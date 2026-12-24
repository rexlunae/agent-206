//! Folders agents may use outside a project (FILE-001): an agent's request,
//! answered in the conversation, and the grants the user keeps in Settings.
//!
//! Nothing here grants by itself: each button sends the user's own command,
//! and the gateway checks the folder and the answer again.
use crate::{
    State,
    error::ErrorNotice,
    forms::{FormDialog, PageSection},
};
use a206_core::{
    Command, ErrorKind, ErrorReport,
    folders::{
        FolderAnswer, FolderGrant, FolderGrantDraft, FolderHolder, FolderLifetime, FolderRequest,
    },
};
use fc_dioxus::prelude::*;
use uuid::Uuid;

const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;

/// What an Always answer reaches, in words.
fn always_label(request: &FolderRequest) -> String {
    match &request.agent {
        Some(agent) => format!("Always allow {agent}"),
        None => "Always allow in my conversations".to_owned(),
    }
}

/// An agent's request for a folder, with how long to allow it, a choice to
/// allow only reading when it asked to write, and Deny.
#[component]
pub(crate) fn PendingFolderRequest(thread: Uuid, request: FolderRequest) -> Element {
    let mut sending = use_signal(|| false);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut read_only = use_signal(|| false);
    let id = request.id;
    let checked = request.clone();
    let answer = use_callback(move |answer: FolderAnswer| {
        if *sending.peek() {
            return;
        }
        if let Err(error) = checked.check(&answer) {
            failure.set(Some(ErrorReport::new(
                ErrorKind::InvalidRequest,
                error.to_string(),
            )));
            return;
        }
        sending.set(true);
        failure.set(None);
        spawn(async move {
            let command = Command::AnswerFolderRequest {
                thread,
                request: id,
                answer,
            };
            // Answered once: the card stays disabled until the next snapshot
            // removes it; on failure the user can try again.
            if let Err(report) = crate::call(command).await {
                failure.set(Some(report));
                sending.set(false);
            }
        });
    });
    let write = request.write;
    let grant = move |lifetime| {
        answer(FolderAnswer::Grant {
            write: write && !read_only(),
            lifetime,
        })
    };
    let availability = Availability::enabled_when(!sending());
    let asked = if request.write {
        "read and change files in"
    } else {
        "read files in"
    };
    let checked_state = use_memo(move || CheckState::from(read_only()));
    rsx! {
        UserPrompt { label: name!("Folder access request"), region: true,
            record: Record { state: Some(Lifecycle::Pending), ..Record::default() },
            title: rsx! { "The agent asks to {asked} " code { "{request.path.display()}" } },
            meta: rsx! { "Its reason: {request.reason}" },
            actions: rsx! {
                Button { variant: ButtonVariant::Primary, availability: availability.clone(), busy: sending(),
                    onclick: move |_| grant(FolderLifetime::Conversation), "Allow in this conversation" }
                Button { variant: ButtonVariant::Secondary, availability: availability.clone(),
                    onclick: move |_| grant(FolderLifetime::For { seconds: HOUR }), "Allow for 1 hour" }
                if !request.helper {
                    Button { variant: ButtonVariant::Secondary, availability: availability.clone(),
                        onclick: move |_| grant(FolderLifetime::Always), "{always_label(&request)}" }
                }
                Button { variant: ButtonVariant::Ghost, availability: availability.clone(),
                    onclick: move |_| answer(FolderAnswer::Deny), "Deny" }
            },
            Text { tone: TextTone::Muted,
                "Only this folder and what is inside it. You can revoke access in Settings, Commands & git, at any time." }
            if request.write {
                Checkbox { label: rsx! { "Allow reading only" }, checked: ReadSignal::from(checked_state), availability,
                    onchange: move |value: bool| read_only.set(value) }
            }
            if let Some(report) = failure() {
                ErrorNotice { report, title: "Could not send the answer".to_string() }
            }
        }
    }
}

