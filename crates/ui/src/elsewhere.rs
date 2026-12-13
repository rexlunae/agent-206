//! The profile's other gateways, read alongside the one in use (GW-020,
//! GW-022, GW-023): what waits on the user there and what runs there, each
//! labeled with its gateway, and the last of it kept, marked stale, while a
//! gateway cannot be reached. Reading attaches to a gateway that is already
//! running; it never starts one, and nothing here answers or changes anything
//! on another gateway: opening an entry switches the window to its gateway.
use crate::{State, gateway_link::GatewayLink, route::Route};
use a206_core::ErrorReport;
#[cfg(any(test, not(target_arch = "wasm32")))]
use a206_core::{RunState, Snapshot};
use fc_dioxus::prelude::*;
use uuid::Uuid;

/// How often the other gateways are read while a page shows them.
#[cfg(not(target_arch = "wasm32"))]
const EVERY: std::time::Duration = std::time::Duration::from_secs(20);

/// A conversation on another gateway, as the Inbox and Running pages list it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) thread: Uuid,
    pub(crate) title: String,
    pub(crate) approvals: usize,
    pub(crate) questions: usize,
}

/// What one gateway last showed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Seen {
    pub(crate) identity: Option<Uuid>,
    /// Conversations with an approval or question waiting, oldest ask first.
    pub(crate) waiting: Vec<Entry>,
    /// Running conversations.
    pub(crate) running: Vec<Entry>,
}

/// One of the profile's other gateways.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Gateway {
    pub(crate) name: String,
    /// What it showed last, if it was ever reached.
    pub(crate) seen: Option<Seen>,
    /// Why the latest read failed; `seen`, if any, is then stale.
    pub(crate) failure: Option<ErrorReport>,
}

#[cfg(any(test, not(target_arch = "wasm32")))]
fn entry(thread: &a206_core::Thread) -> Entry {
    Entry {
        thread: thread.id,
        title: thread.title.clone(),
        approvals: thread.approvals.len(),
        questions: thread.prompts.len(),
    }
}

/// What the Inbox and Running pages show of `snapshot`.
#[cfg(any(test, not(target_arch = "wasm32")))]
pub(crate) fn seen(snapshot: &Snapshot, identity: Option<Uuid>) -> Seen {
    Seen {
        identity,
        waiting: crate::inbox::waiting(snapshot)
            .into_iter()
            .map(entry)
            .collect(),
        running: snapshot
            .threads
            .iter()
            .filter(|thread| thread.state == RunState::Running)
            .map(entry)
            .collect(),
    }
}

/// A gateway's read: `seen` replaces what it showed before; a failure keeps
/// it, marked stale.
#[cfg(any(test, not(target_arch = "wasm32")))]
pub(crate) fn update(gateway: &mut Gateway, read: Result<Seen, ErrorReport>) {
    match read {
        Ok(seen) => {
            gateway.seen = Some(seen);
            gateway.failure = None;
        }
        Err(failure) => gateway.failure = Some(failure),
    }
}

/// The profile's gateways other than the one in use, each with the target
/// it was attached at, kept for the window's life. A name the profile
/// points somewhere else is attached afresh.
#[cfg(not(target_arch = "wasm32"))]
type Attached = std::collections::BTreeMap<
    String,
    (
        a206_core::GatewayTarget,
        a206_runtime::control::GatewayController,
    ),
>;
#[cfg(not(target_arch = "wasm32"))]
static ATTACHED: std::sync::Mutex<Attached> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

