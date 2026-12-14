//! Changes agents asked the user to make (docs/spec/app.md, APP-031/032):
//! shown on the page or Settings section they concern and in the Inbox, where
//! the user applies the proposed values, says they made the change, or turns
//! the request down. Nothing in the conversation applies a request.
use crate::{error::ErrorNotice, overlays::SettingsSection, route::Route};
use a206_core::{
    Command, ErrorReport, Snapshot,
    app::{AppRequest, AppRequestState, Place, Setting, Settle},
};
use fc_dioxus::prelude::*;
use serde_json::Value;
use uuid::Uuid;

/// Longest value text shown before it is cut.
const SHOWN_VALUE: usize = 240;

/// An open request, with the conversation that made it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Asked {
    pub(crate) thread: Uuid,
    pub(crate) title: String,
    pub(crate) request: AppRequest,
}

/// Open requests that concern `place` (and `id`, when the place shows one
/// conversation, agent or project), oldest first. A request that names no ID
/// shows wherever the place does.
pub(crate) fn open_at(snapshot: &Snapshot, place: Place, id: Option<&str>) -> Vec<Asked> {
    let mut asked: Vec<_> = snapshot
        .threads
        .iter()
        .flat_map(|thread| {
            thread
                .app_requests
                .iter()
                .filter(|request| request.state == AppRequestState::Open)
                .filter(|request| request.request.place == place.name())
                .filter(|request| {
                    request.request.id.is_none() || request.request.id.as_deref() == id
                })
                .map(|request| Asked {
                    thread: thread.id,
                    title: thread.title.clone(),
                    request: request.clone(),
                })
        })
        .collect();
    asked.sort_by_key(|asked| asked.request.at);
    asked
}

/// The place a Settings section shows.
pub(crate) fn section_place(section: SettingsSection) -> Place {
    match section {
        SettingsSection::General => Place::General,
        SettingsSection::Connections => Place::Connections,
        SettingsSection::Messengers => Place::Messengers,
        SettingsSection::Joshua => Place::Joshua,
        SettingsSection::Tools => Place::Tools,
        SettingsSection::Security => Place::Security,
        SettingsSection::Gateway => Place::Gateway,
    }
}

/// The place the shell is showing, for [`crate::PageFrame`] to list the
/// requests that concern it.
#[derive(Clone, Copy)]
pub(crate) struct PlaceHere(pub(crate) Signal<Option<(Place, Option<String>)>>);

/// The open requests for the page being shown, when the shell names one.
#[component]
pub(crate) fn RequestsOnPage() -> Element {
    let Some(PlaceHere(here)) = try_use_context::<PlaceHere>() else {
        return rsx! {};
    };
    // The Inbox lists every request already.
    let Some((place, id)) = here().filter(|(place, _)| *place != Place::Waiting) else {
        return rsx! {};
    };
    rsx! { RequestsAt { place, id } }
}

/// Every open request for `place`, each answerable here.
#[component]
pub(crate) fn RequestsAt(place: Place, #[props(default)] id: Option<String>) -> Element {
    let state = use_context::<crate::State>();
    let asked = use_memo(use_reactive!(|place, id| open_at(
        &state.data.read(),
        place,
        id.as_deref()
    )));
    let asked = asked.read();
    rsx! {
        for asked in asked.iter() {
            RequestCard { key: "{asked.request.id}", thread: asked.thread, title: asked.title.clone(),
                request: asked.request.clone(), here: true }
        }
    }
}