/// Who a grant reaches, in words.
fn holder_label(holder: &FolderHolder, title: impl Fn(Uuid) -> Option<String>) -> String {
    match holder {
        FolderHolder::Conversation { id } => match title(*id) {
            Some(title) if !title.is_empty() => format!("Conversation \u{201c}{title}\u{201d}"),
            _ => "One conversation".to_owned(),
        },
        FolderHolder::Agent { id } => format!("Agent {id}"),
        FolderHolder::Conversations => "Your conversations".to_owned(),
    }
}

/// How long a grant lasts, in words.
fn lifetime_label(grant: &FolderGrant, now: u64) -> String {
    match grant.expires_at {
        None => "until revoked".to_owned(),
        Some(at) if at <= now => "expired".to_owned(),
        Some(at) => {
            let left = at - now;
            if left >= DAY {
                format!("for {} more days", left.div_ceil(DAY))
            } else if left >= HOUR {
                format!("for {} more hours", left.div_ceil(HOUR))
            } else {
                format!("for {} more minutes", left.div_ceil(60).max(1))
            }
        }
    }
}

/// The folders agents may use outside a project, each revocable.
#[component]
pub(crate) fn FolderGrants(removing: crate::Saving, onadd: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let grants = crate::use_snapshot(|snapshot| {
        let at = crate::catalogs::now();
        snapshot
            .settings
            .folder_grants
            .iter()
            .filter(|grant| grant.current(at))
            .map(|grant| {
                let title = |id| snapshot.thread(id).map(|t| t.title.clone());
                (grant.clone(), holder_label(&grant.holder, title))
            })
            .collect::<Vec<_>>()
    });
    let sending = removing.sending();
    rsx! { PageSection { title: "Folders agents may use",
        note: "Folders outside any project whose files agents may read, or read and change. Agents ask for others with a request you answer in the conversation.",
        actions: rsx! { Button { variant: ButtonVariant::Secondary, aria_haspopup: "dialog", onclick: move |_| onadd.call(()),
            Icon { name: IconName::Plus, size: IconSize::Sm } "Grant a folder" } },
        if grants.read().is_empty() {
            Text { tone: TextTone::Muted, "None yet. Without a project or a folder here, agents cannot read or write files." }
        } else {
            List { divided: true, aria_label: "Folders agents may use",
                for (grant, holder) in grants.read().iter().cloned() {
                    ListItem { key: "{grant.id}", headline: rsx! { code { "{grant.path.display()}" } },
                        supporting: rsx! {
                            {format!("{holder}: {}, {}", if grant.write { "read and write" } else { "read only" }, lifetime_label(&grant, crate::catalogs::now()))}
                            if let Some(reason) = &grant.reason { br {} "Asked: {reason}" }
                        },
                        trailing: rsx! { Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                            availability: Availability::enabled_when(!sending),
                            onclick: move |_| crate::submit(state, Command::RevokeFolder { id: grant.id }, removing),
                            Icon { name: IconName::Trash, size: IconSize::Sm } "Revoke" } },
                    }
                }
            }
        }
    } }
}

/// Whether `grant` applies to conversation `thread` (with optional `agent` id).
pub(crate) fn grant_applies_to_thread(
    grant: &FolderGrant,
    thread: Uuid,
    agent: Option<&str>,
    now: u64,
) -> bool {
    if !grant.current(now) {
        return false;
    }
    match &grant.holder {
        FolderHolder::Conversation { id } => *id == thread,
        FolderHolder::Conversations => agent.is_none(),
        FolderHolder::Agent { id } => agent.is_some_and(|a| a == id),
    }
}

/// Decode the prefixed audience selector value used by [`ConversationFolders`].
/// Using prefixes prevents an agent whose id is literally `"all"` or
/// `"conversation"` from colliding with the built-in audience values.
fn holder_value_to_holder(value: &str, thread: Uuid) -> FolderHolder {
    if value == "scope:conversation" {
        FolderHolder::Conversation { id: thread }
    } else if value == "scope:conversations" {
        FolderHolder::Conversations
    } else if let Some(agent_id) = value.strip_prefix("agent:") {
        FolderHolder::Agent {
            id: agent_id.to_owned(),
        }
    } else {
        FolderHolder::Conversation { id: thread }
    }
}

