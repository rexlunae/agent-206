//! The coding agents of other vendors that can take a conversation over, each
//! a program installed on the gateway's computer.
use super::column;
use super::sign_in as agent_sign_in;
use crate::folders;
use crate::forms::{self, Form, Saving};
use crate::gateway;
use crate::pages::Shell;
use crate::ui;
use a206_core::acp_agents::{ACP_AGENT_PRESETS, AcpAgent, AcpAgentError, AcpAgentPreset};
use a206_core::profiles::id_for;
use a206_core::{
    BackendConfig, CodingBackend, Command, DetectedCodingAgent, ErrorKind, ErrorReport, Reply,
    lines,
};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::component::input::{Input, InputState, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, Entity, PathPromptOptions, SharedString, Window, div,
};
use std::path::{Path, PathBuf};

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
                    open(&shell, start, None, false, window, cx);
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
    let sign_in_button = agent.agent.as_ref().map(|acp| {
        let (shell, acp) = (shell.clone(), acp.clone());
        let ready = shell.gateway.read(cx).ready();
        let id = format!("agent-sign-in-{}", acp.id);
        let marker = format!("sign-in:{}", acp.label);
        ui::apart(
            id.clone(),
            ui::marked(
                marker,
                ui::button(
                    SharedString::from(id),
                    "Sign in",
                    ButtonVariant::Secondary,
                    ready,
                    move |_, window, cx| sign_in(&shell, &acp, true, window, cx),
                ),
            ),
        )
    });
    let local = shell.gateway.read(cx).local;
    let path_missing = local && local_paths_invalid(agent);
    let missing_pill = path_missing.then(|| {
        ui::marked(
            format!("missing:{}", name(agent)),
            ui::status_pill("Path missing", ui::Tone::Warning, cx),
        )
    });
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
        .children(missing_pill)
        .child(ui::small(models, cx).w(super::SHORT).flex_none().truncate())
        .children(sign_in_button)
        .child(more(shell, agent, cx))
        .on_click(move |_: &ClickEvent, window, cx| {
            open(
                &opened,
                Start::of(&edited),
                Some(&edited),
                false,
                window,
                cx,
            );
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
            open(
                &editing,
                Start::of(&edited),
                Some(&edited),
                false,
                window,
                cx,
            );
        }));
        let menu = match &agent.agent {
            None => menu,
            Some(agent) => {
                let (shell, agent) = (shell.clone(), agent.clone());
                menu.item(
                    ui::menu_item("Sign in…")
                        .on_click(move |_, window, cx| sign_in(&shell, &agent, true, window, cx)),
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

/// Sign in to `agent` via its vendor's own sandboxed flow through the gateway.
fn sign_in(shell: &Shell, agent: &AcpAgent, auto_start: bool, window: &mut Window, cx: &mut App) {
    agent_sign_in::open(shell, agent, auto_start, window, cx);
}

/// Open the edit form for an existing configured coding agent, optionally
/// triggering host detection immediately to repair a missing saved path.
pub(super) fn open_edit(
    shell: &Shell,
    backend: &BackendConfig,
    auto_detect: bool,
    window: &mut Window,
    cx: &mut App,
) {
    open(
        shell,
        Start::of(backend),
        Some(backend),
        auto_detect,
        window,
        cx,
    );
}

fn open(
    shell: &Shell,
    start: Start,
    edits: Option<&BackendConfig>,
    auto_detect: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let edits = edits.cloned();
    let title = match (&edits, start) {
        (Some(edits), _) => format!("Edit {}", name(edits)),
        (None, Start::Other) => "Set up another ACP agent".to_owned(),
        (None, start) => format!("Set up {}", start.name()),
    };
    let form = cx.new(|cx| AgentForm::new(shell, start, edits, auto_detect, window, cx));
    forms::open(title, 560., form, window, cx);
}

struct AgentForm {
    shell: Shell,
    start: Start,
    edits: Option<BackendConfig>,
    program: Entity<InputState>,
    folder: Entity<InputState>,
    script: Entity<InputState>,
    /// The latest auto-filled paths (program, folder, script) from defaults,
    /// host detection, or picking a program, so subsequent automatic updates
    /// can replace untouched auto-filled values without overwriting user edits
    /// or saved configuration.
    auto_filled: (String, String, String),
    /// Untouched broken saved paths (program, folder, script) eligible to be
    /// replaced by automatic host detection (`apply_detected`) during repair,
    /// kept separate from `auto_filled` so manual file picking preserves a
    /// valid saved folder and adapter script.
    detect_replaceable: (String, String, String),
    /// Whether it gets the program folders of Commands & git.
    folders: bool,
    own: Own,
    /// Whether what an agent with its own sign-in runs with is shown.
    more: bool,
    /// Whether the form opened on an existing agent whose saved paths are
    /// missing or failed at run time, so automatic detection should replace
    /// the untouched broken paths.
    repairing_missing: bool,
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
        auto_detect: bool,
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
        let local = shell.gateway.read(cx).local;
        let local_home = local
            .then(|| std::env::var_os("HOME").map(PathBuf::from))
            .flatten();
        // Only pre-fill default paths when they actually exist on a local host;
        // otherwise keep fields empty with placeholders and let host detection
        // (`Command::DetectCodingAgent`) populate real installed paths.
        let verified_defaults = if local {
            existing_default_paths(start, local_home.as_deref())
        } else {
            Default::default()
        };
        let (program, folder, script, folders) = match &edits {
            Some(edits) => (
                edits.executable.clone(),
                edits.runtime_root.clone(),
                edits.adapter_script.clone().unwrap_or_default(),
                edits.program_directories,
            ),
            None => (
                verified_defaults.0.clone(),
                verified_defaults.1.clone(),
                verified_defaults.2.clone(),
                false,
            ),
        };
        let (program_placeholder, folder_placeholder, script_placeholder) =
            path_placeholders(start, local_home.as_deref());
        let repairing_missing = edits
            .as_ref()
            .is_some_and(|edited| auto_detect || (local && local_paths_invalid(edited)));
        let should_detect =
            !matches!(start, Start::Other) && (edits.is_none() || repairing_missing);
        let auto_filled = if edits.is_some() {
            Default::default()
        } else {
            verified_defaults
        };
        let detect_replaceable = if should_detect && repairing_missing {
            (program.clone(), folder.clone(), script.clone())
        } else {
            Default::default()
        };
        let mut form = Self {
            shell: shell.clone(),
            program: forms::line(program, program_placeholder, window, cx),
            folder: forms::line(folder, folder_placeholder, window, cx),
            script: forms::line(script, script_placeholder, window, cx),
            auto_filled,
            detect_replaceable,
            folders,
            own: Own::new(own, window, cx),
            more: matches!(start, Start::Other),
            repairing_missing,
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
                    tracked: &mut String,
                    replaceable: &mut String,
                    value: Option<String>,
                    applied: &mut bool,
                    window: &mut Window,
                    cx: &mut Context<Self>| {
            let Some(value) = value else { return };
            let current = forms::written(field, cx);
            let untouched_repair = !replaceable.is_empty() && current == *replaceable;
            if overwrite || current.is_empty() || current == *tracked || untouched_repair {
                field.update(cx, |state, cx| state.set_value(value.clone(), window, cx));
                *tracked = value;
                replaceable.clear();
                *applied = true;
            }
        };
        fill(
            &self.program,
            &mut self.auto_filled.0,
            &mut self.detect_replaceable.0,
            found.executable,
            &mut applied,
            window,
            cx,
        );
        fill(
            &self.folder,
            &mut self.auto_filled.1,
            &mut self.detect_replaceable.1,
            found.runtime_root,
            &mut applied,
            window,
            cx,
        );
        if let Some(script) = found.adapter_script {
            fill(
                &self.script,
                &mut self.auto_filled.2,
                &mut self.detect_replaceable.2,
                Some(script),
                &mut applied,
                window,
                cx,
            );
        } else if applied {
            let current = forms::written(&self.script, cx);
            let untouched_repair =
                !self.detect_replaceable.2.is_empty() && current == self.detect_replaceable.2;
            if overwrite || current == self.auto_filled.2 || untouched_repair {
                self.script
                    .update(cx, |state, cx| state.set_value("", window, cx));
                self.auto_filled.2.clear();
                self.detect_replaceable.2.clear();
            }
        }
        self.detected_note = if applied {
            Some(if self.repairing_missing && !overwrite {
                "Saved path was missing; detected installed paths on the gateway host. Save to apply."
                    .to_owned()
            } else {
                "Detected installed paths on the gateway host.".to_owned()
            })
        } else {
            let detail = found.note.unwrap_or_else(|| {
                format!(
                    "{} was not found on the gateway host. Install it or choose its installed executable below.",
                    self.start.name()
                )
            });
            Some(if self.repairing_missing {
                format!("The saved path is missing on the gateway host. {detail}")
            } else {
                detail
            })
        };
    }

    /// Open a native file picker for either the Program (`for_program = true`)
    /// or Script (`for_program = false`) field on a local gateway.
    fn pick_file(&mut self, for_program: bool, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = if for_program {
            "Choose program"
        } else {
            "Choose script"
        };
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = picked.await;
            this.update_in(cx, |form, window, cx| match picked {
                Ok(Ok(Some(paths))) => {
                    let Some(path) = paths.into_iter().next() else {
                        return;
                    };
                    form.apply_picked_file(for_program, path, window, cx);
                }
                Ok(Err(error)) => {
                    tracing::warn!(%error, "the system file picker did not open");
                    form.saving.failure = Some(ErrorReport::new(
                        ErrorKind::Unavailable,
                        "the system’s file picker did not open; enter the path instead",
                    ));
                    cx.notify();
                }
                Ok(Ok(None)) | Err(_) => {}
            })
            .ok();
        })
        .detach();
    }

    fn apply_picked_file(
        &mut self,
        for_program: bool,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Verify the picked path resolves (catching broken symlinks)
        // while keeping the user's picked path intact so upgrades
        // behind a stable symlink continue working.
        let resolved = match std::fs::canonicalize(&path) {
            Ok(resolved) => resolved,
            Err(error) => {
                self.saving.failure = Some(ErrorReport::new(
                    ErrorKind::InvalidRequest,
                    format!("could not resolve {}: {error}", path.display()),
                ));
                cx.notify();
                return;
            }
        };
        self.saving.failure = None;
        if for_program {
            let current_folder = forms::written(&self.folder, cx);
            let current_script = forms::written(&self.script, cx);
            let untouched_saved_folder = self.repairing_missing
                && self.edits.as_ref().is_some_and(|e| {
                    !e.runtime_root.is_empty() && e.runtime_root == current_folder
                });
            let untouched_saved_script = self.repairing_missing
                && self.edits.as_ref().is_some_and(|e| {
                    e.adapter_script
                        .as_deref()
                        .is_some_and(|s| !s.is_empty() && s == current_script)
                });
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let shared = env_shared_user_dirs();
            let preserve_folder =
                if current_folder.is_empty() || current_folder == self.auto_filled.1 {
                    false
                } else if untouched_saved_folder {
                    let saved_dir = Path::new(&current_folder);
                    let fits_saved =
                        saved_dir.is_dir() && path_within_folder(&resolved, saved_dir, true);
                    if fits_saved {
                        // Keep the saved folder unless an untouched saved
                        // adapter is missing there and the inferred release
                        // folder supplies a valid matching adapter.
                        let inferred_has_adapter = untouched_saved_script
                            && !Path::new(&current_script).is_file()
                            && Path::new(&current_script)
                                .strip_prefix(saved_dir)
                                .ok()
                                .is_some_and(|rel| {
                                    picked_program_and_root(
                                        &path,
                                        &resolved,
                                        None,
                                        home.as_deref(),
                                        &shared,
                                    )
                                    .1
                                    .is_some_and(|candidate| candidate.join(rel).is_file())
                                });
                        !inferred_has_adapter
                    } else {
                        // Allow inferring a new folder unless a manually edited
                        // script still lives inside the untouched saved folder.
                        !current_script.is_empty()
                            && !untouched_saved_script
                            && saved_dir.is_dir()
                            && Path::new(&current_script).is_file()
                            && path_within_folder(Path::new(&current_script), saved_dir, true)
                    }
                } else {
                    // Always preserve folders the user explicitly entered in this dialog.
                    true
                };
            let explicit_folder = preserve_folder.then(|| PathBuf::from(&current_folder));
            let (program_path, suggested_root) = picked_program_and_root(
                &path,
                &resolved,
                explicit_folder.as_deref(),
                home.as_deref(),
                &shared,
            );
            self.program.update(cx, |state, cx| {
                state.set_value(program_path.display().to_string(), window, cx);
            });
            if let Some(root) = suggested_root {
                let old_root = if !current_folder.is_empty() {
                    PathBuf::from(&current_folder)
                } else {
                    PathBuf::from(&self.auto_filled.1)
                };
                let root_shown = root.display().to_string();
                self.folder.update(cx, |state, cx| {
                    state.set_value(root_shown.clone(), window, cx);
                });
                self.auto_filled.1 = root_shown;
                self.reconcile_script(&old_root, &root, untouched_saved_script, window, cx);
            }
        } else {
            let current_folder = forms::written(&self.folder, cx);
            let script_path = if !current_folder.is_empty()
                && picked_lives_in_folder(&path, &resolved, Path::new(&current_folder))
            {
                &path
            } else {
                &resolved
            };
            self.script.update(cx, |state, cx| {
                state.set_value(script_path.display().to_string(), window, cx);
            });
        }
        cx.notify();
    }

    /// When an auto-filled or repaired folder changes from `old_root` to
    /// `new_root`, keep an untouched auto-filled script aligned (or clear it if
    /// absent), and relocate an untouched saved script when the matching
    /// relative file exists under `new_root` (without silently clearing saved
    /// scripts that are not found there).
    fn reconcile_script(
        &mut self,
        old_root: &Path,
        new_root: &Path,
        untouched_saved_script: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = forms::written(&self.script, cx);
        if current.is_empty() {
            return;
        }
        let is_auto = current == self.auto_filled.2;
        if !is_auto && !untouched_saved_script {
            return;
        }
        let relocated = Path::new(&current)
            .strip_prefix(old_root)
            .ok()
            .map(|rel| new_root.join(rel))
            .filter(|candidate| candidate.is_file())
            .map(|candidate| candidate.display().to_string());
        if let Some(next) = relocated {
            self.script
                .update(cx, |state, cx| state.set_value(next.clone(), window, cx));
            if is_auto {
                self.auto_filled.2 = next;
            }
        } else if is_auto {
            self.script
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.auto_filled.2.clear();
        }
    }

    /// Open the directory picker (native on local gateway, gateway browser over SSH).
    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = forms::written(&self.folder, cx);
        let start = (!current.is_empty()).then(|| PathBuf::from(current));
        let this = cx.entity().downgrade();
        folders::choose(
            &self.shell.gateway,
            start,
            window,
            cx,
            move |folder, window, cx| {
                let shown = folder.display().to_string();
                if let Ok(field) = this.update(cx, |form, _| form.folder.clone()) {
                    field.update(cx, |state, cx| state.set_value(shown, window, cx));
                }
            },
        );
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

/// Standard system installation prefix on this platform.
fn system_prefix() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "/opt/homebrew"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "/usr/local"
    }
}

