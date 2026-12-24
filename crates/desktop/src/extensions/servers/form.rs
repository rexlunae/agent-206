//! The form that sets up an MCP server: a program the gateway runs, or a
//! server reached over HTTP.
use super::details;
use crate::forms::{self, Form, Saving};
use crate::pages::Shell;
use crate::ui;
use a206_core::mcp::LOCAL_AUTHORITY;
use a206_core::{Capability, Command, Id, McpServerConfig};
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, Entity, SharedString, Window, div};
use std::collections::{BTreeMap, BTreeSet};

/// Open the form on `server`, or on one that is not set up yet.
pub fn open(shell: &Shell, server: Option<&McpServerConfig>, window: &mut Window, cx: &mut App) {
    let title = server.map_or_else(
        || SharedString::from("Add an MCP server"),
        |server| format!("Edit {}", server.name).into(),
    );
    let (shell, edits) = (shell.clone(), server.cloned());
    let form = cx.new(|cx| ServerForm::new(shell, edits, window, cx));
    let name = form.read(cx).name.clone();
    forms::open(title, 620., form, window, cx);
    name.update(cx, |name, cx| name.focus(window, cx));
}

struct ServerForm {
    shell: Shell,
    edits: Option<McpServerConfig>,
    remote: bool,
    name: Entity<InputState>,
    url: Entity<InputState>,
    credential: Entity<InputState>,
    executable: Entity<InputState>,
    root: Entity<InputState>,
    args: Entity<TextareaState>,
    env: Entity<TextareaState>,
    authority: BTreeSet<Capability>,
    project: Option<Id>,
    seconds: Entity<InputState>,
    saving: Saving,
}

/// The variables of `text`, one `NAME=value` a line; `None` when a line is
/// something else.
fn variables(text: &str) -> Option<BTreeMap<String, String>> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let (name, value) = line.split_once('=')?;
            let name = name.trim();
            (!name.is_empty()).then(|| (name.to_owned(), value.to_owned()))
        })
        .collect()
}

/// How long a call may take: the gateway's own limit when nothing is
/// written, and `None` when it is not a number of seconds.
fn seconds(written: &str) -> Option<Option<u64>> {
    if written.is_empty() {
        return Some(None);
    }
    written
        .parse()
        .ok()
        .filter(|seconds| *seconds > 0)
        .map(Some)
}

impl ServerForm {
    fn new(
        shell: Shell,
        edits: Option<McpServerConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let blank = McpServerConfig::local("", "", "", "", BTreeSet::new(), None);
        let from = edits.clone().unwrap_or(blank);
        let http = from.http.clone();
        let (url, credential) = http.map_or_else(Default::default, |http| {
            (http.url, http.credential.unwrap_or_default())
        });
        let env = from.env.iter();
        let env: Vec<String> = env.map(|(name, value)| format!("{name}={value}")).collect();
        let limit = from.timeout_seconds.map(|limit| limit.to_string());
        Self {
            shell,
            remote: from.http.is_some(),
            name: forms::line(from.name, "tracker", window, cx),
            url: forms::line(url, "https://mcp.example.com/mcp", window, cx),
            credential: forms::line(credential, "Name of a vault entry", window, cx),
            executable: forms::line(from.executable, "/opt/tracker/bin/server", window, cx),
            root: forms::line(from.runtime_root, "/opt/tracker", window, cx),
            args: forms::text(from.args.join("\n"), 2, window, cx),
            env: forms::text(env.join("\n"), 2, window, cx),
            authority: from.capabilities,
            project: from.project,
            seconds: forms::line(limit.unwrap_or_default(), "", window, cx),
            edits,
            saving: Saving::default(),
        }
    }

    /// It may read a project, so it needs to know which.
    fn reads(&self) -> bool {
        !self.remote && self.authority.contains(&Capability::ReadWorkspace)
    }

    /// The server as written, with what the form does not ask kept from the
    /// one it edits.
    fn server(&self, cx: &App) -> Option<McpServerConfig> {
        let line = |field| forms::written(field, cx);
        let mut server = if self.remote {
            McpServerConfig::remote(&line(&self.name), &line(&self.url), &line(&self.credential))
        } else {
            let mut server = McpServerConfig::local(
                &line(&self.name),
                &line(&self.executable),
                &line(&self.root),
                &forms::written_text(&self.args, cx),
                self.authority.clone(),
                self.project,
            );
            server.env = variables(&forms::whole_text(&self.env, cx))?;
            server
        };
        server.timeout_seconds = seconds(&line(&self.seconds))?;
        if let Some(before) = &self.edits {
            server.enabled = before.enabled;
            server.default_policy = before.default_policy;
            server.tools = before.tools.clone();
            server.program_directories = before.program_directories && !self.remote;
        }
        Some(server)
    }

