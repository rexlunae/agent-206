//! The services a new provider can start from: those that come with the app,
//! and the user's own.
use crate::forms::{self, Form, Saving};
use crate::pages::Shell;
use crate::ui::{self, Tone};
use a206_core::profiles::id_for;
use a206_core::{ProviderApi, ProviderPreset, ProviderPresetList, Settings};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Div, Entity, Window, div, px};

pub fn open(shell: &Shell, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Presets {
            shell: shell.clone(),
        }
    });
    ui::show(|_| "Provider presets".into(), 640., view, window, cx);
}

struct Presets {
    shell: Shell,
}

/// Whether a preset with this id comes with the app.
fn bundled(id: &str) -> bool {
    ProviderPreset::builtins()
        .iter()
        .any(|preset| preset.id == id)
}

fn save(shell: &Shell, cx: &mut App, change: impl FnOnce(&mut ProviderPresetList)) {
    shell.gateway.update(cx, |gateway, cx| {
        gateway.save_settings(|settings| change(&mut settings.provider_presets), cx);
    });
}

impl Presets {
    fn row(&self, list: &ProviderPresetList, preset: &ProviderPreset, cx: &App) -> Div {
        let ready = self.shell.gateway.read(cx).ready();
        let changed = list.entries.iter().any(|entry| entry.id == preset.id);
        let note = match (changed, bundled(&preset.id)) {
            (false, _) => None,
            (true, true) => Some("Changed"),
            (true, false) => Some("Yours"),
        };
        let (shell, id) = (self.shell.clone(), preset.id.clone());
        let offered = !list.disabled.contains(&preset.id);
        let switch = ui::switch(
            format!("Offer {}", preset.name),
            offered,
            ready,
            move |on, _, cx| {
                let (on, id) = (*on, id.clone());
                save(&shell, cx, move |presets| {
                    if on {
                        presets.disabled.remove(&id);
                    } else {
                        presets.disabled.insert(id);
                    }
                });
            },
        );
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .min_h(px(34.))
            .text_sm()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().min_w_0().truncate().child(preset.name.clone()))
                    .children(note.map(|note| ui::chip(note, Tone::Info, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(ui::small(preset.base_url.clone(), cx).truncate()),
            )
            .child(switch)
            .child(self.menu(preset, changed, ready))
    }

    fn menu(&self, preset: &ProviderPreset, changed: bool, ready: bool) -> AnyElement {
        let (shell, preset) = (self.shell.clone(), preset.clone());
        ui::more(format!("more:{}", preset.name), ready, move |menu, _, _| {
            let (editing, edited) = (shell.clone(), preset.clone());
            let (restoring, id) = (shell.clone(), preset.id.clone());
            let label = if bundled(&preset.id) {
                "Restore the original"
            } else {
                "Delete"
            };
            menu.item(ui::menu_item("Edit…").on_click(move |_, window, cx| {
                edit(&editing, Some(&edited), window, cx);
            }))
            .when(changed, |menu| {
                menu.item(ui::menu_item(label).on_click(move |_, _, cx| {
                    save(&restoring, cx, |presets| {
                        presets.entries.retain(|entry| entry.id != id);
                        presets.disabled.remove(&id);
                    });
                }))
            })
        })
    }
}

impl Render for Presets {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.shell.gateway.read(cx);
        let ready = gateway.ready();
        let list = gateway.settings().provider_presets.clone();
        let mut rows = div()
            .id("provider-presets")
            .flex()
            .flex_col()
            .max_h(px(420.))
            .overflow_y_scroll();
        for preset in list.all() {
            rows = rows.child(self.row(&list, &preset, cx));
        }
        let (shell, adding) = (self.shell.clone(), self.shell.clone());
        let bundled = ui::check(
            "Include the ones that come with the app",
            list.include_builtins,
            move |on, _, cx| {
                let on = *on;
                save(&shell, cx, |presets| presets.include_builtins = on);
            },
        );
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::small(
                "What “Add a provider” offers. Providers you added already stay as they are.",
                cx,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(bundled)
                    .child(ui::button(
                        "presets",
                        "New preset…",
                        ButtonVariant::Secondary,
                        ready,
                        move |_, window, cx| edit(&adding, None, window, cx),
                    )),
            )
            .child(rows)
    }
}

