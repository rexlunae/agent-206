//! Optional external coding-agent runtimes.
use crate::State;
use a206_core::{BackendConfig, CodingBackend};
use fc_dioxus::prelude::*;

/// The Codex and Claude Agent runtimes, each with its editor.
#[component]
pub(super) fn BackendRuntimes() -> Element {
    let state = use_context::<State>();
    let snapshot = state.data.read();
    let editors: Vec<_> = [CodingBackend::Codex, CodingBackend::ClaudeAgent]
        .into_iter()
        .map(|kind| {
            let initial = snapshot
                .settings
                .backends
                .iter()
                .find(|b| b.kind == kind)
                .cloned();
            let key = backend_editor_key(kind, initial.as_ref());
            (kind, initial, key)
        })
        .collect();
    rsx! {
        h2 { "Coding-agent backends" }
        Text { tone: TextTone::Muted, "Configure optional Codex or Claude Agent runtimes separately from model providers." }
        for (kind, initial, key) in editors {
            BackendEditor { key: "{key}", kind, initial }
        }
    }
}

/// One runtime's executable, installation and program directories.
#[component]
fn BackendEditor(kind: CodingBackend, initial: Option<BackendConfig>) -> Element {
    let state = use_context::<State>();
    let enabled = initial.is_some();
    let mut executable = use_signal(|| {
        initial
            .as_ref()
            .map(|c| c.executable.clone())
            .unwrap_or_default()
    });
    let mut root = use_signal(|| {
        initial
            .as_ref()
            .map(|c| c.runtime_root.clone())
            .unwrap_or_default()
    });
    let mut script = use_signal(|| {
        initial
            .as_ref()
            .and_then(|c| c.adapter_script.clone())
            .unwrap_or_default()
    });
    let mut programs = use_signal(|| initial.as_ref().is_some_and(|c| c.program_directories));
    let programs_on = use_memo(move || {
        if programs() {
            CheckState::On
        } else {
            CheckState::Off
        }
    });
    rsx! { Card { variant: CardVariant::Elevated,
        CardHeader { CardTitle { "{kind.label()}" } CardSubtitle { if kind == CodingBackend::Codex { "Codex app-server · isolated stdio" } else { "Claude Agent SDK · ACP adapter · isolated stdio" } } }
        CardBody { GridAuto {
            Field { label: rsx! { if kind == CodingBackend::Codex { "Codex executable" } else { "Node executable" } }, Input { value: ReadSignal::from(executable), oninput: move |v| executable.set(v), placeholder: "Absolute executable path" } }
            Field { label: rsx! { "Runtime installation directory" }, hint: rsx! { "Contains the executable, libraries and adapter. Do not select your home, project or private state directory." }, Input { value: ReadSignal::from(root), oninput: move |v| root.set(v), placeholder: "Absolute installation directory" } }
            if kind == CodingBackend::ClaudeAgent {
                Field { label: rsx! { "Claude Agent ACP entry point" }, Input { value: ReadSignal::from(script), oninput: move |v| script.set(v), placeholder: "Absolute adapter JavaScript path" } }
            }
        }
        Checkbox { label: rsx! { "Use program directories" }, checked: ReadSignal::from(programs_on), onchange: move |on: bool| programs.set(on) }
        Text { tone: TextTone::Muted, "When a thread grants Execute, mounts the program directories chosen in Modes settings read-only, with their programs on the runtime's PATH. Changing them stops a running turn." }
        Text { tone: TextTone::Muted, if kind == CodingBackend::Codex { "Requires a provider with the Responses API. Uses the exact API-discovered model you select." } else { "Requires the Anthropic Messages API. Uses API-key authentication through the future broker; subscription login is not offered." } }
        Text { tone: TextTone::Muted, "Experimental · macOS and Linux isolation only · authenticated dispatch and external delegation remain disabled." }
        }
        CardFooter {
            Button { variant: ButtonVariant::Primary, onclick: move |_| {
                state.save_settings(|settings| {
                settings.backends.retain(|b| b.kind != kind);
                settings.backends.push(BackendConfig { kind, executable: executable(), runtime_root: root(), adapter_script: (kind == CodingBackend::ClaudeAgent).then(&*script), program_directories: programs() });
                });
            }, if enabled { "Save runtime" } else { "Configure runtime" } }
            if enabled { Button { variant: ButtonVariant::Ghost, onclick: move |_| { state.save_settings(|settings| { settings.backends.retain(|b| b.kind != kind); }); }, "Disconnect runtime" } }
        }
    } }
}

fn backend_editor_key(kind: CodingBackend, initial: Option<&BackendConfig>) -> String {
    format!("{kind:?}-{initial:?}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_editor_key_changes_with_loaded_configuration() {
        let codex = |program_directories| BackendConfig {
            kind: CodingBackend::Codex,
            executable: "/opt/codex".into(),
            runtime_root: "/opt/codex-runtime".into(),
            adapter_script: None,
            program_directories,
        };
        let unloaded = backend_editor_key(CodingBackend::Codex, None);
        let enabled = codex(true);
        let disabled = codex(false);

        assert_ne!(
            unloaded,
            backend_editor_key(CodingBackend::Codex, Some(&enabled))
        );
        assert_ne!(
            backend_editor_key(CodingBackend::Codex, Some(&enabled)),
            backend_editor_key(CodingBackend::Codex, Some(&disabled))
        );
    }
}
