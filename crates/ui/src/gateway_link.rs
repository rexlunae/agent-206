//! Links that name their gateway (GW-024): a conversation or agent link made
//! on one of the profile's gateways opens there and never on another, not
//! even on a gateway that later took over the same name.
use crate::{State, route::Route};
use a206_core::ErrorReport;
use fc_dioxus::prelude::*;
use uuid::Uuid;

/// The gateway a link was made on: the profile's name for it, and the id the
/// gateway reported then (`name~id` in the address). Reading an address
/// never fails, so a damaged one is refused here rather than read as a link
/// that names no gateway.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GatewayLink {
    pub(crate) name: String,
    /// The id as written in the address, if it had one.
    made_on: Option<String>,
}

/// What a link says about the gateway it was made on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MadeOn {
    /// Made before the gateway reported an id, or by one that reports none.
    Unrecorded,
    Gateway(Uuid),
    /// An id that does not read as one: never taken for any gateway's.
    Unreadable,
}

impl GatewayLink {
    pub(crate) fn new(name: impl Into<String>, made_on: Option<Uuid>) -> Self {
        Self {
            name: name.into(),
            made_on: made_on.map(|id| id.to_string()),
        }
    }
    /// The gateway in use, for a link made now; `None` on the web, which has
    /// one gateway and no names for it.
    pub(crate) fn here() -> Option<Self> {
        crate::client::active_name().map(|name| Self::new(name, crate::client::active_identity()))
    }
    pub(crate) fn made_on(&self) -> MadeOn {
        match &self.made_on {
            None => MadeOn::Unrecorded,
            Some(text) => Uuid::parse_str(text).map_or(MadeOn::Unreadable, MadeOn::Gateway),
        }
    }
}
impl From<&str> for GatewayLink {
    fn from(name: &str) -> Self {
        Self::new(name, None)
    }
}
impl std::fmt::Display for GatewayLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)?;
        if let Some(id) = &self.made_on {
            write!(f, "~{id}")?;
        }
        Ok(())
    }
}
impl std::str::FromStr for GatewayLink {
    type Err = std::convert::Infallible;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(match text.split_once('~') {
            Some((name, id)) => Self {
                name: name.to_owned(),
                made_on: Some(id.to_owned()),
            },
            None => Self {
                name: text.to_owned(),
                made_on: None,
            },
        })
    }
}

/// Which gateway this window is talking to, as far as it knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seen {
    /// No report yet: the gateway has not said who it is.
    Waiting,
    /// It reported, without an id (an older gateway).
    Unconfirmed,
    Is(Uuid),
}

/// What a link finds in this window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Arrival {
    /// The gateway it was made on, or a link that names none: show it.
    Here,
    /// Another of the profile's gateways: offer to switch to it.
    Elsewhere {
        gateway: String,
        current: Option<String>,
    },
    /// A gateway this profile does not have: show nothing in its place.
    /// `named` is false when the link's name is not a gateway name at all.
    Unknown { gateway: String, named: bool },
    /// The gateway in use has not said who it is yet.
    Checking { gateway: String },
    /// The gateway in use is not the one the link was made on, or cannot say.
    Replaced { gateway: String, confirmable: bool },
}

/// Where `link` belongs, given the gateway in use (`current` by name, `seen`
/// by id) and the names of the profile's gateways this window may switch to.
pub(crate) fn arrival(
    link: Option<&GatewayLink>,
    current: Option<&str>,
    seen: Seen,
    known: &[String],
) -> Arrival {
    let Some(link) = link else {
        return Arrival::Here;
    };
    let gateway = link.name.clone();
    if Some(link.name.as_str()) != current {
        return if known.contains(&link.name) {
            Arrival::Elsewhere {
                gateway,
                current: current.map(str::to_owned),
            }
        } else {
            Arrival::Unknown {
                named: a206_core::valid_gateway_name(&gateway),
                gateway,
            }
        };
    }
    match (link.made_on(), seen) {
        (MadeOn::Unrecorded, _) => Arrival::Here,
        (MadeOn::Gateway(made), Seen::Is(id)) if made == id => Arrival::Here,
        (MadeOn::Gateway(_), Seen::Waiting) => Arrival::Checking { gateway },
        (MadeOn::Gateway(_), Seen::Unconfirmed) => Arrival::Replaced {
            gateway,
            confirmable: false,
        },
        (MadeOn::Gateway(_) | MadeOn::Unreadable, _) => Arrival::Replaced {
            gateway,
            confirmable: true,
        },
    }
}

