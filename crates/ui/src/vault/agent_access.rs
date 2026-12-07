//! The switch for agents' use of vault credentials.
use fc_dioxus::prelude::*;

/// Offer an explicit target state only when the broker reports the current one.
#[component]
pub(super) fn AgentAccessControl(
    enabled: Option<bool>,
    availability: Availability,
    onrequest: EventHandler<bool>,
) -> Element {
    let Some(enabled) = enabled else {
        return rsx! {};
    };
    rsx! {
        Card { variant: CardVariant::Subtle,
            CardHeader { CardTitle { "Agent credential access" } }
            CardBody {
                p { "This switch controls whether agents may use vault credentials. Enabling it does not approve an operation or override a credential's policy, destination restrictions or disabled state." }
                p { "Changing this setting requires recent vault authentication. Your own credential access is separate." }
            }
            CardFooter {
                Button { variant: ButtonVariant::Secondary, availability,
                    onclick: move |_| onrequest.call(!enabled),
                    if enabled { "Disable agent credential access" } else { "Enable agent credential access" }
                }
            }
        }
    }
}
