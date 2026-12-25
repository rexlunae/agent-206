//! Thread annotations, policy-gated deletion, cursor-paginated listing,
//! conversation fork, and race-free event subscriptions (GW-008, GW-009, RUN-005).
use super::{Gateway, GatewayError, Result, poisoned};
use crate::{error::check, provider::now, store::ReplayResult};
use a206_core::{
    Clearable, Event, EventKind, Grant, Id, MAX_THREAD_TITLE_LEN, Mode, ModelKey, Reply, RunState,
    Thread, ThreadListFilter, ToolPermission, triggers::TriggerAction,
};
use std::collections::{BTreeMap, BTreeSet};

/// Construct a new conversation stamped with the gateway's current Unix
/// timestamp so every newly created thread (standalone, coordinator, helper,
/// messenger, staffed agent, or fork) sorts ahead of legacy unstamped records.
pub(super) fn new_thread(title: String, mode: Mode) -> Thread {
    let ts = now();
    let mut thread = Thread::new(title, mode);
    thread.created_at = ts;
    thread.updated_at = ts;
    thread
}

/// Outcome of [`Gateway::subscribe`] (GW-008).
#[derive(Debug)]
pub enum SubscribeOutcome {
    /// Catch-up events strictly after the requested cursor, followed by a live
    /// broadcast stream cut atomically under the store lock.
    Subscribed {
        last_event: u64,
        replay: Vec<Event>,
        live: tokio::sync::broadcast::Receiver<Event>,
    },
    /// The requested cursor is outside the retained replay window; the client
    /// must fetch a fresh `Snapshot` and resubscribe from `last_event`.
    ResyncRequired {
        last_event: u64,
        earliest_available: u64,
    },
}

fn default_fork_title(source_title: &str) -> String {
    const SUFFIX: &str = " (fork)";
    let max_prefix = MAX_THREAD_TITLE_LEN.saturating_sub(SUFFIX.len());
    let prefix = if source_title.len() <= max_prefix {
        source_title
    } else {
        let mut end = max_prefix;
        while !source_title.is_char_boundary(end) {
            end -= 1;
        }
        &source_title[..end]
    };
    format!("{prefix}{SUFFIX}")
}

impl Gateway {
    /// Subscribe to committed journal events starting strictly after `since`
    /// (GW-008). Subscribes to the live broadcast channel while holding the
    /// store lock so no event can slip between SQLite replay and live delivery.
    pub fn subscribe(&self, since: u64) -> Result<SubscribeOutcome> {
        check(
            !self.locked.load(std::sync::atomic::Ordering::SeqCst),
            GatewayError::EnvironmentLocked,
        )?;
        let store = self.lock()?;
        let live = store.subscribe_events();
        match store.events_for_subscribe(since)? {
            ReplayResult::Replay { last_event, events } => Ok(SubscribeOutcome::Subscribed {
                last_event,
                replay: events,
                live,
            }),
            ReplayResult::ResyncRequired {
                last_event,
                earliest_available,
            } => Ok(SubscribeOutcome::ResyncRequired {
                last_event,
                earliest_available,
            }),
        }
    }

    /// Current durable event sequence number.
    pub(crate) fn last_event_sequence(&self) -> u64 {
        self.lock().map_or(0, |store| store.state.last_event)
    }

    pub(super) fn update_thread_annotations(
        &self,
        thread: Id,
        title: Option<String>,
        archived: Option<bool>,
        starred: Option<bool>,
        tags: Option<Vec<String>>,
        group_id: Clearable<String>,
    ) -> Result<Reply> {
        if let Some(ref title) = title {
            a206_core::threads::validate_title(title)?;
        }
        let validated_tags = tags
            .as_deref()
            .map(a206_core::threads::validate_tags)
            .transpose()?;
        let validated_group = match group_id {
            Clearable::Unchanged => None,
            Clearable::Clear => Some(None),
            Clearable::Set(raw) => Some(a206_core::threads::validate_group_id(Some(&raw))?),
        };

        let mut store = self.lock()?;
        let target = store.thread_mut(thread)?;
        let mut renamed = false;
        if let Some(title) = title {
            if target.title != title {
                renamed = true;
            }
            target.title = title;
        }
        if let Some(archived) = archived {
            target.annotations.archived = archived;
        }
        if let Some(starred) = starred {
            target.annotations.starred = starred;
        }
        if let Some(tags) = validated_tags {
            target.annotations.tags = tags;
        }
        if let Some(group) = validated_group {
            target.annotations.group_id = group;
        }
        target.updated_at = now();
        let updated = target.clone();
        let mut events = vec![EventKind::ThreadChanged { id: thread }];
        if renamed {
            events.push(EventKind::ThreadRenamed { id: thread });
        }
        store.persist_all(events)?;
        Ok(Reply::Thread(Box::new(updated)))
    }

    /// User-only conversation deletion (GW-009). Refuses deleting a thread with
    /// an active run (`Running` or `Cancelling`), a reserved run, or live
    /// dependent references (project coordinator, child helpers, scheduled
    /// messages, triggers, work items, or open tickets). Revokes any
    /// background command sessions owned by the deleted thread.
    pub(super) fn delete_thread(&self, thread: Id) -> Result<Reply> {
        let mut store = self.lock()?;
        let active_state = store.thread(thread)?.state.is_active();
        let has_running = self
            .running
            .lock()
            .map_err(poisoned("run"))?
            .contains_key(&thread);
        let has_reserved = self
            .reserved
            .lock()
            .map_err(poisoned("run"))?
            .values()
            .any(|(child, _)| *child == thread);
        check(
            !active_state && !has_running && !has_reserved,
            GatewayError::Conflict("cancel the active run before deleting this conversation"),
        )?;
        check(
            !store.state.projects.iter().any(|p| p.manager == thread),
            GatewayError::Conflict("cannot delete a project's coordinator conversation"),
        )?;
        check(
            !store.state.threads.iter().any(|t| t.parent == Some(thread)),
            GatewayError::Conflict("delete child conversations before deleting this conversation"),
        )?;
        check(
            !store.state.jobs.iter().any(|j| j.thread == thread),
            GatewayError::Conflict(
                "remove scheduled messages targeting this conversation before deleting it",
            ),
        )?;
        check(
            !store.triggers(None)?.iter().any(|t| {
                matches!(
                    t.action,
                    TriggerAction::SendMessage { conversation, .. } if conversation == thread
                )
            }),
            GatewayError::Conflict(
                "remove triggers targeting this conversation before deleting it",
            ),
        )?;
        check(
            !store
                .state
                .work_items
                .iter()
                .any(|w| w.thread == Some(thread)),
            GatewayError::Conflict(
                "this conversation is linked to a work item and cannot be deleted",
            ),
        )?;
        check(
            !store.has_open_ticket_for_conversation(thread)?,
            GatewayError::Conflict("close open tickets using this conversation before deleting it"),
        )?;

        store.state.threads.retain(|t| t.id != thread);
        store
            .state
            .settings
            .pinned_threads
            .retain(|id| *id != thread);
        store.persist(Some(EventKind::ThreadDeleted { id: thread }))?;
        drop(store);

        self.accepting
            .lock()
            .map_err(poisoned("steering"))?
            .remove(&thread);
        self.opened_in_run
            .lock()
            .map_err(poisoned("ticket runs"))?
            .remove(&thread);
        self.run_chains
            .lock()
            .map_err(poisoned("trigger chains"))?
            .remove(&thread);
        self.grants_changed()?;
        Ok(Reply::Ok)
    }

    pub(super) fn list_threads(
        &self,
        cursor: Option<String>,
        limit: u32,
        filter: ThreadListFilter,
    ) -> Result<Reply> {
        let store = self.lock()?;
        Ok(Reply::ThreadPage(store.list_threads(
            cursor.as_deref(),
            limit,
            &filter,
        )?))
    }

