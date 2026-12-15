//! Every tool approval, `ask_user` question and change an agent asked for
//! that is waiting on the user, across conversations, answered in place with
//! the same trusted cards the conversation and the page show.
use crate::{PageFrame, State, route::Route};
use a206_core::{Snapshot, Thread, app::AppRequestState};
use fc_dioxus::prelude::*;

/// Conversations with an approval or question waiting, the longest-waiting
/// first, so nothing asked early sinks below later asks.
pub(crate) fn waiting(snapshot: &Snapshot) -> Vec<&Thread> {
    let mut waiting: Vec<_> = snapshot
        .threads
        .iter()
        .filter(|t| {
            !t.approvals.is_empty()
                || !t.prompts.is_empty()
                || !t.folder_requests.is_empty()
                || open_requests(t).next().is_some()
        })
        .collect();
    waiting.sort_by_key(|t| oldest(t));
    waiting
}

fn oldest(thread: &Thread) -> u64 {
    let approvals = thread.approvals.iter().map(|a| a.requested_at);
    let prompts = thread.prompts.iter().map(|p| p.requested_at);
    let folders = thread.folder_requests.iter().map(|r| r.requested_at);
    let requests = open_requests(thread).map(|r| r.at);
    approvals
        .chain(prompts)
        .chain(folders)
        .chain(requests)
        .min()
        .unwrap_or(u64::MAX)
}

/// Changes the conversation's agent asked for that the user has not settled.
fn open_requests(thread: &Thread) -> impl Iterator<Item = &a206_core::app::AppRequest> {
    thread
        .app_requests
        .iter()
        .filter(|r| r.state == AppRequestState::Open)
}

/// How many approvals, questions and change requests are waiting, for the
/// sidebar.
pub(crate) fn count(snapshot: &Snapshot) -> usize {
    snapshot
        .threads
        .iter()
        .map(|t| {
            t.approvals.len() + t.prompts.len() + t.folder_requests.len() + open_requests(t).count()
        })
        .sum()
}

