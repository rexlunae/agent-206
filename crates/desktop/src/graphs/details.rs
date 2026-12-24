//! One decision graph in a dialog: its steps drawn, what the chosen step
//! does, and its runs, each of which can be followed through the drawing.
use super::layout::{Layout, lay_out};
use super::{ask_to_delete, chart, form};
use crate::gateway::{self, Fresh};
use crate::pages::Shell;
use crate::ui::{self, Colors, Pressable as _, Shades as _, Tone};
use a206_core::graphs::words::{counted, outcome, way_taken, ways};
use a206_core::graphs::{
    Graph, GraphAuthor, GraphDetail, GraphDraft, GraphOwner, GraphRun, MAX_RUNS, Node,
};
use a206_core::schedule::format_interval;
use a206_core::{Command, ErrorReport, Id, Reply, app};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, FontWeight, SharedString, Window, div, px,
};
use std::rc::Rc;

struct Details {
    shell: Shell,
    owner: GraphOwner,
    name: String,
    graph: Fresh<GraphDetail>,
    /// The drawing of the revision it was made from.
    drawn: Option<(u64, Rc<Layout>)>,
    /// The step whose details show; the first one until another is clicked.
    step: Option<String>,
    /// The run whose way through the graph is marked.
    run: Option<Id>,
    busy: bool,
    failure: Option<(&'static str, ErrorReport)>,
}

pub fn open(shell: &Shell, owner: GraphOwner, name: String, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    let title = SharedString::from(name.clone());
    let view = cx.new(|cx| {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Details {
            shell,
            owner,
            name,
            graph: Fresh::default(),
            drawn: None,
            step: None,
            run: None,
            busy: false,
            failure: None,
        }
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(title.clone())
            .w(px(1000.))
            // Nothing in it is confirmed by Enter.
            .on_ok(|_, _, _| false)
            .child(view.clone())
    });
}

fn detail(reply: Reply) -> Result<GraphDetail, ErrorReport> {
    match reply {
        Reply::Graph(detail) => Ok(*detail),
        _ => Err(gateway::unexpected("the graph")),
    }
}

/// `text` as it was written, on its own ground.
fn code(text: String, cx: &App) -> Div {
    div()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(Colors::of(cx).subtle)
        .text_xs()
        .font_family(ui::mono(cx))
        .child(text)
}

impl Details {
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.clone();
        gateway::keep_fresh(
            self,
            &gateway,
            |this| &mut this.graph,
            |this| Command::Graph {
                owner: this.owner.clone(),
                name: this.name.clone(),
            },
            detail,
            cx,
        );
    }