    /// Fork a conversation into a new thread copying messages up to
    /// `up_to_message` (inclusive, or the full transcript if `None`), leaving
    /// the source thread untouched (RUN-002, RUN-005).
    pub(super) fn fork_thread(
        &self,
        source: Id,
        up_to_message: Option<Id>,
        title: Option<String>,
        mode: Option<Mode>,
        cwd: Option<String>,
    ) -> Result<Reply> {
        if let Some(ref title) = title {
            a206_core::threads::validate_title(title)?;
        }
        let cwd = super::validate_acp_cwd(cwd)?;

        let mut store = self.lock()?;
        let lineage = super::run::lineage(&store, source)?;
        let orig = lineage[0].clone();
        if let Some(mode) = mode {
            super::check_mode_change(&orig, mode)?;
        }
        let ancestors: Vec<Thread> = lineage[1..].iter().map(|t| (*t).clone()).collect();
        let ancestor_refs: Vec<&Thread> = ancestors.iter().collect();

        let copied_messages = match up_to_message {
            Some(cutoff) => {
                let idx = orig
                    .messages
                    .iter()
                    .position(|m| m.id == cutoff)
                    .ok_or(GatewayError::NotFound("message not found in source thread"))?;
                orig.messages[..=idx].to_vec()
            }
            None => orig.messages.clone(),
        };

        let fork_title = title.unwrap_or_else(|| default_fork_title(&orig.title));
        // Intersect capabilities, model permissions, tool restrictions,
        // approval mode, budget and task scope with every ancestor so detaching
        // a forked helper never regains permissions revoked on a parent.
        let capabilities = crate::tools::scope_capabilities(&orig, &ancestor_refs);
        let model = orig.model.clone().filter(|m| {
            ancestor_refs
                .first()
                .is_none_or(|parent| parent.subagent_models.contains(m))
        });
        let subagent_models: BTreeSet<ModelKey> = if ancestor_refs.is_empty() {
            orig.subagent_models.clone()
        } else {
            orig.subagent_models
                .iter()
                .filter(|m| ancestor_refs.iter().all(|a| a.subagent_models.contains(*m)))
                .cloned()
                .collect()
        };
        let allowed_models: BTreeSet<ModelKey> = subagent_models
            .iter()
            .chain(model.iter())
            .cloned()
            .collect();
        let models: BTreeSet<ModelKey> = orig
            .grant
            .models
            .intersection(&allowed_models)
            .cloned()
            .collect();
        let chain: Vec<&Thread> = std::iter::once(&orig)
            .chain(ancestor_refs.iter().copied())
            .collect();
        let FlatToolScope {
            permissions: tool_permissions,
            named: named_tools,
        } = flatten_tool_scope(&chain, &orig);
        let approval_mode = std::iter::once(&orig)
            .chain(ancestor_refs.iter().copied())
            .map(|t| t.approval_mode)
            .min()
            .unwrap_or(orig.approval_mode);
        let tool_budget = ancestor_refs
            .iter()
            .fold(orig.tool_budget, |budget, ancestor| {
                budget.intersect(ancestor.tool_budget)
            });
        let mut forked = new_thread(fork_title, mode.unwrap_or(orig.mode));
        forked.acp_cwd = cwd;
        forked.project = orig.project;
        forked.parent = None;
        forked.model = model;
        forked.subagent_models = subagent_models;
        forked.grant = Grant {
            capabilities,
            models,
        };
        forked.messages = copied_messages;
        super::run::settle_unfinished(&mut forked);
        forked.state = RunState::Idle;
        forked.effort = orig.effort.clone();
        forked.backend = orig.backend;
        forked.acp_agent = orig.acp_agent.clone();
        forked.tool_permissions = tool_permissions;
        forked.agent_tool_permissions = orig.agent_tool_permissions.clone();
        forked.tool_budget = tool_budget;
        forked.profile = orig.profile.clone();
        forked.team = orig.team.clone();
        forked.named_tools = named_tools;
        forked.helper_models_set = orig.helper_models_set;
        forked.approval_mode = approval_mode;
        forked.agent = orig.agent.clone();
        forked.works_as = orig.works_as.clone();
        forked.forked_from = Some((source, up_to_message));

        store.state.threads.push(forked.clone());
        // The copy must leave room for the shortest admissible prompt (`"x"`,
        // 1 byte) in any conversation (the bound `Send` applies), or the fork
        // would block every send on this gateway. Checked under the lock,
        // before commit.
        let room = store.remaining();
        if !matches!(&room, Ok(left) if *left >= 1 + super::MESSAGE_OVERHEAD + super::run::NEXT_ROUND)
        {
            store.state.threads.pop();
            return Err(room.map_or_else(GatewayError::from, |_| GatewayError::HistoryFull));
        }
        if let Err(error) = store.persist(Some(EventKind::ThreadCreated { id: forked.id })) {
            // `persist` already restores the last committed snapshot on error;
            // only remove the fork by id in case no snapshot exists yet.
            store.state.threads.retain(|t| t.id != forked.id);
            return Err(error.into());
        }
        Ok(Reply::Thread(Box::new(forked)))
    }
}

/// The per-tool settings and task scope a fork keeps once its parent link is
/// gone (see [`flatten_tool_scope`]).
struct FlatToolScope {
    permissions: BTreeMap<String, ToolPermission>,
    named: Option<BTreeSet<String>>,
}

