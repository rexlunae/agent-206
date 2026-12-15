//! What the app tools show the user (docs/spec/app.md): a place an agent
//! asks them to open, and a change it asks them to make there.
//!
//! The card only opens the place through the router. Nothing on it changes
//! anything: the user makes any change on the page it opens, where the
//! usual confirmations apply (APP-021).
use crate::{app_requests::Proposed, route::Route};
use a206_core::app::{self, ChangeRequest, Opening, Place, Setting};
use fc_dioxus::prelude::*;
use serde_json::Value;

/// The card for an `app_open` or `app_request` call that succeeded.
#[component]
pub(crate) fn PlaceCard(tool: String, arguments: String) -> Element {
    let (place, id, why, changes, details) = if tool == app::OPEN {
        let Ok(opening) = serde_json::from_str::<Opening>(&arguments) else {
            return rsx! {};
        };
        (opening.place, opening.id, opening.why, vec![], None)
    } else {
        let Ok(request) = serde_json::from_str::<ChangeRequest>(&arguments) else {
            return rsx! {};
        };
        (
            request.place,
            request.id,
            request.why,
            request.changes,
            request.details,
        )
    };
    let Some(place) = Place::parse(&place) else {
        return rsx! {};
    };
    let Some(route) = Route::of_place(place, id.as_deref()) else {
        return rsx! {};
    };
    let proposed: Vec<(Setting, Value)> = changes
        .into_iter()
        .filter_map(|change| Some((Setting::parse(&change.setting).ok()?, change.value)))
        .collect();
    let asking = tool == app::REQUEST;
    rsx! {
        Card { variant: CardVariant::Elevated,
            CardHeader {
                CardTitle {
                    if asking { "The agent asks you to change {place.label()}" } else { "The agent suggests opening {place.label()}" }
                }
                if asking && place.user_only() {
                    Badge { tone: BadgeTone::Warning, "Only you can change this" }
                }
            }
            CardBody {
                Text { "{why}" }
                if !proposed.is_empty() {
                    Proposed { proposed }
                }
                if let Some(details) = details {
                    Text { "{details}" }
                }
                if asking {
                    Text { tone: TextTone::Muted,
                        "Nothing changes from this card. The request waits on the page it opens and in the Inbox, where you can apply it, make the change yourself or dismiss it." }
                }
            }
            CardFooter {
                LinkButton { variant: ButtonVariant::Secondary, href: route.to_string(),
                    "Open {place.label()}"
                }
            }
        }
    }
}
