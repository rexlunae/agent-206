//! The form that adds or edits an engine.
use super::options::Options;
use super::outside::Outside;
use super::{active, runs_label};
use crate::folders::FolderField;
use crate::forms::{self, Form, Saving};
use crate::pages::Shell;
use crate::ui;
use crate::vault::pick::{self, KeyPick};
use a206_core::joshua::draft::{
    DEVICES, DraftProblem, EXPERT_PLACEMENTS, JoshuaDraft, Runs, next_free_port,
};
use a206_core::{Command, DEFAULT_JOSHUA_N_CTX, JoshuaInstanceConfig, JoshuaInstanceState, Reply};
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Div, Entity, SharedString, Window, div, px};

pub fn open(
    shell: &Shell,
    edits: Option<&JoshuaInstanceConfig>,
    window: &mut Window,
    cx: &mut App,
) {
    let edits = edits.cloned();
    let title = match &edits {
        Some(edits) => format!("Edit {}", edits.name),
        None => "Add an engine".to_owned(),
    };
    let form = cx.new(|cx| EngineForm::new(shell, edits, window, cx));
    forms::open(title, 680., form, window, cx);
}

/// The parts of the form, shown one at a time.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Part {
    Engine,
    Speed,
    Outside,
    Options,
}

struct EngineForm {
    shell: Shell,
    edits: Option<JoshuaInstanceConfig>,
    part: Part,
    runs: Runs,
    name: Entity<InputState>,
    /// The name made from what runs it, until the user writes another.
    suggested: String,
    address: Entity<InputState>,
    remote_port: Entity<InputState>,
    local_port: Entity<InputState>,
    folder: FolderField,
    key: KeyPick,
    /// Whether its models are offered in Chat while it runs.
    chat: bool,
    device: String,
    experts: String,
    window: Entity<InputState>,
    parser: Entity<InputState>,
    workers: Entity<InputState>,
    outside: Entity<Outside>,
    options: Entity<Options>,
    /// Whether it starts, or starts again, once it is saved.
    start: bool,
    saving: Saving,
}

impl EngineForm {
    fn new(
        shell: &Shell,
        edits: Option<JoshuaInstanceConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let from = match &edits {
            Some(edits) => JoshuaDraft::from_config(edits),
            None => {
                let snapshot = &shell.gateway.read(cx).snapshot;
                let port = next_free_port(&snapshot.joshua_instances);
                JoshuaDraft::new(Runs::Embedded, port)
            }
        };
        let gateway = &shell.gateway;
        let options = cx.new(|cx| Options::new(gateway, from.flags, window, cx));
        let outside = cx.new(|cx| Outside::new(shell, from.expose.as_ref(), window, cx));
        cx.observe(&outside, |_, _, cx| cx.notify()).detach();
        cx.observe(&options, |_, _, cx| cx.notify()).detach();
        let mut key = KeyPick::new(&shell.vault, Some(from.credential), window, cx);
        key.title = "Key";
        let folder = FolderField::titled("Models folder", from.models_dir, "~/models", window, cx);
        Self {
            part: Part::Engine,
            runs: from.runs,
            suggested: from.name.clone(),
            name: forms::line(from.name, "Workstation", window, cx),
            address: forms::line(from.ssh_endpoint, "ssh://me@gpu-box", window, cx),
            remote_port: forms::line(from.remote_port, "", window, cx),
            local_port: forms::line(from.local_port, "", window, cx),
            folder,
            key,
            chat: from.auto_register_provider,
            device: from.device,
            experts: from.expert_placement,
            window: forms::line(from.n_ctx, "", window, cx),
            parser: forms::line(from.tool_call_parser, "The model’s own", window, cx),
            workers: forms::line(from.workers, "10.0.0.2:9000, 10.0.0.3:9000", window, cx),
            outside,
            options,
            start: true,
            shell: shell.clone(),
            edits,
            saving: Saving::default(),
        }
    }

    /// The engine that is edited, as it stands now.
    fn now(&self, cx: &App) -> Option<JoshuaInstanceState> {
        let edits = self.edits.as_ref()?;
        super::engine(&self.shell, edits.id, cx)
    }

    /// What is written, without what the way it runs has no use for.
    fn draft(&self, cx: &App) -> JoshuaDraft {
        let embedded = self.runs == Runs::Embedded;
        let written = |field| forms::written(field, cx);
        JoshuaDraft {
            id: self.edits.as_ref().map(|edits| edits.id),
            name: written(&self.name),
            runs: self.runs,
            ssh_endpoint: written(&self.address),
            remote_port: written(&self.remote_port),
            local_port: written(&self.local_port),
            models_dir: self.folder.path(cx).display().to_string(),
            device: self.device.clone(),
            n_ctx: written(&self.window),
            expert_placement: self.experts.clone(),
            tool_call_parser: written(&self.parser),
            workers: if embedded {
                String::new()
            } else {
                written(&self.workers)
            },
            flags: self.options.read(cx).flags.clone(),
            credential: self.key.name(cx).filter(|_| !embedded).unwrap_or_default(),
            auto_register_provider: self.chat,
            // Chosen where it is installed.
            build_backends: self.edits.as_ref().and_then(|e| e.build_backends.clone()),
            expose: self.outside.read(cx).value(cx).filter(|_| embedded),
        }
    }