/// Whether `path` exists as an executable regular file on this computer.
fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Whether a configured backend's saved paths are missing or do not match the
/// sandbox containment invariant on the local gateway host.
fn local_paths_invalid(agent: &BackendConfig) -> bool {
    let exe = Path::new(&agent.executable);
    let root = Path::new(&agent.runtime_root);
    if !is_executable_file(exe) || !root.is_dir() || !path_within_folder(exe, root, true) {
        return true;
    }
    agent.adapter_script.as_deref().is_some_and(|script| {
        let script = Path::new(script);
        !script.is_file() || !path_within_folder(script, root, true)
    })
}

/// Default paths for `start` only when they actually exist on this computer
/// and satisfy canonical containment, so the form never pre-fills a
/// non-existent guessed binary or a cross-tree symlink with a mismatched root.
fn existing_default_paths(start: Start, home: Option<&Path>) -> (String, String, String) {
    let (program, folder, script) = default_paths(start, home);
    if program.is_empty() || folder.is_empty() {
        return Default::default();
    }
    let exe_path = Path::new(&program);
    let folder_path = Path::new(&folder);
    let program_ok =
        is_executable_file(exe_path) && path_within_folder(exe_path, folder_path, true);
    let folder_ok = folder_path.is_dir();
    let script_ok = script.is_empty()
        || (Path::new(&script).is_file()
            && path_within_folder(Path::new(&script), folder_path, true));
    if program_ok && folder_ok && script_ok {
        (program, folder, script)
    } else {
        Default::default()
    }
}

