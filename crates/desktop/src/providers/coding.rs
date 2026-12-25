//! The coding agents of other vendors that can take a conversation over, each
//! a program installed on the gateway's computer.
use super::column;
use crate::forms::{self, Form, Saving};
use crate::gateway;
use crate::pages::Shell;
use crate::{terminal, ui};
use a206_core::acp_agents::{ACP_AGENT_PRESETS, AcpAgent, AcpAgentError, AcpAgentPreset};
use a206_core::profiles::id_for;
use a206_core::{BackendConfig, CodingBackend, Command, DetectedCodingAgent, Reply, lines};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, Div, Entity, SharedString, Window, div};
use std::path::Path;

pub fn card(shell: &Shell, cx: &App) -> Div {
    let gateway = shell.gateway.read(cx);
    let agents = &gateway.settings().backends;
    let mut list = div().flex().flex_col();
    if agents.is_empty() {
        list = list.child(ui::muted(
            "None yet. One you installed can answer a conversation in place of Agent 206.",
            cx,
        ));
    }
    for agent in agents {
        list = list.child(row(shell, agent, cx));
    }
    let adding = shell.clone();
    let add = ui::act_menu(
        "Set up an agent…",
        false,
        gateway.ready(),
        cx,
        move |menu, _, cx| {
            let configured = adding.gateway.read(cx).settings().backends.clone();
            let entry = |start: Start| {
                let shell = adding.clone();
                ui::menu_item(start.name()).on_click(move |_, window, cx| {
                    open(&shell, start, None, window, cx);
                })
            };
            let missing = |start: &Start| !configured.iter().any(|known| start.made(known));
            let mut menu = menu.label("With your providers");
            for kind in [CodingBackend::Codex, CodingBackend::ClaudeAgent] {
                let start = Start::OnProviders(kind);
                if missing(&start) {
                    menu = menu.item(entry(start));
                }
            }
            menu = menu.separator().label("With its own sign-in");
            for start in ACP_AGENT_PRESETS.iter().map(Start::Known) {
                if missing(&start) {
                    menu = menu.item(entry(start));
                }
            }
            menu.item(entry(Start::Other))
        },
    );
    ui::card_with("Coding agents", Some(add), list, cx)
}

/// What the setup of an agent starts from.
#[derive(Clone, Copy)]
enum Start {
    /// It answers with the models of a provider here.
    OnProviders(CodingBackend),
    /// It speaks the Agent Client Protocol, under its vendor's own sign-in.
    Known(&'static AcpAgentPreset),
    /// Another agent that speaks the protocol.
    Other,
}

impl Start {
    fn of(agent: &BackendConfig) -> Self {
        match &agent.agent {
            None => Self::OnProviders(agent.kind),
            Some(agent) => AcpAgentPreset::find(&agent.id).map_or(Self::Other, Self::Known),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::OnProviders(kind) => kind.label(),
            Self::Known(preset) => preset.label,
            Self::Other => "Another ACP agent…",
        }
    }

