//! One extension in a dialog: what it may do, what it offers, and its
//! panels.
use super::{audit, enable, offers, panel};
use crate::gateway;
use crate::pages::Shell;
use crate::ui;
use a206_core::extension::words::network_destinations;
use a206_core::{Capability, Command, ErrorReport, PluginSource, PluginSummary};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, SharedString, Window, div, px};
use std::collections::BTreeSet;

/// Open the details of `plugin`, which the gateway may have installed only
/// just now.
pub fn open(shell: &Shell, plugin: &PluginSummary, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    let title = SharedString::from(plugin.name.clone());
    let (id, new) = (plugin.id.clone(), Some(plugin.clone()));
    let view = cx.new(|cx| {
        cx.observe(&shell.gateway, |this: &mut Details, gateway, cx| {
            // The gateway reports the permissions it was given by now.
            let gateway = gateway.read(cx);
            this.allowed
                .take_if(|(_, from)| from.is_some_and(|from| gateway.answered(from)));
            if gateway.snapshot.plugin(&this.id).is_some() {
                this.new = None;
            }
            cx.notify();
        })
        .detach();
        Details {
            shell,
            id,
            new,
            allowed: None,
            failure: None,
        }
    });
    ui::show(move |_| title.clone(), 860., view, window, cx);
}

struct Details {
    shell: Shell,
    id: String,
    /// What was installed, until the gateway's state has it.
    new: Option<PluginSummary>,
    /// The permissions the user chose here, until the gateway reports them:
    /// with the first answer that holds them, once they were taken.
    allowed: Option<(BTreeSet<Capability>, Option<u64>)>,
    failure: Option<ErrorReport>,
}

impl Details {
    fn allow(&mut self, allowed: BTreeSet<Capability>, window: &Window, cx: &mut Context<Self>) {
        self.failure = None;
        self.allowed = Some((allowed.clone(), None));
        let command = Command::GrantExtension {
            extension: self.id.clone(),
            capabilities: allowed,
        };
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Changing what the extension may do",
            command,
            window,
            cx,
            |this: &mut Self, result, _, cx| match result {
                Ok(_) => {
                    let gateway = this.shell.gateway.read(cx);
                    let from = gateway.next_answer();
                    this.allowed = this
                        .allowed
                        .take()
                        .filter(|_| !gateway.answered(from))
                        .map(|(allowed, _)| (allowed, Some(from)));
                }
                Err(report) => {
                    this.allowed = None;
                    this.failure = Some(report);
                }
            },
        );
        cx.notify();
    }

    fn permissions(&self, plugin: &PluginSummary, cx: &mut Context<Self>) -> Div {
        // One change at a time: each is the whole set.
        let sending = matches!(self.allowed, Some((_, None)));
        let ready = !sending && self.shell.gateway.read(cx).ready();
        let allowed = match &self.allowed {
            Some((allowed, _)) => allowed,
            None => &plugin.granted,
        };
        let mut rows = div().flex().flex_col().gap_1p5();
        if plugin.capabilities.is_empty() {
            rows = rows.child(ui::muted("It asks for none.", cx));
        }
        for capability in plugin.capabilities.iter().copied() {
            let label = capability.label();
            let mut next = allowed.clone();
            if !next.remove(&capability) {
                next.insert(capability);
            }
            let switch = ui::switch(
                label,
                allowed.contains(&capability),
                ready,
                cx.listener(move |this, _: &bool, window, cx| {
                    this.allow(next.clone(), window, cx);
                }),
            );
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_sm()
                    .child(div().flex_1().min_w_0().child(label))
                    .child(switch),
            );
        }
        let network = network_destinations(&plugin.hosts);
        let rows = rows.children(network.map(|network| ui::small(network, cx)));
        ui::card("Permissions", rows, cx)
    }

    fn actions(&self, plugin: &PluginSummary, cx: &mut Context<Self>) -> Div {
        let ready = self.shell.gateway.read(cx).ready();
        let mut row = div().flex().flex_none().gap_2();
        for spec in &plugin.panels {
            let (shell, plugin_id, spec) = (self.shell.clone(), self.id.clone(), spec.clone());
            row = row.child(ui::button(
                spec.id.clone(),
                format!("Open {}", spec.title),
                ButtonVariant::Secondary,
                ready && plugin.enabled,
                move |_, window, cx| {
                    panel::open(&shell, plugin_id.clone(), &spec, window, cx);
                },
            ));
        }
        if plugin.source != PluginSource::Bundled {
            let (shell, id, name) = (self.shell.clone(), self.id.clone(), plugin.name.clone());
            row = row.child(ui::button(
                "extension",
                "Uninstall…",
                ButtonVariant::Ghost,
                ready,
                move |_, window, cx| {
                    let (shell, id) = (shell.clone(), id.clone());
                    ui::confirm(
                        format!("Uninstall “{name}”?"),
                        "Its package and everything it stored are removed.",
                        "Uninstall",
                        window,
                        cx,
                        move |_, cx| {
                            let extension = id.clone();
                            let command = Command::UninstallExtension { extension };
                            shell.send("Uninstalling the extension", command, cx);
                        },
                    );
                },
            ));
        }
        row
    }
}

impl Render for Details {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.shell.gateway.read(cx);
        let (snapshot, ready) = (gateway.snapshot.clone(), gateway.ready());
        let new = self.new.clone();
        let Some(plugin) = snapshot.plugin(&self.id).or(new.as_ref()) else {
            return ui::muted("It is no longer installed.", cx);
        };
        let (shell, id) = (self.shell.clone(), self.id.clone());
        let on = ui::switch("Enabled", plugin.enabled, ready, move |on, _, cx| {
            shell.send("Changing the extension", enable(&id, *on), cx);
        });
        let offers = offers::cards(plugin, cx);
        let failure = self.failure.as_ref();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(on)
                    .child(div().text_sm().pr_2().child("Enabled"))
                    .children(offers::identity(plugin, cx))
                    .child(div().flex_1())
                    .child(self.actions(plugin, cx)),
            )
            .children(failure.map(|report| ui::problem("Not changed", report, cx)))
            .child(div().text_sm().child(plugin.description.clone()))
            .when(plugin.source != PluginSource::Bundled, |body| {
                body.child(audit::findings(&a206_audit::plugin(plugin), cx))
            })
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_4()
                    .child(
                        div()
                            .w(px(340.))
                            .flex_none()
                            .child(self.permissions(plugin, cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .children(offers),
                    ),
            )
    }
}
