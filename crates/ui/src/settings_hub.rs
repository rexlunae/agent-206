//! Tabbed Settings modal dialog: keeps application and gateway configuration
//! over the active workspace without leaving the user's conversation or page.
use crate::{
    State,
    error::ErrorNotice,
    overlays::{Overlays, SettingsSection},
    tasks::Task,
};
use fc_dioxus::prelude::*;

/// Tabbed Settings body shared by the web/TUI HTML `<dialog>` and the
/// Desktop native secondary window.
#[component]
pub(crate) fn SettingsBody(section: SettingsSection) -> Element {
    let state = use_context::<State>();
    let overlays = Overlays::listener();
    let busy = overlays.is_some_and(|o| o.settings_busy());
    let active = overlays.and_then(|o| o.settings()).unwrap_or(section);
    let error = (state.error)();
    rsx! {
        Stack { class: "a206-settings-body",
            if let Some(report) = error {
                ErrorNotice {
                    report,
                    title: "Settings change failed".to_string(),
                    dismiss: move |()| {
                        let mut slot = state.error;
                        slot.set(None);
                    },
                }
            }
            div { class: "a206-settings-layout",
                nav { class: "a206-settings-nav", aria_label: "Settings sections",
                    for s in SettingsSection::ALL {
                        Button {
                            key: "{s.id()}",
                            id: s.id(),
                            class: if s == active { "a206-settings-nav-item a206-settings-nav-item--active" } else { "a206-settings-nav-item" },
                            variant: if s == active { ButtonVariant::Secondary } else { ButtonVariant::Ghost },
                            size: ButtonSize::Sm,
                            aria_current: (s == active).then_some("page"),
                            availability: Availability::enabled_when(!busy || s == active),
                            onclick: move |_| {
                                if let Some(overlays) = overlays {
                                    overlays.open_settings(s);
                                }
                            },
                            Icon { name: s.icon(), size: IconSize::Sm }
                            "{s.label()}"
                        }
                    }
                }
                div { class: "a206-settings-panel",
                    crate::app_requests::RequestsAt { place: crate::app_requests::section_place(active) }
                    match active {
                        SettingsSection::General => rsx! { GeneralContent {} },
                        SettingsSection::Connections => rsx! { crate::settings::ProvidersContent {} },
                        SettingsSection::Messengers => rsx! { crate::messengers::MessengersContent {} },
                        SettingsSection::Joshua => rsx! { crate::joshua::JoshuaContent {} },
                        SettingsSection::Tools => rsx! { crate::settings::ToolsContent {} },
                        SettingsSection::Security => rsx! { crate::pages::SecurityContent {} },
                        SettingsSection::Gateway => rsx! { crate::pages::GatewayContent {} },
                    }
                }
            }
        }
    }
}

/// Unified tabbed Settings dialog. On Desktop, delegates to a native OS
/// secondary window; on Web/TUI/tests, stays mounted as an HTML `<dialog>` so
/// focus restores cleanly and reads no snapshot data until opened.
#[component]
pub(crate) fn SettingsDialog() -> Element {
    let overlays = Overlays::listener();
    let active = overlays.and_then(|o| o.settings());
    let native = use_hook(crate::desktop_windows::secondary);
    use_effect(move || {
        if !native {
            return;
        }
        if let Some(section) = overlays.and_then(|o| o.settings()) {
            crate::desktop_windows::open_settings(section);
        } else {
            crate::desktop_windows::close(crate::desktop_windows::WindowKind::Settings);
        }
    });
    if native {
        return rsx! {};
    }
    let open = active.is_some();
    let busy = open && overlays.is_some_and(|o| o.settings_busy());
    rsx! { Dialog {
        open,
        onclose: move |()| {
            if let Some(overlays) = overlays {
                overlays.close_settings();
            }
        },
        size: DialogSize::Xl,
        scrollable: true,
        title: rsx! { "Settings" },
        description: rsx! { "Configure connections, messengers, local models, tools, security and the gateway without leaving this page." },
        close_label: name!("Close settings"),
        footer: open.then(|| rsx! {
            if busy {
                Text { tag: HtmlTag::Span, tone: TextTone::Muted, role: "status",
                    "Finish the active action before switching tabs or closing." }
            }
            Button {
                variant: ButtonVariant::Primary,
                availability: Availability::enabled_when(!busy),
                onclick: move |_| {
                    if let Some(overlays) = overlays {
                        overlays.close_settings();
                    }
                },
                "Done"
            }
        }),
        if let Some(section) = active {
            SettingsBody { section }
        }
    } }
}

