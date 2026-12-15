use super::*;
use a206_core::{
    Goal, GoalDraft, WorkAssignee, WorkItem, WorkItemDraft, WorkStatus,
    operations::{
        MAX_BLOCKED_REASON, MAX_DESCRIPTION, MAX_GOALS_PER_PROJECT, MAX_TITLE,
        MAX_WORK_ITEMS_PER_PROJECT,
    },
};
use std::collections::BTreeSet;

impl Gateway {
    pub(super) fn save_goal(
        &self,
        draft: GoalDraft,
        expected_revision: Option<u64>,
    ) -> Result<Goal> {
        validate_title(&draft.title, "goal title")?;
        check(
            !draft.outcome.trim().is_empty() && draft.outcome.len() <= MAX_DESCRIPTION,
            GatewayError::Invalid("goal outcome is required and must be within the text limit"),
        )?;
        let mut store = self.lock()?;
        check(
            store
                .state
                .projects
                .iter()
                .any(|project| project.id == draft.project),
            GatewayError::NotFound("goal project not found"),
        )?;
        validate_goal_parent(&store.state.goals, &draft)?;
        let goal = match draft.id {
            Some(id) => {
                let expected = expected_revision.ok_or(GatewayError::Invalid(
                    "goal revision is required for updates",
                ))?;
                let existing = store
                    .state
                    .goals
                    .iter()
                    .find(|goal| goal.id == id)
                    .ok_or(GatewayError::NotFound("goal not found"))?;
                check(
                    existing.revision == expected,
                    GatewayError::Conflict("goal changed since it was read"),
                )?;
                check(
                    existing.project == draft.project,
                    GatewayError::Invalid("a goal cannot be moved to another project"),
                )?;
                Goal {
                    id,
                    project: existing.project,
                    parent: draft.parent,
                    title: draft.title.trim().to_owned(),
                    outcome: draft.outcome.trim().to_owned(),
                    status: draft.status,
                    revision: existing
                        .revision
                        .checked_add(1)
                        .ok_or(GatewayError::Conflict("goal revision is exhausted"))?,
                }
            }
            None => {
                check(
                    expected_revision.is_none(),
                    GatewayError::Invalid("a new goal cannot have an expected revision"),
                )?;
                check(
                    store
                        .state
                        .goals
                        .iter()
                        .filter(|goal| goal.project == draft.project)
                        .count()
                        < MAX_GOALS_PER_PROJECT,
                    GatewayError::Conflict("project goal capacity reached"),
                )?;
                Goal {
                    id: Id::new_v4(),
                    project: draft.project,
                    parent: draft.parent,
                    title: draft.title.trim().to_owned(),
                    outcome: draft.outcome.trim().to_owned(),
                    status: draft.status,
                    revision: 1,
                }
            }
        };
        if let Some(id) = draft.id {
            let existing = store
                .state
                .goals
                .iter_mut()
                .find(|existing| existing.id == id)
                .ok_or(GatewayError::NotFound("goal not found"))?;
            *existing = goal.clone();
        } else {
            store.state.goals.push(goal.clone());
        }
        store.persist(Some(EventKind::GoalChanged {
            project: goal.project,
            goal: goal.id,
        }))?;
        Ok(goal)
    }

