//! What a conversation's agent may do with each tool: a summary in its
//! details, and every tool with its permission in a dialog.
use crate::dialogs;
use crate::pages::Shell;
use crate::ui::{self, Tone};
use a206_core::{
    CodingBackend, Command, ErrorKind, ErrorReport, Grant, Id, Mode, Reply, Snapshot, ToolList,
    ToolOffer, ToolPermission,
};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity, FontWeight, SharedString, Window, div, px};
use std::collections::BTreeMap;

/// What the gateway decides each tool's permission by, from the conversation
/// up through those that started it: the list is read again when it changes.
type PolicyRevision = Vec<(BTreeMap<String, ToolPermission>, Grant, Mode)>;

enum Offered {
    Loading,
    Loaded(ToolList),
    Failed(ErrorReport),
}

pub struct Tools {
    shell: Shell,
    of: Id,
    filter: Entity<InputState>,
    offered: Offered,
    /// What the list was last asked for with; none before it was asked for.
    revision: Option<PolicyRevision>,
    asked: u64,
}

impl Tools {
    pub fn new(shell: Shell, of: Id, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        cx.observe(&shell.gateway, |this, _, cx| this.sync(cx))
            .detach();
        let mut tools = Self {
            shell,
            of,
            filter,
            offered: Offered::Loading,
            revision: None,
            asked: 0,
        };
        tools.sync(cx);
        tools
    }

    /// Read the list again where what it depends on has changed. A coding
    /// agent brings its own tools, so there is none to read.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.read(cx);
        if !gateway.ready() {
            return;
        }
        let revision = gateway
            .snapshot
            .thread(self.of)
            .filter(|thread| thread.backend == CodingBackend::Native)
            .map(|_| policy_revision(&gateway.snapshot, self.of));
        if self.revision == revision {
            return;
        }
        self.revision = revision;
        if self.revision.is_some() {
            self.load(cx);
        } else {
            self.offered = Offered::Loading;
        }
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.asked += 1;
        let asked = self.asked;
        let command = Command::ListTools { thread: self.of };
        let this = cx.entity().downgrade();
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.call("Listing tools", command, cx, move |_, result, cx| {
                this.update(cx, |tools, cx| {
                    if tools.asked != asked {
                        return;
                    }
                    tools.offered = match result {
                        Ok(Reply::Tools(list)) => Offered::Loaded(list),
                        Ok(_) => Offered::Failed(ErrorReport::new(
                            ErrorKind::Protocol,
                            "Unexpected tool listing response.",
                        )),
                        Err(report) => Offered::Failed(report),
                    };
                    cx.notify();
                })
                .ok();
            });
        });
    }

    /// How many tools the agent may use, for the conversation's details.
    pub fn summary(&self) -> String {
        match &self.offered {
            Offered::Loading => "Loading tools…".to_owned(),
            Offered::Failed(_) => "Tools unavailable".to_owned(),
            Offered::Loaded(list) => counts(&list.tools),
        }
    }

    /// Open the list of tools.
    pub fn open(tools: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let view = tools.clone();
        dialogs::open(window, cx, move |dialog, _, _| {
            dialog
                .title("Tool permissions")
                .w(px(640.))
                .child(view.clone())
        });
    }

    /// The choice of what a tool may do.
    fn choice(&self, offer: &ToolOffer) -> AnyElement {
        let unset = match offer.default {
            Some(default) => format!("Default ({})", default.label()),
            None => "Not set (deny)".to_owned(),
        };
        let options = std::iter::once((None, unset.into()))
            .chain(ToolPermission::ALL.map(|each| (Some(each), each.label().into())))
            .collect();
        let shell = self.shell.clone();
        let (thread, tool, resets) = (self.of, offer.name.clone(), offer.default.is_some());
        ui::choice(
            format!("Tool permission {}", offer.name),
            &offer.permission,
            options,
            move |permission, _, cx| {
                let tool = tool.clone();
                let command = if permission.is_none() && resets {
                    Command::ResetToolPermission { thread, tool }
                } else {
                    Command::SetToolPermission {
                        thread,
                        tool,
                        permission,
                    }
                };
                shell.send("Updating tool permission", command, cx);
            },
        )
        .into_any_element()
    }

    /// A tool on one line: its name over what it does, or over what keeps it
    /// from being used.
    fn row(&self, offer: &ToolOffer, staffed: bool, cx: &App) -> impl IntoElement + use<> {
        let tone = match offer.effective {
            ToolPermission::Allow => Tone::Success,
            ToolPermission::Ask => Tone::Warning,
            ToolPermission::Deny => Tone::Neutral,
        };
        let about = if offer.missing.is_empty() {
            offer.description.clone()
        } else {
            let grants: Vec<_> = offer.missing.iter().map(|each| each.label()).collect();
            format!("Needs a grant for: {}", grants.join(", "))
        };
        let description = SharedString::from(offer.description.clone());
        let name = div()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .font_family(ui::mono(cx))
            .truncate()
            .child(offer.name.clone());
        ui::row(format!("tool-{}", offer.name), cx)
            .flex_none()
            .py_1p5()
            .when(!description.is_empty(), |row| {
                row.tooltip(move |window, cx| {
                    Tooltip::new(description.clone())
                        .max_w(px(420.))
                        .build(window, cx)
                })
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(name)
                    .child(ui::small(about, cx).truncate()),
            )
            .child(ui::status_pill(offer.effective.label(), tone, cx))
            .when(!staffed, |row| row.child(self.choice(offer)))
    }
}