/// Candidate example paths based on where each tool is usually installed.
/// Used as placeholders and checked on disk before pre-filling.
fn default_paths(start: Start, home: Option<&Path>) -> (String, String, String) {
    let prefix = system_prefix();
    match start {
        Start::OnProviders(CodingBackend::Codex) => (
            format!("{prefix}/bin/codex"),
            prefix.to_owned(),
            String::new(),
        ),
        Start::OnProviders(CodingBackend::ClaudeAgent) => (
            format!("{prefix}/bin/node"),
            prefix.to_owned(),
            format!(
                "{prefix}/lib/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js"
            ),
        ),
        Start::OnProviders(CodingBackend::Native | CodingBackend::Acp) | Start::Other => {
            Default::default()
        }
        Start::Known(preset) => match preset.id {
            "claude-code" => (
                format!("{prefix}/bin/node"),
                prefix.to_owned(),
                format!(
                    "{prefix}/lib/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js"
                ),
            ),
            "codex" => (
                format!("{prefix}/bin/codex-acp"),
                prefix.to_owned(),
                String::new(),
            ),
            "gemini" => (
                format!("{prefix}/bin/node"),
                prefix.to_owned(),
                format!("{prefix}/lib/node_modules/@google/gemini-cli/dist/index.js"),
            ),
            "antigravity" => match home {
                Some(home) => {
                    let root = home.join(".local/bin");
                    (
                        root.join("agy").display().to_string(),
                        root.display().to_string(),
                        String::new(),
                    )
                }
                None => (
                    format!("{prefix}/bin/agy"),
                    prefix.to_owned(),
                    String::new(),
                ),
            },
            "copilot" => (
                format!("{prefix}/bin/copilot"),
                prefix.to_owned(),
                String::new(),
            ),
            "cline" => (
                format!("{prefix}/bin/node"),
                prefix.to_owned(),
                format!("{prefix}/lib/node_modules/cline/dist/index.js"),
            ),
            "opencode" => match home {
                Some(home) => {
                    let root = home.join(".opencode");
                    (
                        root.join("bin/opencode").display().to_string(),
                        root.display().to_string(),
                        String::new(),
                    )
                }
                None => (
                    format!("{prefix}/bin/opencode"),
                    prefix.to_owned(),
                    String::new(),
                ),
            },
            _ => (
                format!("{prefix}/bin/{}", preset.program),
                prefix.to_owned(),
                String::new(),
            ),
        },
    }
}

