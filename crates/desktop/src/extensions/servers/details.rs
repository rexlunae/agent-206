//! One MCP server in a dialog: how it runs, what it may do, and its tools
//! with who may call them.
use super::{ask_to_remove, change, connect, form, status};
use crate::pages::Shell;
use crate::ui::{self, Tone};
use a206_core::{McpServerConfig, McpServerStatus, ToolPolicy};
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Div, SharedString, Window, div, px};

pub fn open(shell: &Shell, name: String, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    let title = SharedString::from(name.clone());
    let view = cx.new(|cx| {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Details { shell, name }
    });
    ui::show(move |_| title.clone(), 860., view, window, cx);
}

struct Details {
    shell: Shell,
    name: String,
}

impl Details {
    fn actions(
        &self,
        server: &McpServerConfig,
        status: &McpServerStatus,
        cx: &mut Context<Self>,
    ) -> Div {
        let ready = self.shell.gateway.read(cx).ready();
        let up = status.state.is_up();
        let command = connect(&self.name, up);
        let (connecting, editing) = (self.shell.clone(), self.shell.clone());
        let (removing, name, edited) = (self.shell.clone(), self.name.clone(), server.clone());
        div()
            .flex()
            .gap_2()
            .child(ui::button(
                "server",
                if up { "Disconnect" } else { "Connect" },
                ButtonVariant::Secondary,
                ready && server.enabled,
                move |_, _, cx| connecting.send("Connecting the server", command.clone(), cx),
            ))
            .child(ui::button(
                "server",
                "Edit…",
                ButtonVariant::Secondary,
                ready,
                move |_, window, cx| {
                    // Under another name it is another server to this dialog.
                    window.close_dialog(cx);
                    form::open(&editing, Some(&edited), window, cx);
                },
            ))
            .child(ui::button(
                "server",
                "Remove…",
                ButtonVariant::Ghost,
                ready,
                move |_, window, cx| {
                    ask_to_remove(&removing, &name, window, cx, |window, cx| {
                        window.close_dialog(cx);
                    });
                },
            ))
    }

    /// Where it runs and what the gateway lets it do.
    fn setup(&self, server: &McpServerConfig, cx: &mut Context<Self>) -> Div {
        let gateway = self.shell.gateway.read(cx);
        let (snapshot, ready) = (gateway.snapshot.clone(), gateway.ready());
        let mono = |text: &str| {
            div()
                .font_family(ui::mono(cx))
                .text_xs()
                .child(SharedString::from(text.to_owned()))
        };
        let mut facts = div().flex().flex_col().gap_2();
        if let Some(http) = &server.http {
            facts = facts.child(ui::fact("Address", mono(&http.url), cx));
            let credential = http.credential.clone();
            let credential = credential.unwrap_or_else(|| "None".to_owned());
            facts = facts.child(ui::fact(
                "Vault credential",
                SharedString::from(credential),
                cx,
            ));
        } else {
            let mut line = vec![server.executable.clone()];
            line.extend(server.args.iter().cloned());
            facts = facts
                .child(ui::fact("Runs", mono(&line.join(" ")), cx))
                .child(ui::fact("Installed in", mono(&server.runtime_root), cx));
            if !server.env.is_empty() {
                let names: Vec<&str> = server.env.keys().map(String::as_str).collect();
                facts = facts.child(ui::fact("Environment", mono(&names.join(", ")), cx));
            }
        }
        if let Some(id) = server.project {
            let mut projects = snapshot.projects.iter();
            let project = projects.find(|project| project.id == id);
            let project = project.map_or("A project that no longer exists", |p| p.name.as_str());
            facts = facts.child(ui::fact(
                "Project",
                SharedString::from(project.to_owned()),
                cx,
            ));
        }
        let authority = server.authority();
        let authority = if authority.is_empty() {
            ui::muted("No network, project or commands", cx)
        } else {
            ui::chips(authority.into_iter().map(Into::into), Tone::Info, cx)
        };
        facts = facts.child(ui::fact("What it may do", authority, cx));
        if server.http.is_none() {
            let (shell, name) = (self.shell.clone(), self.name.clone());
            let programs = ui::switch(
                "Use the program directories",
                server.program_directories,
                ready,
                move |on, _, cx| {
                    change(&shell, &name, cx, |server| server.program_directories = *on);
                },
            );
            let programs = div()
                .flex()
                .items_center()
                .gap_3()
                .text_sm()
                .child(div().flex_1().child("Use the program directories"))
                .child(programs);
            facts = facts.child(programs).child(ui::small(
                "The ones in Settings, Commands & git. Changing this stops the server.",
                cx,
            ));
        }
        ui::card("Setup", facts, cx)
    }