    /// Whether what is written changes what cannot change under a running
    /// engine.
    fn must_stop(&self, cx: &App) -> bool {
        let Some(engine) = self.now(cx).filter(active) else {
            return false;
        };
        let was = &engine.config;
        self.draft(cx).validate().is_ok_and(|is| {
            is.host != was.host
                || is.embedded != was.embedded
                || is.local_port != was.local_port
                || is.models_dir != was.models_dir
                || is.credential != was.credential
        })
    }

    fn choose(&mut self, runs: Runs, window: &mut Window, cx: &mut Context<Self>) {
        self.runs = runs;
        if self.edits.is_none() && forms::written(&self.name, cx) == self.suggested {
            self.suggested = JoshuaDraft::new(runs, 0).name;
            let name = self.suggested.clone();
            self.name
                .update(cx, |field, cx| field.set_value(name, window, cx));
        }
        cx.notify();
    }

    fn parts(&self) -> Vec<(Part, &'static str)> {
        let mut parts = vec![(Part::Engine, "Engine"), (Part::Speed, "Speed & memory")];
        if self.runs == Runs::Embedded {
            parts.push((Part::Outside, "Other programs"));
        }
        parts.push((Part::Options, "All options"));
        parts
    }

    fn engine(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let ways = [Runs::Embedded, Runs::Process, Runs::Remote];
        let ways = ways.map(|way| (way, runs_label(way).into()));
        let way = ui::choice("Runs", &self.runs, ways.to_vec(), move |way, window, cx| {
            this.update(cx, |form, cx| form.choose(way, window, cx))
                .ok();
        });
        let about = match self.runs {
            Runs::Embedded => "Nothing to install. It starts and stops with the gateway.",
            Runs::Process => "Joshua is installed on the gateway’s computer, and runs beside it.",
            Runs::Remote => "Joshua is installed on that computer, and reached over SSH.",
        };
        let mut fields = forms::fields()
            .child(forms::field(
                "Runs",
                Some(about),
                div().flex().child(way),
                cx,
            ))
            .child(forms::line_field("Name", None, &self.name, cx));
        let remote = self.runs == Runs::Remote;
        if remote {
            fields = fields
                .child(forms::line_field(
                    "SSH address",
                    Some("The gateway’s computer must know its host key already."),
                    &self.address,
                    cx,
                ))
                .child(forms::line_field("Port there", None, &self.remote_port, cx));
        }
        let hint = "The GGUF files in it are the models this engine offers.";
        fields = fields.child(if remote {
            forms::line_field("Models folder", Some(hint), &self.folder.written, cx)
        } else {
            let gateway = &self.shell.gateway;
            self.folder
                .field(hint, gateway, |form: &mut Self| &mut form.folder, cx)
        });
        fields = fields.child(forms::line_field(
            "Port on the gateway’s computer",
            Some("Only that computer can reach it."),
            &self.local_port,
            cx,
        ));
        if self.runs != Runs::Embedded {
            let port = forms::written(&self.local_port, cx);
            let key = pick::For {
                origin: pick::origin(&format!("http://127.0.0.1:{port}")),
                also: None,
                label: "Joshua",
                optional: true,
            };
            let field = self.key.field(|form: &mut Self| &mut form.key, &key, cx);
            fields = fields.child(field);
        }
        fields.child(ui::check(
            "Offer its models in Chat while it runs",
            self.chat,
            cx.listener(|form, on: &bool, _, cx| {
                form.chat = *on;
                cx.notify();
            }),
        ))
    }

    /// A choice of one of `offered` words for a flag.
    fn words(
        &self,
        label: &'static str,
        hint: Option<&'static str>,
        offered: &'static [(&'static str, &'static str)],
        at: fn(&mut Self) -> &mut String,
        current: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let this = cx.entity().downgrade();
        let mut options: Vec<(String, SharedString)> = offered
            .iter()
            .map(|(value, label)| ((*value).to_owned(), (*label).into()))
            .collect();
        // One set elsewhere to something not offered here stays.
        if offered.iter().all(|(value, _)| *value != current) {
            options.push((current.to_owned(), current.to_owned().into()));
        }
        let menu = ui::choice(label, &current.to_owned(), options, move |value, _, cx| {
            this.update(cx, |form, cx| {
                *at(form) = value;
                cx.notify();
            })
            .ok();
        });
        forms::field(label, hint, div().flex().child(menu), cx)
    }

