//! Thread annotations, policy-gated deletion, cursor-paginated listing,
//! conversation fork, and race-free event subscriptions (GW-008, GW-009, RUN-005).
use super::{Gateway, GatewayError, Result, poisoned};
use crate::{error::check, provider::now, store::ReplayResult};
use a206_core::{
    Capability, Event, EventKind, Grant, Id, MAX_THREAD_TITLE_LEN, ModelKey, Reply, RunState,
    Thread, ThreadListFilter,
};
use std::collections::BTreeSet;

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
    pub(super) fn last_event_sequence(&self) -> u64 {
        self.lock().map_or(0, |store| store.state.last_event)
    }

    pub(super) fn update_thread_annotations(
        &self,
        thread: Id,
        title: Option<String>,
        archived: Option<bool>,
        starred: Option<bool>,
        tags: Option<Vec<String>>,
        group_id: Option<Option<String>>,
    ) -> Result<Reply> {
        if let Some(ref title) = title {
            a206_core::threads::validate_title(title)?;
        }
        let validated_tags = tags
            .as_deref()
            .map(a206_core::threads::validate_tags)
            .transpose()?;
        let validated_group = match group_id {
            None => None,
            Some(inner) => Some(a206_core::threads::validate_group_id(inner.as_deref())?),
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
    /// an active run (`Running` or `Cancelling`) or a reserved run.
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
    ) -> Result<Reply> {
        if let Some(ref title) = title {
            a206_core::threads::validate_title(title)?;
        }

        let mut store = self.lock()?;
        let orig = store.thread(source)?.clone();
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
        let ceiling = orig.mode.ceiling();
        let capabilities: BTreeSet<Capability> = orig
            .grant
            .capabilities
            .intersection(&ceiling)
            .copied()
            .collect();
        let allowed_models: BTreeSet<ModelKey> = orig
            .subagent_models
            .iter()
            .chain(orig.model.iter())
            .cloned()
            .collect();
        let models: BTreeSet<ModelKey> = orig
            .grant
            .models
            .intersection(&allowed_models)
            .cloned()
            .collect();

        let ts = now();
        let mut forked = Thread::new(fork_title, orig.mode);
        forked.project = orig.project;
        forked.parent = None;
        forked.model = orig.model.clone();
        forked.subagent_models = orig.subagent_models.clone();
        forked.grant = Grant {
            capabilities,
            models,
        };
        forked.messages = copied_messages;
        forked.state = RunState::Idle;
        forked.effort = orig.effort.clone();
        forked.backend = orig.backend;
        forked.acp_agent = orig.acp_agent.clone();
        forked.tool_permissions = orig.tool_permissions.clone();
        forked.agent_tool_permissions = orig.agent_tool_permissions.clone();
        forked.tool_budget = orig.tool_budget;
        forked.profile = orig.profile.clone();
        forked.team = orig.team.clone();
        forked.named_tools = orig.named_tools.clone();
        forked.helper_models_set = orig.helper_models_set;
        forked.approval_mode = orig.approval_mode;
        forked.agent = orig.agent.clone();
        forked.works_as = orig.works_as.clone();
        forked.forked_from = Some((source, up_to_message));
        forked.created_at = ts;
        forked.updated_at = ts;

        store.state.threads.push(forked.clone());
        store.persist(Some(EventKind::ThreadCreated { id: forked.id }))?;
        Ok(Reply::Thread(Box::new(forked)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{gateway::serve_connection, transport};
    use a206_core::{
        CodingBackend, Command, ErrorKind, MAX_THREAD_TAG_LEN, MAX_THREAD_TAGS, Message, Mode,
        Role, ThreadAnnotations, ToolPermission,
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
                group_id: Some(Some("  sprint-4  ".into())),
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

        // Clearing group_id with Some(None) keeps other fields intact.
        let Reply::Thread(cleared) = call(
            &gw,
            Command::UpdateThreadAnnotations {
                thread: created.id,
                title: None,
                archived: None,
                starred: None,
                tags: None,
                group_id: Some(None),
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
                group_id: None,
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
                group_id: None,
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
                group_id: Some(Some("g1".into())),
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
                group_id: None,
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
}
