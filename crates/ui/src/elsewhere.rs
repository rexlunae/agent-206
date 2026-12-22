//! The profile's other gateways, read alongside the one in use (GW-020,
//! GW-022, GW-023): what waits on the user there and what runs there, each
//! labeled with its gateway, and the last of it kept, marked stale, while a
//! gateway cannot be reached. Reading attaches to a gateway that is already
//! running; it never starts one, and nothing here answers or changes anything
//! on another gateway: opening an entry switches the window to its gateway.
use crate::{State, gateway_link::GatewayLink, route::Route};
use a206_core::ErrorReport;
#[cfg(test)]
use a206_core::RunState;
#[cfg(any(test, not(target_arch = "wasm32")))]
use a206_core::Snapshot;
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
        questions: thread.prompts.len() + thread.folder_requests.len(),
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
            .filter(|thread| thread.state.is_active())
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
    // What the name showed before was another gateway's.
    if let Ok(mut last) = LAST.lock() {
        last.remove(name);
    }
    Ok(controller)
}

/// What each other gateway showed last, kept for the window's life so the
/// Inbox and Running pages share it and a page opened during an outage
/// still shows it, stale. A name pointed elsewhere starts afresh.
#[cfg(not(target_arch = "wasm32"))]
static LAST: std::sync::Mutex<std::collections::BTreeMap<String, Gateway>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// What `names` showed last, in that order; one never read shows nothing.
#[cfg(not(target_arch = "wasm32"))]
fn remembered(names: &[String]) -> Vec<Gateway> {
    let last = LAST.lock().map(|last| last.clone()).unwrap_or_default();
    names
        .iter()
        .map(|name| {
            last.get(name).cloned().unwrap_or(Gateway {
                name: name.clone(),
                seen: None,
                failure: None,
            })
        })
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn record(name: &str, read: Result<Seen, ErrorReport>) {
    if let Ok(mut last) = LAST.lock() {
        let gateway = last.entry(name.to_owned()).or_insert_with(|| Gateway {
            name: name.to_owned(),
            seen: None,
            failure: None,
        });
        update(gateway, read);
    }
}

/// How long one gateway has to answer a round's reads.
#[cfg(not(target_arch = "wasm32"))]
const DEADLINE: std::time::Duration = std::time::Duration::from_secs(15);

/// Read each of `names` at once, each cut off when its `deadline` ends, and
/// hand each result to `done` as it arrives: a gateway that stops answering
/// never holds back another's entries.
#[cfg(any(test, not(target_arch = "wasm32")))]
async fn round<R, F, D, T>(
    names: Vec<String>,
    read: R,
    deadline: D,
    mut done: impl FnMut(&str, Result<Seen, ErrorReport>),
) where
    R: Fn(String) -> F,
    F: std::future::Future<Output = Result<Seen, ErrorReport>>,
    D: Fn() -> T,
    T: std::future::Future<Output = ()>,
{
    use futures_util::{FutureExt as _, StreamExt as _, future::Either};
    let mut reads: futures_util::stream::FuturesUnordered<_> = names
        .into_iter()
        .map(|name| {
            let reading = Box::pin(read(name.clone()));
            let ends = Box::pin(deadline());
            futures_util::future::select(reading, ends).map(move |first| {
                let result = match first {
                    Either::Left((result, _)) => result,
                    Either::Right(((), _)) => Err(ErrorReport::new(
                        a206_core::ErrorKind::Timeout,
                        format!("gateway {name} did not answer in time"),
                    )),
                };
                (name, result)
            })
        })
        .collect();
    while let Some((name, result)) = reads.next().await {
        done(&name, result);
    }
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
        .into_result()?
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
/// while the calling page is shown, starting from what they showed last.
/// Empty on the web, which has one gateway.
pub(crate) fn use_other_gateways() -> Signal<Vec<Gateway>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let others = || {
            let active = crate::client::active_name();
            crate::client::profile_choices()
                .into_iter()
                .map(|choice| choice.name)
                .filter(|name| Some(name) != active.as_ref())
                .collect::<Vec<_>>()
        };
        let mut gateways = use_signal(move || remembered(&others()));
        // Each round asks again which gateway is in use, so after a switch
        // the one left becomes one of the others and the new one drops out.
        use_future(move || async move {
            loop {
                let names = others();
                let shown = names.clone();
                let mut publish = move || {
                    let next = remembered(&shown);
                    if *gateways.peek() != next {
                        gateways.set(next);
                    }
                };
                publish();
                round(
                    names,
                    |name| async move { read(&name).await },
                    || futures_timer::Delay::new(DEADLINE),
                    |name, result| {
                        record(name, result);
                        publish();
                    },
                )
                .await;
                futures_timer::Delay::new(EVERY).await;
            }
        });
        gateways
    }
    #[cfg(target_arch = "wasm32")]
    use_signal(Vec::<Gateway>::new)
}