    fn change(
        &mut self,
        failed: &'static str,
        command: Command,
        window: &Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Window, &mut App) + 'static,
    ) {
        if std::mem::replace(&mut self.busy, true) {
            return;
        }
        self.failure = None;
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Changing the graph",
            command,
            window,
            cx,
            move |this: &mut Self, result, window, cx| {
                this.busy = false;
                this.graph.again();
                match result {
                    Ok(_) => then(window, cx),
                    Err(report) => this.failure = Some((failed, report)),
                }
            },
        );
        cx.notify();
    }

    fn actions(&self, graph: &Graph, cx: &mut Context<Self>) -> Div {
        let ready = !self.busy && self.shell.gateway.read(cx).ready();
        let enabled = graph.enabled;
        let toggle = if enabled { "Disable" } else { "Enable" };
        let edited = graph.clone();
        let key = SharedString::from("graph");
        div()
            .flex()
            .gap_2()
            .child(ui::button(
                key.clone(),
                toggle,
                ButtonVariant::Secondary,
                ready,
                cx.listener(move |this, _, window, cx| {
                    let command = Command::SetGraphEnabled {
                        owner: this.owner.clone(),
                        name: this.name.clone(),
                        enabled: !enabled,
                    };
                    this.change("It was not changed", command, window, cx, |_, _| {});
                }),
            ))
            .child(ui::button(
                key.clone(),
                "Edit",
                ButtonVariant::Secondary,
                ready,
                cx.listener(move |this, _, window, cx| {
                    form::open(&this.shell, Some(&edited), window, cx);
                }),
            ))
            .child(ui::button(
                key,
                "Delete…",
                ButtonVariant::Ghost,
                ready,
                cx.listener(|this, _, window, cx| {
                    let view = cx.entity().downgrade();
                    let name = this.name.clone();
                    ask_to_delete(&name, window, cx, move |window, cx| {
                        view.update(cx, |this, cx| {
                            let command = Command::DeleteGraph {
                                owner: this.owner.clone(),
                                name: this.name.clone(),
                            };
                            this.change("It was not deleted", command, window, cx, |window, cx| {
                                window.close_dialog(cx);
                            });
                        })
                        .ok();
                    });
                }),
            ))
    }

    /// What the chosen step does with what, and how it goes on.
    fn step(&self, draft: &GraphDraft, cx: &App) -> Div {
        let chosen = self.step.as_ref();
        let chosen = chosen.filter(|name| draft.nodes.contains_key(*name));
        let name = chosen.unwrap_or(&draft.start);
        let Some(node) = draft.nodes.get(name) else {
            return div();
        };
        let title = div()
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .child(name.clone());
        let mut body = div().flex().flex_col().gap_3().child(title);
        match node {
            Node::Tool {
                tool,
                arguments,
                captures,
                ..
            } => {
                body = body.child(ui::fact("Tool", SharedString::from(tool.clone()), cx));
                for (argument, value) in arguments {
                    let value = value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_owned);
                    body = body.child(ui::fact(argument.clone(), code(value, cx), cx));
                }
                for capture in captures {
                    let label = format!("Captures {}", capture.name);
                    body = body.child(ui::fact(label, code(capture.pattern.clone(), cx), cx));
                }
                let mut next = div().flex().flex_col().gap_1();
                for way in ways(node) {
                    let to = way.to.unwrap_or_else(|| "back to the model".to_owned());
                    next = next.child(div().child(format!("{} → {to}", way.when)));
                }
                body = body.child(ui::fact("Next", next, cx));
            }
            Node::Finish { result } => {
                body = body.child(ui::fact("Finishes with", code(result.clone(), cx), cx));
            }
            Node::HandBack { note } => {
                let note = code(note.clone(), cx);
                body = body.child(ui::fact("Hands back to the model with", note, cx));
            }
        }
        ui::card("Step", body, cx)
    }

    fn run(&self, run: &GraphRun, revision: u64, cx: &mut Context<Self>) -> AnyElement {
        let c = Colors::of(cx);
        let id = run.id;
        let chosen = self.run == Some(id);
        let (tone, words) = outcome(&run.outcome);
        let took = run.ended_at.map(|end| end.saturating_sub(run.started_at));
        let notes = [
            Some(ui::ago(run.started_at)),
            took.filter(|took| *took > 0)
                .map(|took| format!("took {}", format_interval(took))),
            (run.revision != revision).then(|| format!("revision {}", run.revision)),
        ];
        let notes: Vec<String> = notes.into_iter().flatten().collect();
        let known = self
            .shell
            .gateway
            .read(cx)
            .snapshot
            .thread(run.thread)
            .is_some();
        let conversation = known.then(|| {
            let (shell, thread) = (self.shell.clone(), run.thread.to_string());
            ui::button(
                id,
                "Conversation",
                ButtonVariant::Ghost,
                true,
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    window.close_dialog(cx);
                    shell.show(app::Place::Conversation, Some(&thread), window, cx);
                },
            )
        });
        let selector = format!("run {}:{words}", run.revision);
        ui::row(format!("graph-run-{id}"), cx)
            .debug_selector(move || selector)
            .pressable(cx)
            .when(chosen, |row| row.bg(c.accent_subtle))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .py_1()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(div().text_color(tone.text(&c)).child(words))
                    .child(ui::small(notes.join(" · "), cx)),
            )
            .children(conversation)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.run = (this.run != Some(id)).then_some(id);
                cx.notify();
            }))
            .into_any_element()
    }

    fn runs(&self, detail: &GraphDetail, cx: &mut Context<Self>) -> Div {
        let mut rows = div().flex().flex_col().gap_1();
        if detail.runs.is_empty() {
            rows = rows.child(ui::muted("It has not run yet.", cx));
        }
        for run in &detail.runs {
            rows = rows.child(self.run(run, detail.graph.revision, cx));
        }
        if detail.runs.len() >= MAX_RUNS {
            let kept = format!("Only the latest {MAX_RUNS} are kept.");
            rows = rows.child(ui::small(kept, cx));
        }
        ui::card("Runs", rows, cx)
    }
}

