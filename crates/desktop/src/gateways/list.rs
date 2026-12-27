//! The profile's gateways on the Gateway page: which one this window shows,
//! which one windows open on, and adding, changing and removing them.
use super::profile::{Known, place};
use crate::gateway::{Failure, Gateway};
use crate::pages::Shell;
use crate::places::Place;
use crate::ui::{self, Tone};
use a206_core::ErrorReport;
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Div, SharedString, div};

/// The card that lists them; none before the first is set up.
pub fn card(shell: &Shell, cx: &App) -> Option<Div> {
    let gateway = shell.gateway.read(cx);
    if gateway.known.is_empty() {
        return None;
    }
    let add = {
        let shell = shell.clone();
        ui::button(
            "gateways",
            "Add a gateway…",
            ButtonVariant::Secondary,
            true,
            move |_, window, cx| super::add(&shell, None, window, cx),
        )
    };
    let several = gateway.known.len() > 1;
    let mut rows = div().flex().flex_col();
    for known in &gateway.known {
        let shown = gateway.name.as_ref() == Some(&known.name);
        rows = rows.child(row(shell, known, shown, several, cx));
    }
    Some(ui::card_with("Your gateways", Some(add), rows, cx))
}

fn row(shell: &Shell, known: &Known, shown: bool, several: bool, cx: &App) -> AnyElement {
    let name = known.name.clone();
    let id: SharedString = format!("gateway-{name}").into();
    let switch = {
        let (shell, name) = (shell.clone(), name.clone());
        ui::button(
            name.clone(),
            "Switch",
            ButtonVariant::Secondary,
            true,
            move |_, window, cx| shell.switch(&name, Place::Home, window, cx),
        )
    };
    div()
        .id(id.clone())
        .flex()
        .items_center()
        .gap_2()
        .min_h_9()
        .text_sm()
        .child(
            Icon::new(format!("{id}-icon"), IconName::Globe)
                .size(IconSize::Sm)
                .decorative(),
        )
        .child(div().flex_none().child(name.clone()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(ui::small(place(&known.target), cx)),
        )
        .when(shown, |row| {
            row.child(ui::chip("In this window", Tone::Accent, cx))
        })
        .when(several && known.default, |row| {
            row.child(ui::chip("Default", Tone::Neutral, cx))
        })
        .when(!shown, |row| row.child(switch))
        .child(menu(shell, known, shown))
        .into_any_element()
}

fn menu(shell: &Shell, known: &Known, shown: bool) -> AnyElement {
    let (shell, known) = (shell.clone(), known.clone());
    ui::more(format!("more:{}", known.name), true, move |menu, _, _| {
        let (change, default, forget) = (shell.clone(), shell.clone(), shell.clone());
        let (changed, preferred, gone) = (known.clone(), known.clone(), known.clone());
        let menu = menu.item(ui::menu_item("Change where it runs…").on_click(
            move |_, window, cx| {
                super::add(&change, Some(changed.clone()), window, cx);
            },
        ));
        if known.default {
            return menu;
        }
        let menu = menu.item(
            ui::menu_item("Open new windows on it").on_click(move |_, _, cx| {
                let done = |gateway: &Gateway| {
                    let profile = gateway.profile.as_ref();
                    profile.map_or(Ok(()), |profile| profile.make_default(&preferred.name))
                };
                write(&default, "Changing the default gateway", done, cx);
            }),
        );
        // The window would show a gateway the list does not have.
        if shown {
            return menu;
        }
        menu.separator()
            .item(ui::menu_item("Remove…").on_click(move |_, window, cx| {
                let (shell, name) = (forget.clone(), gone.name.clone());
                ui::confirm(
                    format!("Remove {name} from this list?"),
                    "The gateway and what it holds stay as they are.",
                    "Remove",
                    window,
                    cx,
                    move |_, cx| {
                        let done = |gateway: &Gateway| {
                            let profile = gateway.profile.as_ref();
                            profile.map_or(Ok(()), |profile| profile.forget(&name))
                        };
                        write(&shell, "Removing the gateway", done, cx);
                    },
                );
            }))
    })
}

/// Change the profile with `change`; a refusal shows in the window's banner.
fn write(
    shell: &Shell,
    doing: &str,
    change: impl FnOnce(&Gateway) -> Result<(), ErrorReport>,
    cx: &mut App,
) {
    shell.gateway.update(cx, |gateway, cx| {
        if let Err(report) = change(gateway) {
            gateway.failure = Some(Failure {
                doing: doing.to_owned(),
                report,
            });
        }
        gateway.read_profile(cx);
    });
}