/// Flatten a lineage's tool settings and task scopes into one thread that
/// has no ancestors, with the precedence the live evaluator
/// (`crate::tools::decide_with`) uses: each conversation's own explicit
/// setting first, otherwise its task scope's Deny for a tool its delegator
/// did not name, otherwise the tool's default; the most restrictive wins.
///
/// * A tool some conversation's task scope denies, without that
///   conversation setting it explicitly, stays denied.
/// * Otherwise the fork keeps it in its task list, so a tool a conversation
///   explicitly allowed outside its named list is not lost, and carries the
///   strictest explicit setting. An explicit Allow is kept only when every
///   conversation sets the tool; elsewhere the tool's default applies, which
///   is never looser than what the unset conversation would have given.
///
/// `chain` starts with the forked conversation, then its ancestors. The fork
/// keeps `orig`'s own settings for tools the lineage never mentions.
fn flatten_tool_scope(chain: &[&Thread], orig: &Thread) -> FlatToolScope {
    let mut permissions = orig.tool_permissions.clone();
    if chain.len() == 1 {
        let named = orig.named_tools.as_ref().map(|set| {
            set.iter()
                .map(|name| a206_core::tools::current_tool_name(name).to_owned())
                .collect()
        });
        return FlatToolScope { permissions, named };
    }
    let mut names: BTreeSet<String> = BTreeSet::new();
    for thread in chain {
        names.extend(thread.strictest_tool_settings().into_keys());
        if let Some(named) = &thread.named_tools {
            names.extend(
                named
                    .iter()
                    .map(|name| a206_core::tools::current_tool_name(name).to_owned()),
            );
        }
    }
    let mut named = BTreeSet::new();
    for name in names {
        let mut strictest: Option<ToolPermission> = None;
        let mut scoped_out = false;
        let mut unset = false;
        for thread in chain {
            match thread.strictest_tool_setting(&name) {
                Some(set) => strictest = Some(strictest.map_or(set, |s| s.min(set))),
                None if crate::tools::task_scope(thread, &name).is_some() => scoped_out = true,
                None => unset = true,
            }
        }
        if scoped_out {
            if strictest.is_some() {
                // An explicit setting on another conversation must not lift
                // this denial in the fork.
                permissions.insert(name, ToolPermission::Deny);
            }
            continue;
        }
        named.insert(name.clone());
        match strictest {
            Some(ToolPermission::Allow) if unset => {
                permissions.remove(&name);
            }
            Some(set) => {
                permissions.insert(name, set);
            }
            None => {
                permissions.remove(&name);
            }
        }
    }
    let scoped = chain.iter().any(|t| t.named_tools.is_some());
    FlatToolScope {
        permissions,
        named: scoped.then_some(named),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{gateway::serve_connection, transport};
    use a206_core::{
        Capability, CodingBackend, Command, ErrorKind, MAX_THREAD_TAG_LEN, MAX_THREAD_TAGS,
        Message, Mode, Role, ThreadAnnotations, ToolPermission,
    };
    use a206_protocol::{Request, Response};
    use tokio_util::sync::CancellationToken;

    fn open_gateway() -> (tempfile::TempDir, Gateway) {
        let dir = tempfile::tempdir().unwrap();
        let gw = Gateway::open(dir.path()).unwrap();
        (dir, gw)
    }

    async fn call(gw: &Gateway, body: Command) -> Reply {
        gw.request(Request {
            id: Id::new_v4(),
            body,
        })
        .await
        .body
    }

    #[tokio::test]
    async fn update_thread_annotations_validates_bounds_and_persists() {
        // GW-009: metadata annotations and typed validation errors.
        let (_dir, gw) = open_gateway();
        let Reply::Thread(created) = call(
            &gw,
            Command::CreateThread {
                title: "Initial".into(),
                mode: Mode::Chat,
            },
        )
        .await
        else {
            panic!("expected thread");
        };

        // Valid update sets title, archived, starred, normalized tags, group_id.
        let Reply::Thread(updated) = call(
            &gw,
            Command::UpdateThreadAnnotations {
                thread: created.id,
                title: Some("Renamed".into()),
                archived: Some(true),
                starred: Some(true),
                tags: Some(vec![" work ".into(), "urgent".into(), "work".into()]),
                group_id: Clearable::Set("  sprint-4  ".into()),
            },
        )
        .await
        else {
            panic!("expected updated thread");
        };
        assert_eq!(updated.title, "Renamed");
        assert_eq!(
            updated.annotations,
            ThreadAnnotations {
                archived: true,
                starred: true,
                tags: vec!["work".into(), "urgent".into()],
                group_id: Some("sprint-4".into()),
            }
        );

        // Clearing group_id with Clearable::Clear keeps other fields intact.
        let Reply::Thread(cleared) = call(
            &gw,
            Command::UpdateThreadAnnotations {
                thread: created.id,
                title: None,
                archived: None,
                starred: None,
                tags: None,
                group_id: Clearable::Clear,
            },
        )
        .await
        else {
            panic!("expected updated thread");
        };
        assert_eq!(cleared.annotations.group_id, None);
        assert!(cleared.annotations.archived && cleared.annotations.starred);

        // Exceeding tag count bound fails with InvalidRequest and leaves thread unchanged.
        let too_many = (0..=MAX_THREAD_TAGS).map(|i| format!("t{i}")).collect();
        let Reply::Error(err) = call(
            &gw,
            Command::UpdateThreadAnnotations {
                thread: created.id,
                title: None,
                archived: None,
                starred: None,
                tags: Some(too_many),
                group_id: Clearable::Unchanged,
            },
        )
        .await
        else {
            panic!("expected validation error");
        };
        assert_eq!(err.kind, ErrorKind::InvalidRequest);

        // Exceeding tag length bound fails with InvalidRequest.
        let Reply::Error(err) = call(
            &gw,
            Command::UpdateThreadAnnotations {
                thread: created.id,
                title: None,
                archived: None,
                starred: None,
                tags: Some(vec!["x".repeat(MAX_THREAD_TAG_LEN + 1)]),
                group_id: Clearable::Unchanged,
            },
        )
        .await
        else {
            panic!("expected validation error");
        };
        assert_eq!(err.kind, ErrorKind::InvalidRequest);
    }

    #[tokio::test]
    async fn cancel_transitions_running_to_cancelling_and_delete_refuses_active_runs() {
        // GW-009: RunState::Cancelling transition and policy-gated DeleteThread.
        let (dir, gw) = open_gateway();
        let Reply::Thread(thread) = call(
            &gw,
            Command::CreateThread {
                title: "Active run".into(),
                mode: Mode::Code,
            },
        )
        .await
        else {
            panic!("expected thread");
        };
        let id = thread.id;

        // Simulate an active running thread.
        let token = CancellationToken::new();
        {
            let mut store = gw.lock().unwrap();
            store.thread_mut(id).unwrap().state = RunState::Running;
            store.state.settings.pinned_threads.push(id);
            store.persist(None).unwrap();
        }
        gw.running.lock().unwrap().insert(id, token.clone());

        // DeleteThread refuses Running thread with Conflict.
        let Reply::Error(err) = call(&gw, Command::DeleteThread { thread: id }).await else {
            panic!("expected conflict");
        };
        assert_eq!(err.kind, ErrorKind::Conflict);

        // CancelRun cancels token and transitions Running -> Cancelling.
        assert_eq!(
            call(&gw, Command::CancelRun { thread: id }).await,
            Reply::Ok
        );
        assert!(token.is_cancelled());
        assert_eq!(
            gw.lock().unwrap().thread(id).unwrap().state,
            RunState::Cancelling
        );

        // DeleteThread STILL refuses while Cancelling.
        let Reply::Error(err) = call(&gw, Command::DeleteThread { thread: id }).await else {
            panic!("expected conflict while cancelling");
        };
        assert_eq!(err.kind, ErrorKind::Conflict);

        // Restart recovery settles Cancelling -> Cancelled (GW-009).
        drop(gw);
        let reopened = Gateway::open(dir.path()).unwrap();
        assert_eq!(
            reopened.lock().unwrap().thread(id).unwrap().state,
            RunState::Cancelled
        );

        // Once settled (Cancelled), DeleteThread succeeds atomically, removes
        // from snapshot + pinned_threads + SQLite index, and journals ThreadDeleted.
        let before_seq = reopened.last_event_sequence();
        assert_eq!(
            call(&reopened, Command::DeleteThread { thread: id }).await,
            Reply::Ok
        );
        let snap = reopened.snapshot().unwrap();
        assert!(snap.thread(id).is_none());
        assert!(!snap.settings.pinned_threads.contains(&id));

        let Reply::ThreadPage(page) = call(
            &reopened,
            Command::ListThreads {
                cursor: None,
                limit: 50,
                filter: ThreadListFilter::default(),
            },
        )
        .await
        else {
            panic!("expected ThreadPage");
        };
        assert_eq!(page.total, 0);
        assert!(page.items.is_empty());

        let events = reopened.lock().unwrap().events(before_seq).unwrap();
        assert!(
            events
                .iter()
                .any(|e| e.kind == EventKind::ThreadDeleted { id })
        );

        // Deleting an already deleted thread returns NotFound.
        let Reply::Error(err) = call(&reopened, Command::DeleteThread { thread: id }).await else {
            panic!("expected not found");
        };
        assert_eq!(err.kind, ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn fork_thread_copies_prefix_inherits_narrowed_grants_and_preserves_source() {
        // RUN-002 / RUN-005: ForkThread copies messages up to cutoff inclusive,
        // inherits config & narrowed grants, and keeps source 100% unmodified.
        let (_dir, gw) = open_gateway();
        let Reply::Thread(created) = call(
            &gw,
            Command::CreateThread {
                title: "Original".into(),
                mode: Mode::Plan,
            },
        )
        .await
        else {
            panic!("expected thread");
        };
        let src_id = created.id;
        let project_id = Id::new_v4();
        let model = ModelKey {
            provider: Id::new_v4(),
            model: format!("m-{}", Id::new_v4().simple()),
        };
        let m1 = Message::new(Role::User, "first".into(), 10, CodingBackend::Native);
        let m2 = Message::new(Role::Assistant, "second".into(), 20, CodingBackend::Native);
        let m3 = Message::new(Role::User, "third".into(), 30, CodingBackend::Native);
        {
            let mut store = gw.lock().unwrap();
            let t = store.thread_mut(src_id).unwrap();
            t.project = Some(project_id);
            t.model = Some(model.clone());
            // Deliberately include Execute (outside Plan ceiling) to prove grant narrowing.
            t.grant.capabilities.insert(Capability::ReadWorkspace);
            t.grant.capabilities.insert(Capability::Execute);
            t.grant.models.insert(model.clone());
            t.tool_permissions
                .insert("read_file".into(), ToolPermission::Allow);
            t.messages = vec![m1.clone(), m2.clone(), m3.clone()];
            store.persist(None).unwrap();
        }
        let source_before = gw.lock().unwrap().thread(src_id).unwrap().clone();

        // Fork up to m2 (inclusive).
        let Reply::Thread(partial) = call(
            &gw,
            Command::ForkThread {
                source: src_id,
                up_to_message: Some(m2.id),
                title: Some("Branch A".into()),
                mode: None,
                cwd: None,
            },
        )
        .await
        else {
            panic!("expected forked thread");
        };
        assert_ne!(partial.id, src_id);
        assert_eq!(partial.title, "Branch A");
        assert_eq!(partial.project, Some(project_id));
        assert_eq!(partial.mode, Mode::Plan);
        assert_eq!(partial.model, Some(model.clone()));
        assert_eq!(partial.forked_from, Some((src_id, Some(m2.id))));
        assert_eq!(partial.messages, vec![m1.clone(), m2.clone()]);
        assert_eq!(partial.state, RunState::Idle);
        // Execute is outside Mode::Plan ceiling and must be narrowed out.
        assert!(
            partial
                .grant
                .capabilities
                .contains(&Capability::ReadWorkspace)
        );
        assert!(!partial.grant.capabilities.contains(&Capability::Execute));
        assert_eq!(
            partial.tool_permissions.get("read_file"),
            Some(&ToolPermission::Allow)
        );

        // Full fork (up_to_message: None) gets default title and all 3 messages.
        let Reply::Thread(full) = call(
            &gw,
            Command::ForkThread {
                source: src_id,
                up_to_message: None,
                title: None,
                mode: None,
                cwd: None,
            },
        )
        .await
        else {
            panic!("expected full fork");
        };
        assert_eq!(full.title, "Original (fork)");
        assert_eq!(full.forked_from, Some((src_id, None)));
        assert_eq!(full.messages, vec![m1, m2, m3]);

        // Missing cutoff message returns NotFound.
        let Reply::Error(err) = call(
            &gw,
            Command::ForkThread {
                source: src_id,
                up_to_message: Some(Id::new_v4()),
                title: None,
                mode: None,
                cwd: None,
            },
        )
        .await
        else {
            panic!("expected NotFound");
        };
        assert_eq!(err.kind, ErrorKind::NotFound);

        // Source thread remained 100% unmodified (RUN-002).
        let source_after = gw.lock().unwrap().thread(src_id).unwrap().clone();
        assert_eq!(source_before, source_after);
    }

    #[tokio::test]
    async fn list_threads_command_paginates_filters_and_rejects_bad_cursor() {
        // GW-008, GW-009: gateway ListThreads integration test.
        let (_dir, gw) = open_gateway();
        let mut ids = Vec::new();
        for i in 0..4 {
            let Reply::Thread(t) = call(
                &gw,
                Command::CreateThread {
                    title: format!("Chat {i}"),
                    mode: Mode::Chat,
                },
            )
            .await
            else {
                panic!("expected thread");
            };
            ids.push(t.id);
        }
        // Star two threads and tag one.
        let _ = call(
            &gw,
            Command::UpdateThreadAnnotations {
                thread: ids[1],
                title: None,
                archived: None,
                starred: Some(true),
                tags: Some(vec!["focus".into()]),
                group_id: Clearable::Set("g1".into()),
            },
        )
        .await;
        let _ = call(
            &gw,
            Command::UpdateThreadAnnotations {
                thread: ids[3],
                title: None,
                archived: Some(true),
                starred: Some(true),
                tags: Some(vec!["focus".into()]),
                group_id: Clearable::Unchanged,
            },
        )
        .await;

        let Reply::ThreadPage(page1) = call(
            &gw,
            Command::ListThreads {
                cursor: None,
                limit: 2,
                filter: ThreadListFilter::default(),
            },
        )
        .await
        else {
            panic!("expected ThreadPage");
        };
        assert_eq!(page1.total, 4);
        assert_eq!(page1.items.len(), 2);
        assert!(page1.next_cursor.is_some());

        let Reply::ThreadPage(page2) = call(
            &gw,
            Command::ListThreads {
                cursor: page1.next_cursor.clone(),
                limit: 2,
                filter: ThreadListFilter::default(),
            },
        )
        .await
        else {
            panic!("expected second ThreadPage");
        };
        assert_eq!(page2.total, 4);
        assert_eq!(page2.items.len(), 2);
        assert!(page2.next_cursor.is_none());

        // Filter by starred + archived=false + tag="focus".
        let Reply::ThreadPage(filtered) = call(
            &gw,
            Command::ListThreads {
                cursor: None,
                limit: 0, // defaults to DEFAULT_THREAD_LIST_LIMIT
                filter: ThreadListFilter {
                    archived: Some(false),
                    starred: Some(true),
                    tag: Some("focus".into()),
                    group_id: Some("g1".into()),
                    project_id: None,
                },
            },
        )
        .await
        else {
            panic!("expected filtered ThreadPage");
        };
        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.items[0].id, ids[1]);

        // Malformed cursor returns InvalidRequest.
        let Reply::Error(err) = call(
            &gw,
            Command::ListThreads {
                cursor: Some("not-a-valid-cursor".into()),
                limit: 10,
                filter: ThreadListFilter::default(),
            },
        )
        .await
        else {
            panic!("expected InvalidRequest");
        };
        assert_eq!(err.kind, ErrorKind::InvalidRequest);
    }

    #[tokio::test]
    async fn subscribe_delivers_replay_live_pushes_and_resync_over_transport() {
        // GW-008: in-process Gateway::subscribe AND framed wire transport over serve_connection.
        let (_dir, gw) = open_gateway();

        // Seed 2 events before subscribing.
        let Reply::Thread(t1) = call(
            &gw,
            Command::CreateThread {
                title: "First".into(),
                mode: Mode::Chat,
            },
        )
        .await
        else {
            panic!("expected thread");
        };
        let Reply::Thread(t2) = call(
            &gw,
            Command::CreateThread {
                title: "Second".into(),
                mode: Mode::Chat,
            },
        )
        .await
        else {
            panic!("expected thread");
        };
        let seq_after_two = gw.last_event_sequence();
        assert_eq!(seq_after_two, 2);

        // 1. In-process Gateway::subscribe replays missed event #2 and delivers live event #3.
        let SubscribeOutcome::Subscribed {
            last_event,
            replay,
            mut live,
        } = gw.subscribe(1).unwrap()
        else {
            panic!("expected Subscribed");
        };
        assert_eq!(last_event, 2);
        assert_eq!(replay.len(), 1);
        assert_eq!(replay[0].sequence, 2);
        assert_eq!(replay[0].kind, EventKind::ThreadCreated { id: t2.id });

        // Mutate while subscribed and observe live delivery.
        assert_eq!(
            call(
                &gw,
                Command::RenameThread {
                    id: t1.id,
                    title: "First renamed".into(),
                },
            )
            .await,
            Reply::Ok
        );
        let pushed = live.recv().await.unwrap();
        assert_eq!(pushed.sequence, 3);
        assert_eq!(pushed.kind, EventKind::ThreadRenamed { id: t1.id });

        // 2. Framed transport test over serve_connection with interleaved RPC + push.
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (server_read, server_write) = tokio::io::split(server_io);
        let server_task = tokio::spawn(serve_connection(gw.clone(), server_read, server_write));
        let (mut client_read, mut client_write) = tokio::io::split(client_io);

        let sub_id = Id::new_v4();
        transport::write_frame(
            &mut client_write,
            &Request {
                id: sub_id,
                body: Command::Subscribe { since: 2 },
            },
        )
        .await
        .unwrap();
        let initial: Response<Reply> = transport::read_frame(&mut client_read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(initial.id, sub_id);
        match initial.body {
            Reply::Subscribed {
                subscription,
                last_event,
                replay,
            } => {
                assert_eq!(subscription, sub_id);
                assert_eq!(last_event, 3);
                assert_eq!(replay.len(), 1);
                assert_eq!(replay[0].sequence, 3);
            }
            other => panic!("expected Subscribed, got {other:?}"),
        }

        // Send a normal RPC on the SAME connection and verify BOTH its reply AND
        // the server-pushed EventPush arrive cleanly without interfering!
        let rpc_id = Id::new_v4();
        transport::write_frame(
            &mut client_write,
            &Request {
                id: rpc_id,
                body: Command::RenameThread {
                    id: t2.id,
                    title: "Second renamed".into(),
                },
            },
        )
        .await
        .unwrap();

        let mut got_rpc_reply = false;
        let mut got_push = None;
        for _ in 0..2 {
            let frame: Response<Reply> = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                transport::read_frame(&mut client_read),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap();
            if frame.id == rpc_id {
                assert_eq!(frame.body, Reply::Ok);
                got_rpc_reply = true;
            } else if frame.id == sub_id {
                let Reply::EventPush(event) = frame.body else {
                    panic!("expected EventPush, got {:?}", frame.body);
                };
                got_push = Some(event);
            } else {
                panic!("unexpected frame id: {:?}", frame);
            }
        }
        assert!(got_rpc_reply);
        let pushed_wire = got_push.expect("expected live EventPush over wire");
        assert_eq!(pushed_wire.sequence, 4);
        assert_eq!(pushed_wire.kind, EventKind::ThreadRenamed { id: t2.id });

        // Unsubscribe cleanly.
        let unsub_id = Id::new_v4();
        transport::write_frame(
            &mut client_write,
            &Request {
                id: unsub_id,
                body: Command::Unsubscribe {
                    subscription: sub_id,
                },
            },
        )
        .await
        .unwrap();
        let unsub_reply: Response<Reply> = transport::read_frame(&mut client_read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unsub_reply.id, unsub_id);
        assert_eq!(unsub_reply.body, Reply::Ok);

        // 3. Replay-gap triggers ResyncRequired over the wire!
        gw.lock().unwrap().prune_events_before_for_test(4).unwrap();
        let gap_id = Id::new_v4();
        transport::write_frame(
            &mut client_write,
            &Request {
                id: gap_id,
                body: Command::Subscribe { since: 1 },
            },
        )
        .await
        .unwrap();
        let gap_reply: Response<Reply> = transport::read_frame(&mut client_read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(gap_reply.id, gap_id);
        assert_eq!(
            gap_reply.body,
            Reply::ResyncRequired {
                last_event: 4,
                earliest_available: 4,
            }
        );

        // Closing the client side ends serve_connection cleanly without hanging.
        drop(client_write);
        drop(client_read);
        tokio::time::timeout(std::time::Duration::from_secs(2), server_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn delete_thread_refuses_coordinator_children_jobs_triggers_work_items_and_open_tickets()
    {
        let (_dir, gw) = open_gateway();
        let workspace = tempfile::tempdir().unwrap();

        // 1. Project coordinator cannot be deleted.
        let Reply::Project(project) = call(
            &gw,
            Command::CreateProject {
                name: "Alpha".into(),
                root: workspace.path().to_path_buf(),
                create: false,
            },
        )
        .await
        else {
            panic!("expected project");
        };
        let Reply::Error(err) = call(
            &gw,
            Command::DeleteThread {
                thread: project.manager,
            },
        )
        .await
        else {
            panic!("expected conflict deleting coordinator");
        };
        assert_eq!(err.kind, ErrorKind::Conflict);
        assert!(gw.lock().unwrap().thread(project.manager).is_ok());

        // 2. Parent with child helper cannot be deleted until child is deleted.
        let Reply::Thread(parent) = call(
            &gw,
            Command::CreateThread {
                title: "Parent".into(),
                mode: Mode::Chat,
            },
        )
        .await
        else {
            panic!("expected parent");
        };
        let child_id = {
            let mut store = gw.lock().unwrap();
            let mut child = new_thread("Child".into(), Mode::Chat);
            child.parent = Some(parent.id);
            let id = child.id;
            store.state.threads.push(child);
            store.persist(None).unwrap();
            id
        };
        let Reply::Error(err) = call(&gw, Command::DeleteThread { thread: parent.id }).await else {
            panic!("expected conflict deleting parent with child");
        };
        assert_eq!(err.kind, ErrorKind::Conflict);
        assert_eq!(
            call(&gw, Command::DeleteThread { thread: child_id }).await,
            Reply::Ok
        );
        assert_eq!(
            call(&gw, Command::DeleteThread { thread: parent.id }).await,
            Reply::Ok
        );

        // 3. Thread referenced by a scheduled job cannot be deleted.
        let Reply::Thread(job_thread) = call(
            &gw,
            Command::CreateThread {
                title: "Scheduled".into(),
                mode: Mode::Chat,
            },
        )
        .await
        else {
            panic!("expected job thread");
        };
        {
            let mut store = gw.lock().unwrap();
            store.state.jobs.push(a206_core::Job {
                id: Id::new_v4(),
                name: "Ping".into(),
                thread: job_thread.id,
                text: "hello".into(),
                kind: a206_core::JobKind::Message,
                schedule: a206_core::Schedule::Every {
                    seconds: 60,
                    anchor: Some(now()),
                },
                enabled: true,
                created: now(),
                next: None,
                last: None,
                author: a206_core::JobAuthor::User,
                history: 0,
                deliver_to: None,
                cursor: None,
            });
            store.persist(None).unwrap();
        }
        let Reply::Error(err) = call(
            &gw,
            Command::DeleteThread {
                thread: job_thread.id,
            },
        )
        .await
        else {
            panic!("expected conflict deleting thread with scheduled job");
        };
        assert_eq!(err.kind, ErrorKind::Conflict);

        // 4. Thread referenced by a SendMessage trigger cannot be deleted.
        let Reply::Thread(trig_thread) = call(
            &gw,
            Command::CreateThread {
                title: "Triggered".into(),
                mode: Mode::Chat,
            },
        )
        .await
        else {
            panic!("expected trigger thread");
        };
        {
            let mut store = gw.lock().unwrap();
            let trigger = a206_core::triggers::Trigger {
                id: Id::new_v4(),
                name: "T".into(),
                project: project.id,
                agent: "agent-a".into(),
                source: a206_core::triggers::TriggerSource::Clock {
                    schedule: a206_core::Schedule::Every {
                        seconds: 300,
                        anchor: Some(now()),
                    },
                },
                action: TriggerAction::SendMessage {
                    conversation: trig_thread.id,
                    text: "ping".into(),
                    deliver_to: None,
                },
                enabled: true,
                created: now(),
                next: None,
                last: None,
                author: a206_core::triggers::TriggerAuthor::User,
                opened: None,
                cursor: None,
                revision: 1,
            };
            store
                .persist_triggers(
                    &crate::store::Fired {
                        writes: vec![crate::store::TriggerWrite::Save(Box::new(trigger))],
                        chain: vec![],
                        answers: None,
                    },
                    &[project.id],
                    &[],
                    &[],
                )
                .unwrap();
        }
        let Reply::Error(err) = call(
            &gw,
            Command::DeleteThread {
                thread: trig_thread.id,
            },
        )
        .await
        else {
            panic!("expected conflict deleting thread with trigger");
        };
        assert_eq!(err.kind, ErrorKind::Conflict);

        // 5. Thread linked to a work item cannot be deleted.
        let Reply::Thread(wi_thread) = call(
            &gw,
            Command::CreateThread {
                title: "WorkItem".into(),
                mode: Mode::Chat,
            },
        )
        .await
        else {
            panic!("expected work item thread");
        };
        {
            let mut store = gw.lock().unwrap();
            store.state.work_items.push(a206_core::WorkItem {
                id: Id::new_v4(),
                project: project.id,
                parent: None,
                goal: None,
                title: "WI".into(),
                description: String::new(),
                status: a206_core::WorkStatus::InProgress,
                priority: a206_core::WorkPriority::Normal,
                assignee: None,
                requested_capabilities: BTreeSet::new(),
                blocked_reason: None,
                thread: Some(wi_thread.id),
                brief_admitted: false,
                run_state: None,
                run_error: None,
                revision: 1,
            });
            store.persist(None).unwrap();
        }
        let Reply::Error(err) = call(
            &gw,
            Command::DeleteThread {
                thread: wi_thread.id,
            },
        )
        .await
        else {
            panic!("expected conflict deleting thread linked to work item");
        };
        assert_eq!(err.kind, ErrorKind::Conflict);

        // 6. Thread referenced by an open ticket cannot be deleted.
        let Reply::Thread(tkt_thread) = call(
            &gw,
            Command::CreateThread {
                title: "TicketWork".into(),
                mode: Mode::Chat,
            },
        )
        .await
        else {
            panic!("expected ticket thread");
        };
        {
            let mut store = gw.lock().unwrap();
            let ticket = a206_core::tickets::Ticket {
                id: Id::new_v4(),
                key: "ALP-1".into(),
                project: project.id,
                kind: a206_core::tickets::TicketKind::Task,
                title: "Fix".into(),
                brief: String::new(),
                acceptance: vec![],
                status: a206_core::tickets::TicketStatus::Active,
                waiting: None,
                priority: a206_core::tickets::TicketPriority::Normal,
                owner: a206_core::tickets::Party::User,
                assignee: a206_core::tickets::Party::Agent("dev".into()),
                requester: a206_core::tickets::Requester::User,
                parent: None,
                depends_on: BTreeSet::new(),
                links: vec![],
                conversations: [("dev".into(), tkt_thread.id)].into(),
                opened_at: 1,
                status_since: 1,
                revision: 1,
                next_criterion: 1,
                last_held: None,
            };
            store
                .persist_tickets(&[crate::store::TicketWrite {
                    ticket,
                    number: 1,
                    new: true,
                    entries: vec![],
                    closure: None,
                    asked_from: None,
                    handed_out: None,
                    failure: false,
                }])
                .unwrap();
        }
        let Reply::Error(err) = call(
            &gw,
            Command::DeleteThread {
                thread: tkt_thread.id,
            },
        )
        .await
        else {
            panic!("expected conflict deleting thread referenced by open ticket");
        };
        assert_eq!(err.kind, ErrorKind::Conflict);
    }

    #[tokio::test]
    async fn delete_thread_rescopes_tool_hosts_to_stop_background_commands() {
        use crate::tools::{ToolHost, ToolListing, ToolOutput, ToolRequest, ToolScope};
        use futures_util::future::BoxFuture;
        use std::sync::{Arc, Mutex};

        struct RecordingHost {
            observed: Arc<Mutex<Vec<(bool, bool)>>>,
            target: Id,
            other: Id,
        }
        impl ToolHost for RecordingHost {
            fn list<'a>(&'a self, _: &'a ToolScope) -> BoxFuture<'a, ToolListing> {
                Box::pin(async { ToolListing::default() })
            }
            fn call<'a>(
                &'a self,
                _: &'a ToolScope,
                _: ToolRequest,
            ) -> BoxFuture<'a, std::result::Result<ToolOutput, a206_core::ErrorReport>>
            {
                Box::pin(async { Err(a206_core::ErrorReport::new(ErrorKind::NotFound, "unused")) })
            }
            fn rescope(&self, scope: &dyn Fn(Id) -> Option<ToolScope>) {
                self.observed
                    .lock()
                    .unwrap()
                    .push((scope(self.target).is_some(), scope(self.other).is_some()));
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let gw = Gateway::open(dir.path()).unwrap();
        let Reply::Thread(target) = call(
            &gw,
            Command::CreateThread {
                title: "Will delete".into(),
                mode: Mode::Code,
            },
        )
        .await
        else {
            panic!("expected thread");
        };
        let Reply::Thread(other) = call(
            &gw,
            Command::CreateThread {
                title: "Stays alive".into(),
                mode: Mode::Code,
            },
        )
        .await
        else {
            panic!("expected thread");
        };

        let observed = Arc::new(Mutex::new(Vec::new()));
        let gw = gw.with_tool_host(Arc::new(RecordingHost {
            observed: observed.clone(),
            target: target.id,
            other: other.id,
        }));

        assert_eq!(
            call(&gw, Command::DeleteThread { thread: target.id }).await,
            Reply::Ok
        );
        let calls = observed.lock().unwrap();
        assert_eq!(calls.len(), 1, "delete_thread must trigger host rescope");
        assert!(
            !calls[0].0,
            "deleted thread must resolve to None scope so background sessions stop"
        );
        assert!(calls[0].1, "surviving thread must retain its scope");
    }

    #[tokio::test]
    async fn fork_settles_pending_tool_calls_and_preserves_ancestor_restrictions() {
        use a206_core::{
            ApprovalMode, ApprovalRequest, Capability, ToolBudget, ToolCall, ToolCallState,
        };
        let (_dir, gw) = open_gateway();
        let provider = Id::new_v4();
        let allowed_model = ModelKey {
            provider,
            model: "allowed-m".into(),
        };
        let revoked_model = ModelKey {
            provider,
            model: "revoked-m".into(),
        };

        let (parent_id, child_id) = {
            let mut store = gw.lock().unwrap();
            let mut parent = new_thread("Parent".into(), Mode::Code);
            // Parent initially granted WriteWorkspace + Execute, then revoked them
            // leaving only ReadWorkspace, revoked `revoked_model`, denied `write_file`,
            // tightened approval_mode, budget, and named_tools.
            parent.grant.capabilities = [Capability::ReadWorkspace].into();
            parent.subagent_models = [allowed_model.clone()].into();
            parent
                .tool_permissions
                .insert("write_file".into(), ToolPermission::Deny);
            parent.approval_mode = ApprovalMode::AskAlways;
            parent.tool_budget = ToolBudget {
                rounds: 4,
                tool_calls: 6,
                tokens: Some(500),
            };
            parent.named_tools = Some(["read_file".into(), "search".into()].into());

            let mut child = new_thread("Helper".into(), Mode::Code);
            child.parent = Some(parent.id);
            child.grant.capabilities = [
                Capability::ReadWorkspace,
                Capability::WriteWorkspace,
                Capability::Execute,
            ]
            .into();
            child.model = Some(revoked_model.clone());
            child.subagent_models = [allowed_model.clone(), revoked_model.clone()].into();
            child.grant.models = [allowed_model.clone(), revoked_model.clone()].into();
            child
                .tool_permissions
                .insert("write_file".into(), ToolPermission::Allow);
            child.approval_mode = ApprovalMode::DontAsk;
            child.tool_budget = ToolBudget {
                rounds: 20,
                tool_calls: 50,
                tokens: Some(5000),
            };
            child.named_tools = Some(["read_file".into(), "write_file".into()].into());

            // Also give the helper a pending approval + non-final tool call with nested step.
            let mut assistant = Message::new(
                Role::Assistant,
                "Running tool".into(),
                now(),
                CodingBackend::Native,
            );
            assistant.tool_calls.push(ToolCall {
                id: "call-1".into(),
                generated_id: false,
                tool: "write_file".into(),
                arguments: "{}".into(),
                digest: "d".into(),
                healed: false,
                state: ToolCallState::AwaitingApproval,
                output: None,
                error: None,
                signature: None,
                reduction: None,
                redactions: vec![],
                injection: vec![],
                repeated: None,
                timing: None,
                steps: vec![ToolCall {
                    id: "step-1".into(),
                    generated_id: false,
                    tool: "read_file".into(),
                    arguments: "{}".into(),
                    digest: "d2".into(),
                    healed: false,
                    state: ToolCallState::Requested,
                    output: None,
                    error: None,
                    signature: None,
                    reduction: None,
                    redactions: vec![],
                    injection: vec![],
                    repeated: None,
                    timing: None,
                    steps: vec![],
                    hook_notes: vec![],
                }],
                hook_notes: vec![],
            });
            child.approvals.push(ApprovalRequest {
                id: Id::new_v4(),
                message: assistant.id,
                call: "call-1".into(),
                tool: "write_file".into(),
                arguments: "{}".into(),
                digest: "d".into(),
                capabilities: [Capability::WriteWorkspace].into(),
                requested_at: now(),
            });
            child.messages.push(assistant);

            let ids = (parent.id, child.id);
            store.state.threads.push(parent);
            store.state.threads.push(child);
            store.persist(None).unwrap();
            ids
        };

        let Reply::Thread(forked) = call(
            &gw,
            Command::ForkThread {
                source: child_id,
                up_to_message: None,
                title: Some("Forked helper".into()),
                mode: None,
                cwd: None,
            },
        )
        .await
        else {
            panic!("expected forked thread");
        };

        // Finding 8: detached fork must NOT regain revoked parent permissions.
        assert_eq!(forked.parent, None);
        assert_eq!(
            forked.grant.capabilities,
            [Capability::ReadWorkspace].into()
        );
        assert_eq!(forked.model, None, "revoked model must be cleared on fork");
        assert_eq!(forked.subagent_models, [allowed_model.clone()].into());
        assert_eq!(forked.grant.models, [allowed_model].into());
        assert_eq!(
            forked.tool_permissions.get("write_file"),
            Some(&ToolPermission::Deny)
        );
        assert_eq!(forked.approval_mode, ApprovalMode::AskAlways);
        assert_eq!(
            forked.tool_budget,
            ToolBudget {
                rounds: 4,
                tool_calls: 6,
                tokens: Some(500),
            }
        );
        // `write_file` leaves the task list's denial to its explicit Deny above.
        assert_eq!(
            forked.named_tools,
            Some(["read_file".into(), "write_file".into()].into())
        );

        // Finding 7: fork has no pending approvals and all non-final tool calls are cancelled,
        // while the source thread remains untouched.
        assert!(forked.approvals.is_empty());
        assert_eq!(
            forked.messages[0].tool_calls[0].state,
            ToolCallState::Cancelled
        );
        assert_eq!(
            forked.messages[0].tool_calls[0].steps[0].state,
            ToolCallState::Cancelled
        );

        let store = gw.lock().unwrap();
        assert!(store.thread(parent_id).is_ok());
        let src = store.thread(child_id).unwrap();
        assert_eq!(src.approvals.len(), 1);
        assert_eq!(
            src.messages[0].tool_calls[0].state,
            ToolCallState::AwaitingApproval
        );
        assert_eq!(
            src.messages[0].tool_calls[0].steps[0].state,
            ToolCallState::Requested
        );
    }

    #[tokio::test]
    async fn new_project_coordinator_is_timestamped_and_sorts_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let gw = Gateway::open(dir.path()).unwrap();

        let Reply::Thread(older) = call(
            &gw,
            Command::CreateThread {
                title: "Older chat".into(),
                mode: Mode::Chat,
            },
        )
        .await
        else {
            panic!("expected thread");
        };
        // Backdate older thread slightly so ordering is deterministic regardless of wall clock second.
        {
            let mut store = gw.lock().unwrap();
            let t = store.thread_mut(older.id).unwrap();
            t.created_at = t.created_at.saturating_sub(60);
            t.updated_at = t.updated_at.saturating_sub(60);
            store.persist(None).unwrap();
        }

        let Reply::Project(project) = call(
            &gw,
            Command::CreateProject {
                name: "Nova".into(),
                root: workspace.path().to_path_buf(),
                create: false,
            },
        )
        .await
        else {
            panic!("expected project");
        };

        {
            let store = gw.lock().unwrap();
            let coord = store.thread(project.manager).unwrap();
            assert!(coord.created_at > 0);
            assert!(coord.updated_at > 0);
        }

        let Reply::ThreadPage(page) = call(
            &gw,
            Command::ListThreads {
                cursor: None,
                limit: 10,
                filter: ThreadListFilter::default(),
            },
        )
        .await
        else {
            panic!("expected page");
        };
        assert_eq!(page.items[0].id, project.manager);
        assert_eq!(page.items[1].id, older.id);

        // Reopen from disk and confirm timestamps and ordering persist.
        drop(gw);
        let reopened = Gateway::open(dir.path()).unwrap();
        let Reply::ThreadPage(reopened_page) = call(
            &reopened,
            Command::ListThreads {
                cursor: None,
                limit: 10,
                filter: ThreadListFilter::default(),
            },
        )
        .await
        else {
            panic!("expected reopened page");
        };
        assert_eq!(reopened_page.items[0].id, project.manager);
        assert!(reopened_page.items[0].created_at > 0);
    }

    #[tokio::test]
    async fn framed_wire_group_clear_oversized_replay_and_duplicate_subscribe_ids() {
        let (_dir, gw) = open_gateway();
        let Reply::Thread(thread) = call(
            &gw,
            Command::CreateThread {
                title: "Wire test".into(),
                mode: Mode::Chat,
            },
        )
        .await
        else {
            panic!("expected thread");
        };

        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let (server_read, server_write) = tokio::io::split(server_io);
        let server_task = tokio::spawn(serve_connection(gw.clone(), server_read, server_write));
        let (mut client_read, mut client_write) = tokio::io::split(client_io);

        // Finding 3 (wire round-trip): set -> unchanged -> clear group_id over framed MessagePack.
        let send_rpc = |cmd: Command| Request {
            id: Id::new_v4(),
            body: cmd,
        };
        let set_req = send_rpc(Command::UpdateThreadAnnotations {
            thread: thread.id,
            title: None,
            archived: None,
            starred: None,
            tags: None,
            group_id: Clearable::Set("sprint-4".into()),
        });
        transport::write_frame(&mut client_write, &set_req)
            .await
            .unwrap();
        let set_resp: Response<Reply> = transport::read_frame(&mut client_read)
            .await
            .unwrap()
            .unwrap();
        let Reply::Thread(t) = set_resp.body else {
            panic!("expected thread");
        };
        assert_eq!(t.annotations.group_id.as_deref(), Some("sprint-4"));

        let keep_req = send_rpc(Command::UpdateThreadAnnotations {
            thread: thread.id,
            title: None,
            archived: None,
            starred: Some(true),
            tags: None,
            group_id: Clearable::Unchanged,
        });
        transport::write_frame(&mut client_write, &keep_req)
            .await
            .unwrap();
        let keep_resp: Response<Reply> = transport::read_frame(&mut client_read)
            .await
            .unwrap()
            .unwrap();
        let Reply::Thread(t) = keep_resp.body else {
            panic!("expected thread");
        };
        assert_eq!(t.annotations.group_id.as_deref(), Some("sprint-4"));

        let clear_req = send_rpc(Command::UpdateThreadAnnotations {
            thread: thread.id,
            title: None,
            archived: None,
            starred: None,
            tags: None,
            group_id: Clearable::Clear,
        });
        transport::write_frame(&mut client_write, &clear_req)
            .await
            .unwrap();
        let clear_resp: Response<Reply> = transport::read_frame(&mut client_read)
            .await
            .unwrap()
            .unwrap();
        let Reply::Thread(t) = clear_resp.body else {
            panic!("expected thread");
        };
        assert_eq!(
            t.annotations.group_id, None,
            "Clearable::Clear must clear group_id over the wire"
        );

        // Finding 10: duplicate subscription ID must be refused without overwriting the live sub.
        let dup_sub_id = Id::new_v4();
        let since = gw.last_event_sequence();
        transport::write_frame(
            &mut client_write,
            &Request {
                id: dup_sub_id,
                body: Command::Subscribe { since },
            },
        )
        .await
        .unwrap();
        let first_ack: Response<Reply> = transport::read_frame(&mut client_read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first_ack.id, dup_sub_id);
        assert!(matches!(first_ack.body, Reply::Subscribed { .. }));

        // Reuse the SAME subscription ID while active -> Conflict error.
        transport::write_frame(
            &mut client_write,
            &Request {
                id: dup_sub_id,
                body: Command::Subscribe { since },
            },
        )
        .await
        .unwrap();
        let dup_ack: Response<Reply> = transport::read_frame(&mut client_read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(dup_ack.id, dup_sub_id);
        match dup_ack.body {
            Reply::Error(err) => assert_eq!(err.kind, ErrorKind::Conflict),
            other => panic!("expected Conflict for duplicate subscription ID, got {other:?}"),
        }

        // Unsubscribe the active subscription so its slot is cleanly released.
        let unsub_req = send_rpc(Command::Unsubscribe {
            subscription: dup_sub_id,
        });
        transport::write_frame(&mut client_write, &unsub_req)
            .await
            .unwrap();
        let unsub_resp: Response<Reply> = transport::read_frame(&mut client_read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unsub_resp.body, Reply::Ok);

        // Finding 2 (wire round-trip): retained replay > 4 MiB returns ResyncRequired
        // without disconnecting the connection.
        let huge_download = a206_core::Download {
            id: Id::new_v4(),
            name: "big.gguf".into(),
            source: "y".repeat(64 * 1024),
            received: 0,
            total: Some(1),
            state: a206_core::DownloadState::Running,
            error: None,
            sha256: None,
            failure: None,
            joshua_instance: None,
            group: None,
            resumable: false,
            transport: a206_core::DownloadTransport::Http,
            peers: None,
        };
        {
            let mut store = gw.lock().unwrap();
            store
                .persist_all(vec![EventKind::DownloadChanged(huge_download); 80])
                .unwrap();
        }
        let oversized_sub_id = Id::new_v4();
        transport::write_frame(
            &mut client_write,
            &Request {
                id: oversized_sub_id,
                body: Command::Subscribe { since: 0 },
            },
        )
        .await
        .unwrap();
        let resync: Response<Reply> = transport::read_frame(&mut client_read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resync.id, oversized_sub_id);
        assert!(
            matches!(resync.body, Reply::ResyncRequired { .. }),
            "oversized replay must return ResyncRequired over the wire, got {:?}",
            resync.body
        );

        // Connection must still be alive and answer subsequent RPCs cleanly.
        let ping_req = send_rpc(Command::RenameThread {
            id: thread.id,
            title: "Still alive".into(),
        });
        transport::write_frame(&mut client_write, &ping_req)
            .await
            .unwrap();
        let ping_resp: Response<Reply> = transport::read_frame(&mut client_read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ping_resp.id, ping_req.id);
        assert_eq!(ping_resp.body, Reply::Ok);

        drop(client_write);
        drop(client_read);
        tokio::time::timeout(std::time::Duration::from_secs(2), server_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn fork_of_helper_decides_each_tool_as_the_live_lineage_does() {
        // A fork has no parent, so it carries the lineage's decisions itself:
        // an explicit exception to a parent's task list survives, while a
        // genuine ancestor denial or restriction is never lifted (RUN-005).
        use crate::tools::{ToolSpec, decide};
        let (_dir, gw) = open_gateway();
        let tool = || format!("t{}", Id::new_v4().simple());
        let spec = |name: &str, changes: bool| ToolSpec {
            name: name.to_owned(),
            description: String::new(),
            parameters: serde_json::json!({"type": "object"}),
            capabilities: BTreeSet::new(),
            permission: ToolPermission::Allow,
            whole_output: false,
            side_effects: changes,
            waits_for_user: false,
        };
        let (listed, allowed_outside, unnamed, denied_above, widened, narrowed_by_parent_mode) =
            (tool(), tool(), tool(), tool(), tool(), tool());
        let (parent_id, child_id) = {
            let mut store = gw.lock().unwrap();
            let mut parent = new_thread("parent".into(), Mode::Code);
            parent.named_tools = Some([listed.clone(), widened.clone()].into());
            parent
                .tool_permissions
                .insert(allowed_outside.clone(), ToolPermission::Allow);
            parent
                .tool_permissions
                .insert(denied_above.clone(), ToolPermission::Deny);
            parent
                .tool_permissions
                .insert(narrowed_by_parent_mode.clone(), ToolPermission::Allow);
            let mut child = new_thread("child".into(), Mode::Code);
            child.parent = Some(parent.id);
            child
                .tool_permissions
                .insert(denied_above.clone(), ToolPermission::Allow);
            child
                .tool_permissions
                .insert(widened.clone(), ToolPermission::Allow);
            // Explicit on the child, but the parent's task list excludes it.
            child
                .tool_permissions
                .insert(unnamed.clone(), ToolPermission::Allow);
            let ids = (parent.id, child.id);
            store.state.threads.push(parent);
            store.state.threads.push(child);
            store.persist(None).unwrap();
            ids
        };
        let Reply::Thread(forked) = call(
            &gw,
            Command::ForkThread {
                source: child_id,
                up_to_message: None,
                title: None,
                mode: None,
                cwd: None,
            },
        )
        .await
        else {
            panic!("expected forked thread");
        };
        assert_eq!(forked.parent, None);
        let (parent, child) = {
            let store = gw.lock().unwrap();
            (
                store.thread(parent_id).unwrap().clone(),
                store.thread(child_id).unwrap().clone(),
            )
        };
        let mut checked = 0;
        for name in [
            &listed,
            &allowed_outside,
            &unnamed,
            &denied_above,
            &widened,
            &narrowed_by_parent_mode,
        ] {
            for changes in [false, true] {
                let spec = spec(name, changes);
                let live = decide(&spec, &child, &[&parent]).0;
                let flat = decide(&spec, &forked, &[]).0;
                assert_eq!(flat, live, "{name} (changes: {changes})");
                checked += 1;
            }
        }
        assert_eq!(checked, 12);
        // The scenarios must exercise both outcomes.
        let flat = |name: &str, changes| decide(&spec(name, changes), &forked, &[]).0;
        assert_eq!(flat(&allowed_outside, false), ToolPermission::Allow);
        assert_eq!(flat(&denied_above, false), ToolPermission::Deny);
        assert_eq!(flat(&unnamed, false), ToolPermission::Deny);
        // An explicit Allow on the child is no looser than the parent's default.
        assert_eq!(flat(&widened, true), ToolPermission::Ask);
    }

    #[tokio::test]
    async fn fork_persist_failure_preserves_existing_conversations() {
        let (dir, gw) = open_gateway();
        let Reply::Thread(first) = call(
            &gw,
            Command::CreateThread {
                title: "First".into(),
                mode: Mode::Chat,
            },
        )
        .await
        else {
            panic!("expected first thread");
        };
        let Reply::Thread(second) = call(
            &gw,
            Command::CreateThread {
                title: "Second".into(),
                mode: Mode::Chat,
            },
        )
        .await
        else {
            panic!("expected second thread");
        };

        let db = rusqlite::Connection::open(dir.path().join("state.sqlite3")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER fail_event_insert BEFORE INSERT ON events
             BEGIN SELECT RAISE(ABORT, 'simulated persist failure'); END;",
        )
        .unwrap();
        drop(db);

        let Reply::Error(err) = call(
            &gw,
            Command::ForkThread {
                source: first.id,
                up_to_message: None,
                title: Some("Failed fork".into()),
                mode: None,
                cwd: None,
            },
        )
        .await
        else {
            panic!("expected persist error");
        };
        assert_eq!(err.kind, ErrorKind::Storage);

        // Existing conversations must remain intact in memory (no erroneous `.pop()`),
        // and the uncommitted fork must not be present.
        {
            let store = gw.lock().unwrap();
            let ids: Vec<Id> = store.state.threads.iter().map(|t| t.id).collect();
            assert_eq!(ids, vec![first.id, second.id]);
            assert_eq!(store.thread(first.id).unwrap().title, "First");
            assert_eq!(store.thread(second.id).unwrap().title, "Second");
        }

        // Remove the fault trigger and verify disk state matches as well.
        let db = rusqlite::Connection::open(dir.path().join("state.sqlite3")).unwrap();
        db.execute_batch("DROP TRIGGER fail_event_insert;").unwrap();
        drop(db);
        drop(gw);

        let reopened = Gateway::open(dir.path()).unwrap();
        let store = reopened.lock().unwrap();
        let ids: Vec<Id> = store.state.threads.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![first.id, second.id]);
    }
}
