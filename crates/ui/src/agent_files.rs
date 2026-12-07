//! What the agent profile and agent team editors share. Both are files in
//! the gateway's profile, listed fresh rather than read from the snapshot,
//! and saved against the digest they were opened at.
use crate::{call, error::ErrorNotice};
use a206_core::{
    AgentProfiles, Command, ErrorKind, ErrorReport, ProfileProblem, Reply,
    profiles::{MAX_DESCRIPTION, MAX_INSTRUCTIONS, MAX_NAME, valid_id},
};
use fc_dioxus::prelude::*;

pub(crate) async fn load_profiles() -> Result<AgentProfiles, ErrorReport> {
    decode_profiles(call(Command::AgentProfiles).await?)
}

pub(crate) fn decode_profiles(reply: Reply) -> Result<AgentProfiles, ErrorReport> {
    match reply {
        Reply::AgentProfiles(profiles) => Ok(profiles),
        Reply::Error(report) => Err(report),
        _ => Err(ErrorReport::new(
            ErrorKind::Protocol,
            "gateway did not list agent profiles",
        )),
    }
}

/// Which file an editor is open on: a new one, or a listed one.
#[derive(Clone, PartialEq)]
pub(crate) enum Editing<T> {
    New,
    Existing(Box<T>),
}

/// `text` trimmed, or `None` when that leaves nothing.
pub(crate) fn optional(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Whether the fields every profile and team has fit the gateway's limits.
pub(crate) fn identity_valid(id: &str, name: &str, description: &str, instructions: &str) -> bool {
    let name = name.trim();
    valid_id(id.trim())
        && !name.is_empty()
        && name.len() <= MAX_NAME
        && description.trim().len() <= MAX_DESCRIPTION
        && instructions.len() <= MAX_INSTRUCTIONS
}

/// Save with `command`, then call `onsaved`, or keep the failure to show.
/// `what` names the file in a protocol error.
pub(crate) fn save(
    command: Command,
    what: &'static str,
    mut busy: Signal<bool>,
    mut failure: Signal<Option<ErrorReport>>,
    onsaved: EventHandler<()>,
) {
    failure.set(None);
    busy.set(true);
    spawn(async move {
        match call(command).await {
            Ok(Reply::Ok) => onsaved.call(()),
            Ok(Reply::Error(report)) | Err(report) => failure.set(Some(report)),
            Ok(_) => failure.set(Some(ErrorReport::new(
                ErrorKind::Protocol,
                format!("gateway returned an unexpected response while saving an {what}"),
            ))),
        }
        busy.set(false);
    });
}

/// The files the gateway could not use, each with why.
#[component]
pub(crate) fn Problems(problems: Vec<ProfileProblem>) -> Element {
    rsx! {
        for problem in problems {
            ErrorNotice { key: "{problem.file}", report: problem.error.clone(), title: format!("{} cannot be used", problem.file) }
        }
    }
}

/// The ID, name and description fields. The ID is typed only when
/// `creating`; an existing file keeps its own.
#[component]
pub(crate) fn IdentityFields(
    creating: bool,
    kind: &'static str,
    id_hint: &'static str,
    id_placeholder: &'static str,
    purpose: &'static str,
    id: Signal<String>,
    name: Signal<String>,
    description: Signal<String>,
) -> Element {
    let (mut id, mut name, mut description) = (id, name, description);
    rsx! {
        if creating {
            Field { label: rsx! { "{kind} ID" }, hint: rsx! { "{id_hint}" },
                Input { value: ReadSignal::from(id), oninput: move |value| id.set(value), placeholder: id_placeholder }
            }
        } else {
            Field { label: rsx! { "{kind} ID" }, code { "{id}" } }
        }
        Field { label: rsx! { "Name" }, Input { value: ReadSignal::from(name), oninput: move |value| name.set(value), placeholder: "A short name" } }
        Field { label: rsx! { "Description" }, Input { value: ReadSignal::from(description), oninput: move |value| description.set(value), placeholder: purpose } }
    }
}

/// Why the last save failed, with what to do about a conflict.
#[component]
pub(crate) fn SaveFailure(failure: Signal<Option<ErrorReport>>, title: &'static str) -> Element {
    let Some(report) = failure() else {
        return rsx! {};
    };
    rsx! {
        ErrorNotice { report, title: title.to_string() }
        Text { tone: TextTone::Muted, "If this is a conflict, refresh the list and reopen the latest version before editing." }
    }
}

/// Save and Cancel. Save waits until the form is `ready` and no save runs.
#[component]
pub(crate) fn EditorActions(
    ready: bool,
    busy: Signal<bool>,
    label: &'static str,
    onsave: EventHandler<()>,
    onclose: EventHandler<()>,
) -> Element {
    rsx! {
        Button { variant: ButtonVariant::Primary,
            availability: if ready && !busy() { Availability::Enabled } else { Availability::Disabled },
            onclick: move |_| onsave.call(()),
            if busy() { "Saving…" } else { "{label}" }
        }
        Button { variant: ButtonVariant::Secondary, onclick: move |_| onclose.call(()), "Cancel" }
    }
}

/// A checkbox for one choice in a set.
#[component]
pub(crate) fn Toggle(
    label: Element,
    selected: bool,
    #[props(default)] availability: Availability,
    onchange: EventHandler<bool>,
) -> Element {
    let checked = use_memo(use_reactive!(|selected| if selected {
        CheckState::On
    } else {
        CheckState::Off
    }));
    rsx! { Checkbox { label, checked: ReadSignal::from(checked), availability, onchange: move |value| onchange.call(value) } }
}
