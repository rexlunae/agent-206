//! The Agent modes page: mode prompts, profiles, teams, command programs
//! and git credentials.
use crate::{PageFrame, State};
use a206_core::Mode;
use fc_dioxus::prelude::*;

#[component]
pub(crate) fn Prompts() -> Element {
    let state = use_context::<State>();
    rsx! { PageFrame { icon: IconName::Edit, kicker: "Settings", title: "Agent modes", description: "Prompts guide behavior. Tool permissions are enforced separately at the gateway.", settings_child: true,
        for mode in Mode::ALL { PromptEditor { key: "{mode.label()}", mode, initial: state.data.read().settings.prompts.iter().find(|p| p.mode == mode).map(|p| p.prompt.clone()).unwrap_or_default() } }
        crate::profiles::AgentProfilesCard {}
        crate::teams::AgentTeamsCard {}
        ProgramDirectories {}
        GitCredentials {}
    } }
}
/// Which vault credential `git_push` sends to each forge. The gateway
/// checks each entry and writes its origin as the vault binds it.
#[component]
fn GitCredentials() -> Element {
    let state = use_context::<State>();
    let mut origin = use_signal(String::new);
    let mut username = use_signal(String::new);
    let mut credential = use_signal(String::new);
    let entries = state.data.read().settings.git_credentials.clone();
    let incomplete = origin.read().trim().is_empty()
        || username.read().trim().is_empty()
        || credential.read().trim().is_empty();
    rsx! { Card { variant: CardVariant::Elevated,
        CardHeader { CardTitle { "Git credentials" } CardSubtitle { "The vault credential git_push and git_fetch use with each forge. Each call is still approved by you." } }
        CardBody {
            if entries.is_empty() {
                Text { tone: TextTone::Muted, "None. Agents cannot push until you add one. Store the forge's access token in the vault, bound to the forge's origin, then name it here." }
            }
            for entry in entries {
                Cluster { key: "{entry.origin}",
                    code { "{entry.origin}" }
                    span { "{entry.username} with {entry.credential}" }
                    Button { variant: ButtonVariant::Ghost, onclick: { let origin = entry.origin.clone(); move |_| { state.save_settings(|settings| { settings.git_credentials.retain(|e| e.origin != origin); }); } }, "Remove" }
                }
            }
            Field { label: rsx! { "Origin" }, hint: rsx! { "The forge's https:// origin, such as https://github.com, or its ssh:// server, such as ssh://github.com, without a path." }, Input { value: ReadSignal::from(origin), oninput: move |v| origin.set(v), placeholder: "https://host" } }
            Field { label: rsx! { "Username" }, hint: rsx! { "The username the forge expects with a token, such as x-access-token for GitHub, oauth2 for GitLab or your account name. For ssh, the login name used when a remote's URL names none, such as git." }, Input { value: ReadSignal::from(username), oninput: move |v| username.set(v), placeholder: "Username" } }
            Field { label: rsx! { "Vault credential" }, hint: rsx! { "The name of an API key or token credential in the vault, or for ssh an SSH key, bound to this origin." }, Input { value: ReadSignal::from(credential), oninput: move |v| credential.set(v), placeholder: "Credential name" } }
        }
        CardFooter { Button { variant: ButtonVariant::Secondary, disabled: incomplete, onclick: move |_| { state.save_settings(|settings| { settings.git_credentials.push(a206_core::GitCredential { origin: origin().trim().into(), username: username().trim().into(), credential: credential().trim().into(), forge: None }); }); }, "Add credential" } }
    } }
}
/// The directories, beyond the system's, whose programs sandboxed commands
/// may run. The gateway checks and canonicalizes each one when saved.
#[component]
fn ProgramDirectories() -> Element {
    let state = use_context::<State>();
    let mut entry = use_signal(String::new);
    let directories = state.data.read().settings.program_directories.clone();
    rsx! { Card { variant: CardVariant::Elevated,
        CardHeader { CardTitle { "Command programs" } CardSubtitle { "Directories whose programs sandboxed commands may run, read-only, besides /usr/bin and /bin" } }
        CardBody {
            if directories.is_empty() {
                Text { tone: TextTone::Muted, "None. Add a toolchain or package manager prefix, such as a Homebrew directory, to make its programs available. Its bin directory goes on the command's PATH." }
            }
            for directory in directories {
                Cluster { key: "{directory.display()}",
                    code { "{directory.display()}" }
                    Button { variant: ButtonVariant::Ghost, onclick: { let directory = directory.clone(); move |_| { state.save_settings(|settings| { settings.program_directories.retain(|d| *d != directory); }); } }, "Remove" }
                }
            }
            Field { label: rsx! { "Directory" }, hint: rsx! { "An absolute path. Not your home, a writable project or private state; programs there can read what commands are granted." }, Input { value: ReadSignal::from(entry), oninput: move |v| entry.set(v), placeholder: "Absolute directory path" } }
        }
        CardFooter { Button { variant: ButtonVariant::Secondary, disabled: entry.read().trim().is_empty(), onclick: move |_| { state.save_settings(|settings| { settings.program_directories.push(entry().trim().into()); }); }, "Add directory" } }
    } }
}
#[component]
fn PromptEditor(mode: Mode, initial: String) -> Element {
    let state = use_context::<State>();
    let mut prompt = use_signal(|| initial);
    rsx! { Card {
        CardHeader { CardTitle { "{mode.label()}" } CardSubtitle { {format!("Maximum tool surface: {}", mode.ceiling().iter().map(|c| format!("{c:?}")).collect::<Vec<_>>().join(", "))} } }
        CardBody { Field { label: rsx! { "System prompt" }, Textarea { value: ReadSignal::from(prompt), oninput: move |v| prompt.set(v), rows: "3" } } }
        CardFooter { Button { variant: ButtonVariant::Secondary, onclick: move |_| { state.save_settings(|settings| { if let Some(entry) = settings.prompts.iter_mut().find(|p| p.mode == mode) { entry.prompt = prompt(); } }); }, "Save prompt" } }
    } }
}
