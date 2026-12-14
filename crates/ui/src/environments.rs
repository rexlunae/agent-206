//! The main window's sealed environments (ENV-024, ENV-035, ENV-036).
//!
//! Each environment is listed only by name, icon, colour and lock state:
//! nothing in this window reads an environment's content. Opening one
//! starts its own window process (ENV-030); creating one is a step-by-step
//! dialog that steps up on the main vault, then unlocks and opens it.
use crate::environment::{
    Window, lock, main_broker_at, off_ui, open_environment_window, step_up, tone, unlock_stepped_up,
};
use crate::error::ErrorNotice;
use a206_broker::{Reply, Request};
use a206_core::{ErrorKind, ErrorReport};
use a206_vault_types::{
    DEFAULT_LOCK_MINUTES, EnvironmentDraft, EnvironmentState, MAX_LOCK_MINUTES, MIN_LOCK_MINUTES,
};
use fc_dioxus::prelude::*;
use std::path::PathBuf;
use std::time::Duration;

/// How often the list reads the main broker while it is shown.
const POLL: Duration = Duration::from_secs(2);

/// Icons offered for a new environment: names from the app's icon set
/// (ENV-032).
pub(crate) const ICONS: [(&str, &str); 6] = [
    ("lock", "Lock"),
    ("eye-off", "Hidden"),
    ("star", "Star"),
    ("folder", "Folder"),
    ("globe", "Globe"),
    ("code", "Code"),
];

/// Colours offered for a new environment: the accents the band can paint
/// (ENV-031, ENV-032).
pub(crate) const COLORS: [(&str, &str); 5] = [
    ("violet", "Violet"),
    ("green", "Green"),
    ("amber", "Amber"),
    ("red", "Red"),
    ("slate", "Grey"),
];

fn unexpected() -> ErrorReport {
    ErrorReport::new(
        ErrorKind::Other,
        "The vault broker answered something unexpected.",
    )
}