    pub(super) async fn save_work_item(
        &self,
        draft: WorkItemDraft,
        expected_revision: Option<u64>,
    ) -> Result<WorkItem> {
        validate_title(&draft.title, "work item title")?;
        check(
            draft.description.len() <= MAX_DESCRIPTION,
            GatewayError::Invalid("work item description exceeds the text limit"),
        )?;
        validate_blocked_reason(draft.status, draft.blocked_reason.as_deref())?;
        let unchanged_assignment = {
            let store = self.lock()?;
            draft
                .id
                .and_then(|id| store.state.work_items.iter().find(|item| item.id == id))
                .is_some_and(|item| item.assignee == draft.assignee)
        };
        if !unchanged_assignment && let Some(assignee) = &draft.assignee {
            match assignee {
                WorkAssignee::Profile(id) => {
                    self.agent_profile(id.clone()).await?;
                }
                WorkAssignee::Team(id) => {
                    self.agent_team(id.clone()).await?;
                }
            }
        } else if draft.assignee.is_none() {
            check(
                draft.requested_capabilities.is_empty(),
                GatewayError::Invalid("capabilities require an assigned profile or team"),
            )?;
        }

        let mut store = self.lock()?;
        check(
            store
                .state
                .projects
                .iter()
                .any(|project| project.id == draft.project),
            GatewayError::NotFound("work item project not found"),
        )?;
        validate_work_item_links(&store.state, &draft)?;
        let project = store
            .state
            .projects
            .iter()
            .find(|project| project.id == draft.project)
            .ok_or(GatewayError::NotFound("work item project not found"))?;
        let manager = store.thread(project.manager)?;
        let unchanged_capabilities = draft
            .id
            .and_then(|id| store.state.work_items.iter().find(|item| item.id == id))
            .is_some_and(|item| item.requested_capabilities == draft.requested_capabilities);
        if !unchanged_capabilities {
            check(
                draft
                    .requested_capabilities
                    .is_subset(&manager.grant.capabilities),
                GatewayError::Denied(
                    "requested capabilities exceed the project coordinator's grants",
                ),
            )?;
        }

        let item = match draft.id {
            Some(id) => {
                let expected = expected_revision.ok_or(GatewayError::Invalid(
                    "work item revision is required for updates",
                ))?;
                let existing = store
                    .state
                    .work_items
                    .iter()
                    .find(|item| item.id == id)
                    .ok_or(GatewayError::NotFound("work item not found"))?;
                check(
                    existing.revision == expected,
                    GatewayError::Conflict("work item changed since it was read"),
                )?;
                check(
                    existing.project == draft.project,
                    GatewayError::Invalid("a work item cannot be moved to another project"),
                )?;
                if existing.thread.is_some() {
                    check(
                        same_started_work(existing, &draft),
                        GatewayError::Conflict(
                            "started work cannot be reassigned or rewritten; create a follow-up item",
                        ),
                    )?;
                }
                WorkItem {
                    id,
                    project: existing.project,
                    parent: draft.parent,
                    goal: draft.goal,
                    title: draft.title.trim().to_owned(),
                    description: draft.description,
                    status: draft.status,
                    priority: draft.priority,
                    assignee: draft.assignee,
                    requested_capabilities: draft.requested_capabilities,
                    blocked_reason: normalized_blocked_reason(draft.status, draft.blocked_reason),
                    thread: existing.thread,
                    brief_admitted: existing.brief_admitted,
                    run_state: existing.run_state.clone(),
                    run_error: existing.run_error.clone(),
                    revision: existing
                        .revision
                        .checked_add(1)
                        .ok_or(GatewayError::Conflict("work item revision is exhausted"))?,
                }
            }
            None => {
                check(
                    expected_revision.is_none(),
                    GatewayError::Invalid("a new work item cannot have an expected revision"),
                )?;
                check(
                    store
                        .state
                        .work_items
                        .iter()
                        .filter(|item| item.project == draft.project)
                        .count()
                        < MAX_WORK_ITEMS_PER_PROJECT,
                    GatewayError::Conflict("project work item capacity reached"),
                )?;
                WorkItem {
                    id: Id::new_v4(),
                    project: draft.project,
                    parent: draft.parent,
                    goal: draft.goal,
                    title: draft.title.trim().to_owned(),
                    description: draft.description,
                    status: draft.status,
                    priority: draft.priority,
                    assignee: draft.assignee,
                    requested_capabilities: draft.requested_capabilities,
                    blocked_reason: normalized_blocked_reason(draft.status, draft.blocked_reason),
                    thread: None,
                    brief_admitted: false,
                    run_state: None,
                    run_error: None,
                    revision: 1,
                }
            }
        };
        if let Some(id) = draft.id {
            let existing = store
                .state
                .work_items
                .iter_mut()
                .find(|existing| existing.id == id)
                .ok_or(GatewayError::NotFound("work item not found"))?;
            *existing = item.clone();
        } else {
            store.state.work_items.push(item.clone());
        }
        store.persist(Some(EventKind::WorkItemChanged {
            project: item.project,
            item: item.id,
        }))?;
        Ok(item)
    }

