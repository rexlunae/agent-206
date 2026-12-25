//! The folders outside their projects that agents may read, or read and
//! change.
use super::icon;
use crate::folders::FolderField;
use crate::forms::{self, Form, Saving};
use crate::gateway::agent_name;
use crate::pages::Shell;
use crate::ui::{self, Tone};
use a206_core::folders::{FolderGrant, FolderGrantDraft, FolderHolder};
use a206_core::{Agents, Command, Snapshot};
use future_css_gpui::IconName;
use future_css_gpui::components::ButtonVariant;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, SharedString, Window, div, px};

const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;

pub fn card(shell: &Shell, agents: Option<&Agents>, cx: &App) -> Div {
    let gateway = shell.gateway.read(cx);
    let (opened, known) = (shell.clone(), agents.cloned());
    let add = ui::button(
        "folders",
        "Allow a folder…",
        ButtonVariant::Secondary,
        gateway.ready(),
        move |_, window, cx| open(&opened, known.as_ref(), window, cx),
    );
    let grants = &gateway.settings().folder_grants;
    let now = ui::now();
    let mut list = div().flex().flex_col();
    let mut any = false;
    for grant in grants.iter().filter(|grant| grant.current(now)) {
        any = true;
        list = list.child(row(shell, grant, agents, cx));
    }
    if !any {
        list = list.child(ui::muted(
            "None. An agent that needs one asks you in its conversation.",
            cx,
        ));
    }
    ui::card_with("Folders outside projects", Some(add), list, cx)
}

/// Whom `holder` lets in, by name.
fn who(holder: &FolderHolder, snapshot: &Snapshot, agents: Option<&Agents>) -> SharedString {
    match holder {
        FolderHolder::Conversation { id } => {
            let thread = snapshot.thread(*id);
            thread.map_or_else(
                || "One conversation".into(),
                |thread| thread.title.clone().into(),
            )
        }
        FolderHolder::Agent { id } => agent_name(id, agents),
        FolderHolder::Conversations => EVERY_CONVERSATION.into(),
    }
}

const EVERY_CONVERSATION: &str = "Your conversations";

fn row(shell: &Shell, grant: &FolderGrant, agents: Option<&Agents>, cx: &App) -> Div {
    let gateway = shell.gateway.read(cx);
    let path = grant.path.display().to_string();
    let selector = format!("folder:{path}");
    let (access, tone) = if grant.write {
        ("Read and change", Tone::Warning)
    } else {
        ("Read", Tone::Neutral)
    };
    let ends = grant.expires_at.map_or_else(
        || "Until revoked".to_owned(),
        |at| format!("Ends {}", ui::until(at)),
    );
    let (revoking, id) = (shell.clone(), grant.id);
    let name = who(&grant.holder, &gateway.snapshot, agents);
    let reason = grant.reason.as_ref();
    div()
        .flex()
        .flex_col()
        .debug_selector({
            let selector = selector.clone();
            move || selector
        })
        .px_2()
        .py_1()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .child(icon(&selector, IconName::Folder))
                .child(div().flex_1().min_w_0().truncate().child(path.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(ui::small(name, cx).truncate()),
                )
                .child(
                    div()
                        .w(px(120.))
                        .flex()
                        .flex_none()
                        .child(ui::chip(access, tone, cx)),
                )
                .child(ui::small(ends, cx).w(px(90.)).flex_none())
                .child(ui::apart(
                    format!("revoke-{id}"),
                    ui::button(
                        format!("revoke:{path}"),
                        "Revoke",
                        ButtonVariant::Ghost,
                        gateway.ready(),
                        move |_, _, cx| {
                            revoking.send("Revoking the folder", Command::RevokeFolder { id }, cx);
                        },
                    ),
                )),
        )
        .children(reason.map(|reason| ui::small(format!("Asked for: {reason}"), cx).pl(px(24.))))
}

fn open(shell: &Shell, agents: Option<&Agents>, window: &mut Window, cx: &mut App) {
    let mut holders = vec![(FolderHolder::Conversations, EVERY_CONVERSATION.into())];
    for agent in agents.into_iter().flat_map(|agents| &agents.agents) {
        let holder = FolderHolder::Agent {
            id: agent.id.clone(),
        };
        holders.push((holder, agent.name.clone().into()));
    }
    let form = cx.new(|cx| GrantForm {
        shell: shell.clone(),
        folder: FolderField::new("~/Documents/reports", window, cx),
        holder: FolderHolder::Conversations,
        holders,
        write: false,
        lasts: None,
        saving: Saving::default(),
    });
    forms::open("Allow a folder", 520., form, window, cx);
}

struct GrantForm {
    shell: Shell,
    folder: FolderField,
    holder: FolderHolder,
    holders: Vec<(FolderHolder, SharedString)>,
    write: bool,
    /// For how many seconds; until it is revoked when none.
    lasts: Option<u64>,
    saving: Saving,
}

impl GrantForm {
    fn folder(&mut self) -> &mut FolderField {
        &mut self.folder
    }
}

impl Form for GrantForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn refused(&self) -> &'static str {
        "Not allowed"
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        forms::lacking([(self.folder.is_there(cx), "a folder")])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let grant = FolderGrantDraft {
            path: self.folder.path(cx),
            write: self.write,
            holder: self.holder.clone(),
            seconds: self.lasts,
        };
        let gateway = self.shell.gateway.clone();
        forms::save(
            self,
            &gateway,
            "Allowing the folder",
            Command::GrantFolder { grant },
            window,
            cx,
            |_, _, _| {},
        );
    }
}

impl Render for GrantForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let access = ui::segmented(
            "folder-access",
            self.write,
            &[(false, "Read"), (true, "Read and change")],
            {
                let this = this.clone();
                move |write, _, cx| {
                    this.update(cx, |form, cx| {
                        form.write = write;
                        cx.notify();
                    })
                    .ok();
                }
            },
            cx,
        );
        let holder = ui::choice("For", &self.holder, self.holders.clone(), {
            let this = this.clone();
            move |holder, _, cx| {
                this.update(cx, |form, cx| {
                    form.holder = holder;
                    cx.notify();
                })
                .ok();
            }
        });
        let lengths = vec![
            (None, "Until revoked".into()),
            (Some(HOUR), "1 hour".into()),
            (Some(DAY), "1 day".into()),
            (Some(7 * DAY), "1 week".into()),
        ];
        let lasts = ui::choice("How long", &self.lasts, lengths, move |lasts, _, cx| {
            this.update(cx, |form, cx| {
                form.lasts = lasts;
                cx.notify();
            })
            .ok();
        });
        let gateway = self.shell.gateway.clone();
        forms::fields()
            .child(self.folder.field(
                "On the gateway’s computer. Not your home itself, a credentials folder or Agent 206’s own data.",
                &gateway,
                Self::folder,
                cx,
            ))
            .child(forms::field("Access", None, div().flex().child(access), cx))
            .child(forms::beside(
                vec![("For", holder), ("How long", lasts)],
                cx,
            ))
            .child(forms::footer(self, "Allow", cx))
    }
}