    /// Whether `agent` was set up from this.
    fn made(self, agent: &BackendConfig) -> bool {
        match self {
            Self::OnProviders(kind) => agent.serves(kind, None),
            Self::Known(preset) => agent.serves(CodingBackend::Acp, Some(preset.id)),
            Self::Other => false,
        }
    }
}

fn name(agent: &BackendConfig) -> String {
    match &agent.agent {
        Some(agent) => agent.label.clone(),
        None => agent.kind.label().to_owned(),
    }
}

fn row(shell: &Shell, agent: &BackendConfig, cx: &App) -> impl IntoElement + use<> {
    let (opened, edited) = (shell.clone(), agent.clone());
    let selector = format!("agent:{}", name(agent));
    let models = match agent.agent {
        Some(_) => "Its own sign-in",
        None => "Your providers",
    };
    ui::row(selector.clone(), cx)
        .debug_selector({
            let selector = selector.clone();
            move || selector
        })
        .child(
            Icon::new(
                SharedString::from(format!("{selector}-icon")),
                IconName::Terminal,
            )
            .size(IconSize::Sm)
            .decorative(),
        )
        .child(column().truncate().child(name(agent)))
        .child(column().child(ui::small(agent.executable.clone(), cx).truncate()))
        .child(ui::small(models, cx).w(super::SHORT).flex_none().truncate())
        .child(more(shell, agent, cx))
        .on_click(move |_: &ClickEvent, window, cx| {
            open(&opened, Start::of(&edited), Some(&edited), window, cx);
        })
}

fn more(shell: &Shell, agent: &BackendConfig, cx: &App) -> AnyElement {
    let (shell, agent) = (shell.clone(), agent.clone());
    let ready = shell.gateway.read(cx).ready();
    let name = name(&agent);
    let id = format!("agent-more-{name}");
    let menu = ui::more(format!("more:{name}"), ready, move |menu, _, _| {
        let (editing, edited) = (shell.clone(), agent.clone());
        let (removing, removed) = (shell.clone(), agent.clone());
        let menu = menu.item(ui::menu_item("Edit…").on_click(move |_, window, cx| {
            open(&editing, Start::of(&edited), Some(&edited), window, cx);
        }));
        let menu = match &agent.agent {
            None => menu,
            Some(agent) => {
                let (shell, agent) = (shell.clone(), agent.clone());
                menu.item(
                    ui::menu_item("Sign in…")
                        .on_click(move |_, window, cx| sign_in(&shell, &agent, window, cx)),
                )
            }
        };
        menu.item(ui::menu_item("Remove…").on_click(move |_, window, cx| {
            ask_to_remove(&removing, &removed, window, cx);
        }))
    });
    ui::apart(id, menu)
}

fn ask_to_remove(shell: &Shell, agent: &BackendConfig, window: &mut Window, cx: &mut App) {
    let (gateway, agent) = (shell.gateway.clone(), agent.clone());
    ui::confirm(
        format!("Remove {}?", name(&agent)),
        "Conversations that use it stop answering until you choose something else for them. \
         The program itself stays installed.",
        "Remove",
        window,
        cx,
        move |_, cx| {
            let id = agent.agent.as_ref().map(|agent| agent.id.clone());
            gateway.update(cx, |gateway, cx| {
                let change = |settings: &mut a206_core::Settings| {
                    settings
                        .backends
                        .retain(|known| !known.serves(agent.kind, id.as_deref()));
                };
                gateway.save_settings(change, cx);
            });
        },
    );
}

/// How to sign in to `agent`: its vendor's own way, in a terminal.
fn sign_in(shell: &Shell, agent: &AcpAgent, window: &mut Window, cx: &mut App) {
    let report = shell.gateway.read(cx).report.as_ref();
    let info = report.and_then(|report| report.info.as_ref());
    let command = terminal::command(
        info.map(|info| Path::new(&info.data_dir)),
        &format!("backend login {}", agent.id),
    );
    terminal::show(
        format!("Sign in to {}", agent.label),
        command,
        "It opens the vendor’s own sign-in, which Agent 206 never sees.",
        window,
        cx,
    );
}

fn open(
    shell: &Shell,
    start: Start,
    edits: Option<&BackendConfig>,
    window: &mut Window,
    cx: &mut App,
) {
    let edits = edits.cloned();
    let title = match (&edits, start) {
        (Some(edits), _) => format!("Edit {}", name(edits)),
        (None, Start::Other) => "Set up another ACP agent".to_owned(),
        (None, start) => format!("Set up {}", start.name()),
    };
    let form = cx.new(|cx| AgentForm::new(shell, start, edits, window, cx));
    forms::open(title, 560., form, window, cx);
}

struct AgentForm {
    shell: Shell,
    start: Start,
    edits: Option<BackendConfig>,
    program: Entity<InputState>,
    folder: Entity<InputState>,
    script: Entity<InputState>,
    /// Whether it gets the program folders of Commands & git.
    folders: bool,
    own: Own,
    /// Whether what an agent with its own sign-in runs with is shown.
    more: bool,
    /// Whether the form is currently probing the gateway host for paths.
    detecting: bool,
    /// Short status line from the latest host detection attempt.
    detected_note: Option<String>,
    saving: Saving,
}

/// What only an agent with its own sign-in has.
struct Own {
    label: Entity<InputState>,
    args: Entity<TextareaState>,
    hosts: Entity<TextareaState>,
    login_program: Entity<InputState>,
    login_args: Entity<TextareaState>,
}

impl Own {
    fn new(from: AcpAgent, window: &mut Window, cx: &mut Context<AgentForm>) -> Self {
        Self {
            label: forms::line(from.label, "A name you recognize", window, cx),
            args: forms::text(lines::write(&from.args), 1, window, cx),
            hosts: forms::text(from.hosts.join("\n"), 2, window, cx),
            login_program: forms::line(
                from.login_program.unwrap_or_default(),
                "The agent itself",
                window,
                cx,
            ),
            login_args: forms::text(lines::write(&from.login_args), 1, window, cx),
        }
    }
}

impl AgentForm {
    fn new(
        shell: &Shell,
        start: Start,
        edits: Option<BackendConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let own = edits.as_ref().and_then(|edits| edits.agent.clone());
        let own = own.unwrap_or_else(|| match start {
            Start::Known(preset) => preset.agent(),
            Start::OnProviders(_) | Start::Other => AcpAgent {
                id: String::new(),
                label: String::new(),
                args: Vec::new(),
                login_program: None,
                login_args: Vec::new(),
                hosts: Vec::new(),
            },
        });
        let (program, folder, script, folders) = match &edits {
            Some(edits) => (
                edits.executable.clone(),
                edits.runtime_root.clone(),
                edits.adapter_script.clone().unwrap_or_default(),
                edits.program_directories,
            ),
            None => Default::default(),
        };
        let (program_placeholder, folder_placeholder, script_placeholder) =
            path_placeholders(start);
        let should_detect = edits.is_none() && !matches!(start, Start::Other);
        let mut form = Self {
            shell: shell.clone(),
            program: forms::line(program, program_placeholder, window, cx),
            folder: forms::line(folder, folder_placeholder, window, cx),
            script: forms::line(script, script_placeholder, window, cx),
            folders,
            own: Own::new(own, window, cx),
            more: matches!(start, Start::Other),
            detecting: false,
            detected_note: None,
            start,
            edits,
            saving: Saving::default(),
        };
        if should_detect {
            form.detect(false, window, cx);
        }
        form
    }