#[component]
pub(crate) fn Inbox() -> Element {
    let state = use_context::<State>();
    let connected = (state.connected)();
    // Select only waiting threads without message bodies so streamed replies
    // elsewhere never re-render the Inbox.
    let items = crate::use_snapshot(|snapshot| {
        waiting(snapshot)
            .into_iter()
            .map(|thread| {
                let parent = thread
                    .parent
                    .and_then(|parent| snapshot.thread(parent))
                    .map(|t| t.title.clone());
                (crate::without_messages(thread), parent)
            })
            .collect::<Vec<_>>()
    });
    let waiting = items.read();
    let here = crate::elsewhere::use_label_here()();
    rsx! { PageFrame { icon: IconName::Bell, title: "Inbox", description: "Tool calls asking for approval, questions agents asked and changes they asked you to make, from every conversation and subagent, oldest first. Each answer goes to the conversation that asked.",
        if !connected {
            // The cards would only fail; the last report may be stale too.
            Alert { tone: AlertTone::Warning, title: rsx! { "The gateway is not connected" }, "Approvals and questions can be answered once it reconnects." }
        } else if waiting.is_empty() {
            EmptyState {
                title: rsx! { "Nothing is waiting on you" },
                body: rsx! { "When an agent asks to run a tool, asks you a question or asks you to change a setting, it appears here and in its conversation." },
                actions: rsx! {
                    Cluster {
                        LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, href: Route::Conversations {}.to_string(), "Open conversations" }
                        LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: Route::Running {}.to_string(), "View running" }
                    }
                },
            }
        } else {
            for (thread, parent) in waiting.iter() {
                { let id = thread.id;
                  rsx! { Card { key: "{id}", variant: CardVariant::Elevated,
                    CardHeader {
                        CardTitle { LinkButton { variant: ButtonVariant::Ghost, href: Route::chat(id).to_string(), "{thread.title}" } }
                        CardSubtitle {
                            if let Some(here) = &here { "Gateway {here} · " }
                            "{thread.mode.label()} · {thread.backend.label()}"
                            if let Some(parent) = parent { " · Subagent of {parent}" }
                        }
                    }
                    CardBody {
                        for request in &thread.approvals { crate::tools::PendingApproval { key: "{request.id}", thread: id, request: request.clone() } }
                        for question in &thread.prompts { crate::prompts::PendingPrompt { key: "{question.id}", thread: id, question: question.clone() } }
                        for request in &thread.folder_requests { crate::folders::PendingFolderRequest { key: "{request.id}", thread: id, request: request.clone() } }
                        for request in open_requests(thread) { crate::app_requests::RequestCard { key: "{request.id}", thread: id, title: thread.title.clone(), request: request.clone() } }
                    }
                } } }
            }
        }
        crate::elsewhere::OtherGateways { showing: crate::elsewhere::Showing::Waiting }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{ApprovalRequest, Mode, UserPrompt};
    use dioxus::history::{History, MemoryHistory};
    use std::rc::Rc;
    use uuid::Uuid;

    fn text() -> String {
        format!("t-{}", Uuid::new_v4().simple())
    }
    fn approval(requested_at: u64) -> ApprovalRequest {
        ApprovalRequest {
            id: Uuid::new_v4(),
            message: Uuid::new_v4(),
            call: text(),
            tool: text(),
            arguments: format!("{{\"path\":\"{}\"}}", text()),
            digest: text(),
            capabilities: Default::default(),
            requested_at,
        }
    }
    fn question(requested_at: u64) -> UserPrompt {
        UserPrompt {
            id: Uuid::new_v4(),
            call: text(),
            question: text(),
            choices: vec![text()],
            other: false,
            requested_at,
        }
    }

    #[test]
    fn the_longest_waiting_conversation_comes_first() {
        let mut snapshot = crate::empty_snapshot();
        let idle = Thread::new(text(), Mode::Chat);
        let mut late = Thread::new(text(), Mode::Chat);
        late.approvals = vec![approval(30)];
        let mut early = Thread::new(text(), Mode::Chat);
        // A later approval does not hide that its question came first.
        early.approvals = vec![approval(40)];
        early.prompts = vec![question(10), question(50)];
        snapshot.threads = vec![idle, late.clone(), early.clone()];
        let ids: Vec<_> = waiting(&snapshot).iter().map(|t| t.id).collect();
        assert_eq!(ids, [early.id, late.id]);
        assert_eq!(count(&snapshot), 4);
    }

    #[derive(Clone, Debug, PartialEq, Routable)]
    enum Fixture {
        #[route("/")]
        Page {},
    }

    #[derive(Clone, Copy)]
    struct Online(bool);

    #[component]
    fn Page() -> Element {
        let snapshot = use_context::<Snapshot>();
        let Online(online) = use_context::<Online>();
        let mut state = crate::route::tests::loaded_state(snapshot);
        state.connected = use_signal(|| online);
        use_context_provider(|| state);
        rsx! { Inbox {} }
    }

    fn render(online: bool, threads: Vec<Thread>) -> String {
        fn app() -> Element {
            rsx! { Router::<Fixture> {} }
        }
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = threads;
        let mut dom = VirtualDom::new(app);
        dom.provide_root_context(snapshot);
        dom.provide_root_context(Online(online));
        dom.provide_root_context(Rc::new(MemoryHistory::default()) as Rc<dyn History>);
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn each_ask_is_answerable_under_its_conversation() {
        let parent = Thread::new(text(), Mode::Chat);
        let mut child = Thread::new(text(), Mode::Chat);
        child.parent = Some(parent.id);
        let request = approval(1);
        let asked = question(2);
        child.approvals = vec![request.clone()];
        child.prompts = vec![asked.clone()];
        let html = render(true, vec![parent.clone(), child.clone()]);
        assert!(html.contains(&child.title), "{html}");
        assert!(html.contains(&format!("Subagent of {}", parent.title)));
        assert!(html.contains(&format!("/conversations/{}", child.id)));
        // The arguments the decision is bound to, and the question itself.
        assert!(html.contains(&request.tool));
        assert!(html.contains("Allow once"));
        assert!(html.contains(&asked.question));
        // A conversation with nothing waiting is not listed.
        assert!(!html.contains(&format!("/conversations/{}\"", parent.id)));
    }

    #[test]
    fn nothing_is_offered_while_the_gateway_is_offline() {
        let mut thread = Thread::new(text(), Mode::Chat);
        thread.approvals = vec![approval(1)];
        let html = render(false, vec![thread.clone()]);
        assert!(html.contains("The gateway is not connected"));
        assert!(!html.contains("Allow once"));
        assert!(render(true, vec![]).contains("Nothing is waiting on you"));
    }

    #[test]
    fn a_change_request_waits_in_the_inbox_until_settled() {
        use a206_core::app::{AppRequest, ChangeRequest, Place};
        let mut thread = Thread::new(text(), Mode::Chat);
        let open = AppRequest {
            id: Uuid::new_v4(),
            call: text(),
            at: 7,
            request: ChangeRequest {
                place: Place::Security.name().to_owned(),
                id: None,
                why: text(),
                changes: vec![],
                details: Some(text()),
            },
            state: AppRequestState::Open,
        };
        let mut settled = open.clone();
        settled.id = Uuid::new_v4();
        settled.request.why = text();
        settled.state = AppRequestState::Done;
        thread.app_requests = vec![open.clone(), settled.clone()];
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = vec![thread.clone()];
        assert_eq!(count(&snapshot), 1);
        assert_eq!(oldest(&thread), 7);
        let html = render(true, vec![thread.clone()]);
        assert!(html.contains(&open.request.why), "{html}");
        assert!(html.contains("Mark done") && html.contains("Open Security"));
        assert!(!html.contains(&settled.request.why));
        thread.app_requests = vec![settled];
        assert!(render(true, vec![thread]).contains("Nothing is waiting on you"));
    }
}