/// Realistic path placeholders when a field is cleared or for custom agents.
fn path_placeholders(start: Start, home: Option<&Path>) -> (String, String, String) {
    let prefix = system_prefix();
    let defaults = default_paths(start, home);
    if !defaults.0.is_empty() {
        let script = if defaults.2.is_empty() {
            format!("{prefix}/lib/node_modules/.../dist/index.js")
        } else {
            defaults.2
        };
        return (defaults.0, defaults.1, script);
    }
    (
        format!("{prefix}/bin/agent"),
        prefix.to_owned(),
        format!("{prefix}/lib/node_modules/agent/dist/index.js"),
    )
}

fn env_shared_user_dirs() -> Vec<PathBuf> {
    [
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
    ]
    .into_iter()
    .filter_map(std::env::var_os)
    .map(PathBuf::from)
    .filter(|path| path.is_absolute())
    .map(|path| std::fs::canonicalize(&path).unwrap_or(path))
    .collect()
}

/// Suggest a safe installation folder for a picked executable without exposing
/// `$HOME`, `~/.local`, custom XDG user directories, or broad system directories
/// like `/` or `/usr`.
fn suggested_root_for_file(
    file: &Path,
    home: Option<&Path>,
    shared_user_dirs: &[PathBuf],
) -> Option<PathBuf> {
    let parent = file.parent()?;
    let unsafe_root = |dir: &Path| {
        matches!(
            dir.to_str(),
            Some("/" | "/usr" | "/opt" | "/var" | "/etc" | "/home" | "/Users")
        ) || shared_user_dirs
            .iter()
            .any(|shared| shared.starts_with(dir))
            || home.is_some_and(|home| {
                home.starts_with(dir)
                    || [
                        ".local",
                        ".local/share",
                        ".local/state",
                        ".config",
                        ".cache",
                        "Library",
                        "Library/Application Support",
                    ]
                    .iter()
                    .any(|rel| home.join(rel).starts_with(dir))
            })
    };
    if parent.file_name().is_some_and(|name| name == "bin")
        && let Some(prefix) = parent.parent()
        && !unsafe_root(prefix)
    {
        return Some(prefix.to_path_buf());
    }
    (!unsafe_root(parent)).then(|| parent.to_path_buf())
}

/// Whether both the picked file's containing directory (resolving folder
/// aliases without following the final symlink) and its resolved target live
/// inside `folder`'s canonical location.
fn picked_lives_in_folder(picked: &Path, resolved: &Path, folder: &Path) -> bool {
    let canonical_folder = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    let parent_in_folder = picked.parent().is_some_and(|parent| {
        let canonical_parent =
            std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        canonical_parent.starts_with(&canonical_folder)
    });
    parent_in_folder && resolved.starts_with(&canonical_folder)
}

/// Decide the program path and (when auto-filling) installation folder to fill
/// from a locally picked file and its canonicalized target.
///
/// Preserves a stable symlink when its own safe root (or an explicit folder)
/// covers both the symlink and its target, so upgrades behind the link keep
/// working. When inference must fall back to a target-specific root for a
/// cross-tree symlink, pairs that root with the resolved target path so the
/// saved program and folder stay consistent even if the external link moves.
fn picked_program_and_root(
    picked: &Path,
    resolved: &Path,
    explicit_folder: Option<&Path>,
    home: Option<&Path>,
    shared_user_dirs: &[PathBuf],
) -> (PathBuf, Option<PathBuf>) {
    if let Some(folder) = explicit_folder {
        return if picked_lives_in_folder(picked, resolved, folder) {
            (picked.to_path_buf(), None)
        } else {
            (resolved.to_path_buf(), None)
        };
    }
    if let Some(root) = suggested_root_for_file(picked, home, shared_user_dirs)
        && picked_lives_in_folder(picked, resolved, &root)
    {
        return (picked.to_path_buf(), Some(root));
    }
    let canonical_home = home.map(|h| std::fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf()));
    let root = suggested_root_for_file(resolved, canonical_home.as_deref(), shared_user_dirs);
    (resolved.to_path_buf(), root)
}