    fn detect_target(&self) -> Option<(CodingBackend, Option<String>)> {
        match self.start {
            Start::OnProviders(kind) => Some((kind, None)),
            Start::Known(preset) => Some((CodingBackend::Acp, Some(preset.id.to_owned()))),
            Start::Other => None,
        }
    }

    fn detect(&mut self, overwrite: bool, window: &Window, cx: &mut Context<Self>) {
        if self.detecting {
            return;
        }
        let Some((kind, agent)) = self.detect_target() else {
            return;
        };
        self.detecting = true;
        if overwrite {
            self.detected_note = None;
        }
        let command = Command::DetectCodingAgent { kind, agent };
        gateway::read_in(
            &self.shell.gateway,
            command,
            window,
            cx,
            move |form, result, window, cx| {
                form.detecting = false;
                match result {
                    Ok(Reply::DetectedCodingAgent(found)) => {
                        form.apply_detected(found, overwrite, window, cx);
                    }
                    Ok(_) => {}
                    Err(_) if !overwrite => {}
                    Err(report) => {
                        form.detected_note = Some(format!("Detection failed: {report:#}"));
                    }
                }
            },
        );
        cx.notify();
    }

    fn apply_detected(
        &mut self,
        found: DetectedCodingAgent,
        overwrite: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut applied = false;
        let fill = |field: &Entity<InputState>,
                    value: Option<String>,
                    applied: &mut bool,
                    window: &mut Window,
                    cx: &mut Context<Self>| {
            let Some(value) = value else { return };
            if overwrite || forms::written(field, cx).is_empty() {
                field.update(cx, |state, cx| state.set_value(value, window, cx));
                *applied = true;
            }
        };
        fill(&self.program, found.executable, &mut applied, window, cx);
        fill(&self.folder, found.runtime_root, &mut applied, window, cx);
        if let Some(script) = found.adapter_script {
            fill(&self.script, Some(script), &mut applied, window, cx);
        } else if overwrite && applied {
            self.script
                .update(cx, |state, cx| state.set_value("", window, cx));
        }
        self.detected_note = if applied {
            Some("Detected installed paths on the gateway host.".to_owned())
        } else {
            found.note
        };
    }

    fn kind(&self) -> CodingBackend {
        match self.start {
            Start::OnProviders(kind) => kind,
            Start::Known(_) | Start::Other => CodingBackend::Acp,
        }
    }

