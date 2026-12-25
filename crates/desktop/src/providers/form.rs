//! The form for a model provider.
use super::details;
use crate::forms::{self, Form, Saving};
use crate::pages::Shell;
use crate::ui;
use crate::vault::pick::{self, KeyPick};
use a206_core::{Id, ProviderApi, ProviderConfig, ProviderPreset};
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, Entity, SharedString, Window, div};

/// Open the form on `edits`, or for a new provider.
pub fn open(shell: &Shell, edits: Option<&ProviderConfig>, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| ProviderForm::new(shell.clone(), edits.cloned(), window, cx));
    let title = if edits.is_some() {
        "Edit provider"
    } else {
        "Add a provider"
    };
    forms::open(title, 520., form, window, cx);
}

struct ProviderForm {
    shell: Shell,
    edits: Option<ProviderConfig>,
    /// Those a new one can start from.
    presets: Vec<ProviderPreset>,
    /// The one it starts from, or `None` for another service.
    preset: Option<String>,
    label: Entity<InputState>,
    address: Entity<InputState>,
    api: ProviderApi,
    key: KeyPick,
    saving: Saving,
}

impl ProviderForm {
    fn new(
        shell: Shell,
        edits: Option<ProviderConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let presets = shell.gateway.read(cx).settings().provider_presets.clone();
        let from = edits.clone();
        let (label, address, key, api) = from.map_or_else(Default::default, |from| {
            (from.label, from.base_url, from.credential, from.api)
        });
        Self {
            presets: presets.effective(),
            preset: None,
            label: forms::line(label, "A name you recognize", window, cx),
            address: forms::line(address, "https://api.example.com/v1", window, cx),
            api,
            key: KeyPick::new(&shell.vault, key, window, cx),
            shell,
            edits,
            saving: Saving::default(),
        }
    }

    fn key(&mut self) -> &mut KeyPick {
        &mut self.key
    }

    /// Start from the preset `id`, or from nothing.
    fn start_from(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let preset = self
            .presets
            .iter()
            .find(|preset| Some(&preset.id) == id.as_ref());
        let (label, address, api) = preset.map_or_else(Default::default, |preset| {
            (preset.name.clone(), preset.base_url.clone(), preset.api)
        });
        self.preset = id;
        self.api = api;
        for (field, value) in [(&self.label, label), (&self.address, address)] {
            field.update(cx, |field, cx| field.set_value(value, window, cx));
        }
        self.key.clear(window, cx);
        cx.notify();
    }

    fn services(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let mut options: Vec<(Option<String>, SharedString)> =
            vec![(None, "Another service".into())];
        options.extend(
            self.presets
                .iter()
                .map(|preset| (Some(preset.id.clone()), preset.name.clone().into())),
        );
        let service = ui::choice("Service", &self.preset, options, move |id, window, cx| {
            this.update(cx, |form, cx| form.start_from(id, window, cx))
                .ok();
        });
        let chosen = self
            .presets
            .iter()
            .find(|preset| Some(&preset.id) == self.preset.as_ref());
        let setup = chosen.map(|preset| preset.setup.clone().into());
        forms::field_with("Service".into(), setup, div().flex().child(service), cx)
    }
}

impl Form for ProviderForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let address = forms::written(&self.address, cx);
        forms::lacking([
            (!forms::written(&self.label, cx).is_empty(), "a name"),
            (
                a206_core::providers::base_url(&address).is_ok(),
                "an https:// address",
            ),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let edits = self.edits.clone();
        let provider = ProviderConfig {
            id: edits.as_ref().map_or_else(Id::new_v4, |edits| edits.id),
            label: forms::written(&self.label, cx),
            base_url: forms::written(&self.address, cx),
            credential: self.key.name(cx),
            api: self.api,
            shared: false,
        };
        // Its models come from what changed, unless that is only its name.
        let same = edits.as_ref().is_some_and(|edits| {
            ProviderConfig {
                label: provider.label.clone(),
                ..edits.clone()
            } == provider
        });
        let id = provider.id;
        let gateway = self.shell.gateway.clone();
        let handle = window.window_handle();
        forms::save_settings(
            self,
            &gateway,
            "Saving the provider",
            |settings| forms::put(&mut settings.providers, edits.as_ref(), provider),
            window,
            cx,
            move |form, _, cx| {
                if same {
                    return;
                }
                let shell = form.shell.clone();
                cx.defer(move |cx| {
                    handle
                        .update(cx, |_, window, cx| {
                            details::open(&shell, id, true, window, cx);
                        })
                        .ok();
                });
            },
        );
    }
}

impl Render for ProviderForm {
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
        let label = forms::written(&self.label, cx);
        let key = pick::For {
            origin: pick::origin(&forms::written(&self.address, cx)),
            also: None,
            label: &label,
            optional: true,
        };
        let adds = self.edits.is_none();
        forms::fields()
            .when(adds, |fields| fields.child(self.services(cx)))
            .child(forms::line_field("Name", None, &self.label, cx))
            .child(forms::line_field(
                "Address",
                Some("With the API’s path, usually /v1. Plain http:// only on the gateway’s own computer."),
                &self.address,
                cx,
            ))
            .child(forms::field(
                "Protocol",
                None,
                div().flex().child(protocol),
                cx,
            ))
            .child(self.key.field(Self::key, &key, cx))
            .when(!adds, |fields| {
                fields.child(ui::small(
                    "Replies its models are writing now stop when you save.",
                    cx,
                ))
            })
            .child(forms::footer(self, if adds { "Add" } else { "Save" }, cx))
    }
}