fn edit(shell: &Shell, edits: Option<&ProviderPreset>, window: &mut Window, cx: &mut App) {
    let edits = edits.cloned();
    let title = if edits.is_some() {
        "Edit preset"
    } else {
        "New preset"
    };
    let form = cx.new(|cx| {
        let from = edits.clone();
        let (name, group, address, setup, api) = from.map_or_else(Default::default, |from| {
            (from.name, from.group, from.base_url, from.setup, from.api)
        });
        let group = if edits.is_some() {
            group
        } else {
            "Custom".to_owned()
        };
        PresetForm {
            shell: shell.clone(),
            name: forms::line(name, "A name you recognize", window, cx),
            group: forms::line(group, "Custom", window, cx),
            address: forms::line(address, "https://api.example.com/v1", window, cx),
            setup: forms::text(setup, 2, window, cx),
            api,
            edits,
            saving: Saving::default(),
        }
    });
    forms::open(title, 520., form, window, cx);
}

struct PresetForm {
    shell: Shell,
    edits: Option<ProviderPreset>,
    name: Entity<InputState>,
    group: Entity<InputState>,
    address: Entity<InputState>,
    setup: Entity<TextareaState>,
    api: ProviderApi,
    saving: Saving,
}

impl PresetForm {
    /// The id it is saved under, or `None` when a new one has the name of
    /// one that is there.
    fn id(&self, cx: &App) -> Option<String> {
        if let Some(edits) = &self.edits {
            return Some(edits.id.clone());
        }
        let id = id_for(&forms::written(&self.name, cx));
        let settings = self.shell.gateway.read(cx).settings();
        let taken = bundled(&id)
            || settings
                .provider_presets
                .entries
                .iter()
                .any(|entry| entry.id == id);
        (!id.is_empty() && !taken).then_some(id)
    }
}

impl Form for PresetForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let named = !forms::written(&self.name, cx).is_empty();
        let address = forms::written(&self.address, cx);
        forms::lacking([
            (named, "a name"),
            (
                !named || self.id(cx).is_some(),
                "a name no other preset has",
            ),
            (
                address.is_empty() || a206_core::providers::base_url(&address).is_ok(),
                "an https:// address or none",
            ),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.id(cx) else {
            return;
        };
        let group = forms::written(&self.group, cx);
        let preset = ProviderPreset {
            id,
            name: forms::written(&self.name, cx),
            group: if group.is_empty() {
                "Custom".to_owned()
            } else {
                group
            },
            api: self.api,
            base_url: forms::written(&self.address, cx),
            setup: forms::written_text(&self.setup, cx),
        };
        let gateway = self.shell.gateway.clone();
        let change = move |settings: &mut Settings| {
            let presets = &mut settings.provider_presets;
            presets.disabled.remove(&preset.id);
            presets.entries.retain(|entry| entry.id != preset.id);
            presets.entries.push(preset);
            Ok(())
        };
        let doing = "Saving the preset";
        forms::save_settings(self, &gateway, doing, change, window, cx, |_, _, _| {});
    }
}

impl Render for PresetForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let protocols = ProviderApi::ALL
            .map(|api| (api, api.label().into()))
            .to_vec();
        let protocol = ui::choice("Protocol", &self.api, protocols, move |api, _, cx| {
            this.update(cx, |form, cx| {
                form.api = api;
                cx.notify();
            })
            .ok();
        });
        forms::fields()
            .child(forms::line_field("Name", None, &self.name, cx))
            .child(forms::line_field("Group", None, &self.group, cx))
            .child(forms::line_field(
                "Address",
                Some("Leave it empty when every account has its own."),
                &self.address,
                cx,
            ))
            .child(forms::field(
                "Protocol",
                None,
                div().flex().child(protocol),
                cx,
            ))
            .child(forms::text_field(
                "Note",
                Some("Shown when it is chosen. Never a password or key."),
                &self.setup,
                cx,
            ))
            .child(forms::footer(self, "Save", cx))
    }
}