    /// The agent with its own sign-in, as written.
    fn agent(&self, cx: &App) -> Option<AcpAgent> {
        let own = &self.own;
        let label = forms::written(&own.label, cx);
        let known = self.edits.as_ref().and_then(|edits| edits.agent.as_ref());
        let id = match (self.start, known) {
            (Start::OnProviders(_), _) => return None,
            (_, Some(known)) => known.id.clone(),
            (Start::Known(preset), None) => preset.id.to_owned(),
            (Start::Other, None) => id_for(&label),
        };
        let login = forms::written(&own.login_program, cx);
        Some(AcpAgent {
            id,
            label,
            args: lines::read(&forms::written_text(&own.args, cx)),
            login_program: (!login.is_empty()).then_some(login),
            login_args: lines::read(&forms::written_text(&own.login_args, cx)),
            hosts: lines::plain(&forms::written_text(&own.hosts, cx)),
        })
    }

    /// Whether another agent has the id this one would get.
    fn taken(&self, agent: &AcpAgent, cx: &App) -> bool {
        let settings = self.shell.gateway.read(cx).settings();
        self.edits.is_none()
            && matches!(self.start, Start::Other)
            && (AcpAgentPreset::find(&agent.id).is_some()
                || settings
                    .backends
                    .iter()
                    .any(|known| known.serves(CodingBackend::Acp, Some(&agent.id))))
    }

    /// What an agent with its own sign-in runs with.
    fn own_fields(&self, cx: &App) -> Div {
        let own = &self.own;
        forms::fields()
            .child(forms::line_field("Name", None, &own.label, cx))
            .child(forms::text_field(
                "Arguments",
                Some("What starts it as an ACP agent, one on each line."),
                &own.args,
                cx,
            ))
            .child(forms::text_field(
                "Websites it may reach",
                Some("One on each line. A dot in front allows the names under it too."),
                &own.hosts,
                cx,
            ))
            .child(forms::line_field(
                "Sign-in program",
                Some("Its file name, when another program beside it signs in."),
                &own.login_program,
                cx,
            ))
            .child(forms::text_field(
                "Sign-in arguments",
                Some("One on each line."),
                &own.login_args,
                cx,
            ))
    }
}

/// Whether `path` names a place whatever folder the gateway runs in.
fn whole_path(path: &str) -> bool {
    path.starts_with('/')
}

/// Realistic path examples tailored to the selected coding agent.
fn path_placeholders(start: Start) -> (String, String, String) {
    match start {
        Start::OnProviders(CodingBackend::Codex) => (
            "/usr/local/bin/codex".to_owned(),
            "/usr/local".to_owned(),
            String::new(),
        ),
        Start::OnProviders(CodingBackend::ClaudeAgent) => (
            "/opt/claude-agent/bin/node".to_owned(),
            "/opt/claude-agent".to_owned(),
            "/opt/claude-agent/lib/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js"
                .to_owned(),
        ),
        Start::OnProviders(CodingBackend::Native | CodingBackend::Acp) | Start::Other => (
            "/opt/agent/bin/agent".to_owned(),
            "/opt/agent".to_owned(),
            "/opt/agent/dist/index.js".to_owned(),
        ),
        Start::Known(preset) => (
            format!("/opt/{}/bin/{}", preset.id, preset.program),
            format!("/opt/{}", preset.id),
            format!("/opt/{}/lib/node_modules/{}/dist/index.js", preset.id, preset.program),
        ),
    }
}

/// What to write instead of what was refused.
fn wanted(error: AcpAgentError) -> &'static str {
    match error {
        AcpAgentError::Label => "a name",
        AcpAgentError::Id => "a shorter name with a letter or digit",
        AcpAgentError::Arguments => "at most 16 short arguments",
        AcpAgentError::Hosts => "websites such as api.example.com",
        AcpAgentError::LoginProgram => "a file name as sign-in program",
    }
}