    pub(super) async fn start_work_item(&self, id: Id) -> Result<Reply> {
        {
            let mut starts = self.work_starts.lock().map_err(poisoned("work starts"))?;
            check(
                starts.insert(id),
                GatewayError::Conflict("work item is already starting"),
            )?;
        }
        let gateway = self.clone();
        tokio::spawn(async move {
            struct Starting(Arc<Mutex<BTreeSet<Id>>>, Id);
            impl Drop for Starting {
                fn drop(&mut self) {
                    if let Ok(mut starts) = self.0.lock() {
                        starts.remove(&self.1);
                    }
                }
            }
            let _starting = Starting(gateway.work_starts.clone(), id);
            gateway.dispatch_work_item(id).await
        })
        .await?
    }

    async fn dispatch_work_item(&self, id: Id) -> Result<Reply> {
        let Reply::Thread(thread) = self.prepare_work_item(id).await? else {
            return Err(GatewayError::Invalid(
                "gateway did not prepare the work item",
            ));
        };
        let text = {
            let store = self.lock()?;
            let item = store
                .state
                .work_items
                .iter()
                .find(|item| item.id == id)
                .ok_or(GatewayError::NotFound("work item not found"))?;
            if item.brief_admitted {
                let mut thread = *thread;
                if let Some(state) = &item.run_state {
                    thread.state = state.clone();
                    thread.error = item.run_error.clone();
                }
                return Ok(Reply::Thread(Box::new(thread)));
            }
            let project = store
                .state
                .projects
                .iter()
                .find(|project| project.id == item.project)
                .ok_or(GatewayError::NotFound("work item project not found"))?;
            check(
                item.requested_capabilities
                    .is_subset(&store.thread(project.manager)?.grant.capabilities),
                GatewayError::Denied(
                    "requested capabilities exceed the project coordinator's grants",
                ),
            )?;
            let goal = item
                .goal
                .and_then(|id| store.state.goals.iter().find(|goal| goal.id == id));
            item.prompt(goal)
        };
        let reply = self
            .send(thread.id, text, vec![], vec![], Some(id), None)
            .await?;
        if let Reply::Thread(result) = &reply {
            let mut store = self.lock()?;
            let item = store
                .state
                .work_items
                .iter_mut()
                .find(|item| item.id == id)
                .ok_or(GatewayError::NotFound("work item not found"))?;
            item.run_state = Some(result.state.clone());
            item.run_error = result.error.clone();
            item.revision = item
                .revision
                .checked_add(1)
                .ok_or(GatewayError::Conflict("work item revision is exhausted"))?;
            let project = item.project;
            store.persist(Some(EventKind::WorkItemChanged { project, item: id }))?;
        }
        Ok(reply)
    }