impl Render for Details {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(cx);
        let Some(detail) = self.graph.value.clone() else {
            return match &self.graph.failure {
                Some(report) => ui::problem("The graph was not read", report, cx),
                None => ui::muted("Reading…", cx),
            };
        };
        let graph = &detail.graph;
        let draft = &graph.draft;
        let layout = match &self.drawn {
            Some((revision, layout)) if *revision == graph.revision => layout.clone(),
            _ => {
                let layout = Rc::new(lay_out(draft));
                self.drawn = Some((graph.revision, layout.clone()));
                layout
            }
        };
        let (tone, state) = if graph.enabled {
            (Tone::Success, "Enabled")
        } else {
            (Tone::Neutral, "Disabled")
        };
        let by = match graph.author {
            GraphAuthor::User => "you",
            GraphAuthor::Conversation { .. } => "its agent",
        };
        let saved = format!(
            "Revision {}, saved by {by} {} · {}",
            graph.revision,
            ui::ago(graph.saved_at),
            counted(&graph.counts)
        );
        let takes = draft.inputs.iter().map(|input| {
            let need = if input.required { "" } else { " (optional)" };
            let label = format!("{}{need}", input.name);
            ui::fact(label, SharedString::from(input.description.clone()), cx)
        });
        let takes: Vec<Div> = takes.collect();
        let run = detail.runs.iter().find(|run| Some(run.id) == self.run);
        // The steps of another revision are not the ones drawn, whatever
        // their names.
        let (taken, earlier) = match run {
            Some(run) if run.revision == graph.revision => (Some(way_taken(run)), None),
            Some(run) => (None, Some(run)),
            None => (None, None),
        };
        let earlier = earlier.map(|run| {
            let steps = way_taken(run).join(" → ");
            let went = format!("Revision {} went: {steps}", run.revision);
            let drawn = format!("Revision {} is drawn above.", graph.revision);
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .text_sm()
                .child(ui::filled("earlier run", div().child(went)))
                .child(ui::small(drawn, cx))
        });
        let first = self.step.clone().unwrap_or_else(|| draft.start.clone());
        let this = cx.entity().downgrade();
        let drawing = chart::chart(
            draft,
            layout,
            Some(&first),
            taken.as_deref(),
            move |step, _, cx| {
                this.update(cx, |this, cx| {
                    this.step = Some(step.to_owned());
                    cx.notify();
                })
                .ok();
            },
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(ui::status_pill(state, tone, cx))
                    .child(ui::small(saved, cx))
                    .child(div().flex_1())
                    .child(self.actions(graph, cx)),
            )
            .children(
                self.failure
                    .as_ref()
                    .map(|(what, report)| ui::problem(what, report, cx)),
            )
            .when(!draft.description.is_empty(), |body| {
                body.child(div().text_sm().child(draft.description.clone()))
            })
            .child(
                div()
                    .id("graph-drawing")
                    .p_3()
                    .rounded_md()
                    .bg(Colors::of(cx).canvas)
                    .border_1()
                    .border_color(Colors::of(cx).border_subtle)
                    .max_h(px(360.))
                    .overflow_scroll()
                    .child(drawing),
            )
            .children(earlier)
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .child(self.step(draft, cx))
                            .when(!takes.is_empty(), |side| {
                                let takes = div().flex().flex_col().gap_2().children(takes);
                                side.child(ui::card("Inputs", takes, cx))
                            }),
                    )
                    .child(div().flex_1().min_w_0().child(self.runs(&detail, cx))),
            )
    }
}