    fn policy(
        &self,
        what: String,
        policy: ToolPolicy,
        set: impl Fn(&mut McpServerConfig, ToolPolicy) + Clone + 'static,
    ) -> AnyElement {
        let (shell, name) = (self.shell.clone(), self.name.clone());
        let options = ToolPolicy::ALL.map(|policy| (policy, policy.label().into()));
        ui::choice(what, &policy, options.into(), move |policy, _, cx| {
            let set = set.clone();
            change(&shell, &name, cx, move |server| set(server, policy));
        })
    }

    fn tools(&self, server: &McpServerConfig, status: &McpServerStatus, cx: &App) -> Div {
        let line = |name: Div, says: Option<String>, control: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .text_sm()
                        .child(name)
                        .children(says.map(|says| ui::small(says, cx))),
                )
                .child(control)
        };
        let mut rows = div().flex().flex_col().gap_3();
        for tool in &status.tools {
            let name = tool.name.clone();
            let policy = self.policy(
                format!("Policy for {name}"),
                server.policy(&name),
                move |server, policy| {
                    server.tools.insert(name.clone(), policy);
                },
            );
            rows = rows.child(line(
                div().font_family(ui::mono(cx)).child(tool.name.clone()),
                tool.description.clone(),
                policy,
            ));
        }
        if status.tools.is_empty() {
            let none = if status.state.is_up() {
                "It offers no tools."
            } else {
                "Connect it to see its tools."
            };
            rows = rows.child(ui::muted(none, cx));
        }
        rows = rows.child(line(
            div().child("Any tool not set here"),
            None,
            self.policy(
                "Policy for any other tool".to_owned(),
                server.default_policy,
                |server, policy| server.default_policy = policy,
            ),
        ));
        ui::card("Tools", rows, cx)
    }

    /// What else the server advertised, by name.
    fn advertised(&self, status: &McpServerStatus, cx: &App) -> Vec<Div> {
        let entry = |name: &str, says: &str| {
            div()
                .flex()
                .flex_col()
                .text_sm()
                .child(SharedString::from(name.to_owned()))
                .child(ui::small(says.to_owned(), cx))
        };
        let resources = status.resources.iter().map(|resource| {
            let says = resource.description.as_ref().unwrap_or(&resource.uri);
            entry(&resource.name, says)
        });
        let prompts = status.prompts.iter().map(|prompt| {
            let says = prompt.description.as_deref().unwrap_or_default();
            entry(&prompt.name, says)
        });
        let (resources, prompts): (Vec<Div>, Vec<Div>) = (resources.collect(), prompts.collect());
        [("Resources", resources), ("Prompts", prompts)]
            .into_iter()
            .filter(|(_, entries)| !entries.is_empty())
            .map(|(title, entries)| {
                let entries = div().flex().flex_col().gap_2().children(entries);
                ui::card(title, entries, cx)
            })
            .collect()
    }
}

impl Render for Details {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.shell.gateway.read(cx);
        let (snapshot, ready) = (gateway.snapshot.clone(), gateway.ready());
        let mut servers = snapshot.settings.mcp_servers.iter();
        let Some(server) = servers.find(|server| server.name == self.name) else {
            return ui::muted("It is no longer set up.", cx);
        };
        let status = status(&snapshot, &self.name);
        let failures = [
            ("It did not start", &status.failure),
            ("Its resources were not read", &status.resources_failure),
            ("Its prompts were not read", &status.prompts_failure),
        ];
        let failures: Vec<Div> = failures
            .into_iter()
            .filter_map(|(what, report)| Some(ui::problem(what, report.as_ref()?, cx)))
            .collect();
        let (shell, name) = (self.shell.clone(), self.name.clone());
        let on = ui::switch("Enabled", server.enabled, ready, move |on, _, cx| {
            change(&shell, &name, cx, |server| server.enabled = *on);
        });
        let itself = status.server.clone();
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
                    .child(ui::status_pill(
                        status.state.label(),
                        status.state.tone(),
                        cx,
                    ))
                    .children(
                        itself.map(|itself| {
                            ui::small(format!("Calls itself {itself}"), cx).flex_none()
                        }),
                    )
                    .child(div().flex_1())
                    .child(self.actions(server, &status, cx)),
            )
            .children(failures)
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_4()
                    .child(div().w(px(330.)).flex_none().child(self.setup(server, cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .child(self.tools(server, &status, cx))
                            .children(self.advertised(&status, cx)),
                    ),
            )
    }
}