#[cfg(not(target_arch = "wasm32"))]
fn attached(name: &str) -> Result<a206_runtime::control::GatewayController, ErrorReport> {
    use a206_core::ErrorKind;
    let poisoned =
        |what: &str| ErrorReport::new(ErrorKind::Internal, format!("the {what} lock was poisoned"));
    let (root, _) = crate::client::PROFILE
        .lock()
        .map_err(|_| poisoned("profile"))?
        .clone()
        .ok_or_else(|| ErrorReport::new(ErrorKind::Unavailable, "no profile is configured"))?;
    let selection = a206_runtime::connection::Selection {
        remote: None,
        gateway: Some(name.to_owned()),
    };
    let target = a206_runtime::connection::require(&root, selection)
        .map_err(|error| a206_runtime::error::report(&error))?;
    let mut all = ATTACHED.lock().map_err(|_| poisoned("other gateways'"))?;
    if let Some((at, controller)) = all.get(name)
        && *at == target
    {
        return Ok(controller.clone());
    }
    // Attach only: reading another gateway never starts it.
    let controller =
        a206_runtime::control::GatewayController::attach(root, target.remote().map(str::to_owned));
    all.insert(name.to_owned(), (target, controller.clone()));
    Ok(controller)
}

/// Read gateway `name`'s status and state.
#[cfg(not(target_arch = "wasm32"))]
async fn read(name: &str) -> Result<Seen, ErrorReport> {
    use a206_core::{Command, Reply};
    if crate::state::gateway_stand_in() {
        return Err(ErrorReport::new(
            a206_core::ErrorKind::Unavailable,
            "a test's snapshot stands in for the gateway",
        ));
    }
    let controller = attached(name)?;
    let report = |error: a206_runtime::control::ControlError| a206_runtime::error::report(&error);
    let identity = match controller
        .call(Command::GatewayStatus)
        .await
        .map_err(report)?
    {
        Reply::Gateway(info) => info.identity,
        reply => return Err(unexpected(reply)),
    };
    match controller
        .call(Command::Snapshot)
        .await
        .map_err(report)?
        .into_result()?
    {
        Reply::Snapshot(snapshot) => Ok(seen(&snapshot, identity)),
        reply => Err(unexpected(reply)),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn unexpected(_: a206_core::Reply) -> ErrorReport {
    ErrorReport::new(
        a206_core::ErrorKind::Protocol,
        "the gateway answered with something other than what was asked",
    )
}

/// The profile's other gateways, read now and then again every [`EVERY`]
/// while the calling page is shown. Empty on the web, which has one gateway.
pub(crate) fn use_other_gateways() -> Signal<Vec<Gateway>> {
    let state = use_context::<State>();
    let gateways = use_signal(Vec::<Gateway>::new);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut gateways = gateways;
        let _ = state;
        // Each round asks again which gateway is in use, so after a switch
        // the one left becomes one of the others and the new one drops out.
        use_future(move || async move {
            loop {
                let active = crate::client::active_name();
                let names: Vec<String> = crate::client::profile_choices()
                    .into_iter()
                    .map(|choice| choice.name)
                    .filter(|name| Some(name) != active.as_ref())
                    .collect();
                let mut next = Vec::with_capacity(names.len());
                for name in names {
                    let mut gateway = gateways
                        .peek()
                        .iter()
                        .find(|gateway| gateway.name == name)
                        .cloned()
                        .unwrap_or(Gateway {
                            name: name.clone(),
                            seen: None,
                            failure: None,
                        });
                    update(&mut gateway, read(&name).await);
                    next.push(gateway);
                }
                if *gateways.peek() != next {
                    gateways.set(next);
                }
                futures_timer::Delay::new(EVERY).await;
            }
        });
    }
    #[cfg(target_arch = "wasm32")]
    let _ = state;
    gateways
}

/// The gateway in use, to label entries with, when the profile has others
/// to tell it from.
pub(crate) fn label_here() -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let choices = crate::client::profile_choices();
        if choices.len() > 1 {
            return crate::client::active_name();
        }
    }
    None
}

/// [`label_here`], read again only when the window turns to another gateway.
pub(crate) fn use_label_here() -> Memo<Option<String>> {
    let state = use_context::<State>();
    use_memo(move || {
        let _switched = (state.gateway_generation)();
        label_here()
    })
}

/// Which list of the other gateways a page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Showing {
    Waiting,
    Running,
}