    async fn prepare_work_item(&self, id: Id) -> Result<Reply> {
        let item = {
            let store = self.lock()?;
            let item = store
                .state
                .work_items
                .iter()
                .find(|item| item.id == id)
                .cloned()
                .ok_or(GatewayError::NotFound("work item not found"))?;
            check(
                !matches!(item.status, WorkStatus::Done | WorkStatus::Cancelled),
                GatewayError::Conflict("completed or cancelled work cannot be started"),
            )?;
            if let Some(thread) = item.thread {
                let project = store
                    .state
                    .projects
                    .iter()
                    .find(|project| project.id == item.project)
                    .ok_or(GatewayError::NotFound("work item project not found"))?;
                let existing = store.thread(thread)?.clone();
                check(
                    existing.project == Some(item.project)
                        && existing.parent == Some(project.manager),
                    GatewayError::Conflict("work conversation no longer belongs to its project"),
                )?;
                return Ok(Reply::Thread(Box::new(existing)));
            }
            item
        };
        let (profile, team) = match item.assignee.as_ref() {
            Some(WorkAssignee::Profile(id)) => (self.agent_profile(id.clone()).await?, None),
            Some(WorkAssignee::Team(id)) => {
                let (_, profile, team) = self.agent_team(id.clone()).await?;
                (profile, Some(team))
            }
            None => {
                return Err(GatewayError::Invalid(
                    "assign this work item before starting it",
                ));
            }
        };

        let mut store = self.lock()?;
        let item_index = store
            .state
            .work_items
            .iter()
            .position(|current| current.id == id)
            .ok_or(GatewayError::NotFound("work item not found"))?;
        let current = store.state.work_items[item_index].clone();
        if let Some(thread) = current.thread {
            return Ok(Reply::Thread(Box::new(store.thread(thread)?.clone())));
        }
        check(
            current.revision == item.revision && current.assignee == item.assignee,
            GatewayError::Conflict("work item changed while its assignee was being loaded"),
        )?;
        check(
            !matches!(current.status, WorkStatus::Done | WorkStatus::Cancelled),
            GatewayError::Conflict("completed or cancelled work cannot be started"),
        )?;
        let project = store
            .state
            .projects
            .iter()
            .find(|project| project.id == current.project)
            .cloned()
            .ok_or(GatewayError::NotFound("work item project not found"))?;
        let parent = store.thread(project.manager)?;
        check(
            parent.project == Some(project.id) && parent.parent.is_none(),
            GatewayError::Conflict("project coordinator conversation is unavailable"),
        )?;
        check(
            parent.team.is_none(),
            GatewayError::Denied("a team cannot be started inside another team"),
        )?;
        check(
            current
                .requested_capabilities
                .is_subset(&parent.grant.capabilities),
            GatewayError::Conflict(
                "project coordinator grants changed; update the work item's requested capabilities",
            ),
        )?;
        let Some((mode, model)) = a206_core::profiles::delegation(
            Some(&profile),
            &parent.subagent_models,
            &store.state.settings.providers,
        ) else {
            return Err(GatewayError::Denied(
                "assigned profile has no model permitted by the project coordinator",
            ));
        };
        let mut thread = super::profiles::subagent(
            &store,
            project.manager,
            Spawn {
                title: current.title.clone(),
                mode,
                model,
                requested: current.requested_capabilities.clone(),
                profile: Some(profile.id.clone()),
            },
            Some(&profile),
        )?;
        if let Some(team) = team {
            thread.subagent_models = parent.subagent_models.clone();
            thread.tool_permissions = parent.strictest_tool_settings();
            thread.team = Some(Box::new(team));
        }
        let updated = &mut store.state.work_items[item_index];
        updated.thread = Some(thread.id);
        updated.status = WorkStatus::InProgress;
        updated.blocked_reason = None;
        updated.revision = updated
            .revision
            .checked_add(1)
            .ok_or(GatewayError::Conflict("work item revision is exhausted"))?;
        store.state.threads.push(thread.clone());
        store.persist(Some(EventKind::WorkItemChanged {
            project: current.project,
            item: current.id,
        }))?;
        Ok(Reply::Thread(Box::new(thread)))
    }
}

fn validate_title(title: &str, label: &'static str) -> Result<()> {
    check(
        !title.trim().is_empty() && title.trim().len() <= MAX_TITLE,
        GatewayError::Invalid(label),
    )
}