/// Check whether `file` is inside `folder`, matching `Process::launch`'s
/// canonicalized containment check when both paths exist locally and falling
/// back to lexical containment otherwise.
fn path_within_folder(file: &Path, folder: &Path, local: bool) -> bool {
    if local
        && let (Ok(canonical_file), Ok(canonical_folder)) =
            (std::fs::canonicalize(file), std::fs::canonicalize(folder))
    {
        return canonical_file.starts_with(&canonical_folder);
    }
    file.starts_with(folder)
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
        let program = forms::written(&self.program, cx);
        let folder = forms::written(&self.folder, cx);
        let script = forms::written(&self.script, cx);
        let scripted = match self.kind() {
            CodingBackend::ClaudeAgent => whole_path(&script),
            CodingBackend::Acp => script.is_empty() || whole_path(&script),
            CodingBackend::Codex | CodingBackend::Native => true,
        };
        let local = self.shell.gateway.read(cx).local;
        let program_ok = whole_path(&program);
        let folder_ok = whole_path(&folder);
        let program_exists = !local || !program_ok || is_executable_file(Path::new(&program));
        let folder_exists = !local || !folder_ok || Path::new(&folder).is_dir();
        let script_exists =
            !local || script.is_empty() || !whole_path(&script) || Path::new(&script).is_file();
        let program_in_folder = !program_ok
            || !folder_ok
            || path_within_folder(Path::new(&program), Path::new(&folder), local);
        let script_in_folder = script.is_empty()
            || !folder_ok
            || !whole_path(&script)
            || path_within_folder(Path::new(&script), Path::new(&folder), local);
        let mut needs = forms::lacking([
            (program_ok, "the program’s full path"),
            (folder_ok, "its folder’s full path"),
            (scripted, "the script’s full path"),
            (program_exists, "an existing program file"),
            (folder_exists, "an existing installation folder"),
            (script_exists, "an existing script file"),
            (program_in_folder, "the program inside its folder"),
            (script_in_folder, "the script inside its folder"),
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
                            .update(cx, |_, window, cx| {
                                sign_in(&shell, &agent, false, window, cx)
                            })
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
        let local = self.shell.gateway.read(cx).local;
        let program_field = {
            let pick = ui::button(
                "agent-program-file",
                "Choose file…",
                ButtonVariant::Secondary,
                local,
                cx.listener(|form, _, window, cx| form.pick_file(true, window, cx)),
            );
            let control = div()
                .flex()
                .items_center()
                .gap_2()
                .child(ui::filled(
                    "Program",
                    Input::new(&self.program).aria_label("Program"),
                ))
                .child(pick);
            forms::field("Program", Some(program), control, cx)
        };
        let folder_field = {
            let pick = ui::button(
                "agent-folder",
                "Choose folder…",
                ButtonVariant::Secondary,
                true,
                cx.listener(|form, _, window, cx| form.pick_folder(window, cx)),
            );
            let control = div()
                .flex()
                .items_center()
                .gap_2()
                .child(ui::filled(
                    "Folder it is installed in",
                    Input::new(&self.folder).aria_label("Folder it is installed in"),
                ))
                .child(pick);
            forms::field(
                "Folder it is installed in",
                Some("It can read everything there, so not your home or a project."),
                control,
                cx,
            )
        };
        let script_field = script.map(|hint| {
            let pick = ui::button(
                "agent-script-file",
                "Choose script…",
                ButtonVariant::Secondary,
                local,
                cx.listener(|form, _, window, cx| form.pick_file(false, window, cx)),
            );
            let control = div()
                .flex()
                .items_center()
                .gap_2()
                .child(ui::filled(
                    "Script",
                    Input::new(&self.script).aria_label("Script"),
                ))
                .child(pick);
            forms::field("Script", Some(hint), control, cx)
        });
        forms::fields()
            .children(needs.map(|needs| ui::small(needs, cx)))
            .children(vendor.map(|preset| ui::small(preset.terms, cx)))
            .children(status.map(|note| ui::small(note, cx)))
            .child(program_field)
            .child(folder_field)
            .children(script_field)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggested_root_for_file_keeps_dot_local_bin_and_xdg_scoped() {
        let home = Path::new("/home/alice");
        let xdg = vec![PathBuf::from("/data/xdg-share")];
        assert_eq!(
            suggested_root_for_file(Path::new("/home/alice/.local/bin/agy"), Some(home), &xdg),
            Some(PathBuf::from("/home/alice/.local/bin"))
        );
        assert_eq!(
            suggested_root_for_file(Path::new("/data/xdg-share/bin/agy"), Some(home), &xdg),
            Some(PathBuf::from("/data/xdg-share/bin")),
            "must not climb into a custom XDG data directory"
        );
        assert_eq!(
            suggested_root_for_file(Path::new("/opt/codex/bin/codex"), Some(home), &xdg),
            Some(PathBuf::from("/opt/codex"))
        );
        assert_eq!(
            suggested_root_for_file(Path::new("/usr/bin/codex"), Some(home), &xdg),
            Some(PathBuf::from("/usr/bin"))
        );
        assert_eq!(
            suggested_root_for_file(Path::new("/home/alice/agy"), Some(home), &xdg),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn picked_symlink_preserves_stable_root_and_handles_cross_tree_targets() {
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join(format!("a206-coding-test-{}", uuid::Uuid::new_v4()));

        // Internal release symlink: <base>/opt/codex/bin/codex -> ../releases/v1/codex
        let codex_root = base.join("opt/codex");
        let codex_bin = codex_root.join("bin");
        let codex_v1 = codex_root.join("releases/v1");
        let codex_v2 = codex_root.join("releases/v2");
        std::fs::create_dir_all(&codex_bin).unwrap();
        std::fs::create_dir_all(&codex_v1).unwrap();
        std::fs::create_dir_all(&codex_v2).unwrap();
        let v1_target = codex_v1.join("codex");
        let v2_target = codex_v2.join("codex");
        std::fs::write(&v1_target, b"#!/bin/sh\n").unwrap();
        std::fs::write(&v2_target, b"#!/bin/sh\n").unwrap();
        let stable_link = codex_bin.join("codex");
        symlink(&v1_target, &stable_link).unwrap();

        let resolved = std::fs::canonicalize(&stable_link).unwrap();
        let (saved_program, suggested) =
            picked_program_and_root(&stable_link, &resolved, None, None, &[]);
        assert_eq!(saved_program, stable_link);
        assert_eq!(
            suggested.as_deref(),
            Some(codex_root.as_path()),
            "internal symlink should keep the stable install root, not the release directory"
        );
        assert!(path_within_folder(&saved_program, &codex_root, true));

        // Cross-tree symlink: <base>/shim/bin/codex -> <base>/opt/codex/releases/v1/codex
        let shim_bin = base.join("shim/bin");
        std::fs::create_dir_all(&shim_bin).unwrap();
        let cross_link = shim_bin.join("codex");
        symlink(&v1_target, &cross_link).unwrap();

        let cross_resolved = std::fs::canonicalize(&cross_link).unwrap();
        let (cross_program, cross_suggested) =
            picked_program_and_root(&cross_link, &cross_resolved, None, None, &[]);
        let expected_cross_root = std::fs::canonicalize(&codex_v1).unwrap();
        assert_eq!(
            cross_program, cross_resolved,
            "cross-tree fallback must pair the resolved target with the target-specific folder"
        );
        assert_eq!(
            cross_suggested.as_deref(),
            Some(expected_cross_root.as_path()),
            "cross-tree symlink should fall back to a root containing its resolved target"
        );
        assert!(path_within_folder(
            &cross_program,
            &expected_cross_root,
            true
        ));
        assert!(
            !path_within_folder(&cross_link, &base.join("shim"), true),
            "containment must reject a folder that does not contain the symlink target"
        );

        // Explicit folder alias: <base>/opt/codex-alias -> <base>/opt/codex.
        // Picking <base>/opt/codex/bin/codex under the alias must still preserve
        // the stable symlink so retargeting to v2 and removing v1 keeps working.
        let alias_root = base.join("opt/codex-alias");
        symlink(&codex_root, &alias_root).unwrap();
        let (alias_program, alias_suggested) = picked_program_and_root(
            &stable_link,
            &resolved,
            Some(alias_root.as_path()),
            None,
            &[],
        );
        assert_eq!(alias_program, stable_link);
        assert_eq!(alias_suggested, None);
        assert!(picked_lives_in_folder(&stable_link, &resolved, &alias_root));

        // Repoint both symlinks to v2: the internal and aliased configs follow
        // v2, and the cross-tree config remains valid while v1 is present.
        std::fs::remove_file(&stable_link).unwrap();
        symlink(&v2_target, &stable_link).unwrap();
        std::fs::remove_file(&cross_link).unwrap();
        symlink(&v2_target, &cross_link).unwrap();
        assert!(path_within_folder(&saved_program, &codex_root, true));
        assert!(path_within_folder(&alias_program, &alias_root, true));
        assert!(path_within_folder(
            &cross_program,
            &expected_cross_root,
            true
        ));

        // Deleting v1 still leaves the aliased stable symlink valid against v2.
        std::fs::remove_file(&v1_target).unwrap();
        assert!(path_within_folder(&alias_program, &alias_root, true));

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn default_paths_are_valid_for_every_preset() {
        let home = Path::new("/home/alice");
        for start in [
            Start::OnProviders(CodingBackend::Codex),
            Start::OnProviders(CodingBackend::ClaudeAgent),
        ]
        .into_iter()
        .chain(ACP_AGENT_PRESETS.iter().map(Start::Known))
        {
            let (program, folder, script) = default_paths(start, Some(home));
            assert!(whole_path(&program), "{program}");
            assert!(whole_path(&folder), "{folder}");
            assert!(program.starts_with(&folder), "{program} not in {folder}");
            if !script.is_empty() {
                assert!(whole_path(&script), "{script}");
                assert!(script.starts_with(&folder), "{script} not in {folder}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn antigravity_default_path_uses_dot_local_bin_and_ignores_cross_tree_symlink() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let antigravity = ACP_AGENT_PRESETS
            .iter()
            .find(|p| p.id == "antigravity")
            .unwrap();
        let home = Path::new("/home/alice");
        let (program, folder, script) = default_paths(Start::Known(antigravity), Some(home));
        assert_eq!(program, "/home/alice/.local/bin/agy");
        assert_eq!(folder, "/home/alice/.local/bin");
        assert!(script.is_empty());

        let base = std::env::temp_dir().join(format!("a206-agy-default-{}", uuid::Uuid::new_v4()));
        let fake_home = base.join("home");
        let local_bin = fake_home.join(".local/bin");
        let external_bin = base.join("opt/antigravity/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(&external_bin).unwrap();

        // Cross-tree symlink ~/.local/bin/agy -> /opt/antigravity/bin/agy must NOT
        // pre-fill mismatched (~/.local/bin/agy, ~/.local/bin) before Detect runs.
        let external_agy = external_bin.join("agy");
        std::fs::write(&external_agy, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&external_agy, std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&external_agy, local_bin.join("agy")).unwrap();
        assert_eq!(
            existing_default_paths(Start::Known(antigravity), Some(&fake_home)),
            Default::default(),
            "cross-tree symlink must wait for gateway detection to resolve its real root"
        );

        // Direct executable at ~/.local/bin/agy pre-fills cleanly.
        std::fs::remove_file(local_bin.join("agy")).unwrap();
        let direct_agy = local_bin.join("agy");
        std::fs::write(&direct_agy, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&direct_agy, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            existing_default_paths(Start::Known(antigravity), Some(&fake_home)),
            (
                direct_agy.display().to_string(),
                local_bin.display().to_string(),
                String::new(),
            )
        );

        std::fs::remove_dir_all(&base).ok();
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn custom_acp_executable_repair_preserves_saved_folder_and_adapter_script(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use std::os::unix::fs::PermissionsExt;

        let base = std::env::temp_dir().join(format!("a206-custom-acp-{}", uuid::Uuid::new_v4()));
        let kit = base.join("custom-kit");
        let replacement_bin = kit.join("runtime/bin");
        std::fs::create_dir_all(&replacement_bin).unwrap();
        let replacement_node = replacement_bin.join("node");
        std::fs::write(&replacement_node, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&replacement_node, std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let adapter_js = kit.join("adapter.js");
        std::fs::write(&adapter_js, b"console.log('ok');\n").unwrap();

        let missing_node = kit.join("bin/node");
        let custom = BackendConfig {
            kind: CodingBackend::Acp,
            executable: missing_node.display().to_string(),
            runtime_root: kit.display().to_string(),
            adapter_script: Some(adapter_js.display().to_string()),
            program_directories: false,
            agent: Some(AcpAgent {
                id: "custom-node".to_owned(),
                label: "Custom Node".to_owned(),
                args: vec!["--acp".to_owned()],
                login_program: None,
                login_args: Vec::new(),
                hosts: Vec::new(),
            }),
        };

        cx.update(gpui_kit::init);
        let mut sample = crate::sample::Sample::new();
        sample.snapshot.settings.backends.push(custom.clone());
        let gateway = cx.new(|_| {
            let mut gateway = crate::gateway::Gateway::preloaded(
                sample.snapshot,
                std::rc::Rc::new(|command| {
                    matches!(command, Command::SaveSettings(_)).then_some(Reply::Ok)
                }),
            );
            gateway.local = true;
            gateway
        });
        let form_entity: std::rc::Rc<std::cell::RefCell<Option<Entity<AgentForm>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let form_slot = form_entity.clone();
        let gw_for_window = gateway.clone();
        let custom_for_window = custom.clone();
        let window = cx.open_window(
            gpui::size(gpui::px(800.), gpui::px(800.)),
            move |window, cx| {
                let vault = cx.new(|cx| crate::vault::Vault::new(gw_for_window.clone(), cx));
                let shell = Shell {
                    gateway: gw_for_window,
                    vault,
                    workspace: gpui::WeakEntity::new_invalid(),
                };
                let form = cx.new(|cx| {
                    AgentForm::new(
                        &shell,
                        Start::Other,
                        Some(custom_for_window),
                        false,
                        window,
                        cx,
                    )
                });
                *form_slot.borrow_mut() = Some(form.clone());
                gpui_kit::base::Root::new(form, window, cx)
            },
        );
        let cx = gpui::VisualTestContext::from_window(window.into(), cx).into_mut();
        let form = form_entity.borrow().clone().unwrap();
        cx.update(|window, cx| {
            form.update(cx, |form, cx| {
                form.apply_picked_file(true, replacement_node.clone(), window, cx);
                assert!(
                    form.needs(cx).is_empty(),
                    "repaired custom ACP form should be valid: {:?}",
                    form.needs(cx)
                );
                form.submit(window, cx);
            });
        });
        cx.run_until_parked();

        let saved = gateway
            .update(cx, |gw, _| std::mem::take(&mut gw.sent))
            .into_iter()
            .find_map(|command| match command {
                Command::SaveSettings(settings) => Some(*settings),
                _ => None,
            })
            .expect("SaveSettings sent");
        let repaired = saved
            .backends
            .iter()
            .find(|b| b.serves(CodingBackend::Acp, Some("custom-node")))
            .expect("saved custom ACP agent");
        assert_eq!(repaired.executable, replacement_node.display().to_string());
        assert_eq!(repaired.runtime_root, kit.display().to_string());
        assert_eq!(
            repaired.adapter_script.as_deref(),
            Some(adapter_js.to_str().unwrap())
        );

        // Case 2: Old folder still exists, replacement executable lives in a
        // new folder (no adapter script) -> infers new folder so Save works.
        let old_dir = base.join("old-agent");
        let new_dir = base.join("new-agent");
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::create_dir_all(new_dir.join("bin")).unwrap();
        let new_exe = new_dir.join("bin/agent");
        std::fs::write(&new_exe, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&new_exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let old_scriptless = BackendConfig {
            kind: CodingBackend::Acp,
            executable: old_dir.join("bin/agent").display().to_string(),
            runtime_root: old_dir.display().to_string(),
            adapter_script: None,
            program_directories: false,
            agent: Some(AcpAgent {
                id: "old-agent".to_owned(),
                label: "Old Agent".to_owned(),
                args: Vec::new(),
                login_program: None,
                login_args: Vec::new(),
                hosts: Vec::new(),
            }),
        };
        let gw_for_case2 = gateway.clone();
        cx.update(|window, cx| {
            let vault = cx.new(|cx| crate::vault::Vault::new(gw_for_case2.clone(), cx));
            let shell = Shell {
                gateway: gw_for_case2,
                vault,
                workspace: gpui::WeakEntity::new_invalid(),
            };
            let form = cx.new(|cx| {
                AgentForm::new(
                    &shell,
                    Start::Other,
                    Some(old_scriptless.clone()),
                    false,
                    window,
                    cx,
                )
            });
            form.update(cx, |form, cx| {
                form.apply_picked_file(true, new_exe.clone(), window, cx);
                assert!(
                    form.needs(cx).is_empty(),
                    "replacement outside existing old folder should infer new folder: {:?}",
                    form.needs(cx)
                );
                assert_eq!(
                    forms::written(&form.folder, cx),
                    new_dir.display().to_string()
                );
            });
        });

        // Case 3: Entire custom installation moved from moved-old to moved-new
        // with its adapter script -> infers moved-new and relocates the script.
        let moved_old = base.join("moved-old");
        let moved_new = base.join("moved-new");
        std::fs::create_dir_all(moved_new.join("bin")).unwrap();
        let moved_new_node = moved_new.join("bin/node");
        std::fs::write(&moved_new_node, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&moved_new_node, std::fs::Permissions::from_mode(0o755)).unwrap();
        let moved_new_adapter = moved_new.join("adapter.js");
        std::fs::write(&moved_new_adapter, b"console.log('moved');\n").unwrap();
        let moved_cfg = BackendConfig {
            kind: CodingBackend::Acp,
            executable: moved_old.join("bin/node").display().to_string(),
            runtime_root: moved_old.display().to_string(),
            adapter_script: Some(moved_old.join("adapter.js").display().to_string()),
            program_directories: false,
            agent: Some(AcpAgent {
                id: "moved-agent".to_owned(),
                label: "Moved Agent".to_owned(),
                args: Vec::new(),
                login_program: None,
                login_args: Vec::new(),
                hosts: Vec::new(),
            }),
        };
        let gw_for_case3 = gateway.clone();
        cx.update(|window, cx| {
            let vault = cx.new(|cx| crate::vault::Vault::new(gw_for_case3.clone(), cx));
            let shell = Shell {
                gateway: gw_for_case3,
                vault,
                workspace: gpui::WeakEntity::new_invalid(),
            };
            let form = cx.new(|cx| {
                AgentForm::new(
                    &shell,
                    Start::Other,
                    Some(moved_cfg.clone()),
                    false,
                    window,
                    cx,
                )
            });
            form.update(cx, |form, cx| {
                form.apply_picked_file(true, moved_new_node.clone(), window, cx);
                assert!(
                    form.needs(cx).is_empty(),
                    "moved custom installation should infer new folder and relocate script: {:?}",
                    form.needs(cx)
                );
                assert_eq!(
                    forms::written(&form.folder, cx),
                    moved_new.display().to_string()
                );
                assert_eq!(
                    forms::written(&form.script, cx),
                    moved_new_adapter.display().to_string()
                );
            });
        });

        // Case 4: External symlink pointing to a release executable inside the
        // existing saved folder preserves the saved folder and adapter script.
        let sym_root = base.join("sym-agent");
        let sym_release = sym_root.join("releases/v2");
        let ext_bin = base.join("external-bin");
        std::fs::create_dir_all(&sym_release).unwrap();
        std::fs::create_dir_all(&ext_bin).unwrap();
        let sym_target = sym_release.join("agent");
        std::fs::write(&sym_target, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&sym_target, std::fs::Permissions::from_mode(0o755)).unwrap();
        let sym_adapter = sym_root.join("adapter.js");
        std::fs::write(&sym_adapter, b"console.log('sym');\n").unwrap();
        let ext_link = ext_bin.join("agent");
        std::os::unix::fs::symlink(&sym_target, &ext_link).unwrap();
        let sym_cfg = BackendConfig {
            kind: CodingBackend::Acp,
            executable: sym_root.join("releases/v1/agent").display().to_string(),
            runtime_root: sym_root.display().to_string(),
            adapter_script: Some(sym_adapter.display().to_string()),
            program_directories: false,
            agent: Some(AcpAgent {
                id: "sym-agent".to_owned(),
                label: "Sym Agent".to_owned(),
                args: Vec::new(),
                login_program: None,
                login_args: Vec::new(),
                hosts: Vec::new(),
            }),
        };
        let gw_for_case4 = gateway.clone();
        cx.update(|window, cx| {
            let vault = cx.new(|cx| crate::vault::Vault::new(gw_for_case4.clone(), cx));
            let shell = Shell {
                gateway: gw_for_case4,
                vault,
                workspace: gpui::WeakEntity::new_invalid(),
            };
            let form = cx.new(|cx| {
                AgentForm::new(
                    &shell,
                    Start::Other,
                    Some(sym_cfg.clone()),
                    false,
                    window,
                    cx,
                )
            });
            form.update(cx, |form, cx| {
                form.apply_picked_file(true, ext_link.clone(), window, cx);
                assert!(
                    form.needs(cx).is_empty(),
                    "external symlink targeting saved folder must preserve folder and adapter: {:?}",
                    form.needs(cx)
                );
                assert_eq!(
                    forms::written(&form.program, cx),
                    std::fs::canonicalize(&sym_target)
                        .unwrap()
                        .display()
                        .to_string()
                );
                assert_eq!(
                    forms::written(&form.folder, cx),
                    sym_root.display().to_string()
                );
                assert_eq!(
                    forms::written(&form.script, cx),
                    sym_adapter.display().to_string()
                );
            });
        });

        // Case 5: External launcher targets a new release inside the saved
        // folder whose untouched saved adapter moved into the new release ->
        // prefers the inferred release folder so the adapter relocates.
        let acme_releases = base.join("acme/releases");
        let acme_v2 = acme_releases.join("v2");
        let acme_v2_bin = acme_v2.join("bin");
        let launcher_dir = base.join("launcher-bin");
        std::fs::create_dir_all(&acme_v2_bin).unwrap();
        std::fs::create_dir_all(&launcher_dir).unwrap();
        let acme_v2_exe = acme_v2_bin.join("acme");
        std::fs::write(&acme_v2_exe, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&acme_v2_exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let acme_v2_adapter = acme_v2.join("adapter.js");
        std::fs::write(&acme_v2_adapter, b"console.log('v2');\n").unwrap();
        let acme_launcher = launcher_dir.join("acme");
        std::os::unix::fs::symlink(&acme_v2_exe, &acme_launcher).unwrap();
        let acme_cfg = BackendConfig {
            kind: CodingBackend::Acp,
            executable: acme_releases.join("v1/bin/acme").display().to_string(),
            runtime_root: acme_releases.display().to_string(),
            adapter_script: Some(acme_releases.join("adapter.js").display().to_string()),
            program_directories: false,
            agent: Some(AcpAgent {
                id: "acme-agent".to_owned(),
                label: "Acme Agent".to_owned(),
                args: Vec::new(),
                login_program: None,
                login_args: Vec::new(),
                hosts: Vec::new(),
            }),
        };
        let gw_for_case5 = gateway.clone();
        cx.update(|window, cx| {
            let vault = cx.new(|cx| crate::vault::Vault::new(gw_for_case5.clone(), cx));
            let shell = Shell {
                gateway: gw_for_case5,
                vault,
                workspace: gpui::WeakEntity::new_invalid(),
            };
            let form = cx.new(|cx| {
                AgentForm::new(
                    &shell,
                    Start::Other,
                    Some(acme_cfg.clone()),
                    false,
                    window,
                    cx,
                )
            });
            form.update(cx, |form, cx| {
                form.apply_picked_file(true, acme_launcher.clone(), window, cx);
                assert!(
                    form.needs(cx).is_empty(),
                    "inferred release folder with moved adapter must allow saving: {:?}",
                    form.needs(cx)
                );
                assert_eq!(
                    forms::written(&form.folder, cx),
                    std::fs::canonicalize(&acme_v2)
                        .unwrap()
                        .display()
                        .to_string()
                );
                assert_eq!(
                    forms::written(&form.script, cx),
                    std::fs::canonicalize(&acme_v2_adapter)
                        .unwrap()
                        .display()
                        .to_string()
                );
            });
        });

        std::fs::remove_dir_all(&base).ok();
    }
}