fn report(error: &(dyn std::error::Error + 'static)) -> ErrorReport {
    a206_runtime::error::report(error)
}

/// The profile's environments, or `None` while its vault broker is not
/// running (and so every environment is locked). Never starts a broker.
async fn environments(main_root: PathBuf) -> Result<Option<Vec<EnvironmentState>>, ErrorReport> {
    match a206_runtime::vault::connect_running(&main_root).await {
        Ok(None) => return Ok(None),
        Ok(Some(_)) => {}
        Err(error) => return Err(report(&error)),
    }
    let mut client = main_broker_at(&main_root).await?;
    match client.call(Request::Environments).await {
        Ok(Reply::Environments(list)) => Ok(Some(list)),
        Ok(_) => Err(unexpected()),
        Err(error) => Err(report(&error)),
    }
}

async fn lock_all(main_root: PathBuf) -> Result<(), ErrorReport> {
    let mut client = main_broker_at(&main_root).await?;
    client
        .call(Request::LockEnvironments)
        .await
        .map(drop)
        .map_err(|error| report(&error))
}

/// How far creating got before it failed.
#[derive(Debug)]
struct NotOpened {
    /// The environment, once the main vault saved it: a retry unlocks and
    /// opens this one rather than creating another.
    saved: Option<uuid::Uuid>,
    report: ErrorReport,
}

/// Step up, create the environment (unless `saved` already holds it),
/// unlock it and open its window.
async fn create(
    main_root: PathBuf,
    draft: EnvironmentDraft,
    saved: Option<uuid::Uuid>,
    password: String,
    code: String,
) -> Result<(), NotOpened> {
    let failed = |saved, report| NotOpened { saved, report };
    let mut client = main_broker_at(&main_root)
        .await
        .map_err(|r| failed(saved, r))?;
    step_up(&mut client, password, code)
        .await
        .map_err(|r| failed(saved, r))?;
    let id = match saved {
        Some(id) => id,
        None => match client.call(Request::CreateEnvironment { draft }).await {
            Ok(Reply::Environment(record)) => record.id,
            Ok(_) => return Err(failed(None, unexpected())),
            Err(error) => return Err(failed(None, report(&error))),
        },
    };
    let window = Window::new(main_root.clone(), id);
    unlock_stepped_up(&mut client, &window)
        .await
        .map_err(|r| failed(Some(id), r))?;
    open_environment_window(&main_root, id).map_err(|error| failed(Some(id), report(&error)))
}

/// What a row says of an environment's lock.
pub(crate) fn state_label(environment: &EnvironmentState) -> String {
    match (environment.unlocked, environment.locks_in) {
        (false, _) => "Locked".to_owned(),
        (true, None) => "Unlocked".to_owned(),
        (true, Some(seconds)) => {
            format!("Unlocked, locks in {}:{:02}", seconds / 60, seconds % 60)
        }
    }
}

fn badge_tone(color: &str) -> BadgeTone {
    match tone(color) {
        AlertTone::Success => BadgeTone::Success,
        AlertTone::Warning => BadgeTone::Warning,
        AlertTone::Danger => BadgeTone::Danger,
        AlertTone::Info => BadgeTone::Info,
        _ => BadgeTone::Neutral,
    }
}

/// The environments card on Security, for a local profile at `main_root`.
#[component]
pub(crate) fn EnvironmentsCard(main_root: PathBuf) -> Element {
    let mut listed = use_signal(|| None::<Result<Option<Vec<EnvironmentState>>, ErrorReport>>);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut creating = use_signal(|| false);
    let root = main_root.clone();
    use_future(move || {
        let root = root.clone();
        async move {
            loop {
                listed.set(Some(off_ui(environments(root.clone())).await));
                futures_timer::Delay::new(POLL).await;
            }
        }
    });
    let current = listed();
    let any_unlocked = matches!(&current, Some(Ok(Some(list))) if list.iter().any(|e| e.unlocked));
    let ready = matches!(&current, Some(Ok(Some(_))));
    let root_all = main_root.clone();
    rsx! {
        Card {
            CardHeader {
                CardTitle { Cluster { tag: HtmlTag::Span, gap: ClusterGap::S2, inline: true, Icon { name: IconName::Lock, size: IconSize::Sm } "Sealed environments" } }
                Cluster { gap: ClusterGap::S2,
                    if any_unlocked {
                        Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary,
                            onclick: move |_| {
                                let root = root_all.clone();
                                spawn(async move { if let Err(report) = off_ui(lock_all(root)).await { failure.set(Some(report)); } });
                            },
                            "Lock all"
                        }
                    }
                    Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, availability: Availability::enabled_when(ready),
                        onclick: move |_| creating.set(true),
                        Icon { name: IconName::Plus, size: IconSize::Sm } "New environment"
                    }
                }
            }
            CardBody { Stack {
                Text { tone: TextTone::Muted, "Each environment keeps its conversations, settings and credentials encrypted in its own vault, and opens in a window of its own. This list shows only their names." }
                if let Some(report) = failure() { ErrorNotice { report, title: "The environment did not change".to_owned(), dismiss: move |_| failure.set(None) } }
                match current {
                    None => rsx! { Text { tone: TextTone::Muted, "Reading environments…" } },
                    Some(Err(report)) => rsx! { ErrorNotice { report, title: "Environments unavailable".to_owned() } },
                    Some(Ok(None)) => rsx! { Text { tone: TextTone::Muted, "Unlock the vault to see and open environments." } },
                    Some(Ok(Some(list))) if list.is_empty() => rsx! { Text { "No environments yet." } },
                    Some(Ok(Some(list))) => rsx! {
                        for environment in list {
                            EnvironmentRow { key: "{environment.record.id}", main_root: main_root.clone(), environment, onfailure: move |report| failure.set(Some(report)) }
                        }
                    },
                }
            } }
        }
        if creating() {
            CreateEnvironment { main_root: main_root.clone(), onclose: move |_| creating.set(false) }
        }
    }
}

#[component]
fn EnvironmentRow(
    main_root: PathBuf,
    environment: EnvironmentState,
    onfailure: EventHandler<ErrorReport>,
) -> Element {
    let draft = environment.record.draft.clone();
    let id = environment.record.id;
    let icon = IconName::from_name(&draft.icon).unwrap_or(IconName::Lock);
    let state = state_label(&environment);
    let unlocked = environment.unlocked;
    let open_root = main_root.clone();
    rsx! {
        Cluster { class: "a206-environment-row", gap: ClusterGap::S2,
            Icon { name: icon, size: IconSize::Sm }
            strong { "{draft.name}" }
            Badge { tone: badge_tone(&draft.color), dot: true, if unlocked { "{state}" } else { "Locked" } }
            Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary,
                onclick: move |_| {
                    if let Err(error) = open_environment_window(&open_root, id) {
                        onfailure.call(report(&error));
                    }
                },
                "Open"
            }
            if unlocked {
                Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                    onclick: move |_| {
                        let window = Window::new(main_root.clone(), id);
                        spawn(async move { if let Err(report) = off_ui(async move { lock(&window).await }).await { onfailure.call(report); } });
                    },
                    Icon { name: IconName::Lock, size: IconSize::Sm } "Lock"
                }
            }
        }
    }
}

/// The creation dialog's steps (ENV-036).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Look,
    Lock,
    Confirm,
}