fn validate_goal_parent(goals: &[Goal], draft: &GoalDraft) -> Result<()> {
    let mut cursor = draft.parent;
    let mut seen = BTreeSet::new();
    while let Some(parent_id) = cursor {
        check(
            Some(parent_id) != draft.id && seen.insert(parent_id),
            GatewayError::Invalid("goal hierarchy cannot contain a cycle"),
        )?;
        let parent = goals
            .iter()
            .find(|goal| goal.id == parent_id)
            .ok_or(GatewayError::NotFound("parent goal not found"))?;
        check(
            parent.project == draft.project,
            GatewayError::Invalid("parent goal belongs to another project"),
        )?;
        cursor = parent.parent;
    }
    Ok(())
}

fn validate_work_item_links(state: &Snapshot, draft: &WorkItemDraft) -> Result<()> {
    if let Some(goal_id) = draft.goal {
        let goal = state
            .goals
            .iter()
            .find(|goal| goal.id == goal_id)
            .ok_or(GatewayError::NotFound("work item goal not found"))?;
        check(
            goal.project == draft.project,
            GatewayError::Invalid("work item goal belongs to another project"),
        )?;
    }
    let mut cursor = draft.parent;
    let mut seen = BTreeSet::new();
    while let Some(parent_id) = cursor {
        check(
            Some(parent_id) != draft.id && seen.insert(parent_id),
            GatewayError::Invalid("work item hierarchy cannot contain a cycle"),
        )?;
        let parent = state
            .work_items
            .iter()
            .find(|item| item.id == parent_id)
            .ok_or(GatewayError::NotFound("parent work item not found"))?;
        check(
            parent.project == draft.project,
            GatewayError::Invalid("parent work item belongs to another project"),
        )?;
        cursor = parent.parent;
    }
    Ok(())
}

fn validate_blocked_reason(status: WorkStatus, reason: Option<&str>) -> Result<()> {
    if status == WorkStatus::Blocked {
        check(
            reason.is_some_and(|reason| {
                !reason.trim().is_empty() && reason.trim().len() <= MAX_BLOCKED_REASON
            }),
            GatewayError::Invalid("blocked work requires a reason within the text limit"),
        )?;
    } else if let Some(reason) = reason {
        check(
            reason.len() <= MAX_BLOCKED_REASON,
            GatewayError::Invalid("blocked reason exceeds the text limit"),
        )?;
    }
    Ok(())
}

fn normalized_blocked_reason(status: WorkStatus, reason: Option<String>) -> Option<String> {
    reason
        .map(|reason| reason.trim().to_owned())
        .filter(|reason| !reason.is_empty())
        .filter(|_| status == WorkStatus::Blocked)
}

