//! Model providers: the accounts whose models answer, the web search
//! services, and the coding agents that can take a conversation over.
mod coding;
mod details;
mod form;
mod presets;
mod search;
mod sign_in;

use crate::pages::Shell;
use crate::ui::{self, Tone};
use a206_core::{Catalog, Id, ProviderConfig};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{App, ClickEvent, Div, Pixels, SharedString, Window, div, px};

/// Open the form on `provider`.
pub fn edit(shell: &Shell, provider: &ProviderConfig, window: &mut Window, cx: &mut App) {
    form::open(shell, Some(provider), window, cx);
}

/// Open the coding agent form on `backend`, optionally auto-detecting installed
/// paths immediately when repairing a missing path.
pub fn edit_coding_agent(
    shell: &Shell,
    backend: &a206_core::BackendConfig,
    auto_detect: bool,
    window: &mut Window,
    cx: &mut App,
) {
    coding::open_edit(shell, backend, auto_detect, window, cx);
}

/// Open the form for a provider that is not set up yet.
pub fn add(shell: &Shell, window: &mut Window, cx: &mut App) {
    form::open(shell, None, window, cx);
}

pub fn render(shell: &Shell, cx: &App) -> Div {
    // Coding agents keep files of their own, and an import writes agents:
    // neither can be sealed.
    let sealed = shell.gateway.read(cx).is_sealed();
    let body = div()
        .flex()
        .flex_col()
        .gap_4()
        .child(providers(shell, cx))
        .child(search::card(shell, cx))
        .children((!sealed).then(|| coding::card(shell, cx)));
    ui::page(
        "providers",
        IconName::Sparkles,
        "Providers",
        div().children((!sealed).then(|| {
            opens(
                "Import…",
                ButtonVariant::Secondary,
                shell,
                cx,
                crate::imports::open,
            )
        })),
        body,
        cx,
    )
}

/// A button on the page that opens something.
fn opens(
    label: &'static str,
    variant: ButtonVariant,
    shell: &Shell,
    cx: &App,
    open: impl Fn(&Shell, &mut Window, &mut App) + 'static,
) -> gpui_kit::AnyElement {
    let (shell, ready) = (shell.clone(), shell.gateway.read(cx).ready());
    ui::button("providers", label, variant, ready, move |_, window, cx| {
        open(&shell, window, cx)
    })
}

/// How wide the short columns are.
const SHORT: Pixels = px(112.);

/// A column as wide as its neighbors.
fn column() -> Div {
    div().flex_1().min_w_0()
}

/// The room a row's menu takes.
const MENU: Pixels = px(28.);

fn providers(shell: &Shell, cx: &App) -> Div {
    let gateway = shell.gateway.read(cx);
    let actions = div()
        .flex()
        .gap_2()
        .child(opens(
            "Presets…",
            ButtonVariant::Ghost,
            shell,
            cx,
            presets::open,
        ))
        .child(opens(
            "Add a provider…",
            ButtonVariant::Primary,
            shell,
            cx,
            add,
        ));
    let known = &gateway.settings().providers;
    let mut list = div().flex().flex_col();
    if known.is_empty() {
        list = list.child(ui::muted(
            "None yet. Add one to choose its models in a chat.",
            cx,
        ));
    } else {
        list = list.child(
            div()
                .flex()
                .gap_2()
                // Past the icon of a row.
                .pl(px(32.))
                .pr_2()
                .pb_1()
                .child(column().child(ui::small("Name", cx)))
                .child(column().child(ui::small("Address", cx)))
                .child(ui::small("Models", cx).w(SHORT).flex_none())
                .child(ui::small("Balance", cx).w(SHORT).flex_none()),
        );
    }
    for provider in known {
        list = list.child(row(shell, provider, cx));
    }
    ui::card_with(
        "Model providers",
        Some(actions.into_any_element()),
        list,
        cx,
    )
}

fn catalog(shell: &Shell, provider: Id, cx: &App) -> Option<Catalog> {
    let gateway = shell.gateway.read(cx);
    gateway.snapshot.catalog(provider).cloned()
}

fn row(shell: &Shell, provider: &ProviderConfig, cx: &App) -> impl IntoElement + use<> {
    let (opened, id) = (shell.clone(), provider.id);
    let settings = shell.gateway.read(cx).settings();
    let default = settings.default_model.as_ref();
    let default = default.is_some_and(|key| key.provider == id);
    let catalog = catalog(shell, id, cx);
    let models = catalog.as_ref().map_or_else(
        || "Not loaded".to_owned(),
        |catalog| ui::count(catalog.models.len(), "model", "models"),
    );
    let balance = catalog.as_ref().and_then(a206_core::words::balance);
    let selector = format!("provider:{}", provider.label);
    ui::row(selector.clone(), cx)
        .debug_selector(move || selector)
        .child(
            Icon::new(
                SharedString::from(format!("provider-icon-{id}")),
                IconName::Sparkles,
            )
            .size(IconSize::Sm)
            .decorative(),
        )
        .child(
            column()
                .flex()
                .items_center()
                .gap_2()
                .child(div().min_w_0().truncate().child(provider.label.clone()))
                .when(default, |name| {
                    name.child(ui::chip("Default", Tone::Accent, cx))
                })
                .when(provider.shared, |name| name.child(not_secured(cx))),
        )
        .child(column().child(ui::small(provider.base_url.clone(), cx).truncate()))
        .child(ui::small(models, cx).w(SHORT).flex_none().truncate())
        .child(
            ui::small(balance.unwrap_or_else(|| "–".to_owned()), cx)
                .w(SHORT)
                .flex_none()
                .truncate(),
        )
        .on_click(move |_: &ClickEvent, window, cx| {
            details::open(&opened, id, false, window, cx);
        })
}

/// The mark of a provider of the main profile in a sealed environment
/// (ENV-018).
fn not_secured(cx: &App) -> Div {
    ui::chip(a206_core::words::NOT_SECURED, Tone::Warning, cx)
}