/// The other gateways' entries for a page, each labeled with its gateway.
#[component]
pub(crate) fn OtherGateways(showing: Showing) -> Element {
    let gateways = use_other_gateways();
    rsx! { OtherGatewayList { gateways: gateways(), showing } }
}

#[component]
pub(crate) fn OtherGatewayList(gateways: Vec<Gateway>, showing: Showing) -> Element {
    let state = use_context::<State>();
    let mut failure = use_signal(|| None::<ErrorReport>);
    if gateways.is_empty() {
        return rsx! {};
    }
    let open = move |(gateway, identity, thread): (String, Option<Uuid>, Uuid)| {
        let route = Route::Chat {
            id: thread,
            split: None,
            message: None,
            gateway: Some(GatewayLink::new(gateway.clone(), identity)),
        };
        #[cfg(not(target_arch = "wasm32"))]
        failure.set(crate::client::switch_gateway_to(state, &gateway, route).err());
        #[cfg(target_arch = "wasm32")]
        let _ = (route, state, &mut failure);
    };
    rsx! {
        if let Some(error) = failure() {
            crate::error::ErrorNotice { report: error, title: "Could not switch gateways".to_string() }
        }
        for gateway in gateways {
            OtherGateway { key: "{gateway.name}", gateway, showing, on_open: open }
        }
    }
}

