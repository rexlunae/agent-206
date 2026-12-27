//! What agents can work with beyond their own tools: extensions and the
//! permissions they have, skills the user approved, and MCP servers.
use crate::act::New;
use crate::pages::Shell;
use crate::ui::{self, Colors, Pressable as _, Tone};
use a206_core::extension::words::{lacks_permissions, permissions};
use a206_core::{Command, ExtensionProposal, PluginSource, PluginSummary};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, Entity, FontWeight, SharedString, Window, div, px,
};

mod audit;
pub mod details;
pub mod install;
mod offers;
mod panel;
mod proposal;
mod servers;
mod skills;

pub use servers::add as add_server;

use skills::Skills;

/// The parts of the page, one shown at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Extensions,
    Skills,
    Servers,
}

pub struct ExtensionsPage {
    shell: Shell,
    part: Part,
    skills: Entity<Skills>,
}

/// The first columns of a row here: an icon in color while what it stands
/// for is on, and its name.
fn named(key: &str, icon: IconName, on: bool, name: impl Into<SharedString>, cx: &App) -> Div {
    let c = Colors::of(cx);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_3()
        .w(px(250.))
        .child(
            Icon::new(SharedString::from(format!("{key}-icon")), icon)
                .size(IconSize::Sm)
                .color(if on { c.accent_text } else { c.muted })
                .decorative(),
        )
        .child(ui::clipped(name).font_weight(FontWeight::MEDIUM))
}

impl ExtensionsPage {
    pub fn new(shell: Shell, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        let skills = cx.new(|cx| Skills::new(shell.clone(), cx));
        Self {
            shell,
            part: Part::Extensions,
            skills,
        }
    }

    /// Read again what the gateway does not tell of: skills are files.
    pub fn reread(&mut self, cx: &mut Context<Self>) {
        self.skills.update(cx, Skills::reread);
    }

    fn extension(&self, plugin: &PluginSummary, ready: bool, cx: &mut Context<Self>) -> AnyElement {
        let c = Colors::of(cx);
        let (shell, opened) = (self.shell.clone(), plugin.clone());
        let id = &plugin.id;
        let named_as = format!("extension:{}", plugin.name);
        let toggle = {
            let (shell, id) = (self.shell.clone(), plugin.id.clone());
            ui::switch(
                format!("Enable {}", plugin.name),
                plugin.enabled,
                ready,
                move |on, _, cx| shell.send("Changing the extension", enable(&id, *on), cx),
            )
        };
        let allowed = ui::small(permissions(plugin), cx)
            .w(px(190.))
            .flex_none()
            .when(lacks_permissions(plugin), |text| {
                text.text_color(c.warning_text)
            });
        ui::row(format!("extension-{id}"), cx)
            .debug_selector(move || named_as)
            .pressable(cx)
            .gap_3()
            .child(named(
                id,
                IconName::Sparkles,
                plugin.enabled,
                plugin.name.clone(),
                cx,
            ))
            .child(ui::clipped(plugin.description.clone()).text_color(c.muted))
            .child(allowed)
            .child(ui::apart(format!("extension-on-{id}"), toggle))
            .on_click(move |_: &ClickEvent, window, cx| {
                details::open(&shell, &opened, window, cx);
            })
            .into_any_element()
    }

    fn prepared(&self, proposal: &ExtensionProposal, cx: &mut Context<Self>) -> AnyElement {
        let (shell, digest) = (self.shell.clone(), proposal.digest.clone());
        let summary = &proposal.summary;
        let named_as = format!("proposal:{}", summary.name);
        ui::row(format!("proposal-{digest}"), cx)
            .debug_selector(move || named_as)
            .pressable(cx)
            .gap_3()
            .child(named(
                &digest,
                IconName::Sparkles,
                false,
                summary.name.clone(),
                cx,
            ))
            .child(ui::clipped(summary.description.clone()).text_color(Colors::of(cx).muted))
            .child(ui::small(ui::ago(proposal.proposed_at), cx).flex_none())
            .child(ui::chip("Needs your review", Tone::Warning, cx))
            .on_click(move |_: &ClickEvent, window, cx| {
                proposal::open(&shell, digest.clone(), window, cx);
            })
            .into_any_element()
    }

