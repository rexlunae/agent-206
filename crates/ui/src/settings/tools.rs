//! The Commands & git page: the directories whose programs agents' commands
//! may run, and the vault credentials their git tools use.
use crate::{
    PageFrame, State,
    forms::{FormDialog, PageSection},
};
use fc_dioxus::prelude::*;

/// What the page's dialog is adding.
#[derive(Clone, Copy, PartialEq)]
enum Adding {
    Folder,
    Directory,
    Credential,
}

#[component]
pub(crate) fn ToolsContent() -> Element {
    let mut adding = use_signal(|| None::<Adding>);
    let removing = crate::Saving::use_new();
    crate::overlays::DialogBusy::use_guard(adding().is_some() || removing.sending());
    rsx! { Stack {
        if let Some(report) = removing.rejected() {
            crate::error::ErrorNotice { report, title: "Not saved".to_string(), dismiss: move |()| removing.dismiss() }
        }
        crate::folders::FolderGrants { removing, onadd: move |_| adding.set(Some(Adding::Folder)) }
        ProgramDirectories { removing, onadd: move |_| adding.set(Some(Adding::Directory)) }
        GitCredentials { removing, onadd: move |_| adding.set(Some(Adding::Credential)) }
        match adding() {
            Some(Adding::Folder) => rsx! { crate::folders::AddFolder { onclose: move |_| adding.set(None) } },
            Some(Adding::Directory) => rsx! { AddDirectory { onclose: move |_| adding.set(None) } },
            Some(Adding::Credential) => rsx! { AddGitCredential { onclose: move |_| adding.set(None) } },
            None => rsx! {},
        }
    } }
}

#[component]
pub(crate) fn Tools() -> Element {
    rsx! { PageFrame { icon: IconName::GitBranch, title: "Commands & git",
        description: "Folders agents may use outside projects, what their sandboxed commands may run, and the credentials their git tools use.",
        ToolsContent {}
    } }
}

/// The directories, beyond the system's, whose programs sandboxed commands
/// may run. The gateway checks and canonicalizes each one when saved.
#[component]
fn ProgramDirectories(removing: crate::Saving, onadd: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let directories = crate::use_snapshot(|snapshot| snapshot.settings.program_directories.clone());
    let sending = removing.sending();
    rsx! { PageSection { title: "Command programs",
        note: "Directories whose programs sandboxed commands may run, read-only, besides /usr/bin and /bin.",
        actions: rsx! { Button { variant: ButtonVariant::Secondary, aria_haspopup: "dialog", onclick: move |_| onadd.call(()),
            Icon { name: IconName::Plus, size: IconSize::Sm } "Add directory" } },
        if directories.read().is_empty() {
            Text { tone: TextTone::Muted, "None yet. Add a toolchain or package manager prefix, such as a Homebrew directory, to make its programs available." }
        } else {
            List { divided: true, aria_label: "Command program directories",
                for directory in directories.read().iter().cloned() {
                    ListItem { key: "{directory.display()}", headline: rsx! { code { "{directory.display()}" } },
                        trailing: rsx! { Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                            availability: Availability::enabled_when(!sending),
                            onclick: move |_| { let directory = directory.clone(); state.save_settings_for(removing, move |settings| settings.program_directories.retain(|d| *d != directory)); },
                            Icon { name: IconName::Trash, size: IconSize::Sm } "Remove" } },
                    }
                }
            }
        }
    } }
}

#[component]
fn AddDirectory(onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let mut entry = use_signal(String::new);
    rsx! { FormDialog { title: "Add a program directory", submit: "Add directory", onclose,
        description: "Its bin directory goes on the PATH of sandboxed commands, read-only.",
        ready: !entry.read().trim().is_empty(),
        onsubmit: move |saving| state.save_settings_for(saving, |settings| settings.program_directories.push(entry().trim().into())),
        Field { label: rsx! { "Directory" }, hint: rsx! { "An absolute path. Not your home, a writable project or private state; programs there can read what commands are granted." },
            Input { value: ReadSignal::from(entry), oninput: move |v| entry.set(v), placeholder: "Absolute directory path" } }
    } }
}

/// Which vault credential `git_push` and `git_fetch` send to each forge. The
/// gateway checks each entry and writes its origin as the vault binds it.
#[component]
fn GitCredentials(removing: crate::Saving, onadd: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let entries = crate::use_snapshot(|snapshot| snapshot.settings.git_credentials.clone());
    let sending = removing.sending();
    rsx! { PageSection { title: "Git credentials",
        note: "The vault credential git_push and git_fetch use with each forge. Each call is still approved by you.",
        actions: rsx! { Button { variant: ButtonVariant::Secondary, aria_haspopup: "dialog", onclick: move |_| onadd.call(()),
            Icon { name: IconName::Plus, size: IconSize::Sm } "Add credential" } },
        if entries.read().is_empty() {
            Text { tone: TextTone::Muted, "None yet. Agents cannot push until you add one: store the forge's access token in the vault, bound to the forge's origin, then name it here." }
        } else {
            List { divided: true, aria_label: "Git credentials",
                for entry in entries.read().iter().cloned() {
                    ListItem { key: "{entry.origin}", headline: rsx! { code { "{entry.origin}" } },
                        supporting: rsx! { "{entry.username} with {entry.credential}" },
                        trailing: rsx! { Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                            availability: Availability::enabled_when(!sending),
                            onclick: move |_| { let origin = entry.origin.clone(); state.save_settings_for(removing, move |settings| settings.git_credentials.retain(|e| e.origin != origin)); },
                            Icon { name: IconName::Trash, size: IconSize::Sm } "Remove" } },
                    }
                }
            }
        }
    } }
}