/// General settings: app-wide appearance, mode prompts, guided setup and import.
#[component]
fn GeneralContent() -> Element {
    let overlays = Overlays::listener();
    rsx! { Stack {
        ConversationDefaultsCard {}
        GridAuto {
            Shortcut { icon: IconName::Sun, title: "Appearance", note: "Design, palette, color scheme and contrast.",
                Button { variant: ButtonVariant::Secondary, aria_haspopup: "dialog",
                    onclick: move |_| {
                        if let Some(overlays) = overlays {
                            overlays.open_appearance();
                        }
                    },
                    "Change appearance"
                }
            }
            Shortcut { icon: IconName::Edit, title: "Mode prompts & defaults", note: "System prompts and default capabilities each mode starts from.",
                Button { variant: ButtonVariant::Secondary, aria_haspopup: "dialog",
                    onclick: move |_| {
                        if let Some(overlays) = overlays {
                            overlays.open_mode_prompts();
                        }
                    },
                    "Edit mode defaults"
                }
            }
            Shortcut { icon: IconName::Star, title: "Get started", note: "The vault, an authenticator, pairing and a model provider, one step at a time.",
                Button { variant: ButtonVariant::Secondary, aria_haspopup: "dialog",
                    onclick: move |_| {
                        if let Some(overlays) = overlays {
                            overlays.open_task(Task::GetStarted);
                        }
                    },
                    "Open setup"
                }
            }
            Shortcut { icon: IconName::Upload, title: "Import", note: "Connections and messengers from RustyClaw, Claude Code or Codex.",
                Button { variant: ButtonVariant::Secondary, aria_haspopup: "dialog",
                    onclick: move |_| {
                        if let Some(overlays) = overlays {
                            overlays.open_task(Task::Import);
                        }
                    },
                    "Import settings"
                }
            }
        }
    } }
}

