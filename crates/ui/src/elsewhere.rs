//! The profile's other gateways, read alongside the one in use (GW-020,
//! GW-022, GW-023): what waits on the user there and what runs there, each
//! labeled with its gateway, and the last of it kept, marked stale, while a
//! gateway cannot be reached. Reading attaches to a gateway that is already
//! running; it never starts one, and nothing here answers or changes anything
//! on another gateway: opening an entry switches the window to its gateway.
use crate::{State, gateway_link::GatewayLink, route::Route};
use a206_core::ErrorReport;
use a206_core::others::Other;
use a206_core::words::plural;
use fc_dioxus::prelude::*;
use uuid::Uuid;

/// How often the other gateways are read while a page shows them.
#[cfg(not(target_arch = "wasm32"))]
const EVERY: std::time::Duration = std::time::Duration::from_secs(20);
/// How long one gateway has to answer a round's reads.
#[cfg(not(target_arch = "wasm32"))]
const DEADLINE: std::time::Duration = std::time::Duration::from_secs(15);

/// The connections to them, kept for the window's life.
#[cfg(not(target_arch = "wasm32"))]
static OTHERS: a206_runtime::others::OtherGateways = a206_runtime::others::OtherGateways::new();

/// Ask gateway `name` what it shows now.
#[cfg(not(target_arch = "wasm32"))]
async fn read(name: &str) -> Result<a206_core::others::Seen, ErrorReport> {
    use a206_core::ErrorKind;
    if crate::state::gateway_stand_in() {
        return Err(ErrorReport::new(
            ErrorKind::Unavailable,
            "a test's snapshot stands in for the gateway",
        ));
    }
    let (root, _) = crate::client::PROFILE
        .lock()
        .map_err(|_| ErrorReport::new(ErrorKind::Internal, "the profile lock was poisoned"))?
        .clone()
        .ok_or_else(|| ErrorReport::new(ErrorKind::Unavailable, "no profile is configured"))?;
    OTHERS.ask(&root, name).await
}

/// The profile's other gateways, read now and then again every [`EVERY`]
/// while the calling page is shown, starting from what they showed last.
/// Empty on the web, which has one gateway.
pub(crate) fn use_other_gateways() -> Signal<Vec<Other>> {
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
        let mut gateways = use_signal(move || OTHERS.shown(&others()));
        // Each round asks again which gateway is in use, so after a switch
        // the one left becomes one of the others and the new one drops out.
        use_future(move || async move {
            loop {
                let names = others();
                let shown = names.clone();
                let mut publish = move || {
                    let next = OTHERS.shown(&shown);
                    if *gateways.peek() != next {
                        gateways.set(next);
                    }
                };
                publish();
                a206_runtime::others::round(
                    names,
                    |name| async move { read(&name).await },
                    || futures_timer::Delay::new(DEADLINE),
                    |name, result| {
                        OTHERS.record(name, result);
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
    use_signal(Vec::<Other>::new)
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
pub(crate) fn OtherGatewayList(gateways: Vec<Other>, showing: Showing) -> Element {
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
    gateway: Other,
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
    let (entries, tickets) = match showing {
        Showing::Waiting => (seen.waiting, seen.tickets),
        Showing::Running => (seen.running, 0),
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
            if tickets > 0 {
                Text { {plural(tickets, "ticket for you there", "tickets for you there")} }
            }
            if entries.is_empty() && tickets == 0 {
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
                        let asks = entry.asks.clone();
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
#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::tests::Live;
    use a206_core::ErrorKind;
    use a206_core::others::{Entry, Seen};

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
    fn each_entry_from_another_gateway_is_labeled_and_marked_stale_when_unreachable() {
        let entry = Entry {
            thread: Uuid::new_v4(),
            title: "asks for a tool".into(),
            asks: "1 approval and 2 questions".into(),
        };
        let seen = Seen {
            identity: Some(Uuid::new_v4()),
            waiting: vec![entry.clone()],
            tickets: 0,
            running: vec![],
        };
        let gateways = vec![
            Other {
                name: "lab".into(),
                seen: Some(seen.clone()),
                failure: None,
            },
            Other {
                name: "attic".into(),
                seen: Some(seen),
                failure: Some(ErrorReport::new(ErrorKind::Unavailable, "no route")),
            },
            Other {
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