#[component]
fn AddGitCredential(onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let mut origin = use_signal(String::new);
    let mut username = use_signal(String::new);
    let mut credential = use_signal(String::new);
    let ready = [origin, username, credential]
        .iter()
        .all(|field| !field.read().trim().is_empty());
    rsx! { FormDialog { title: "Add a git credential", submit: "Add credential", onclose, ready,
        description: "Names a credential already in the vault. The token itself is never entered here.",
        onsubmit: move |saving| state.save_settings_for(saving, |settings| settings.git_credentials.push(a206_core::GitCredential {
            origin: origin().trim().into(), username: username().trim().into(), credential: credential().trim().into(), forge: None,
        })),
        Field { label: rsx! { "Origin" }, hint: rsx! { "The forge's https:// origin, such as https://github.com, or its ssh:// server, such as ssh://github.com, without a path." },
            Input { value: ReadSignal::from(origin), oninput: move |v| origin.set(v), placeholder: "https://host" } }
        Field { label: rsx! { "Username" }, hint: rsx! { "The username the forge expects with a token, such as x-access-token for GitHub, oauth2 for GitLab or your account name. For ssh, the login name used when a remote's URL names none, such as git." },
            Input { value: ReadSignal::from(username), oninput: move |v| username.set(v), placeholder: "Username" } }
        Field { label: rsx! { "Vault credential" }, hint: rsx! { "The name of an API key or token credential in the vault, or for ssh an SSH key, bound to this origin." },
            Input { value: ReadSignal::from(credential), oninput: move |v| credential.set(v), placeholder: "Credential name" } }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::tests::Live;
    use crate::route::tests::render_page;

    /// The gateway checks a directory after the form is sent. One it refuses
    /// comes back to the dialog that sent it, which keeps what was typed.
    #[test]
    fn a_refused_directory_stays_in_its_dialog_with_the_reason() {
        thread_local! { static CLOSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
        let mut page = Live::page(crate::empty_snapshot(), || {
            rsx! { AddDirectory { onclose: move |()| CLOSED.with(|closed| closed.set(true)) } }
        });
        let submit = |html: &str| -> String {
            html.split("<button")
                .find(|button| button.contains("fc-btn--primary"))
                .map(str::to_owned)
                .unwrap_or_default()
        };
        assert!(
            submit(&page.html()).contains("disabled"),
            "nothing to send yet"
        );
        page.type_into("fc-input", "/opt/tools");
        assert!(!submit(&page.html()).contains("disabled"));
        page.click("fc-btn--primary");
        let html = page.html();
        assert!(
            html.contains("Add a program directory"),
            "the dialog is still open: {html}"
        );
        assert!(html.contains("Not saved"), "{html}");
        assert!(
            html.contains("snapshot stands in for the gateway"),
            "{html}"
        );
        // The field kept its text: the form can be sent again as it is.
        assert!(!submit(&html).contains("disabled"), "{html}");
        assert!(
            !CLOSED.with(std::cell::Cell::get),
            "a refused save does not close the form"
        );
    }

    #[test]
    fn the_page_lists_what_is_configured_and_keeps_its_forms_in_dialogs() {
        let mut snapshot = crate::empty_snapshot();
        snapshot.settings.program_directories = vec!["/opt/tools".into()];
        snapshot.settings.git_credentials = vec![a206_core::GitCredential {
            origin: "https://forge.invalid".into(),
            username: "x-access-token".into(),
            credential: "forge-token".into(),
            forge: None,
        }];
        let html = render_page(snapshot, || rsx! { Tools {} });
        for shown in [
            "/opt/tools",
            "https://forge.invalid",
            "x-access-token with forge-token",
            "Add directory",
            "Add credential",
        ] {
            assert!(html.contains(shown), "{shown} missing: {html}");
        }
        // No form is open until one is asked for.
        assert!(!html.contains("<dialog"), "{html}");
        assert!(!html.contains("Absolute directory path"), "{html}");
    }

    #[test]
    fn an_add_dialog_starts_empty_and_cannot_submit_until_filled() {
        let html = render_page(
            crate::empty_snapshot(),
            || rsx! { AddGitCredential { onclose: |_| {} } },
        );
        assert!(html.contains("<dialog"), "{html}");
        for field in ["Origin", "Username", "Vault credential", "Cancel"] {
            assert!(html.contains(field), "{field} missing: {html}");
        }
        let submit = html
            .split("Add credential</button>")
            .next()
            .and_then(|before| before.rsplit("<button").next())
            .unwrap_or_default();
        assert!(submit.contains("disabled"), "{submit}");
    }

    #[test]
    fn tools_content_renders_without_h1_and_keeps_lists_and_add_triggers() {
        let mut snapshot = crate::empty_snapshot();
        snapshot.settings.program_directories = vec!["/opt/tools".into()];
        snapshot.settings.git_credentials = vec![a206_core::GitCredential {
            origin: "https://forge.invalid".into(),
            username: "x-access-token".into(),
            credential: "forge-token".into(),
            forge: None,
        }];
        let html = render_page(snapshot, || rsx! { ToolsContent {} });
        assert!(
            !html.contains("<h1"),
            "modal content must not render h1: {html}"
        );
        for shown in [
            "/opt/tools",
            "https://forge.invalid",
            "Add directory",
            "Add credential",
        ] {
            assert!(html.contains(shown), "{shown} missing: {html}");
        }
    }
}