fn same_started_work(existing: &WorkItem, draft: &WorkItemDraft) -> bool {
    existing.parent == draft.parent
        && existing.goal == draft.goal
        && existing.title == draft.title.trim()
        && existing.description == draft.description
        && existing.priority == draft.priority
        && existing.assignee == draft.assignee
        && existing.requested_capabilities == draft.requested_capabilities
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{
        AgentProfileDraft, AgentTeamDraft, Capability, Catalog, ModelInfo, ModelKey, ProviderApi,
        ProviderConfig, TeamRole,
    };
    use a206_protocol::Request;
    use std::path::Path;

    async fn call(gateway: &Gateway, command: Command) -> Reply {
        gateway
            .request(Request {
                id: Id::new_v4(),
                body: command,
            })
            .await
            .body
    }

    async fn project(gateway: &Gateway, root: &Path, name: &str) -> Project {
        match call(
            gateway,
            Command::CreateProject {
                name: name.into(),
                root: root.to_path_buf(),
                create: false,
            },
        )
        .await
        {
            Reply::Project(project) => project,
            reply => panic!("project creation failed: {reply:?}"),
        }
    }

    fn goal(project: Id) -> GoalDraft {
        GoalDraft {
            id: None,
            project,
            parent: None,
            title: "Ship the project".into(),
            outcome: "The project has a verified release.".into(),
            status: GoalStatus::Active,
        }
    }

    fn work_item(project: Id) -> WorkItemDraft {
        WorkItemDraft {
            id: None,
            project,
            parent: None,
            goal: None,
            title: "Prepare release notes".into(),
            description: "Summarize the user-visible changes.".into(),
            status: WorkStatus::Todo,
            priority: a206_core::WorkPriority::Normal,
            assignee: None,
            requested_capabilities: BTreeSet::new(),
            blocked_reason: None,
        }
    }

    #[tokio::test]
    async fn project_work_validates_links_blockers_and_revisions() {
        let state = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(state.path()).unwrap();
        let first = project(&gateway, workspace.path(), "First").await;
        let second = project(&gateway, workspace.path(), "Second").await;
        let Reply::Goal(goal) = call(
            &gateway,
            Command::SaveGoal {
                draft: goal(first.id),
                expected_revision: None,
            },
        )
        .await
        else {
            panic!("goal saved");
        };

        let mut wrong_project = work_item(second.id);
        wrong_project.goal = Some(goal.id);
        let Reply::Error(report) = call(
            &gateway,
            Command::SaveWorkItem {
                draft: wrong_project,
                expected_revision: None,
            },
        )
        .await
        else {
            panic!("cross-project goal refused");
        };
        assert_eq!(report.kind, ErrorKind::InvalidRequest);

        let mut draft = work_item(first.id);
        draft.goal = Some(goal.id);
        let Reply::WorkItem(parent) = call(
            &gateway,
            Command::SaveWorkItem {
                draft,
                expected_revision: None,
            },
        )
        .await
        else {
            panic!("work item saved");
        };
        let mut child_draft = work_item(first.id);
        child_draft.parent = Some(parent.id);
        child_draft.goal = Some(goal.id);
        let Reply::WorkItem(child) = call(
            &gateway,
            Command::SaveWorkItem {
                draft: child_draft,
                expected_revision: None,
            },
        )
        .await
        else {
            panic!("child work item saved");
        };
        let mut cycle = WorkItemDraft {
            id: Some(parent.id),
            project: parent.project,
            parent: Some(child.id),
            goal: parent.goal,
            title: parent.title.clone(),
            description: parent.description.clone(),
            status: parent.status,
            priority: parent.priority,
            assignee: parent.assignee.clone(),
            requested_capabilities: parent.requested_capabilities.clone(),
            blocked_reason: None,
        };
        let Reply::Error(report) = call(
            &gateway,
            Command::SaveWorkItem {
                draft: cycle.clone(),
                expected_revision: Some(parent.revision),
            },
        )
        .await
        else {
            panic!("cyclic work items refused");
        };
        assert_eq!(report.kind, ErrorKind::InvalidRequest);

        cycle.parent = None;
        cycle.status = WorkStatus::Blocked;
        let Reply::Error(report) = call(
            &gateway,
            Command::SaveWorkItem {
                draft: cycle.clone(),
                expected_revision: Some(parent.revision),
            },
        )
        .await
        else {
            panic!("blocked item without a reason refused");
        };
        assert_eq!(report.kind, ErrorKind::InvalidRequest);

        cycle.blocked_reason = Some("Waiting on a review.".into());
        let Reply::WorkItem(blocked) = call(
            &gateway,
            Command::SaveWorkItem {
                draft: cycle.clone(),
                expected_revision: Some(parent.revision),
            },
        )
        .await
        else {
            panic!("blocked item with a reason saved");
        };
        assert_eq!(blocked.status, WorkStatus::Blocked);
        assert_eq!(blocked.revision, parent.revision + 1);
        let Reply::Error(report) = call(
            &gateway,
            Command::SaveWorkItem {
                draft: cycle,
                expected_revision: Some(parent.revision),
            },
        )
        .await
        else {
            panic!("stale revision refused");
        };
        assert_eq!(report.kind, ErrorKind::Conflict);
    }

    #[tokio::test]
    async fn starting_assigned_profile_or_team_links_work_under_the_project_coordinator() {
        let state = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(state.path()).unwrap();
        let project = project(&gateway, workspace.path(), "Operations").await;

        let profile_dir = state.path().join(a206_core::profiles::DIRECTORY);
        for id in ["coordinator", "member"] {
            crate::agent_profiles::save(
                &profile_dir,
                AgentProfileDraft {
                    id: id.into(),
                    name: id.into(),
                    description: None,
                    mode: Some(Mode::Plan),
                    model: None,
                    connection: None,
                    capabilities: Some([Capability::ReadWorkspace].into()),
                    instructions: String::new(),
                },
                None,
            )
            .unwrap();
        }
        crate::agent_teams::save(
            &state.path().join(a206_core::teams::DIRECTORY),
            &profile_dir,
            AgentTeamDraft {
                id: "research".into(),
                name: "Research".into(),
                description: None,
                coordinator: "coordinator".into(),
                members: vec!["member".into()],
                instructions: String::new(),
            },
            None,
        )
        .unwrap();

        let provider = Id::new_v4();
        let model = ModelKey {
            provider,
            model: format!("model-{}", Id::new_v4().simple()),
        };
        {
            let mut store = gateway.lock().unwrap();
            store.state.settings.providers.push(ProviderConfig {
                id: provider,
                label: "Operations test".into(),
                base_url: "https://provider.invalid".into(),
                credential: None,
                api: ProviderApi::default(),
                shared: false,
            });
            store.state.catalogs.push(Catalog {
                provider,
                source: "operations test".into(),
                fetched_at: 0,
                expires_at: u64::MAX,
                models: vec![ModelInfo {
                    key: model.clone(),
                    name: "operations model".into(),
                    context_limit: None,
                    output_limit: None,
                    input_cost_per_token: None,
                    output_cost_per_token: None,
                    reasoning: None,
                    reasoning_efforts: vec![],
                    reasoning_object: false,
                    image_input: None,
                }],
                balance: None,
                balance_currency: None,
                token_balance: None,
            });
            let manager = store.thread_mut(project.manager).unwrap();
            manager.grant.capabilities.insert(Capability::ReadWorkspace);
            store.persist(None).unwrap();
        }
        assert!(matches!(
            call(
                &gateway,
                Command::SetSubagentModel {
                    id: project.manager,
                    model: model.clone(),
                    allowed: true
                }
            )
            .await,
            Reply::Ok
        ));

        let mut retry_draft = work_item(project.id);
        retry_draft.assignee = Some(WorkAssignee::Profile("coordinator".into()));
        retry_draft
            .requested_capabilities
            .insert(Capability::ReadWorkspace);
        let Reply::WorkItem(retry_item) = call(
            &gateway,
            Command::SaveWorkItem {
                draft: retry_draft,
                expected_revision: None,
            },
        )
        .await
        else {
            panic!("retry task saved")
        };
        let Reply::Thread(prepared) = gateway.prepare_work_item(retry_item.id).await.unwrap()
        else {
            panic!("retry task prepared")
        };
        {
            let mut store = gateway.lock().unwrap();
            store
                .thread_mut(project.manager)
                .unwrap()
                .grant
                .capabilities
                .remove(&Capability::ReadWorkspace);
            store.persist(None).unwrap();
        }
        assert!(matches!(
            call(
                &gateway,
                Command::StartWorkItem {
                    item: retry_item.id
                }
            )
            .await,
            Reply::Error(_)
        ));
        assert!(
            !gateway
                .snapshot()
                .unwrap()
                .work_items
                .iter()
                .find(|item| item.id == retry_item.id)
                .unwrap()
                .brief_admitted
        );
        {
            let mut store = gateway.lock().unwrap();
            store
                .thread_mut(project.manager)
                .unwrap()
                .grant
                .capabilities
                .insert(Capability::ReadWorkspace);
            store.persist(None).unwrap();
        }
        let Reply::Thread(retried) = call(
            &gateway,
            Command::StartWorkItem {
                item: retry_item.id,
            },
        )
        .await
        else {
            panic!("retry task started")
        };
        assert_eq!(retried.id, prepared.id);
        assert_eq!(
            retried
                .messages
                .iter()
                .filter(|message| message.role == Role::User)
                .count(),
            1
        );

        for (assignee, title) in [
            (WorkAssignee::Profile("coordinator".into()), "Profile task"),
            (WorkAssignee::Team("research".into()), "Team task"),
        ] {
            let mut draft = work_item(project.id);
            draft.title = title.into();
            draft.assignee = Some(assignee);
            draft
                .requested_capabilities
                .insert(Capability::ReadWorkspace);
            let Reply::WorkItem(item) = call(
                &gateway,
                Command::SaveWorkItem {
                    draft,
                    expected_revision: None,
                },
            )
            .await
            else {
                panic!("assigned task saved");
            };
            let Reply::Thread(thread) =
                call(&gateway, Command::StartWorkItem { item: item.id }).await
            else {
                panic!("assigned task started");
            };
            assert_eq!(thread.parent, Some(project.manager));
            assert_eq!(thread.project, Some(project.id));
            assert!(
                thread
                    .grant
                    .capabilities
                    .contains(&Capability::ReadWorkspace)
            );
            let saved = gateway.snapshot().unwrap();
            let linked = saved
                .work_items
                .iter()
                .find(|candidate| candidate.id == item.id)
                .unwrap();
            assert_eq!(linked.thread, Some(thread.id));
            assert_eq!(linked.status, WorkStatus::InProgress);
            assert!(linked.brief_admitted);
            assert_eq!(linked.run_state, Some(thread.state.clone()));
            assert_eq!(
                thread
                    .messages
                    .iter()
                    .filter(|message| message.role == Role::User)
                    .count(),
                1
            );
            let Reply::Thread(repeated) =
                call(&gateway, Command::StartWorkItem { item: item.id }).await
            else {
                panic!("repeated start should return the existing thread");
            };
            assert_eq!(repeated.id, thread.id);
            assert_eq!(
                repeated
                    .messages
                    .iter()
                    .filter(|message| message.role == Role::User)
                    .count(),
                1
            );
            {
                let mut store = gateway.lock().unwrap();
                let follow_up = store.thread_mut(thread.id).unwrap();
                follow_up.state = RunState::Complete;
                follow_up.error = None;
                store.persist(None).unwrap();
            }
            let Reply::Thread(repeated_after_follow_up) =
                call(&gateway, Command::StartWorkItem { item: item.id }).await
            else {
                panic!("repeated start should return the assigned run outcome");
            };
            assert_eq!(repeated_after_follow_up.state, thread.state);
            assert_eq!(repeated_after_follow_up.error, thread.error);
            {
                let mut store = gateway.lock().unwrap();
                store
                    .thread_mut(project.manager)
                    .unwrap()
                    .grant
                    .capabilities
                    .remove(&Capability::ReadWorkspace);
                store.persist(None).unwrap();
            }
            let closed = WorkItemDraft {
                id: Some(linked.id),
                project: linked.project,
                parent: linked.parent,
                goal: linked.goal,
                title: linked.title.clone(),
                description: linked.description.clone(),
                status: WorkStatus::Done,
                priority: linked.priority,
                assignee: linked.assignee.clone(),
                requested_capabilities: linked.requested_capabilities.clone(),
                blocked_reason: None,
            };
            assert!(matches!(
                call(
                    &gateway,
                    Command::SaveWorkItem {
                        draft: closed,
                        expected_revision: Some(linked.revision)
                    }
                )
                .await,
                Reply::WorkItem(_)
            ));
            {
                let mut store = gateway.lock().unwrap();
                store
                    .thread_mut(project.manager)
                    .unwrap()
                    .grant
                    .capabilities
                    .insert(Capability::ReadWorkspace);
                store.persist(None).unwrap();
            }
            if title == "Team task" {
                assert_eq!(
                    thread.team.as_ref().map(|team| team.role),
                    Some(TeamRole::Coordinator)
                );
            } else {
                assert!(thread.team.is_none());
            }
        }
    }
}