    fn speed(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        self.window.update(cx, |field, cx| {
            field.set_placeholder(DEFAULT_JOSHUA_N_CTX.to_string(), window, cx);
        });
        let mut fields = forms::fields()
            .child(self.words(
                "Runs models on",
                None,
                DEVICES,
                |form| &mut form.device,
                &self.device,
                cx,
            ))
            .child(forms::line_field(
                "Context window",
                Some("In tokens, for a model that is loaded without one of its own."),
                &self.window,
                cx,
            ))
            .child(self.words(
                "Keep experts on",
                Some(
                    "For mixture-of-experts models. In memory, one larger than the GPU still runs. On the GPU, it is faster.",
                ),
                EXPERT_PLACEMENTS,
                |form| &mut form.experts,
                &self.experts,
                cx,
            ))
            .child(forms::line_field(
                "Tool-call format",
                Some("Only when the model’s calls are not understood."),
                &self.parser,
                cx,
            ));
        if self.runs != Runs::Embedded {
            fields = fields.child(forms::line_field(
                "Other computers that share the work",
                Some("Their addresses and ports, separated by commas."),
                &self.workers,
                cx,
            ));
        }
        fields
    }

    /// Start it once it is saved, or start it again with what changed.
    fn begin(&self, config: &JoshuaInstanceConfig, was_active: bool, cx: &mut Context<Self>) {
        let id = config.id;
        let shell = self.shell.clone();
        if was_active {
            let command = Command::RestartJoshuaInstance { id };
            shell.send("Restarting the engine", command, cx);
            return;
        }
        let start = Command::StartJoshuaInstance { id };
        if config.embedded {
            shell.send("Starting the engine", start, cx);
            return;
        }
        // Only what is installed there can start; the page says when it is
        // not.
        self.shell.gateway.update(cx, |gateway, cx| {
            let look = Command::RefreshJoshuaInstance { id };
            gateway.call(
                "Checking the engine",
                look,
                cx,
                move |gateway, result, cx| {
                    if let Ok(Reply::JoshuaInstance(engine)) = result
                        && engine.installed_version.is_some()
                        && !engine.run_state.is_running()
                    {
                        gateway.send("Starting the engine", start, cx);
                    }
                },
            );
        });
    }
}

fn needs(problem: DraftProblem) -> &'static str {
    match problem {
        DraftProblem::Name => "a name",
        DraftProblem::LocalPort => "a port from 1025 to 65535",
        DraftProblem::SshEndpoint => "an SSH address",
        DraftProblem::RemotePort => "a port there from 1025 to 65535",
        DraftProblem::ModelsDir => "a models folder, without ..",
        DraftProblem::ContextLength => "a context window in tokens, or none",
        DraftProblem::EmbeddedCredential => "no key",
        DraftProblem::EmbeddedWorkers => "no other computers",
        DraftProblem::Exposure => "how other programs reach it",
    }
}

impl Form for EngineForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        if let Err(problem) = self.draft(cx).validate() {
            let lacks = self.outside.read(cx).lacks(cx);
            let lacks = lacks.filter(|_| problem == DraftProblem::Exposure);
            return vec![lacks.unwrap_or(needs(problem))];
        }
        forms::lacking([(!self.must_stop(cx), "the engine stopped first")])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(config) = self.draft(cx).validate() else {
            return;
        };
        let was_active = self.now(cx).is_some_and(|engine| active(&engine));
        let begins = self.start && (was_active || self.edits.is_none());
        let gateway = self.shell.gateway.clone();
        let command = Command::SaveJoshuaInstance {
            config: config.clone(),
        };
        let doing = "Saving the engine";
        forms::save(
            self,
            &gateway,
            doing,
            command,
            window,
            cx,
            move |form, _, cx| {
                if begins {
                    form.begin(&config, was_active, cx);
                }
            },
        );
    }
}

impl Render for EngineForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let embedded = self.runs == Runs::Embedded;
        if self.part == Part::Outside && !embedded {
            self.part = Part::Engine;
        }
        self.options
            .update(cx, |options, _| options.embedded = embedded);
        let this = cx.entity().downgrade();
        let parts = ui::segmented(
            "engine-part",
            self.part,
            &self.parts(),
            move |part, _, cx| {
                this.update(cx, |form, cx| {
                    form.part = part;
                    cx.notify();
                })
                .ok();
            },
            cx,
        );
        let body: AnyElement = match self.part {
            Part::Engine => self.engine(cx).into_any_element(),
            Part::Speed => self.speed(window, cx).into_any_element(),
            Part::Outside => self.outside.clone().into_any_element(),
            Part::Options => self.options.clone().into_any_element(),
        };
        let running = self.now(cx).is_some_and(|engine| active(&engine));
        let start = match (&self.edits, running) {
            (None, _) => Some("Start it now"),
            (Some(_), true) => Some("Restart it, so that the changes take effect"),
            (Some(_), false) => None,
        };
        let start = start.map(|label| {
            ui::check(
                label,
                self.start,
                cx.listener(|form, on: &bool, _, cx| {
                    form.start = *on;
                    cx.notify();
                }),
            )
        });
        let verb = if self.edits.is_some() { "Save" } else { "Add" };
        // As tall whichever part shows, so that nothing jumps.
        let body = div()
            .id("engine-part-shown")
            .h(px(480.))
            .overflow_y_scroll()
            .child(body);
        forms::fields()
            .child(parts)
            .child(body)
            .children(start)
            .child(forms::footer(self, verb, cx))
    }
}
