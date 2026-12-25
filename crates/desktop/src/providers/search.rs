//! The web search services agents can send a query to.
use super::{SHORT, column, opens};
use crate::forms::{self, Form, Saving};
use crate::pages::Shell;
use crate::ui;
use crate::vault::pick::{self, KeyPick};
use a206_core::web_search::{SearchApi, SearchConfig, has_dot_segment};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, Div, Entity, SharedString, Window, div};

pub fn card(shell: &Shell, cx: &App) -> Div {
    let add = opens(
        "Add a service…",
        ButtonVariant::Secondary,
        shell,
        cx,
        |shell, window, cx| open(shell, None, window, cx),
    );
    let services = &shell.gateway.read(cx).settings().search_services;
    let mut list = div().flex().flex_col();
    if services.is_empty() {
        list = list.child(ui::muted(
            "None yet. Agents need one to search the web.",
            cx,
        ));
    }
    for service in services {
        list = list.child(row(shell, service, cx));
    }
    ui::card_with("Web search", Some(add), list, cx)
}

fn row(shell: &Shell, service: &SearchConfig, cx: &App) -> impl IntoElement + use<> {
    let (opened, edited) = (shell.clone(), service.clone());
    let selector = format!("search:{}", service.label);
    let key = match service.credential.as_str() {
        "" => "No key",
        name => name,
    };
    ui::row(selector.clone(), cx)
        .debug_selector(move || selector)
        .child(
            Icon::new(
                SharedString::from(format!("search-icon-{}", service.id)),
                IconName::Search,
            )
            .size(IconSize::Sm)
            .decorative(),
        )
        .child(column().truncate().child(service.label.clone()))
        .child(column().child(ui::small(service.base_url.clone(), cx).truncate()))
        .child(
            ui::small(service.api.label(), cx)
                .w(SHORT)
                .flex_none()
                .truncate(),
        )
        .child(
            ui::small(key.to_owned(), cx)
                .w(SHORT)
                .flex_none()
                .truncate(),
        )
        .child(more(shell, service, cx))
        .on_click(move |_: &ClickEvent, window, cx| open(&opened, Some(&edited), window, cx))
}

fn more(shell: &Shell, service: &SearchConfig, cx: &App) -> AnyElement {
    let (shell, service) = (shell.clone(), service.clone());
    let ready = shell.gateway.read(cx).ready();
    let id = format!("search-more-{}", service.id);
    let menu = ui::more(
        format!("more:{}", service.label),
        ready,
        move |menu, _, _| {
            let (editing, edited) = (shell.clone(), service.clone());
            let (gateway, removed) = (shell.gateway.clone(), service.clone());
            menu.item(ui::menu_item("Edit…").on_click(move |_, window, cx| {
                open(&editing, Some(&edited), window, cx);
            }))
            .item(ui::menu_item("Remove…").on_click(move |_, window, cx| {
                let (gateway, id) = (gateway.clone(), removed.id);
                ui::confirm(
                    format!("Remove {}?", removed.label),
                    "Agents can no longer search with it. Its key stays in the vault.",
                    "Remove",
                    window,
                    cx,
                    move |_, cx| {
                        gateway.update(cx, |gateway, cx| {
                            gateway.save_settings(
                                |settings| settings.search_services.retain(|s| s.id != id),
                                cx,
                            );
                        });
                    },
                );
            }))
        },
    );
    ui::apart(id, menu)
}

fn open(shell: &Shell, edits: Option<&SearchConfig>, window: &mut Window, cx: &mut App) {
    let edits = edits.cloned();
    let title = if edits.is_some() {
        "Edit search service"
    } else {
        "Add a search service"
    };
    let form = cx.new(|cx| {
        let api = SearchApi::ALL[0];
        let from = edits
            .clone()
            .unwrap_or_else(|| SearchConfig::new(api.label().to_owned(), api, String::new()));
        ServiceForm {
            label: forms::line(from.label, "A name you recognize", window, cx),
            address: forms::line(from.base_url, "https://api.example.com", window, cx),
            key: KeyPick::new(&shell.vault, Some(from.credential), window, cx),
            api: from.api,
            id: from.id,
            shell: shell.clone(),
            edits,
            saving: Saving::default(),
        }
    });
    forms::open(title, 520., form, window, cx);
}

struct ServiceForm {
    shell: Shell,
    edits: Option<SearchConfig>,
    id: a206_core::Id,
    api: SearchApi,
    label: Entity<InputState>,
    address: Entity<InputState>,
    key: KeyPick,
    saving: Saving,
}

impl ServiceForm {
    fn key(&mut self) -> &mut KeyPick {
        &mut self.key
    }

    fn choose(&mut self, api: SearchApi, window: &mut Window, cx: &mut Context<Self>) {
        // A name the user chose stays.
        if forms::written(&self.label, cx) == self.api.label() {
            self.label
                .update(cx, |label, cx| label.set_value(api.label(), window, cx));
        }
        self.address.update(cx, |address, cx| {
            address.set_value(api.default_base_url(), window, cx)
        });
        self.key.clear(window, cx);
        self.api = api;
        cx.notify();
    }
}

impl Form for ServiceForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let address = forms::written(&self.address, cx);
        let usable = a206_core::providers::base_url(&address).is_ok() && !has_dot_segment(&address);
        forms::lacking([
            (!forms::written(&self.label, cx).is_empty(), "a name"),
            (usable, "an https:// address"),
            (
                !self.api.needs_key() || self.key.name(cx).is_some(),
                "a key",
            ),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let service = SearchConfig {
            id: self.id,
            label: forms::written(&self.label, cx),
            api: self.api,
            base_url: forms::written(&self.address, cx),
            credential: self.key.name(cx).unwrap_or_default(),
        };
        let (gateway, edits) = (self.shell.gateway.clone(), self.edits.clone());
        forms::save_settings(
            self,
            &gateway,
            "Saving the search service",
            |settings| forms::put(&mut settings.search_services, edits.as_ref(), service),
            window,
            cx,
            |_, _, _| {},
        );
    }
}

impl Render for ServiceForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let services = SearchApi::ALL.map(|api| (api, api.label().into())).to_vec();
        let service = ui::choice("Service", &self.api, services, move |api, window, cx| {
            this.update(cx, |form, cx| form.choose(api, window, cx))
                .ok();
        });
        let label = forms::written(&self.label, cx);
        let key = pick::For {
            origin: pick::origin(&forms::written(&self.address, cx)),
            also: None,
            label: &label,
            optional: !self.api.needs_key(),
        };
        let verb = if self.edits.is_some() { "Save" } else { "Add" };
        forms::fields()
            .child(forms::field(
                "Service",
                Some(self.api.setup()),
                div().flex().child(service),
                cx,
            ))
            .child(forms::line_field(
                "Name",
                Some("Agents pick a service by it."),
                &self.label,
                cx,
            ))
            .child(forms::line_field("Address", None, &self.address, cx))
            .child(self.key.field(Self::key, &key, cx))
            .child(forms::footer(self, verb, cx))
    }
}