/// App-wide defaults applied to newly created conversations: default model and tool budget.
#[component]
fn ConversationDefaultsCard() -> Element {
    let state = use_context::<State>();
    let default_model = crate::use_snapshot(|s| s.settings.default_model.clone());
    let default_budget = crate::use_snapshot(|s| s.settings.default_tool_budget);
    let catalog_models = crate::use_snapshot(|s| {
        let mut items: Vec<(String, String, a206_core::ModelKey)> = Vec::new();
        for catalog in &s.catalogs {
            let provider_label = s.provider(catalog.provider).map_or_else(
                || "Connection".to_owned(),
                |p| crate::shared_providers::named(p, p.label.clone()),
            );
            for model in &catalog.models {
                let encoded = format!("{}::{}", model.key.provider, model.key.model);
                let label = format!("{provider_label} · {}", model.name);
                items.push((encoded, label, model.key.clone()));
            }
        }
        items
    });

    let selected_model = use_memo(move || {
        Some(
            default_model()
                .map(|k| format!("{}::{}", k.provider, k.model))
                .unwrap_or_default(),
        )
    });
    let mut rounds_draft = use_signal(|| default_budget().rounds.to_string());
    let mut calls_draft = use_signal(|| default_budget().tool_calls.to_string());
    let mut synced_budget = use_signal(|| *default_budget.peek());
    use_effect(move || {
        let current = default_budget();
        if *synced_budget.peek() != current {
            synced_budget.set(current);
            rounds_draft.set(current.rounds.to_string());
            calls_draft.set(current.tool_calls.to_string());
        }
    });

    let max_budget = a206_core::ToolBudget::MAX;
    let parsed_rounds = rounds_draft()
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|v| (1..=max_budget).contains(v));
    let parsed_calls = calls_draft()
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|v| (1..=max_budget).contains(v));
    let rounds_error = parsed_rounds
        .is_none()
        .then(|| rsx! { "Enter a whole number from 1 to {max_budget}." });
    let calls_error = parsed_calls
        .is_none()
        .then(|| rsx! { "Enter a whole number from 1 to {max_budget}." });
    let budget_changed = parsed_rounds
        .zip(parsed_calls)
        .is_some_and(|(r, c)| r != default_budget().rounds || c != default_budget().tool_calls);

    let mut options = vec![SelectChoice::new("", "Last used model (automatic)")];
    for (encoded, label, _) in catalog_models.read().iter() {
        options.push(SelectChoice::new(encoded.clone(), label.clone()));
    }

    rsx! { Card {
        CardHeader { CardTitle { "Conversation defaults" } }
        CardBody { Stack {
            Text { tone: TextTone::Muted, "Applied when you start a new conversation. Existing conversations keep their own settings." }
            Field { label: rsx! { "Default model" },
                Select {
                    label: name!("Default model for new conversations"),
                    value: ReadSignal::from(selected_model),
                    options,
                    onchange: move |value: String| {
                        let chosen = catalog_models
                            .read()
                            .iter()
                            .find(|(encoded, _, _)| *encoded == value)
                            .map(|(_, _, key)| key.clone());
                        state.save_settings(|settings| {
                            settings.default_model = chosen.clone();
                        });
                    },
                }
            }
            // Enter in a budget field saves the budget (keyboard.js).
            Cluster { "data-a206-default-scope": "true",
                Field {
                    label: rsx! { "Default rounds per reply" },
                    error: rounds_error,
                    Input {
                        value: ReadSignal::from(rounds_draft),
                        r#type: InputType::Number,
                        invalid: parsed_rounds.is_none(),
                        oninput: move |v| rounds_draft.set(v),
                    }
                }
                Field {
                    label: rsx! { "Default tool calls per reply" },
                    error: calls_error,
                    Input {
                        value: ReadSignal::from(calls_draft),
                        r#type: InputType::Number,
                        invalid: parsed_calls.is_none(),
                        oninput: move |v| calls_draft.set(v),
                    }
                }
                Button {
                    variant: ButtonVariant::Secondary,
                    availability: Availability::enabled_when(budget_changed),
                    onclick: move |_| {
                        if let (Some(rounds), Some(tool_calls)) = (parsed_rounds, parsed_calls) {
                            state.save_settings(|settings| {
                                settings.default_tool_budget.rounds = rounds;
                                settings.default_tool_budget.tool_calls = tool_calls;
                            });
                        }
                    },
                    "Save budget"
                }
            }
        } }
    } }
}

/// One thing General offers: what it is, and the control that opens it.
#[component]
fn Shortcut(icon: IconName, title: &'static str, note: &'static str, children: Element) -> Element {
    rsx! { Card {
        CardHeader { CardTitle { Cluster { Icon { name: icon, size: IconSize::Sm } "{title}" } } }
        CardBody { Text { tone: TextTone::Muted, "{note}" } }
        CardFooter { {children} }
    } }
}

