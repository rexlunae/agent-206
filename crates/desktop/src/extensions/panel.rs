//! A panel an extension describes, drawn with this app's own parts: its
//! text is only ever text.
use crate::gateway;
use crate::pages::Shell;
use crate::ui::{self, Colors};
use a206_core::extension::{Node, PanelSpec, UiEvent, View};
use a206_core::{Command, ErrorReport, Id, Reply};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Div, FontWeight, SharedString, Window, div};

pub fn open(shell: &Shell, extension: String, spec: &PanelSpec, window: &mut Window, cx: &mut App) {
    let title = SharedString::from(spec.title.clone());
    // A panel that works on a project starts with one.
    let works_on_one = spec.capabilities.iter().any(|c| c.toward_project());
    let projects = &shell.gateway.read(cx).snapshot.projects;
    let project = projects
        .first()
        .filter(|_| works_on_one)
        .map(|project| project.id);
    let (shell, panel) = (shell.clone(), spec.id.clone());
    let view = cx.new(|cx| {
        let mut panel = Panel {
            shell,
            extension,
            panel,
            project,
            asked: 0,
            asking: false,
            view: None,
            failure: None,
        };
        panel.ask(None, window, cx);
        panel
    });
    ui::show(move |_| title.clone(), 760., view, window, cx);
}

struct Panel {
    shell: Shell,
    extension: String,
    panel: String,
    project: Option<Id>,
    /// Which question is the latest: an answer to an earlier one is dropped.
    asked: u64,
    asking: bool,
    view: Option<View>,
    failure: Option<ErrorReport>,
}

impl Panel {
    /// Ask for the panel, after `pressed` was pressed in it. What it showed
    /// stays until the answer, but nothing in it can be pressed meanwhile.
    fn ask(&mut self, pressed: Option<String>, window: &Window, cx: &mut Context<Self>) {
        self.asked += 1;
        self.asking = true;
        let asked = self.asked;
        let command = Command::OpenPanel {
            extension: self.extension.clone(),
            panel: self.panel.clone(),
            project: self.project,
            event: pressed.map(|element| UiEvent { element }),
        };
        let gateway = self.shell.gateway.clone();
        gateway::change(
            &gateway,
            "Asking the extension",
            command,
            window,
            cx,
            move |this: &mut Self, result, _, _| {
                if this.asked != asked {
                    return;
                }
                this.asking = false;
                let result = result.and_then(|reply| match reply {
                    Reply::Panel(view) => Ok(view),
                    _ => Err(gateway::unexpected("a panel")),
                });
                match result {
                    Ok(view) => {
                        this.view = Some(view);
                        this.failure = None;
                    }
                    Err(report) => {
                        this.view = None;
                        this.failure = Some(report);
                    }
                }
            },
        );
        cx.notify();
    }

    fn nodes(&self, nodes: &[Node], cx: &mut Context<Self>) -> Div {
        let nodes: Vec<AnyElement> = nodes.iter().map(|node| self.node(node, cx)).collect();
        div().flex().flex_col().gap_3().children(nodes)
    }

    fn node(&self, node: &Node, cx: &mut Context<Self>) -> AnyElement {
        let c = Colors::of(cx);
        match node {
            Node::Heading { text } => div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(text.clone())
                .into_any_element(),
            Node::Text { text } => div().text_sm().child(text.clone()).into_any_element(),
            Node::Code { text } => ui::code(text.clone(), cx).into_any_element(),
            Node::Badge { text, tone } => div()
                .flex()
                .child(ui::chip(text.clone(), (*tone).into(), cx))
                .into_any_element(),
            Node::Fields { rows } => div()
                .flex()
                .flex_col()
                .children(rows.iter().map(|field| {
                    ui::field_row(
                        field.label.clone(),
                        SharedString::from(field.value.clone()),
                        cx,
                    )
                }))
                .into_any_element(),
            Node::List { items } => div()
                .flex()
                .flex_col()
                .text_sm()
                .children(items.iter().map(|item| {
                    div()
                        .py_1()
                        .border_b_1()
                        .border_color(c.border_subtle)
                        .child(item.clone())
                }))
                .into_any_element(),
            Node::Button { id, label } => {
                let pressed = id.clone();
                let ready = !self.asking && self.shell.gateway.read(cx).ready();
                div()
                    .flex()
                    .child(ui::button(
                        id.clone(),
                        label.clone(),
                        ButtonVariant::Secondary,
                        ready,
                        cx.listener(move |this, _, window, cx| {
                            this.ask(Some(pressed.clone()), window, cx);
                        }),
                    ))
                    .into_any_element()
            }
            Node::Section { title, nodes } => div()
                .flex()
                .flex_col()
                .gap_2()
                .pl_3()
                .border_l_2()
                .border_color(c.border_subtle)
                .children(title.as_ref().map(|title| {
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(title.clone())
                }))
                .child(self.nodes(nodes, cx))
                .into_any_element(),
        }
    }
}

impl Render for Panel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let projects = snapshot.projects.iter();
        let projects = projects.map(|project| (Some(project.id), project.name.clone().into()));
        let options = [(None, "No project".into())].into_iter().chain(projects);
        let this = cx.entity().downgrade();
        let project = ui::choice(
            "Project",
            &self.project,
            options.collect(),
            move |project, window, cx| {
                this.update(cx, |this, cx| {
                    this.project = project;
                    this.ask(None, window, cx);
                })
                .ok();
            },
        );
        let body = match (&self.view, &self.failure) {
            (_, Some(report)) => ui::problem("The extension did not answer", report, cx),
            (Some(view), None) => {
                let nodes = view.nodes.clone();
                self.nodes(&nodes, cx)
            }
            (None, None) => ui::muted("Asking the extension…", cx),
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(ui::field_row("Project", project, cx))
            .child(body)
    }
}