/// Active folder grants applicable to one conversation, with an inline form to
/// add a folder grant scoped to this conversation without nesting a dialog.
#[component]
pub(crate) fn ConversationFolders(thread: Uuid, agent: Option<String>) -> Element {
    let state = use_context::<State>();
    let mut adding = use_signal(|| false);
    let mut path = use_signal(String::new);
    let mut holder = use_signal(|| "scope:conversation".to_owned());
    let mut duration = use_signal(String::new);
    let mut write = use_signal(|| false);
    let write_state = use_memo(move || CheckState::from(write()));
    let granting = crate::Saving::use_new();
    let revoking = crate::Saving::use_new();
    use_effect(move || {
        if granting.saved() {
            path.set(String::new());
            write.set(false);
            adding.set(false);
            granting.dismiss();
        }
    });
    let grant_busy = granting.sending();
    let revoke_busy = revoking.sending();
    let agent_filter = agent.clone();
    let grants = crate::use_snapshot(move |snapshot| {
        let at = crate::catalogs::now();
        snapshot
            .settings
            .folder_grants
            .iter()
            .filter(|grant| grant_applies_to_thread(grant, thread, agent_filter.as_deref(), at))
            .map(|grant| {
                let title = |id| snapshot.thread(id).map(|t| t.title.clone());
                (grant.clone(), holder_label(&grant.holder, title))
            })
            .collect::<Vec<_>>()
    });
    rsx! {
        Stack {
            Text { tone: TextTone::Muted,
                "Folders outside the project that this conversation may read, or read and change. Commands and file tools reach granted folders at their host paths." }
            if let Some(report) = revoking.rejected() {
                ErrorNotice { report, title: "Could not revoke folder".to_string(), dismiss: move |_| revoking.dismiss() }
            }
            if grants.read().is_empty() {
                Text { tone: TextTone::Muted, "No folders granted for this conversation yet." }
            } else {
                List { divided: true, aria_label: "Conversation folder grants",
                    for (grant, holder_text) in grants.read().iter().cloned() {
                        ListItem { key: "{grant.id}", headline: rsx! { code { "{grant.path.display()}" } },
                            supporting: rsx! {
                                {format!("{holder_text}: {}, {}", if grant.write { "read and write" } else { "read only" }, lifetime_label(&grant, crate::catalogs::now()))}
                                if let Some(reason) = &grant.reason { br {} "Asked: {reason}" }
                            },
                            trailing: rsx! { Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                                availability: Availability::enabled_when(!revoke_busy),
                                onclick: move |_| crate::submit(state, Command::RevokeFolder { id: grant.id }, revoking),
                                Icon { name: IconName::Trash, size: IconSize::Sm } "Revoke" } },
                        }
                    }
                }
            }
            if adding() {
                div { "data-a206-default-scope": "true",
                    Stack {
                        if let Some(report) = granting.rejected() {
                            ErrorNotice { report, title: "Could not grant folder".to_string(), dismiss: move |_| granting.dismiss() }
                        }
                        Field { label: rsx! { "Folder" }, hint: rsx! { "An absolute path, or one starting with ~/." },
                            Input { value: ReadSignal::from(path), oninput: move |v| path.set(v), placeholder: "~/models" } }
                        Field { label: rsx! { "Who may use it" },
                            NativeSelect { value: holder(), onchange: move |v| holder.set(v),
                                option { value: "scope:conversation", "This conversation only" }
                                option { value: "scope:conversations", "My conversations without an agent" }
                                if let Some(id) = &agent {
                                    option { value: "agent:{id}", "Agent {id}" }
                                }
                            } }
                        Field { label: rsx! { "For how long" },
                            NativeSelect { value: duration(), onchange: move |v| duration.set(v),
                                option { value: "", "Until I revoke it" }
                                option { value: "hour", "1 hour" }
                                option { value: "day", "1 day" }
                                option { value: "week", "1 week" }
                            } }
                        Checkbox { label: rsx! { "Also allow creating and changing files" }, checked: ReadSignal::from(write_state),
                            onchange: move |value: bool| write.set(value) }
                        Cluster {
                            Button { variant: ButtonVariant::Primary, size: ButtonSize::Sm,
                                availability: Availability::enabled_when(!grant_busy && !path.read().trim().is_empty()),
                                onclick: move |_| {
                                    let target_holder = holder_value_to_holder(&holder(), thread);
                                    let seconds = match duration().as_str() {
                                        "hour" => Some(HOUR),
                                        "day" => Some(DAY),
                                        "week" => Some(7 * DAY),
                                        _ => None,
                                    };
                                    let grant = FolderGrantDraft {
                                        path: path().trim().into(),
                                        write: write(),
                                        holder: target_holder,
                                        seconds,
                                    };
                                    crate::submit(state, Command::GrantFolder { grant }, granting);
                                },
                                "Grant folder"
                            }
                            Button { variant: ButtonVariant::Ghost, size: ButtonSize::Sm,
                                availability: Availability::enabled_when(!grant_busy),
                                onclick: move |_| {
                                    granting.dismiss();
                                    adding.set(false);
                                },
                                "Cancel"
                            }
                        }
                    }
                }
            } else {
                Cluster {
                    Button { variant: ButtonVariant::Secondary, size: ButtonSize::Sm,
                        onclick: move |_| adding.set(true),
                        Icon { name: IconName::Plus, size: IconSize::Sm } "Add folder access"
                    }
                }
            }
        }
    }
}