/// Fallback route component when a legacy settings URL is reached directly
/// (for example via a pre-existing browser history entry) without
/// `OverlayNavigation` intercepting it first.
#[component]
pub(crate) fn OpenSettings(section: SettingsSection) -> Element {
    let overlays = Overlays::listener();
    let navigator = use_navigator();
    use_hook(move || {
        // Normalize the route before opening so `OverlayNavigation::replace("/")`
        // does not clear the section we are opening.
        navigator.replace(crate::route::Route::Workspace {});
        if let Some(overlays) = overlays {
            overlays.open_settings(section);
        }
    });
    rsx! {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlays::{DialogBusy, Open, Overlays, SettingsSection};
    use crate::route::tests::Live;

    #[component]
    fn Host(initial: Option<SettingsSection>, busy_initial: usize) -> Element {
        let busy = use_context_provider(|| DialogBusy(Signal::new(busy_initial)));
        let overlays = use_context_provider(|| {
            Overlays::new(
                Open {
                    appearance: Signal::new(false),
                    settings: Signal::new(initial),
                    pending: Signal::new(None),
                    busy,
                },
                Signal::new(false),
                busy,
                Signal::new(false),
                crate::tasks::Tasks::new(),
                crate::conversation::Details {
                    open: Signal::new(None),
                    expanded: Signal::new(false),
                },
            )
        });
        let mut busy_sig = busy.0;
        rsx! {
            Button { id: "open-connections", onclick: move |_| overlays.open_settings(SettingsSection::Connections), "Open connections" }
            Button { id: "open-gateway", onclick: move |_| overlays.open_settings(SettingsSection::Gateway), "Open gateway" }
            Button { id: "release-busy", onclick: move |_| busy_sig.set(0), "Release busy" }
            SettingsDialog {}
        }
    }

    #[test]
    fn settings_dialog_stays_mounted_when_closed_and_switches_tabs_when_open() {
        let mut page = Live::page(crate::empty_snapshot(), || {
            rsx! { Host { initial: None, busy_initial: 0 } }
        });
        let closed = page.html();
        assert!(
            closed.contains("Settings</h2>"),
            "dialog stays mounted while closed: {closed}"
        );
        assert!(
            !closed.contains("Model providers"),
            "closed dialog must not render section body: {closed}"
        );

        page.click_id("open-connections");
        let conn = page.html();
        assert!(conn.contains("Model providers"), "{conn}");
        assert!(!conn.contains("<h1"), "dialog must not render h1: {conn}");

        page.click_id("security");
        let sec = page.html();
        assert!(sec.contains("Encrypted vault"), "{sec}");
        assert!(
            !sec.contains("Model providers"),
            "inactive tab unmounts: {sec}"
        );

        page.click_id("open-gateway");
        let gw = page.html();
        assert!(gw.contains("Open Security"), "{gw}");
        page.click_id("gateway-open-security");
        let back_to_sec = page.html();
        assert!(back_to_sec.contains("Encrypted vault"), "{back_to_sec}");

        page.click_named("Close settings");
        let after_close = page.html();
        assert!(after_close.contains("Settings</h2>"), "{after_close}");
        assert!(!after_close.contains("Encrypted vault"), "{after_close}");
    }

    #[test]
    fn settings_dialog_surfaces_gateway_errors_inside_modal() {
        #[component]
        fn ErrorHost() -> Element {
            let mut state = use_context::<State>();
            use_hook(move || {
                state.error.set(Some(a206_core::ErrorReport::new(
                    a206_core::ErrorKind::InvalidRequest,
                    "Could not persist settings",
                )));
            });
            rsx! { Host { initial: Some(SettingsSection::General), busy_initial: 0 } }
        }
        let page = Live::page(crate::empty_snapshot(), || rsx! { ErrorHost {} });
        let html = page.html();
        let dialog = html
            .split("<dialog")
            .nth(1)
            .and_then(|rest| rest.split("</dialog>").next())
            .expect("settings dialog markup");
        assert!(
            dialog.contains("Could not persist settings"),
            "gateway error must appear inside dialog: {dialog}"
        );
    }

    #[test]
    fn settings_dialog_blocks_close_and_tab_switch_while_busy() {
        let mut page = Live::page(crate::empty_snapshot(), || {
            rsx! { Host { initial: Some(SettingsSection::Connections), busy_initial: 1 } }
        });
        assert!(page.html().contains("Model providers"));
        page.click_id("security");
        assert!(
            page.html().contains("Model providers"),
            "busy lock must block tab switch"
        );
        page.click_named("Close settings");
        assert!(
            page.html().contains("Model providers"),
            "busy lock must block close"
        );
        page.click_id("release-busy");
        page.click_id("security");
        assert!(
            page.html().contains("Encrypted vault"),
            "tab switch works after busy release"
        );
        page.click_named("Close settings");
        assert!(
            !page.html().contains("Encrypted vault"),
            "close works after busy release"
        );
    }

    #[test]
    fn child_dialog_holds_and_releases_dialog_busy_automatically() {
        let mut page = Live::page(crate::empty_snapshot(), || {
            rsx! { Host { initial: Some(SettingsSection::Connections), busy_initial: 0 } }
        });
        assert!(page.html().contains("Model providers"));
        page.click_id("add-provider-button");
        assert!(page.html().contains("Add a provider"));
        // Child dialog holds DialogBusy: switching tab or closing parent is blocked.
        page.click_id("security");
        assert!(
            page.html().contains("Model providers"),
            "child dialog must block parent tab switch"
        );
        page.click_named("Close settings");
        assert!(
            page.html().contains("Model providers"),
            "child dialog must block parent close"
        );
        page.click_named("Close");
        assert!(!page.html().contains("Add a provider"));
        // Once child closes, parent tab switch & close work again.
        page.click_id("security");
        assert!(page.html().contains("Encrypted vault"));
        page.click_named("Close settings");
        assert!(!page.html().contains("Encrypted vault"));
    }

    #[test]
    fn change_gateway_is_disabled_while_gateway_or_dialog_is_busy() {
        #[component]
        fn BusyGatewayHost() -> Element {
            let mut state = use_context::<State>();
            use_hook(move || {
                state
                    .gateway_busy
                    .set(Some(a206_core::GatewayAction::Restart));
            });
            rsx! { Host { initial: Some(SettingsSection::Gateway), busy_initial: 0 } }
        }
        let disabled_for = |html: &str| {
            html.split("Change gateway</button>")
                .next()
                .and_then(|before| before.rsplit("<button").next())
                .expect("Change gateway button")
                .contains("disabled")
        };
        let page = Live::page(crate::empty_snapshot(), || rsx! { BusyGatewayHost {} });
        assert!(
            disabled_for(&page.html()),
            "Change gateway must be disabled while gateway action is running"
        );
        // Holding DialogBusy (e.g. a running HealthChecks repair) also disables it.
        let busy_dialog = Live::page(crate::empty_snapshot(), || {
            rsx! { Host { initial: Some(SettingsSection::Gateway), busy_initial: 1 } }
        });
        assert!(
            disabled_for(&busy_dialog.html()),
            "Change gateway must be disabled while DialogBusy is active"
        );
    }

    #[test]
    fn removing_edited_provider_releases_dialog_busy() {
        #[component]
        fn ProviderRemovalHost() -> Element {
            let mut state = use_context::<State>();
            rsx! {
                Button { id: "drop-providers", onclick: move |_| {
                    state.data.write().settings.providers.clear();
                }, "Drop providers" }
                Host { initial: Some(SettingsSection::Connections), busy_initial: 0 }
            }
        }
        let mut snapshot = crate::empty_snapshot();
        let id = uuid::Uuid::new_v4();
        snapshot.settings.providers.push(a206_core::ProviderConfig {
            id,
            label: "Transient".into(),
            base_url: "http://127.0.0.1:11434".into(),
            credential: None,
            api: Default::default(),
            shared: false,
        });
        let mut page = Live::page(snapshot, || rsx! { ProviderRemovalHost {} });
        page.click_id(&format!("edit-provider-{id}"));
        // While editing the existing provider, switching tabs is blocked.
        page.click_id("security");
        assert!(
            page.html().contains("Model providers"),
            "active provider editor must hold DialogBusy"
        );
        // Removing the provider clears editing and releases DialogBusy.
        page.click_id("drop-providers");
        page.click_id("security");
        assert!(
            page.html().contains("Encrypted vault"),
            "removing the edited provider must release DialogBusy"
        );
    }
}