/// "3 allowed · 2 ask first · 1 denied".
fn counts(tools: &[ToolOffer]) -> String {
    let words = |permission| match permission {
        ToolPermission::Allow => "allowed",
        ToolPermission::Ask => "ask first",
        ToolPermission::Deny => "denied",
    };
    let parts: Vec<_> = ToolPermission::ALL
        .into_iter()
        .rev()
        .filter_map(|permission| {
            let n = tools.iter().filter(|t| t.effective == permission).count();
            (n > 0).then(|| format!("{n} {}", words(permission)))
        })
        .collect();
    if parts.is_empty() {
        "None".to_owned()
    } else {
        parts.join(" · ")
    }
}

/// Whether `query`, in lower case, is in what is said of the tool.
fn matches(offer: &ToolOffer, query: &str) -> bool {
    [&offer.name, &offer.description]
        .into_iter()
        .any(|text| text.to_lowercase().contains(query))
}

fn policy_revision(snapshot: &Snapshot, thread: Id) -> PolicyRevision {
    const MAX_LINEAGE: usize = 33;
    std::iter::successors(snapshot.thread(thread), |t| {
        t.parent.and_then(|parent| snapshot.thread(parent))
    })
    .take(MAX_LINEAGE)
    .map(|t| (t.tool_permissions.clone(), t.grant.clone(), t.mode))
    .collect()
}

impl Render for Tools {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = &self.shell.gateway.read(cx).snapshot;
        let staffed = snapshot
            .thread(self.of)
            .is_some_and(|thread| thread.agent.is_some());
        let column = div().flex().flex_col().gap_3();
        let list = match &self.offered {
            Offered::Loading => return column.child(ui::small("Loading tools…", cx)),
            Offered::Failed(report) => {
                return column.child(ui::problem("Tools unavailable", report, cx));
            }
            Offered::Loaded(list) => list,
        };
        let query = self.filter.read(cx).value().trim().to_lowercase();
        let shown: Vec<_> = list
            .tools
            .iter()
            .filter(|offer| matches(offer, &query))
            .map(|offer| self.row(offer, staffed, cx))
            .collect();
        let nothing = shown.is_empty().then(|| {
            ui::muted(
                if list.tools.is_empty() {
                    "No tool sources are connected to this gateway."
                } else {
                    "No tool matches."
                },
                cx,
            )
        });
        column
            .child(ui::small(
                if staffed {
                    "Set for the agent on its project’s staffing"
                } else {
                    "By default, tools that only read are allowed and the others ask first"
                },
                cx,
            ))
            .child(ui::marked("Filter tools", Input::new(&self.filter)))
            .children(list.unavailable.iter().map(|source| {
                ui::problem(
                    &format!("{} could not list its tools", source.source),
                    &source.error,
                    cx,
                )
            }))
            .child(
                div()
                    .id("tools")
                    .max_h(px(440.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(shown)
                    .children(nothing),
            )
    }
}