/// The gateway in use, to label entries with, when the profile has others
/// to tell it from.
pub(crate) fn label_here() -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    return label_among(&crate::client::profile_choices());
    #[cfg(target_arch = "wasm32")]
    None
}

/// The gateway in use among the profile's `choices`, when there are others.
#[cfg(not(target_arch = "wasm32"))]
fn label_among(choices: &[crate::client::GatewayChoice]) -> Option<String> {
    if choices.len() < 2 {
        return None;
    }
    choices
        .iter()
        .find(|choice| choice.active)
        .map(|choice| choice.name.clone())
}

/// [`label_here`], read again only when the window turns to another gateway.
pub(crate) fn use_label_here() -> Memo<Option<String>> {
    // A view rendered without the app's state (a component test) has no
    // switch to follow.
    let state = try_use_context::<State>();
    use_memo(move || {
        if let Some(state) = state {
            let _switched = (state.gateway_generation)();
        }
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
    let failure = gateway.failure.clone();
    let Some(seen) = gateway.seen else {
        return rsx! { Card {
            CardHeader { CardTitle { "Gateway {name}" } CardSubtitle { "Not connected" } }
            CardBody {
                "Nothing from it has been read. Its entries appear here while it is running and reachable."
                if let Some(error) = failure {
                    crate::error::ErrorNotice { report: error, title: format!("Could not read gateway {name}") }
                }
            }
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
            if let Some(error) = failure {
                crate::error::ErrorNotice { report: error, title: format!("Could not read gateway {name}") }
            }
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
    fn views_name_their_gateway_only_when_the_profile_has_others() {
        use crate::client::GatewayChoice;
        let choice = |name: &str, active| GatewayChoice {
            name: name.into(),
            place: "This computer".into(),
            active,
        };
        assert_eq!(label_among(&[choice("home", true)]), None);
        assert_eq!(
            label_among(&[choice("home", false), choice("lab", true)]),
            Some("lab".into())
        );
        // A window on an endpoint the profile does not name labels nothing.
        assert_eq!(
            label_among(&[choice("home", false), choice("lab", false)]),
            None
        );
    }

    #[test]
    fn what_a_gateway_showed_outlives_the_page_that_read_it() {
        // Names of their own, so other tests never share these entries.
        let lab = format!("lab-{}", Uuid::new_v4().simple());
        let never = format!("never-{}", Uuid::new_v4().simple());
        let seen = Seen {
            identity: Some(Uuid::new_v4()),
            ..Seen::default()
        };
        record(&lab, Ok(seen.clone()));
        let unreachable = ErrorReport::new(ErrorKind::Unavailable, "no route to host");
        record(&lab, Err(unreachable.clone()));
        // A page opened now, during the outage, starts from what was read.
        let shown = remembered(&[lab.clone(), never.clone()]);
        assert_eq!(shown[0].seen, Some(seen));
        assert_eq!(shown[0].failure, Some(unreachable));
        assert_eq!(shown[1].seen, None);
        assert_eq!(shown[1].name, never);
    }

    #[test]
    fn a_gateway_that_stops_answering_never_holds_back_another() {
        use std::{cell::RefCell, future::Future, pin::pin, task::Context};
        let answered = Seen {
            identity: Some(Uuid::new_v4()),
            ..Seen::default()
        };
        let read = |name: String| {
            let answered = answered.clone();
            async move {
                if name == "stalled" {
                    std::future::pending::<()>().await;
                }
                Ok(answered)
            }
        };
        let mut context = Context::from_waker(std::task::Waker::noop());
        // While the deadline has not passed, the answer that came is handed on
        // and the stalled read still waits.
        let done = RefCell::new(Vec::new());
        let mut waiting = pin!(round(
            vec!["stalled".into(), "office".into()],
            read,
            std::future::pending::<()>,
            |name, result| done.borrow_mut().push((name.to_owned(), result)),
        ));
        assert!(waiting.as_mut().poll(&mut context).is_pending());
        assert_eq!(
            *done.borrow(),
            vec![("office".to_owned(), Ok(answered.clone()))]
        );
        // Once it has, the stalled gateway is told apart as out of time.
        let done = RefCell::new(Vec::new());
        let mut ended = pin!(round(
            vec!["stalled".into(), "office".into()],
            read,
            || std::future::ready(()),
            |name, result| done.borrow_mut().push((name.to_owned(), result)),
        ));
        assert!(ended.as_mut().poll(&mut context).is_ready());
        let done = done.borrow();
        assert_eq!(done.len(), 2);
        let (_, stalled) = done.iter().find(|(name, _)| name == "stalled").unwrap();
        assert_eq!(
            stalled.as_ref().map_err(|e| e.kind),
            Err(a206_core::ErrorKind::Timeout)
        );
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
        // Why a gateway could not be read is shown, not only that it could not.
        assert!(html.contains("Could not read gateway attic"), "{html}");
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