impl Form for AgentForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let script = forms::written(&self.script, cx);
        let scripted = match self.kind() {
            CodingBackend::ClaudeAgent => whole_path(&script),
            CodingBackend::Acp => script.is_empty() || whole_path(&script),
            CodingBackend::Codex | CodingBackend::Native => true,
        };
        let mut needs = forms::lacking([
            (
                whole_path(&forms::written(&self.program, cx)),
                "the program’s full path",
            ),
            (
                whole_path(&forms::written(&self.folder, cx)),
                "its folder’s full path",
            ),
            (scripted, "the script’s full path"),
        ]);
        if let Some(agent) = self.agent(cx) {
            // An empty name also makes an empty id.
            let wrong = if agent.label.is_empty() {
                Some(AcpAgentError::Label)
            } else {
                agent.validate().err()
            };
            needs.extend(wrong.map(wanted));
            if self.taken(&agent, cx) {
                needs.push("a name no other agent has");
            }
        }
        needs
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let script = forms::written(&self.script, cx);
        let agent = self.agent(cx);
        let config = BackendConfig {
            kind: self.kind(),
            executable: forms::written(&self.program, cx),
            runtime_root: forms::written(&self.folder, cx),
            adapter_script: (self.kind() != CodingBackend::Codex && !script.is_empty())
                .then_some(script),
            program_directories: self.folders,
            agent: agent.clone(),
        };
        let (gateway, edits) = (self.shell.gateway.clone(), self.edits.clone());
        let (shell, handle) = (self.shell.clone(), window.window_handle());
        let new = edits.is_none();
        forms::save_settings(
            self,
            &gateway,
            "Saving the coding agent",
            |settings| forms::put(&mut settings.backends, edits.as_ref(), config),
            window,
            cx,
            move |_, _, cx| {
                // A new one can answer nothing until the user signed in.
                if let Some(agent) = agent.filter(|_| new) {
                    cx.defer(move |cx| {
                        handle
                            .update(cx, |_, window, cx| sign_in(&shell, &agent, window, cx))
                            .ok();
                    });
                }
            },
        );
    }
}

impl Render for AgentForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let kind = self.kind();
        let on_node = "For an npm package, the node in its folder.";
        let program = match kind {
            CodingBackend::ClaudeAgent => "The node in its folder.",
            CodingBackend::Acp => on_node,
            CodingBackend::Codex | CodingBackend::Native => "On the gateway’s computer.",
        };
        let script = match kind {
            CodingBackend::ClaudeAgent => Some("The adapter’s JavaScript file."),
            CodingBackend::Acp => Some("Only for an npm package: its JavaScript file."),
            CodingBackend::Codex | CodingBackend::Native => None,
        };
        let needs = match kind {
            CodingBackend::Codex => Some("It needs a provider with the OpenAI Responses protocol."),
            CodingBackend::ClaudeAgent => {
                Some("It needs a provider with the Anthropic Messages protocol.")
            }
            CodingBackend::Acp | CodingBackend::Native => None,
        };
        let folders = ui::check(
            "Let it use the program folders in Commands & git",
            self.folders,
            cx.listener(|form, on: &bool, _, cx| {
                form.folders = *on;
                cx.notify();
            }),
        );
        let vendor = match self.start {
            Start::Known(preset) => Some(preset),
            Start::OnProviders(_) | Start::Other => None,
        };
        let docs = vendor.map(|preset| {
            ui::button(
                "agent",
                "Its documentation",
                ButtonVariant::Ghost,
                true,
                |_, _, cx| cx.open_url(preset.docs),
            )
        });
        let more = vendor.map(|_| {
            let verb = if self.more {
                "Hide details"
            } else {
                "Name, arguments and websites…"
            };
            ui::button(
                "agent",
                verb,
                ButtonVariant::Ghost,
                true,
                cx.listener(|form, _, _, cx| {
                    form.more = !form.more;
                    cx.notify();
                }),
            )
        });
        let detect = self.detect_target().map(|_| {
            let label = if self.detecting {
                "Detecting…"
            } else {
                "Detect"
            };
            ui::button(
                "agent-detect",
                label,
                ButtonVariant::Ghost,
                !self.detecting && self.shell.gateway.read(cx).ready(),
                cx.listener(|form, _, window, cx| {
                    form.detect(true, window, cx);
                }),
            )
        });
        let status = if self.detecting {
            Some("Checking the gateway host for an installation…".to_owned())
        } else {
            self.detected_note.clone()
        };
        forms::fields()
            .children(needs.map(|needs| ui::small(needs, cx)))
            .children(vendor.map(|preset| ui::small(preset.terms, cx)))
            .children(status.map(|note| ui::small(note, cx)))
            .child(forms::line_field(
                "Program",
                Some(program),
                &self.program,
                cx,
            ))
            .child(forms::line_field(
                "Folder it is installed in",
                Some("It can read everything there, so not your home or a project."),
                &self.folder,
                cx,
            ))
            .children(script.map(|hint| forms::line_field("Script", Some(hint), &self.script, cx)))
            .child(folders)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .children(detect)
                    .children(more)
                    .children(docs),
            )
            .when(self.more, |fields| fields.child(self.own_fields(cx)))
            .child(forms::footer(
                self,
                if self.edits.is_some() {
                    "Save"
                } else {
                    "Set up"
                },
                cx,
            ))
    }
}
