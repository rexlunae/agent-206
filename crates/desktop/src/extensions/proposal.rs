//! A package an agent prepared, for the user to install or turn away.
use super::{audit, details, offers};
use crate::gateway;
use crate::pages::Shell;
use crate::places::Place;
use crate::ui::{self, Colors};
use a206_core::extension::words::network_destinations;
use a206_core::words::Tone;
use a206_core::{Command, ErrorReport, ExtensionProposal, Reply};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, SharedString, Window, div};

pub fn open(shell: &Shell, digest: String, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    let view = cx.new(|cx| {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Review {
            shell,
            digest,
            busy: false,
            failure: None,
        }
    });
    ui::show(|_| "Review an extension".into(), 860., view, window, cx);
}

struct Review {
    shell: Shell,
    /// The package reviewed: another version of it has another digest.
    digest: String,
    busy: bool,
    failure: Option<ErrorReport>,
}

impl Review {
    /// Send what the user decided and close, or say why it was refused.
    fn settle(&mut self, command: Command, window: &Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.busy, true) {
            return;
        }
        self.failure = None;
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Settling the extension an agent prepared",
            command,
            window,
            cx,
            |this: &mut Self, result, window, cx| {
                this.busy = false;
                match result {
                    Ok(reply) => {
                        window.close_dialog(cx);
                        if let Reply::Extension(installed) = reply {
                            // Off and without permissions: those come next.
                            details::open(&this.shell, &installed, window, cx);
                        }
                    }
                    Err(report) => this.failure = Some(report),
                }
            },
        );
        cx.notify();
    }

    fn footer(&self, cx: &mut Context<Self>) -> Div {
        let ready = !self.busy && self.shell.gateway.read(cx).ready();
        let settle = |label, variant, command: fn(String) -> Command, cx: &mut Context<Self>| {
            ui::button(
                "proposal",
                label,
                variant,
                ready,
                cx.listener(move |this, _, window, cx| {
                    let command = command(this.digest.clone());
                    this.settle(command, window, cx);
                }),
            )
        };
        div()
            .flex()
            .justify_end()
            .gap_2()
            .child(settle(
                "Dismiss",
                ButtonVariant::Ghost,
                |digest| Command::DismissProposal { digest },
                cx,
            ))
            .child(settle(
                "Install",
                ButtonVariant::Primary,
                |digest| Command::InstallProposal { digest },
                cx,
            ))
    }

    /// Whose it is: the conversation it was prepared in.
    fn origin(&self, proposal: &ExtensionProposal, cx: &App) -> Div {
        let snapshot = &self.shell.gateway.read(cx).snapshot;
        let row = div().flex().items_center().gap_2().text_sm();
        let Some(thread) = snapshot.thread(proposal.thread) else {
            return row.child("Prepared in a conversation that no longer exists");
        };
        let (shell, id) = (self.shell.clone(), thread.id);
        row.child("Prepared in").child(ui::button(
            id,
            thread.title.clone(),
            ButtonVariant::Ghost,
            true,
            move |_, window, cx| {
                window.close_dialog(cx);
                shell.go(Place::Chat(Some(id)), window, cx);
            },
        ))
    }
}

impl Render for Review {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let mut proposals = snapshot.extension_proposals.iter();
        let Some(proposal) = proposals.find(|proposal| proposal.digest == self.digest) else {
            return ui::muted("It was settled, or its agent prepared another version.", cx);
        };
        let summary = &proposal.summary;
        let asks: Vec<SharedString> = summary
            .capabilities
            .iter()
            .map(|capability| capability.label().into())
            .collect();
        let asks = if asks.is_empty() {
            ui::muted("None.", cx)
        } else {
            ui::chips(asks, Tone::Info, cx)
        };
        let asks = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(asks)
            .children(network_destinations(&summary.hosts).map(|to| ui::small(to, cx)));
        let replaces = snapshot.plugin(&summary.id).map(|installed| {
            div()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(c.warning_subtle)
                .text_color(c.warning_text)
                .text_sm()
                .child(format!(
                    "Replaces {} {}, and takes back every permission you gave it.",
                    installed.name, installed.version
                ))
        });
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().pr_1().child(summary.name.clone()))
                    .child(ui::chip("Prepared by an agent", Tone::Warning, cx))
                    .child(offers::package(&proposal.digest, cx))
                    .children(offers::version(summary, cx))
                    .child(ui::small(summary.id.clone(), cx).font_family(ui::mono(cx))),
            )
            .child(self.origin(proposal, cx))
            .child(div().text_sm().child(summary.description.clone()))
            .children(replaces)
            .child(audit::findings(&a206_audit::plugin(summary), cx))
            .child(ui::card("Permissions it will ask for", asks, cx))
            .children(offers::cards(summary, cx))
            .children(
                self.failure
                    .as_ref()
                    .map(|report| ui::problem("Not done", report, cx)),
            )
            .child(self.footer(cx))
    }
}