    fn extensions(&self, cx: &mut Context<Self>) -> Div {
        let gateway = self.shell.gateway.read(cx);
        let (snapshot, ready) = (gateway.snapshot.clone(), gateway.ready());
        let mut body = div().flex().flex_col().gap_4();
        if !snapshot.extension_proposals.is_empty() {
            let rows: Vec<AnyElement> = snapshot
                .extension_proposals
                .iter()
                .map(|proposal| self.prepared(proposal, cx))
                .collect();
            let rows = div().flex().flex_col().children(rows);
            body = body.child(ui::card("Prepared by agents", rows, cx));
        }
        if snapshot.plugins.is_empty() {
            return body.child(
                EmptyState::new("extensions-empty", "No extensions")
                    .icon(IconName::Sparkles)
                    .description("Extensions give agents more tools, and schedules more triggers."),
            );
        }
        let (bundled, installed): (Vec<_>, Vec<_>) = snapshot
            .plugins
            .iter()
            .partition(|plugin| plugin.source == PluginSource::Bundled);
        for (title, plugins) in [("Installed by you", installed), ("Bundled", bundled)] {
            if plugins.is_empty() {
                continue;
            }
            let on = plugins.iter().filter(|plugin| plugin.enabled).count();
            let count = ui::small(format!("{on} of {} enabled", plugins.len()), cx);
            let rows: Vec<AnyElement> = plugins
                .iter()
                .map(|plugin| self.extension(plugin, ready, cx))
                .collect();
            let rows = div().flex().flex_col().children(rows);
            body = body.child(ui::card_with(
                title,
                Some(count.into_any_element()),
                rows,
                cx,
            ));
        }
        body
    }

    /// The part's own way to have more in it, where the window has one.
    fn action(&self, ready: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shell = self.shell.clone();
        let sealed = shell.gateway.read(cx).is_sealed();
        Some(match self.part {
            Part::Extensions if !New::Extension.is_in(sealed) => return None,
            Part::Extensions => ui::button(
                "extensions",
                "Install an extension",
                ButtonVariant::Primary,
                ready,
                move |_, window, cx| install::open(&shell, window, cx),
            ),
            Part::Skills => ui::button(
                "extensions",
                "Look again",
                ButtonVariant::Secondary,
                ready,
                cx.listener(|this, _, _, cx| this.reread(cx)),
            ),
            Part::Servers => ui::button(
                "extensions",
                "Add a server",
                ButtonVariant::Primary,
                ready,
                move |_, window, cx| servers::add(&shell, window, cx),
            ),
        })
    }
}

/// Turn the extension `id` on or off.
fn enable(id: &str, enabled: bool) -> Command {
    Command::EnableExtension {
        extension: id.to_owned(),
        enabled,
    }
}

impl Render for ExtensionsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.shell.gateway.read(cx).ready();
        let this = cx.entity().downgrade();
        let parts = ui::segmented(
            "extension-parts",
            self.part,
            &[
                (Part::Extensions, "Extensions"),
                (Part::Skills, "Skills"),
                (Part::Servers, "MCP servers"),
            ],
            move |part, _, cx| {
                this.update(cx, |this, cx| {
                    this.part = part;
                    cx.notify();
                })
                .ok();
            },
            cx,
        );
        let body = match self.part {
            Part::Extensions => self.extensions(cx).into_any_element(),
            Part::Skills => self.skills.clone().into_any_element(),
            Part::Servers => servers::list(&self.shell, cx).into_any_element(),
        };
        let actions = div()
            .flex()
            .items_center()
            .gap_3()
            .child(parts)
            .children(self.action(ready, cx));
        ui::page(
            "extensions-page",
            IconName::Sparkles,
            "Extensions",
            actions,
            body,
            cx,
        )
    }
}