/// Shows `children` only when the link's `gateway` is the one in use.
#[component]
pub(crate) fn OnGateway(gateway: Option<GatewayLink>, children: Element) -> Element {
    let state = use_context::<State>();
    let route = use_route::<Route>();
    let mut failure = use_signal(|| None::<ErrorReport>);
    // Read so a switch or a fresh report renders this again.
    let reported = state
        .gateway
        .read()
        .as_ref()
        .map(|report| report.info.is_some());
    let seen = match (crate::client::active_identity(), reported) {
        (Some(id), _) => Seen::Is(id),
        (None, Some(true)) => Seen::Unconfirmed,
        (None, _) => Seen::Waiting,
    };
    #[cfg(not(target_arch = "wasm32"))]
    let known: Vec<String> = crate::client::profile_choices()
        .into_iter()
        .map(|choice| choice.name)
        .collect();
    #[cfg(target_arch = "wasm32")]
    let known: Vec<String> = Vec::new();
    let current = crate::client::active_name();
    rsx! { ArrivalNotice {
        arrival: arrival(gateway.as_ref(), current.as_deref(), seen, &known),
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
        // Only a real gateway name goes into a command to copy: a link's
        // text is the sender's, not this profile's.
        Arrival::Unknown {
            gateway,
            named: true,
        } => rsx! { EmptyState {
            title: rsx! { "This link is for gateway {gateway}" },
            body: rsx! { "This profile has no gateway named {gateway}, so the link is not opened on another. Add it with agent206 gateway setup --name {gateway}." },
        } },
        Arrival::Unknown { named: false, .. } => rsx! { EmptyState {
            title: rsx! { "This link names no gateway of this profile" },
            body: rsx! { "Its gateway name is not one a profile can hold, so it is not opened on any gateway." },
        } },
        Arrival::Checking { gateway } => rsx! { EmptyState {
            title: rsx! { "Checking gateway {gateway}" },
            body: rsx! { "This link was made on gateway {gateway}. It opens once the gateway confirms it is the same one." },
        } },
        Arrival::Replaced {
            gateway,
            confirmable: true,
        } => rsx! { EmptyState {
            title: rsx! { "This link was made on another gateway" },
            body: rsx! { "Gateway {gateway} in this profile is not the gateway this link was made on, so it is not opened here." },
        } },
        Arrival::Replaced {
            gateway,
            confirmable: false,
        } => rsx! { EmptyState {
            title: rsx! { "Gateway {gateway} cannot confirm this link" },
            body: rsx! { "This gateway does not report which gateway it is, so a link made on a gateway that does is not opened here. Updating the gateway lets it confirm the link." },
        } },
    }
}

#[cfg(test)]
mod tests {
    use super::{Arrival, ArrivalNotice, GatewayLink, MadeOn, Seen, arrival};
    use crate::route::{Route, tests::Live};
    use fc_dioxus::prelude::*;
    use uuid::Uuid;

    #[test]
    fn a_link_opens_only_on_the_gateway_it_names() {
        let known = ["home".to_owned(), "lab".to_owned()];
        let home = Uuid::new_v4();
        let at = |name: &str| GatewayLink::from(name);
        assert_eq!(
            arrival(None, Some("home"), Seen::Is(home), &known),
            Arrival::Here
        );
        assert_eq!(
            arrival(Some(&at("home")), Some("home"), Seen::Is(home), &known),
            Arrival::Here
        );
        assert_eq!(
            arrival(Some(&at("lab")), Some("home"), Seen::Is(home), &known),
            Arrival::Elsewhere {
                gateway: "lab".into(),
                current: Some("home".into())
            }
        );
        assert_eq!(
            arrival(Some(&at("attic")), Some("home"), Seen::Is(home), &known),
            Arrival::Unknown {
                gateway: "attic".into(),
                named: true
            }
        );
        // A window on an unnamed endpoint never takes a named link as its own.
        assert_eq!(
            arrival(Some(&at("home")), None, Seen::Is(home), &[]),
            Arrival::Unknown {
                gateway: "home".into(),
                named: true
            }
        );
        // A name no profile can hold is never offered as a command.
        assert_eq!(
            arrival(
                Some(&at("x; rm -rf ~")),
                Some("home"),
                Seen::Is(home),
                &known
            ),
            Arrival::Unknown {
                gateway: "x; rm -rf ~".into(),
                named: false
            }
        );
    }

    #[test]
    fn a_link_never_opens_on_a_gateway_that_took_over_its_name() {
        let known = ["lab".to_owned()];
        let made = Uuid::new_v4();
        let link = GatewayLink::new("lab", Some(made));
        let open = |seen| arrival(Some(&link), Some("lab"), seen, &known);
        assert_eq!(open(Seen::Is(made)), Arrival::Here);
        assert_eq!(
            open(Seen::Is(Uuid::new_v4())),
            Arrival::Replaced {
                gateway: "lab".into(),
                confirmable: true
            }
        );
        assert_eq!(
            open(Seen::Waiting),
            Arrival::Checking {
                gateway: "lab".into()
            }
        );
        assert_eq!(
            open(Seen::Unconfirmed),
            Arrival::Replaced {
                gateway: "lab".into(),
                confirmable: false
            }
        );
        // A damaged id is nobody's.
        let damaged: GatewayLink = "lab~not-an-id".parse().unwrap();
        assert_eq!(damaged.made_on(), MadeOn::Unreadable);
        assert_eq!(
            arrival(Some(&damaged), Some("lab"), Seen::Is(made), &known),
            Arrival::Replaced {
                gateway: "lab".into(),
                confirmable: true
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
        for arrival in [
            Arrival::Unknown {
                gateway: "attic".into(),
                named: true,
            },
            Arrival::Checking {
                gateway: "lab".into(),
            },
            Arrival::Replaced {
                gateway: "lab".into(),
                confirmable: true,
            },
            Arrival::Replaced {
                gateway: "lab".into(),
                confirmable: false,
            },
        ] {
            let page = Live::page(crate::empty_snapshot(), move || {
                rsx! { Host { arrival: arrival.clone() } }
            });
            let html = page.html();
            assert!(!html.contains("the conversation"), "{html}");
            assert!(!html.contains("Switch to"), "{html}");
        }
        let odd = Live::page(crate::empty_snapshot(), || {
            rsx! { Host { arrival: Arrival::Unknown { gateway: "x; rm -rf ~".into(), named: false } } }
        });
        let html = odd.html();
        assert!(!html.contains("rm -rf"), "{html}");
        assert!(!html.contains("gateway setup"), "{html}");
    }

    #[test]
    fn conversation_and_agent_links_carry_their_gateway() {
        let id = Uuid::new_v4();
        let made = Uuid::new_v4();
        let chat = Route::Chat {
            id,
            split: None,
            message: None,
            gateway: Some(GatewayLink::new("lab", Some(made))),
        };
        let text = chat.to_string();
        assert!(text.ends_with(&format!("gateway=lab~{made}")), "{text}");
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