/// Grant a folder directly: to the user's own conversations or to one agent,
/// for a while or until revoked.
#[component]
pub(crate) fn AddFolder(onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let mut path = use_signal(String::new);
    let mut holder = use_signal(String::new);
    let mut duration = use_signal(String::new);
    let mut write = use_signal(|| false);
    let write_state = use_memo(move || CheckState::from(write()));
    // Every agent the gateway knows, by name, so a grant can go to one
    // that has not talked or been staffed yet.
    let listed = crate::agents::use_agents();
    let agents = use_memo(move || {
        listed
            .value
            .read()
            .as_ref()
            .map(|listed| {
                listed
                    .agents
                    .iter()
                    .map(|agent| (agent.id.clone(), agent.name.clone()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    });
    let unlisted = listed.failure.read().as_ref().map(ToString::to_string);
    rsx! { FormDialog { title: "Grant a folder", submit: "Grant", onclose,
        description: "Agents reach the folder with absolute paths. It cannot be your home folder itself, Agent 206's own data or a credentials folder such as ~/.ssh.",
        ready: !path.read().trim().is_empty(),
        onsubmit: move |saving| {
            let holder = match holder().as_str() {
                "" => FolderHolder::Conversations,
                agent => FolderHolder::Agent { id: agent.to_owned() },
            };
            let seconds = match duration().as_str() {
                "hour" => Some(HOUR),
                "day" => Some(DAY),
                "week" => Some(7 * DAY),
                _ => None,
            };
            let grant = FolderGrantDraft { path: path().trim().into(), write: write(), holder, seconds };
            crate::submit(state, Command::GrantFolder { grant }, saving);
        },
        Field { label: rsx! { "Folder" }, hint: rsx! { "An absolute path, or one starting with ~/." },
            Input { value: ReadSignal::from(path), oninput: move |v| path.set(v), placeholder: "~/Documents/reports" } }
        Field { label: rsx! { "Who may use it" },
            NativeSelect { value: holder(), onchange: move |v| holder.set(v),
                option { value: "", "My conversations without an agent" }
                for (id, name) in agents.read().iter() { option { key: "{id}", value: "{id}", "Agent {name} ({id})" } }
            } }
        if let Some(failure) = unlisted {
            Text { tone: TextTone::Danger, "Agents could not be listed: {failure}" }
        }
        Field { label: rsx! { "For how long" },
            NativeSelect { value: duration(), onchange: move |v| duration.set(v),
                option { value: "", "Until I revoke it" }
                option { value: "hour", "1 hour" }
                option { value: "day", "1 day" }
                option { value: "week", "1 week" }
            } }
        Checkbox { label: rsx! { "Also allow creating and changing files" }, checked: ReadSignal::from(write_state),
            onchange: move |value: bool| write.set(value) }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(request: FolderRequest) -> String {
        #[derive(Props, Clone, PartialEq)]
        struct Shown {
            request: FolderRequest,
        }
        fn root(props: Shown) -> Element {
            rsx! { PendingFolderRequest { thread: Uuid::nil(), request: props.request } }
        }
        let mut dom = VirtualDom::new_with_props(root, Shown { request });
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }
    fn request(write: bool, agent: Option<&str>, helper: bool) -> FolderRequest {
        FolderRequest {
            id: Uuid::new_v4(),
            call: Uuid::new_v4().to_string(),
            path: format!("/srv/{}", Uuid::new_v4().simple()).into(),
            write,
            reason: Uuid::new_v4().simple().to_string(),
            agent: agent.map(str::to_owned),
            helper,
            requested_at: 0,
        }
    }

    #[test]
    fn the_card_names_the_folder_and_offers_only_what_fits() {
        let asked = request(false, None, false);
        let html = render(asked.clone());
        assert!(html.contains(&asked.path.display().to_string()));
        assert!(html.contains(&asked.reason));
        assert!(html.contains("read files in") && !html.contains("Allow reading only"));
        assert!(html.contains("Always allow in my conversations"));
        assert!(!html.contains(&asked.id.to_string()) && !html.contains(&asked.call));

        let html = render(request(true, Some("coder"), false));
        assert!(html.contains("read and change files in") && html.contains("Allow reading only"));
        assert!(html.contains("Always allow coder"));

        let html = render(request(true, Some("coder"), true));
        assert!(
            !html.contains("Always allow"),
            "a helper is granted only for itself"
        );
    }

    #[test]
    fn grants_say_who_holds_them_and_for_how_long() {
        let grant = FolderGrant {
            id: Uuid::new_v4(),
            path: "/w".into(),
            write: false,
            holder: FolderHolder::Conversations,
            expires_at: Some(1_000 + 2 * HOUR),
            reason: None,
            granted_at: 0,
        };
        assert_eq!(lifetime_label(&grant, 1_000), "for 2 more hours");
        assert_eq!(lifetime_label(&grant, 1_000 + 2 * HOUR), "expired");
        assert_eq!(holder_label(&grant.holder, |_| None), "Your conversations");
        assert_eq!(
            holder_label(&FolderHolder::Conversation { id: Uuid::nil() }, |_| Some(
                "Notes".into()
            )),
            "Conversation \u{201c}Notes\u{201d}"
        );
    }

    #[test]
    fn conversation_grant_filter_keeps_only_applicable_active_grants() {
        let mine = Uuid::new_v4();
        let other = Uuid::new_v4();
        let make = |holder, expires_at| FolderGrant {
            id: Uuid::new_v4(),
            path: "/srv/data".into(),
            write: true,
            holder,
            expires_at,
            reason: None,
            granted_at: 0,
        };
        let own = make(FolderHolder::Conversation { id: mine }, None);
        let foreign = make(FolderHolder::Conversation { id: other }, None);
        let global = make(FolderHolder::Conversations, None);
        let agent = make(FolderHolder::Agent { id: "coder".into() }, None);
        let expired = make(FolderHolder::Conversation { id: mine }, Some(10));

        assert!(grant_applies_to_thread(&own, mine, None, 100));
        assert!(!grant_applies_to_thread(&foreign, mine, None, 100));
        assert!(grant_applies_to_thread(&global, mine, None, 100));
        assert!(!grant_applies_to_thread(&global, mine, Some("coder"), 100));
        assert!(grant_applies_to_thread(&agent, mine, Some("coder"), 100));
        assert!(!grant_applies_to_thread(&agent, mine, None, 100));
        assert!(!grant_applies_to_thread(&expired, mine, None, 100));
    }

    #[test]
    fn holder_values_never_collide_with_agent_ids() {
        let thread = Uuid::new_v4();
        assert_eq!(
            holder_value_to_holder("scope:conversation", thread),
            FolderHolder::Conversation { id: thread }
        );
        assert_eq!(
            holder_value_to_holder("scope:conversations", thread),
            FolderHolder::Conversations
        );
        assert_eq!(
            holder_value_to_holder("agent:all", thread),
            FolderHolder::Agent { id: "all".into() }
        );
        assert_eq!(
            holder_value_to_holder("agent:conversation", thread),
            FolderHolder::Agent {
                id: "conversation".into()
            }
        );
    }
}