/// One open request: why the agent asks, the values it proposes beside the
/// current ones, and what the user can do about it. `here` leaves out the
/// link to the place when the card is already shown there.
#[component]
pub(crate) fn RequestCard(
    thread: Uuid,
    title: String,
    request: AppRequest,
    #[props(default)] here: bool,
) -> Element {
    let mut sending = use_signal(|| false);
    let mut confirming = use_signal(|| false);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let id = request.id;
    let settle = use_callback(move |settle: Settle| {
        if *sending.peek() {
            return;
        }
        sending.set(true);
        failure.set(None);
        spawn(async move {
            let command = Command::SettleAppRequest {
                thread,
                request: id,
                settle,
            };
            // Settled once: after success the card stays disabled until the
            // next snapshot removes it; after a failure the user can retry.
            if let Err(report) = crate::call(command).await {
                failure.set(Some(report));
                sending.set(false);
                confirming.set(false);
            }
        });
    });
    let asked = &request.request;
    let place = Place::parse(&asked.place);
    let route = place.and_then(|place| Route::of_place(place, asked.id.as_deref()));
    let label = place.map_or_else(|| asked.place.clone(), |place| place.label().to_owned());
    let proposed = asked.proposed();
    let applies = asked.applies();
    let count = proposed.len();
    let availability = Availability::enabled_when(!sending());
    rsx! {
        Card { variant: CardVariant::Elevated, role: "region", aria_label: "Change requested by an agent",
            CardHeader {
                CardTitle { "An agent asks you to change {label}" }
                CardSubtitle {
                    "From "
                    LinkButton { variant: ButtonVariant::Ghost, size: ButtonSize::Sm, href: Route::chat(thread).to_string(), "{title}" }
                }
                if place.is_some_and(Place::user_only) {
                    Badge { tone: BadgeTone::Warning, "Only you can change this" }
                }
            }
            CardBody {
                Text { "{asked.why}" }
                if !proposed.is_empty() {
                    Proposed { proposed, whole: true }
                }
                if let Some(details) = &asked.details {
                    Text { "{details}" }
                }
                if !applies {
                    Text { tone: TextTone::Muted,
                        "Make this change yourself on the page, then mark it done. The app cannot apply it for you." }
                }
                if confirming() {
                    Alert { tone: AlertTone::Warning, title: rsx! { "Apply these values?" },
                        if count == 1 { "This saves the proposed value over the current one." } else { "This saves all {count} proposed values over the current ones." }
                    }
                }
                if let Some(report) = failure() {
                    ErrorNotice { report, title: "Could not settle the request".to_string() }
                }
            }
            CardFooter {
                Cluster {
                    if confirming() {
                        Button { variant: ButtonVariant::Primary, availability: availability.clone(), busy: sending(),
                            onclick: move |_| settle(Settle::Apply), "Apply" }
                        Button { variant: ButtonVariant::Ghost, availability: availability.clone(),
                            onclick: move |_| confirming.set(false), "Cancel" }
                    } else {
                        if applies {
                            Button { variant: ButtonVariant::Primary, availability: availability.clone(),
                                onclick: move |_| confirming.set(true), "Apply these values" }
                        }
                        Button { variant: ButtonVariant::Secondary, availability: availability.clone(),
                            onclick: move |_| settle(Settle::Done), "Mark done" }
                        Button { variant: ButtonVariant::Ghost, availability: availability.clone(),
                            onclick: move |_| settle(Settle::Dismiss), "Dismiss" }
                        if !here {
                            if let Some(route) = route {
                                LinkButton { variant: ButtonVariant::Ghost, href: route.to_string(), "Open {label}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Each proposed setting, beside its value now when the app has one.
#[component]
pub(crate) fn Proposed(proposed: Vec<(Setting, Value)>, #[props(default)] whole: bool) -> Element {
    let settings: Vec<Setting> = proposed.iter().map(|(setting, _)| *setting).collect();
    let state = try_use_context::<crate::State>();
    let now = use_memo(move || {
        state.map(|state| {
            let data = state.data.read();
            settings
                .iter()
                .map(|setting| setting.read(&data.settings))
                .collect::<Vec<_>>()
        })
    });
    let now = now();
    rsx! {
        DescriptionList { layout: DlLayout::Stacked,
            for (index, (setting, value)) in proposed.into_iter().enumerate() {
                DescriptionItem { key: "{setting.name()}", term: rsx! { "{setting.label()}" },
                    if let Some(current) = now.as_ref().and_then(|now| now.get(index)) {
                        "Now {shown(current, whole)}; proposed {shown(&value, whole)}"
                    } else {
                        "Proposed {shown(&value, whole)}"
                    }
                }
            }
        }
    }
}

/// A value as the user reads it: text as it is, nothing as "none", the rest
/// as compact JSON, cut when long unless `whole` (a value the user may apply
/// is shown whole, so nothing in it is hidden).
pub(crate) fn shown(value: &Value, whole: bool) -> String {
    let text = match value {
        Value::Null => "none".to_owned(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    match text.char_indices().nth(SHOWN_VALUE).filter(|_| !whole) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{
        Mode, Thread,
        app::{ChangeRequest, ProposedValue},
    };

    fn text() -> String {
        format!("t-{}", Uuid::new_v4().simple())
    }
    fn request(
        place: Place,
        id: Option<String>,
        at: u64,
        changes: Vec<ProposedValue>,
    ) -> AppRequest {
        AppRequest {
            id: Uuid::new_v4(),
            call: text(),
            at,
            request: ChangeRequest {
                place: place.name().to_owned(),
                id,
                why: text(),
                changes,
                details: None,
            },
            state: AppRequestState::Open,
        }
    }
    fn value(setting: Setting, value: Value) -> ProposedValue {
        ProposedValue {
            setting: setting.name().to_owned(),
            value,
        }
    }

    #[test]
    fn a_page_lists_only_its_own_open_requests_oldest_first() {
        let mut snapshot = crate::empty_snapshot();
        let agent = text();
        let mut one = Thread::new(text(), Mode::Chat);
        let mut two = Thread::new(text(), Mode::Chat);
        let late = request(Place::Tools, None, 20, vec![]);
        let early = request(Place::Tools, None, 10, vec![]);
        let mut settled = request(Place::Tools, None, 5, vec![]);
        settled.state = AppRequestState::Dismissed;
        let elsewhere = request(Place::Security, None, 1, vec![]);
        let for_agent = request(Place::Agent, Some(agent.clone()), 3, vec![]);
        one.app_requests = vec![late.clone(), settled, elsewhere];
        two.app_requests = vec![early.clone(), for_agent.clone()];
        snapshot.threads = vec![one.clone(), two.clone()];
        let ids = |asked: Vec<Asked>| {
            asked
                .into_iter()
                .map(|a| (a.thread, a.request.id))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(open_at(&snapshot, Place::Tools, None)),
            [(two.id, early.id), (one.id, late.id)]
        );
        assert_eq!(
            ids(open_at(&snapshot, Place::Agent, Some(&agent))),
            [(two.id, for_agent.id)]
        );
        assert!(open_at(&snapshot, Place::Agent, Some(&text())).is_empty());
    }

    fn render(request: AppRequest, here: bool) -> String {
        #[derive(Props, Clone, PartialEq)]
        struct Shown {
            request: AppRequest,
            here: bool,
        }
        fn root(props: Shown) -> Element {
            rsx! { RequestCard { thread: Uuid::nil(), title: "Asking".to_string(), request: props.request, here: props.here } }
        }
        let mut dom = VirtualDom::new_with_props(root, Shown { request, here });
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn only_values_the_app_can_apply_are_offered_for_applying() {
        let simple = request(
            Place::Appearance,
            None,
            1,
            vec![value(Setting::ThemeDesign, Value::String("ocean".into()))],
        );
        let html = render(simple.clone(), false);
        assert!(html.contains(&simple.request.why), "{html}");
        assert!(
            html.contains("Apply these values")
                && html.contains("Mark done")
                && html.contains("Dismiss")
        );
        assert!(html.contains("Proposed ocean"), "{html}");
        assert!(html.contains("Open Appearance"));
        // Shown on its own page, it does not link to itself.
        assert!(!render(simple, true).contains("Open Appearance"));

        // A user-only setting the app does not apply from a value, and a
        // request with only words, are made on the page.
        let providers = request(
            Place::Connections,
            None,
            1,
            vec![value(Setting::Providers, Value::Array(vec![]))],
        );
        let html = render(providers, false);
        assert!(!html.contains("Apply these values"), "{html}");
        assert!(html.contains("Only you can change this") && html.contains("Mark done"));
        let words = request(Place::Security, None, 1, vec![]);
        assert!(!render(words, false).contains("Apply these values"));

        // A value the user may apply is shown whole, so nothing hides past a cut.
        let hidden = format!("/{}", "a".repeat(SHOWN_VALUE * 2));
        let directories = request(
            Place::Tools,
            None,
            1,
            vec![value(
                Setting::ProgramDirectories,
                Value::Array(vec![Value::String(hidden.clone())]),
            )],
        );
        let html = render(directories, false);
        assert!(
            html.contains("Apply these values") && html.contains(&hidden),
            "{html}"
        );
    }

    fn asking(requests: Vec<AppRequest>) -> Thread {
        let mut thread = Thread::new(text(), Mode::Chat);
        thread.app_requests = requests;
        thread
    }

    /// The work board opened without a project shows the first project's
    /// requests, as it shows that project's board.
    #[test]
    fn the_default_work_board_lists_its_projects_requests() {
        let mut snapshot = crate::empty_snapshot();
        let project = |name: String| a206_core::Project {
            id: Uuid::new_v4(),
            name,
            root: text(),
            manager: Uuid::new_v4(),
        };
        let (first, second) = (project(text()), project(text()));
        let shown = request(Place::Work, Some(first.id.to_string()), 1, vec![]);
        let other = request(Place::Work, Some(second.id.to_string()), 2, vec![]);
        snapshot.projects = vec![first, second];
        snapshot.threads = vec![asking(vec![shown.clone(), other.clone()])];
        let html = crate::route::tests::render_page(
            snapshot,
            || rsx! { crate::operations::Work { project: None } },
        );
        assert!(html.contains(&shown.request.why), "{html}");
        assert!(!html.contains(&other.request.why));
    }

    /// Pages that are not a `PageFrame` list their requests too, from the
    /// place the shell names.
    #[test]
    fn home_lists_its_requests() {
        let mut snapshot = crate::empty_snapshot();
        let home = request(Place::Home, None, 1, vec![]);
        snapshot.threads = vec![asking(vec![home.clone()])];
        let html = crate::route::tests::render_page(snapshot, || {
            use_context_provider(|| PlaceHere(Signal::new(Some((Place::Home, None)))));
            rsx! { crate::pages::Overview {} }
        });
        assert!(html.contains(&home.request.why), "{html}");
        assert!(!html.contains("Open Home"));
    }
}