    fn local(&self, cx: &mut Context<Self>) -> Div {
        let snapshot = self.shell.gateway.read(cx).snapshot.clone();
        let this = cx.entity().downgrade();
        let authority = ui::checks(
            "Authority",
            LOCAL_AUTHORITY,
            &self.authority,
            move |capability, on, _, cx| {
                this.update(cx, |form, cx| {
                    let authority = &mut form.authority;
                    // Writing takes reading along, and goes with it.
                    match (capability, on) {
                        (Capability::WriteWorkspace, true) => {
                            authority.insert(Capability::ReadWorkspace);
                        }
                        (Capability::ReadWorkspace, false) => {
                            authority.remove(&Capability::WriteWorkspace);
                        }
                        _ => {}
                    }
                    if on {
                        authority.insert(capability);
                    } else {
                        authority.remove(&capability);
                    }
                    cx.notify();
                })
                .ok();
            },
        );
        let project = self.reads().then(|| {
            let projects = snapshot.projects.iter();
            let projects = projects.map(|project| (Some(project.id), project.name.clone().into()));
            let this = cx.entity().downgrade();
            let choice = ui::choice(
                "Project",
                &self.project,
                projects.collect(),
                move |project, _, cx| {
                    this.update(cx, |form, cx| {
                        form.project = project;
                        cx.notify();
                    })
                    .ok();
                },
            );
            forms::field("Project", None, div().flex().child(choice), cx)
        });
        forms::fields()
            .child(forms::line_field(
                "Program",
                Some("Its full path on the gateway’s computer."),
                &self.executable,
                cx,
            ))
            .child(forms::line_field(
                "Installation folder",
                Some("Holds the program and all it loads. Not your home, a project or the gateway’s own folder."),
                &self.root,
                cx,
            ))
            .child(forms::text_field(
                "Arguments",
                Some("One a line. Never a password or key."),
                &self.args,
                cx,
            ))
            .child(forms::text_field(
                "Environment",
                Some("NAME=value, one a line. Never a password or key."),
                &self.env,
                cx,
            ))
            .child(forms::field("What it may do", None, authority, cx))
            .children(project)
    }

    fn remote(&self, cx: &App) -> Div {
        forms::fields()
            .child(forms::line_field(
                "Address",
                Some("HTTPS, or HTTP on the gateway’s own computer. Each call sends it what the tool is given."),
                &self.url,
                cx,
            ))
            .child(forms::line_field(
                "Vault credential",
                Some("Optional. The vault sends it to this address alone; agents never see it."),
                &self.credential,
                cx,
            ))
    }
}

impl Form for ServerForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let written = |field| !forms::written(field, cx).is_empty();
        let text = forms::whole_text(&self.env, cx);
        let limit = forms::written(&self.seconds, cx);
        forms::lacking([
            (written(&self.name), "a name"),
            (!self.remote || written(&self.url), "an address"),
            (self.remote || written(&self.executable), "a program"),
            (self.remote || written(&self.root), "its folder"),
            (
                self.remote || variables(&text).is_some(),
                "an environment of NAME=value lines",
            ),
            (!self.reads() || self.project.is_some(), "a project"),
            (seconds(&limit).is_some(), "a time limit in seconds"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server(cx) else {
            return;
        };
        let gateway = self.shell.gateway.clone();
        let mut settings = gateway.read(cx).settings().clone();
        let before = self.edits.as_ref().map(|before| &before.name);
        let mut servers = settings.mcp_servers.iter_mut();
        match servers.find(|known| Some(&known.name) == before) {
            Some(known) => *known = server.clone(),
            None => settings.mcp_servers.push(server.clone()),
        }
        let command = Command::SaveSettings(Box::new(settings));
        let handle = window.window_handle();
        forms::save(
            self,
            &gateway,
            "Saving the server",
            command,
            window,
            cx,
            move |form, _, cx| {
                // It is off at first: its details have the switch, and its
                // tools once it is connected.
                let shell = form.shell.clone();
                cx.defer(move |cx| {
                    handle
                        .update(cx, |_, window, cx| {
                            details::open(&shell, server.name, window, cx);
                        })
                        .ok();
                });
            },
        );
    }
}

impl Render for ServerForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let place = ui::segmented(
            "server-place",
            self.remote,
            &[(false, "On the gateway’s computer"), (true, "Over HTTP")],
            move |remote, _, cx| {
                this.update(cx, |form, cx| {
                    form.remote = remote;
                    cx.notify();
                })
                .ok();
            },
            cx,
        );
        let place = div().flex().child(place);
        let fields = if self.remote {
            self.remote(cx)
        } else {
            self.local(cx)
        };
        forms::fields()
            .child(forms::line_field(
                "Name",
                Some("Lowercase letters, digits and hyphens."),
                &self.name,
                cx,
            ))
            .child(forms::field("Where it is", None, place, cx))
            .child(fields)
            .child(forms::line_field(
                "Time limit for a call, in seconds",
                Some("Optional."),
                &self.seconds,
                cx,
            ))
            .child(forms::footer(self, "Save", cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables_are_lines_of_a_name_and_a_value() {
        let value = Id::new_v4().to_string();
        let text = format!("LEVEL={value}\n\n FLAGS = a=b \n");
        let read = variables(&text).unwrap();
        assert_eq!(read["LEVEL"], value);
        assert_eq!(read["FLAGS"], " a=b ");
        assert_eq!(variables(""), Some(BTreeMap::new()));
        assert_eq!(variables("LEVEL"), None);
        assert_eq!(variables("=x"), None);
    }

    #[test]
    fn a_time_limit_is_whole_seconds_or_left_out() {
        assert_eq!(seconds(""), Some(None));
        assert_eq!(seconds("90"), Some(Some(90)));
        for wrong in ["0", "-1", "1.5", "soon"] {
            assert_eq!(seconds(wrong), None, "{wrong}");
        }
    }
}