impl Part {
    const ALL: [Self; 3] = [Self::Look, Self::Lock, Self::Confirm];
    fn title(self) -> &'static str {
        match self {
            Self::Look => "Name, icon and colour",
            Self::Lock => "Lock period",
            Self::Confirm => "Confirm and open",
        }
    }
    fn state(self, at: Self) -> StepState {
        let index = |part: Self| Self::ALL.iter().position(|p| *p == part).unwrap_or(0);
        if index(self) < index(at) {
            StepState::Complete
        } else {
            StepState::Upcoming
        }
    }
}

/// The draft the dialog's fields make, or why it cannot be made yet.
pub(crate) fn draft_from(
    name: &str,
    icon: &str,
    color: &str,
    minutes: &str,
) -> Result<EnvironmentDraft, String> {
    let lock_minutes = minutes.trim().parse::<u16>().map_err(|_| {
        format!("Enter a whole number of minutes from {MIN_LOCK_MINUTES} to {MAX_LOCK_MINUTES}.")
    })?;
    let draft = EnvironmentDraft {
        name: name.trim().to_owned(),
        icon: icon.to_owned(),
        color: color.to_owned(),
        lock_minutes,
    };
    draft.check().map_err(|defect| {
        let text = defect.to_string();
        let mut chars = text.chars();
        chars
            .next()
            .map(|first| first.to_uppercase().chain(chars).collect::<String>() + ".")
            .unwrap_or_default()
    })?;
    Ok(draft)
}

