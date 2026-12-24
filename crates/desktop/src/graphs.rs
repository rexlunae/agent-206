//! Decision graphs: the procedures agents (and the user) saved, by whose
//! they are, each drawn with its runs in a dialog.
use crate::gateway::{self, Fresh};
use crate::pages::Shell;
use crate::ui::{self, Colors, Tone};
use a206_core::graphs::words::{by_owner, counted, owner_heading};
use a206_core::graphs::{GraphOwner, GraphSummary};
use a206_core::{Agents, Command, ErrorReport, Reply};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, FontWeight, SharedString, Window, div, px};

mod chart;
mod details;
mod form;
mod layout;

pub struct GraphsPage {
    shell: Shell,
    /// Graphs are not in the snapshot; the journal tells of their changes.
    graphs: Fresh<Vec<GraphSummary>>,
    agents: Fresh<Agents>,
}

fn graphs(reply: Reply) -> Result<Vec<GraphSummary>, ErrorReport> {
    match reply {
        Reply::Graphs(graphs) => Ok(graphs),
        _ => Err(gateway::unexpected("the graphs")),
    }
}

/// Ask before a graph is deleted.
fn ask_to_delete(
    name: &str,
    window: &mut Window,
    cx: &mut App,
    act: impl Fn(&mut Window, &mut App) + 'static,
) {
    ui::confirm(
        format!("Delete “{name}”?"),
        "Its runs are forgotten too.",
        "Delete",
        window,
        cx,
        act,
    );
}

impl GraphsPage {
    pub fn new(shell: Shell, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            graphs: Fresh::default(),
            agents: Fresh::default(),
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.graphs,
            |_| Command::Graphs { owner: None },
            graphs,
            cx,
        );
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.agents,
            |_| Command::Agents,
            gateway::agents,
            cx,
        );
    }

    fn row(&self, graph: &GraphSummary, ready: bool, cx: &mut Context<Self>) -> AnyElement {
        let c = Colors::of(cx);
        let (owner, name) = (graph.owner.clone(), graph.name.clone());
        let key = format!("{}/{name}", owner.key());
        let named = format!("graph:{name}");
        let shell = self.shell.clone();
        ui::row(format!("graph-{key}"), cx)
            .debug_selector(move || named)
            .cursor_pointer()
            .gap_3()
            .child(
                Icon::new(
                    SharedString::from(format!("graph-icon-{key}")),
                    IconName::GitBranch,
                )
                .size(IconSize::Sm)
                .color(if graph.enabled {
                    c.accent_text
                } else {
                    c.muted
                })
                .decorative(),
            )
            .child(
                div()
                    .w(px(220.))
                    .flex_none()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(graph.name.clone()),
            )
            .child(ui::clipped(graph.description.clone()).text_color(c.muted))
            .when(!graph.enabled, |row| {
                row.child(ui::chip("Disabled", Tone::Neutral, cx))
            })
            .child(ui::small(counted(&graph.counts), cx).flex_none())
            .child(self.more(graph, ready))
            .on_click(move |_: &ClickEvent, window, cx| {
                details::open(&shell, owner.clone(), name.clone(), window, cx);
            })
            .into_any_element()
    }

    fn more(&self, graph: &GraphSummary, ready: bool) -> AnyElement {
        let beside = format!("graph-more-{}/{}", graph.owner.key(), graph.name);
        let (shell, graph) = (self.shell.clone(), graph.clone());
        let menu = ui::more(format!("more:{}", graph.name), ready, move |menu, _, _| {
            let (toggling, deleting) = (shell.clone(), shell.clone());
            let (owner, name) = (graph.owner.clone(), graph.name.clone());
            let toggle = Command::SetGraphEnabled {
                owner: owner.clone(),
                name: name.clone(),
                enabled: !graph.enabled,
            };
            let label = if graph.enabled { "Disable" } else { "Enable" };
            menu.item(ui::menu_item(label).on_click(move |_, _, cx| {
                toggling.send("Changing the graph", toggle.clone(), cx);
            }))
            .item(ui::menu_item("Delete…").on_click(move |_, window, cx| {
                let shell = deleting.clone();
                let (owner, name) = (owner.clone(), name.clone());
                let command = Command::DeleteGraph {
                    owner,
                    name: name.clone(),
                };
                ask_to_delete(&name, window, cx, move |_, cx| {
                    shell.send("Deleting the graph", command.clone(), cx);
                });
            }))
        });
        // The row beneath opens the graph.
        div()
            .id(SharedString::from(beside))
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(menu)
            .into_any_element()
    }
}

impl Render for GraphsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(cx);
        let gateway = self.shell.gateway.read(cx);
        let (snapshot, ready) = (gateway.snapshot.clone(), gateway.ready());
        let mut body = div().flex().flex_col().gap_4();
        if let Some(report) = &self.graphs.failure {
            body = body.child(ui::problem("The graphs were not read", report, cx));
        }
        match self.graphs.value.as_deref() {
            None if self.graphs.failure.is_none() => {
                body = body.child(ui::muted("Reading…", cx));
            }
            None => {}
            Some([]) => {
                body = body.child(
                    EmptyState::new("graphs-empty", "No graphs yet")
                        .icon(IconName::GitBranch)
                        .description(
                            "An agent saves a graph when it has worked out steps worth repeating. Running one takes those steps without asking the model in between.",
                        ),
                );
            }
            Some(all) => {
                for (owner, graphs) in by_owner(all) {
                    let mut rows = div().flex().flex_col();
                    for graph in &graphs {
                        rows = rows.child(self.row(graph, ready, cx));
                    }
                    let agents = self.agents.value.as_ref();
                    let title = owner_heading(&owner, &snapshot.projects, agents);
                    body = body.child(ui::card(title, rows, cx));
                }
            }
        }
        let add = ui::button(
            "graphs",
            "New graph",
            ButtonVariant::Primary,
            ready,
            cx.listener(|this, _, window, cx| {
                form::open(&this.shell, GraphOwner::Gateway, None, window, cx);
            }),
        );
        ui::page(
            "graphs-page",
            IconName::GitBranch,
            "Graphs",
            div().child(add),
            body,
            cx,
        )
    }
}