/// One other gateway's card: its entries, or why there are none to show.
#[component]
fn OtherGateway(
    gateway: Gateway,
    showing: Showing,
    on_open: EventHandler<(String, Option<Uuid>, Uuid)>,
) -> Element {
    let name = gateway.name.clone();
    let stale = gateway.failure.is_some();
    let Some(seen) = gateway.seen else {
        return rsx! { Card {
            CardHeader { CardTitle { "Gateway {name}" } CardSubtitle { "Not connected" } }
            CardBody { "Nothing from it has been read. Its entries appear here while it is running and reachable." }
        } };
    };
    let entries = match showing {
        Showing::Waiting => seen.waiting,
        Showing::Running => seen.running,
    };
    let identity = seen.identity;
    rsx! { Card {
        CardHeader {
            CardTitle { "Gateway {name}" }
            CardSubtitle {
                if stale { "Unreachable. This is what it showed last, and it may be out of date." }
                else { "Opening an entry switches this window to gateway {name}." }
            }
        }
        CardBody {
            if entries.is_empty() {
                match showing {
                    Showing::Waiting => rsx! { "Nothing is waiting on you there." },
                    Showing::Running => rsx! { "Nothing is running there." },
                }
            }
            List { dense: true,
                for entry in entries {
                    {
                        let gateway = name.clone();
                        let thread = entry.thread;
                        let asks = asks(&entry);
                        rsx! { ListItem { key: "{thread}",
                            headline_clipped: Clipped::lines(entry.title.clone(), 1),
                            action: ListAction::Button(EventHandler::new(move |_| on_open.call((gateway.clone(), identity, thread)))),
                            trailing: rsx! {
                                Badge { tone: if stale { BadgeTone::Warning } else { BadgeTone::Accent }, "{name}" }
                                if stale { Badge { tone: BadgeTone::Warning, "Stale" } }
                                if !asks.is_empty() { Badge { tone: BadgeTone::Warning, "{asks}" } }
                            },
                        } }
                    }
                }
            }
        }
    } }
}
fn asks(entry: &Entry) -> String {
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut parts = Vec::new();
    if entry.approvals > 0 {
        parts.push(plural(entry.approvals, "approval", "approvals"));
    }
    if entry.questions > 0 {
        parts.push(plural(entry.questions, "question", "questions"));
    }
    parts.join(" and ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::tests::Live;
    use a206_core::{ApprovalRequest, ErrorKind, Thread};

    fn thread(title: &str, state: RunState, approvals: usize) -> Thread {
        let mut thread = Thread::new(title.to_owned(), a206_core::Mode::default());
        thread.state = state;
        thread.approvals = (0..approvals)
            .map(|n| ApprovalRequest {
                id: Uuid::new_v4(),
                message: Uuid::new_v4(),
                call: format!("call-{n}"),
                tool: format!("tool-{}", Uuid::new_v4().simple()),
                arguments: "{}".into(),
                digest: format!("digest-{n}"),
                capabilities: Default::default(),
                requested_at: n as u64,
            })
            .collect();
        thread
    }

    #[test]
    fn another_gateway_shows_what_waits_and_runs_there_and_keeps_it_when_unreachable() {
        let mut snapshot = crate::empty_snapshot();
        let asking = thread("asks for a tool", RunState::Idle, 2);
        let busy = thread("works on a report", RunState::Running, 0);
        let quiet = thread("finished long ago", RunState::Idle, 0);
        snapshot.threads = vec![asking.clone(), busy.clone(), quiet];
        let identity = Uuid::new_v4();
        let seen = seen(&snapshot, Some(identity));
        assert_eq!(seen.identity, Some(identity));
        assert_eq!(
            seen.waiting
                .iter()
                .map(|e| (e.thread, e.approvals))
                .collect::<Vec<_>>(),
            vec![(asking.id, 2)]
        );
        assert_eq!(
            seen.running.iter().map(|e| e.thread).collect::<Vec<_>>(),
            vec![busy.id]
        );
        let mut gateway = Gateway {
            name: "lab".into(),
            seen: None,
            failure: None,
        };
        update(&mut gateway, Ok(seen.clone()));
        assert_eq!(gateway.seen.as_ref(), Some(&seen));
        let unreachable = ErrorReport::new(ErrorKind::Unavailable, "no route to host");
        update(&mut gateway, Err(unreachable.clone()));
        assert_eq!(gateway.seen.as_ref(), Some(&seen), "last state kept");
        assert_eq!(gateway.failure, Some(unreachable));
        update(&mut gateway, Ok(Seen::default()));
        assert_eq!(gateway.failure, None, "a fresh read is no longer stale");
    }

    #[test]
    fn each_entry_from_another_gateway_is_labeled_and_marked_stale_when_unreachable() {
        let entry = Entry {
            thread: Uuid::new_v4(),
            title: "asks for a tool".into(),
            approvals: 1,
            questions: 2,
        };
        let seen = Seen {
            identity: Some(Uuid::new_v4()),
            waiting: vec![entry.clone()],
            running: vec![],
        };
        let gateways = vec![
            Gateway {
                name: "lab".into(),
                seen: Some(seen.clone()),
                failure: None,
            },
            Gateway {
                name: "attic".into(),
                seen: Some(seen),
                failure: Some(ErrorReport::new(ErrorKind::Unavailable, "no route")),
            },
            Gateway {
                name: "cellar".into(),
                seen: None,
                failure: None,
            },
        ];
        let waiting = {
            let gateways = gateways.clone();
            Live::page(crate::empty_snapshot(), move || {
                rsx! { OtherGatewayList { gateways: gateways.clone(), showing: Showing::Waiting } }
            })
        };
        let html = waiting.html();
        assert!(html.contains("Gateway lab"), "{html}");
        assert!(html.contains("asks for a tool"), "{html}");
        assert!(html.contains("1 approval and 2 questions"), "{html}");
        assert!(html.contains("Unreachable"), "{html}");
        assert!(html.contains("Stale"), "{html}");
        assert!(html.contains("Gateway cellar"), "{html}");
        assert!(html.contains("Not connected"), "{html}");
        let running = Live::page(crate::empty_snapshot(), move || {
            rsx! { OtherGatewayList { gateways: gateways.clone(), showing: Showing::Running } }
        });
        let html = running.html();
        assert!(!html.contains("asks for a tool"), "{html}");
        assert!(html.contains("Nothing is running there."), "{html}");
        let none = Live::page(crate::empty_snapshot(), || {
            rsx! { OtherGatewayList { gateways: Vec::new(), showing: Showing::Waiting } }
        });
        assert!(!none.html().contains("Gateway"));
    }
}