#[component]
fn CreateEnvironment(main_root: PathBuf, onclose: EventHandler<()>) -> Element {
    let mut at = use_signal(|| Part::Look);
    let mut name = use_signal(String::new);
    let mut icon = use_signal(|| Some(ICONS[0].0.to_owned()));
    let mut color = use_signal(|| Some(COLORS[0].0.to_owned()));
    let mut minutes = use_signal(|| DEFAULT_LOCK_MINUTES.to_string());
    let mut password = use_signal(String::new);
    let mut code = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut failure = use_signal(|| None::<ErrorReport>);
    // Set once the main vault has saved the environment, so a retry after a
    // failed unlock or launch never creates a second one.
    let mut saved = use_signal(|| None::<uuid::Uuid>);
    let draft = draft_from(
        &name(),
        icon().as_deref().unwrap_or_default(),
        color().as_deref().unwrap_or_default(),
        &minutes(),
    );
    let look_ready = draft_from(
        &name(),
        icon().as_deref().unwrap_or_default(),
        color().as_deref().unwrap_or_default(),
        &DEFAULT_LOCK_MINUTES.to_string(),
    )
    .is_ok();
    let shown = at();
    let can_submit = draft.is_ok() && !(password().is_empty() && code().trim().is_empty());
    let problem = match shown {
        Part::Look if !name().trim().is_empty() && !look_ready => draft.clone().err(),
        Part::Lock => draft.clone().err(),
        _ => None,
    };
    let icons: Vec<SelectChoice> = ICONS
        .iter()
        .map(|(v, l)| SelectChoice::new(*v, *l))
        .collect();
    let colors: Vec<SelectChoice> = COLORS
        .iter()
        .map(|(v, l)| SelectChoice::new(*v, *l))
        .collect();
    rsx! { Dialog { open: true, onclose: move |_| if !busy() { onclose.call(()) }, title: rsx! { "New environment" }, size: DialogSize::Md, scrollable: true,
        description: rsx! { "Its conversations, settings and credentials are kept encrypted in a vault of its own, whose key your main vault holds." },
        footer: rsx! {
            Button { variant: ButtonVariant::Ghost, availability: Availability::enabled_when(!busy()), onclick: move |_| onclose.call(()), "Cancel" }
            match shown {
                Part::Look => rsx! {
                    Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(look_ready), onclick: move |_| at.set(Part::Lock), "Next" }
                },
                Part::Lock => rsx! {
                    Button { variant: ButtonVariant::Ghost, onclick: move |_| at.set(Part::Look), "Back" }
                    Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(draft.is_ok()), onclick: move |_| at.set(Part::Confirm), "Next" }
                },
                Part::Confirm => rsx! {
                    if saved().is_none() {
                        Button { variant: ButtonVariant::Ghost, availability: Availability::enabled_when(!busy()), onclick: move |_| at.set(Part::Lock), "Back" }
                    }
                    Button { variant: ButtonVariant::Primary, busy: busy(), availability: Availability::enabled_when(can_submit && !busy()),
                        onclick: {
                            let main_root = main_root.clone();
                            let draft = draft.clone();
                            move |_| {
                                let Ok(draft) = draft.clone() else { return };
                                let (typed, typed_code) = (password.peek().clone(), code.peek().clone());
                                password.set(String::new());
                                code.set(String::new());
                                busy.set(true);
                                let root = main_root.clone();
                                let already = *saved.peek();
                                spawn(async move {
                                    let outcome = off_ui(async move {
                                        Ok(create(root, draft, already, typed, typed_code).await)
                                    })
                                    .await;
                                    match outcome {
                                        Ok(Ok(())) => onclose.call(()),
                                        Ok(Err(not)) => {
                                            if not.saved.is_some() {
                                                saved.set(not.saved);
                                            }
                                            failure.set(Some(not.report));
                                        }
                                        Err(report) => failure.set(Some(report)),
                                    }
                                    busy.set(false);
                                });
                            }
                        },
                        Icon { name: IconName::Lock, size: IconSize::Sm } if saved().is_some() { "Unlock and open" } else { "Create and open" }
                    }
                },
            }
        },
        Stack {
            Steps { label: name!("New environment steps"),
                for part in Part::ALL {
                    Step { key: "{part:?}", state: part.state(shown), current: part == shown, "{part.title()}" }
                }
            }
            match shown {
                Part::Look => rsx! {
                    Field { label: rsx! { "Name" }, hint: rsx! { "Shown on its window and in this list. 1 to 64 characters." },
                        Input { value: ReadSignal::from(name), oninput: move |v| name.set(v) }
                    }
                    Field { label: rsx! { "Icon" },
                        Select { label: name!("Environment icon"), value: ReadSignal::from(icon), options: icons, onchange: move |v: String| icon.set(Some(v)) }
                    }
                    Field { label: rsx! { "Colour" }, hint: rsx! { "Its window's band is painted in this colour." },
                        Select { label: name!("Environment colour"), value: ReadSignal::from(color), options: colors, onchange: move |v: String| color.set(Some(v)) }
                    }
                },
                Part::Lock => rsx! {
                    Field { label: rsx! { "Lock after this many minutes without input" }, hint: rsx! { "From 1 to 240. Its window warns 30 seconds before it locks." },
                        Input { inputmode: "numeric", value: ReadSignal::from(minutes), oninput: move |v| minutes.set(v) }
                    }
                },
                Part::Confirm => rsx! {
                    p { "Confirm with your main vault's password, or its authenticator code if it has one. The environment is created, unlocked and opened in its own window." }
                    Field { label: rsx! { "Main vault password" },
                        Input { r#type: InputType::Password, autocomplete: "current-password", value: ReadSignal::from(password), oninput: move |v| password.set(v) }
                    }
                    Field { label: rsx! { "Authenticator code" }, hint: rsx! { "Only if your vault has two-factor authentication." },
                        Input { autocomplete: "one-time-code", inputmode: "numeric", value: ReadSignal::from(code), oninput: move |v| code.set(v) }
                    }
                },
            }
            if let Some(text) = problem { Text { tone: TextTone::Muted, "{text}" } }
            if let Some(report) = failure() {
                ErrorNotice { report, title: if saved().is_some() { "The environment was created, but did not open".to_owned() } else { "The environment was not created".to_owned() } }
            }
        }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(unlocked: bool, locks_in: Option<u32>) -> EnvironmentState {
        EnvironmentState {
            record: a206_vault_types::EnvironmentRecord {
                id: uuid::Uuid::nil(),
                draft: EnvironmentDraft::new("Research", "lock", "violet"),
                created: 0,
            },
            unlocked,
            locks_in,
        }
    }

    /// ENV-035: a row says only whether it is locked and how long is left.
    #[test]
    fn rows_say_how_long_until_the_lock() {
        assert_eq!(state_label(&state(false, Some(5))), "Locked");
        assert_eq!(state_label(&state(true, None)), "Unlocked");
        assert_eq!(
            state_label(&state(true, Some(125))),
            "Unlocked, locks in 2:05"
        );
    }

    /// ENV-032, ENV-036: the dialog's fields make a checked draft.
    #[test]
    fn the_dialog_makes_a_checked_draft() {
        let draft = draft_from(" Research ", "shield", "green", "15").expect("valid");
        assert_eq!(draft.name, "Research");
        assert_eq!(draft.lock_minutes, 15);
        assert!(draft_from("", "lock", "violet", "10").is_err());
        assert!(draft_from("Research", "lock", "violet", "0").is_err());
        assert!(draft_from("Research", "lock", "violet", "241").is_err());
        assert!(draft_from("Research", "lock", "violet", "ten").is_err());
    }

    /// ENV-032: every icon offered is in the app's icon set, and every
    /// colour offered paints its own band.
    #[test]
    fn offered_icons_and_colours_are_real() {
        for (icon, _) in ICONS {
            assert!(IconName::from_name(icon).is_some(), "{icon}");
        }
        for (color, _) in COLORS {
            assert!(
                EnvironmentDraft {
                    name: "x".into(),
                    icon: "lock".into(),
                    color: color.into(),
                    lock_minutes: 10
                }
                .check()
                .is_ok()
            );
        }
    }
}
