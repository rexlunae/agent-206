//! Links that name their gateway (GW-024): a conversation or agent link made
//! on one of the profile's gateways opens there and never on another.
use crate::{State, route::Route};
use a206_core::ErrorReport;
use fc_dioxus::prelude::*;

/// What a link naming `gateway` finds in this window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Arrival {
    /// The gateway in use, or a link that names none: show it.
    Here,
    /// Another of the profile's gateways: offer to switch to it.
    Elsewhere {
        gateway: String,
        current: Option<String>,
    },
    /// A gateway this profile does not have: show nothing in its place.
    Unknown { gateway: String },
}

/// Where a link naming `gateway` belongs, given the gateway in use and the
/// names of the profile's gateways this window may switch to.
pub(crate) fn arrival(gateway: Option<&str>, current: Option<&str>, known: &[String]) -> Arrival {
    match gateway {
        None => Arrival::Here,
        Some(gateway) if Some(gateway) == current => Arrival::Here,
        Some(gateway) if known.iter().any(|name| name == gateway) => Arrival::Elsewhere {
            gateway: gateway.to_owned(),
            current: current.map(str::to_owned),
        },
        Some(gateway) => Arrival::Unknown {
            gateway: gateway.to_owned(),
        },
    }
}

/// Shows `children` only when the link's `gateway` is the one in use.
#[component]
pub(crate) fn OnGateway(gateway: Option<String>, children: Element) -> Element {
    let state = use_context::<State>();
    let route = use_route::<Route>();
    let mut failure = use_signal(|| None::<ErrorReport>);
    // Read so a switch, which replaces the report, renders this again.
    let _report = state.gateway.read();
    #[cfg(not(target_arch = "wasm32"))]
    let known: Vec<String> = crate::client::profile_choices()
        .into_iter()
        .map(|choice| choice.name)
        .collect();
    #[cfg(target_arch = "wasm32")]
    let known: Vec<String> = Vec::new();
    let current = crate::client::active_name();
    rsx! { ArrivalNotice {
        arrival: arrival(gateway.as_deref(), current.as_deref(), &known),
        failure: failure(),
        on_switch: move |gateway: String| {
            #[cfg(not(target_arch = "wasm32"))]
            failure.set(crate::client::switch_gateway_to(state, &gateway, route.clone()).err());
            #[cfg(target_arch = "wasm32")]
            let _ = (gateway, &route, &mut failure, state);
        },
        {children}
    } }
}

#[component]
pub(crate) fn ArrivalNotice(
    arrival: Arrival,
    failure: Option<ErrorReport>,
    on_switch: EventHandler<String>,
    children: Element,
) -> Element {
    match arrival {
        Arrival::Here => children,
        Arrival::Elsewhere { gateway, current } => {
            let here = current.unwrap_or_else(|| "another gateway".to_owned());
            let name = gateway.clone();
            rsx! { EmptyState {
                title: rsx! { "This link is for gateway {gateway}" },
                body: rsx! { "This window shows {here}. Switch to {gateway} to open it there." },
                actions: rsx! {
                    Button { variant: ButtonVariant::Primary, aria_label: "Switch to {gateway}", onclick: move |_| on_switch.call(name.clone()), "Switch to {gateway}" }
                    if let Some(error) = failure {
                        crate::error::ErrorNotice { report: error, title: "Could not switch gateways".to_string() }
                    }
                },
            } }
        }
        Arrival::Unknown { gateway } => rsx! { EmptyState {
            title: rsx! { "This link is for gateway {gateway}" },
            body: rsx! { "This profile has no gateway named {gateway}, so the link is not opened on another. Add it with agent206 gateway setup --name {gateway}." },
        } },
    }
}

#[cfg(test)]
mod tests {
    use super::{Arrival, ArrivalNotice, arrival};
    use crate::route::{Route, tests::Live};
    use fc_dioxus::prelude::*;

    #[test]
    fn a_link_opens_only_on_the_gateway_it_names() {
        let known = ["home".to_owned(), "lab".to_owned()];
        assert_eq!(arrival(None, Some("home"), &known), Arrival::Here);
        assert_eq!(arrival(Some("home"), Some("home"), &known), Arrival::Here);
        assert_eq!(
            arrival(Some("lab"), Some("home"), &known),
            Arrival::Elsewhere {
                gateway: "lab".into(),
                current: Some("home".into())
            }
        );
        assert_eq!(
            arrival(Some("attic"), Some("home"), &known),
            Arrival::Unknown {
                gateway: "attic".into()
            }
        );
        // A window on an unnamed endpoint never takes a named link as its own.
        assert_eq!(
            arrival(Some("home"), None, &[]),
            Arrival::Unknown {
                gateway: "home".into()
            }
        );
    }

    #[test]
    fn a_link_for_another_gateway_hides_the_page_and_offers_to_switch() {
        #[component]
        fn Host(arrival: Arrival) -> Element {
            let mut switched = use_signal(|| None::<String>);
            rsx! {
                ArrivalNotice { arrival, failure: None, on_switch: move |name| switched.set(Some(name)),
                    p { "the conversation" }
                }
                if let Some(name) = switched() { p { "switching to {name}" } }
            }
        }
        let here = Live::page(
            crate::empty_snapshot(),
            || rsx! { Host { arrival: Arrival::Here } },
        );
        assert!(here.html().contains("the conversation"));
        let mut elsewhere = Live::page(crate::empty_snapshot(), || {
            rsx! { Host { arrival: Arrival::Elsewhere { gateway: "lab".into(), current: Some("home".into()) } } }
        });
        let html = elsewhere.html();
        assert!(!html.contains("the conversation"), "{html}");
        assert!(html.contains("This window shows home"), "{html}");
        elsewhere.click_named("Switch to lab");
        assert!(elsewhere.html().contains("switching to lab"));
        let unknown = Live::page(crate::empty_snapshot(), || {
            rsx! { Host { arrival: Arrival::Unknown { gateway: "attic".into() } } }
        });
        let html = unknown.html();
        assert!(!html.contains("the conversation"), "{html}");
        assert!(!html.contains("Switch to"), "{html}");
    }

    #[test]
    fn conversation_and_agent_links_carry_their_gateway() {
        let id = uuid::Uuid::new_v4();
        let chat = Route::Chat {
            id,
            split: None,
            message: None,
            gateway: Some("lab".into()),
        };
        let text = chat.to_string();
        assert!(text.ends_with("gateway=lab"), "{text}");
        assert_eq!(text.parse::<Route>().ok(), Some(chat));
        let agent = Route::Agent {
            id: "coder".into(),
            gateway: Some("lab".into()),
        };
        assert_eq!(agent.to_string().parse::<Route>().ok(), Some(agent));
        // A link that names no gateway stays as it was.
        let plain = Route::Chat {
            id,
            split: None,
            message: None,
            gateway: None,
        };
        assert!(!plain.to_string().contains("gateway"));
        assert_eq!(plain.to_string().parse::<Route>().ok(), Some(plain));
    }
}
