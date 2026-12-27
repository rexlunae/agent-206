//! Slash commands typed in a conversation's composer. Each one is an action
//! the conversation's own controls or the search dialog already offer, or a
//! skill the user approved.
use crate::{
    Capability, CodingBackend, Command, ErrorKind, ErrorReport, JobKind, Mode, ModelInfo, RunState,
    Schedule, Snapshot, Thread, find, schedule::parse_interval, trust, words,
};
use std::collections::BTreeMap;

/// The extension that loads skills for a model.
pub const SKILLS_EXTENSION: &str = "agent206.skills";
/// What a project skill's name starts with, so that it never stands in for
/// one of the profile's.
pub const PROJECT_SKILL: &str = "project:";

/// One command the composer understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    pub name: &'static str,
    pub argument: Argument,
    pub about: &'static str,
}

/// The text that may follow a command's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Argument {
    None,
    Required(&'static str),
    /// May be left out, which means something of its own.
    Optional(&'static str),
}

impl Spec {
    /// What completing to this command puts in the composer.
    pub fn completion(&self) -> String {
        match self.argument {
            Argument::Required(_) | Argument::Optional(_) => format!("/{} ", self.name),
            Argument::None => format!("/{}", self.name),
        }
    }
    pub fn usage(&self) -> String {
        match self.argument {
            Argument::Required(argument) => format!("/{} {argument}", self.name),
            Argument::Optional(argument) => format!("/{} [{argument}]", self.name),
            Argument::None => format!("/{}", self.name),
        }
    }
}

pub const COMMANDS: [Spec; 14] = [
    Spec {
        name: "new",
        argument: Argument::None,
        about: "Start a new conversation",
    },
    Spec {
        name: "rename",
        argument: Argument::Required("title"),
        about: "Rename this conversation",
    },
    Spec {
        name: "clear",
        argument: Argument::None,
        about: "Start over in a new conversation; this one is kept",
    },
    Spec {
        name: "fork",
        argument: Argument::None,
        about: "Continue in a copy of this conversation",
    },
    Spec {
        name: "compact",
        argument: Argument::None,
        about: "Summarize earlier messages, keeping the latest turn",
    },
    Spec {
        name: "stop",
        argument: Argument::None,
        about: "Stop the running response",
    },
    Spec {
        name: "pause",
        argument: Argument::None,
        about: "Pause the running response before its next model round",
    },
    Spec {
        name: "resume",
        argument: Argument::None,
        about: "Let a paused response continue",
    },
    Spec {
        name: "mode",
        argument: Argument::Required("mode"),
        about: "Switch this conversation's agent mode",
    },
    Spec {
        name: "model",
        argument: Argument::Required("model"),
        about: "Choose a connected model by name",
    },
    Spec {
        name: "effort",
        argument: Argument::Optional("level"),
        about: "Set reasoning effort (off for none); alone, the automatic effort",
    },
    Spec {
        name: "attach",
        argument: Argument::Required("path"),
        about: "Attach a file or folder on the gateway's computer; a relative path is in the project",
    },
    Spec {
        name: "in",
        argument: Argument::Required("interval message"),
        about: "Send a message to this conversation once, after an interval such as 30m",
    },
    Spec {
        name: "every",
        argument: Argument::Required("interval message"),
        about: "Send a message to this conversation repeatedly, such as every 24h",
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slash {
    New,
    Rename(String),
    Compact,
    Stop,
    Pause,
    Resume,
    Mode(String),
    Model(String),
    /// `None` is the automatic effort the selector calls Auto.
    Effort(Option<String>),
    /// Attach a path on the gateway's host to the draft; the composer runs
    /// it, since it changes the draft rather than the gateway.
    Attach(String),
    /// Schedule `text` once, `interval` from now.
    In(Timed),
    /// Schedule `text` every `interval`, starting `interval` from now.
    Every(Timed),
    /// Continue in a copy of the conversation.
    Fork,
}

/// A scheduled message: an interval as typed, then the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timed {
    pub interval: String,
    pub text: String,
}

/// What Enter does with a draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Typed {
    /// A command to run instead of sending.
    Run(Slash),
    /// Send this text as a message. Text that only looks like a command, such
    /// as a path, is sent as typed; a leading `//` sends one `/`.
    Send(String),
}

/// What a client's commands may name beside [`COMMANDS`]: the skills a
/// message to `thread` can call for. They are those the user approved for the
/// profile, and with `project:` before them those approved for the project the
/// conversation can read.
pub fn skills(thread: &Thread, snapshot: &Snapshot) -> Vec<String> {
    let loads = |plugin: &crate::PluginSummary| plugin.id == SKILLS_EXTENSION && plugin.enabled;
    if thread.backend != CodingBackend::Native || !snapshot.plugins.iter().any(loads) {
        return vec![];
    }
    let settings = &snapshot.settings;
    let reads = thread
        .grant
        .capabilities
        .contains(&Capability::ReadWorkspace);
    let project = snapshot.projects.iter().find(|project| {
        reads
            && thread.project == Some(project.id)
            && trust::is_project_trusted(&settings.trusted_workspaces, project)
    });
    let of_project = project
        .and_then(|project| settings.enabled_project_skills.get(&project.id))
        .into_iter()
        .flat_map(|skills| skills.keys());
    settings
        .enabled_skills
        .keys()
        .cloned()
        .chain(of_project.map(|name| format!("{PROJECT_SKILL}{name}")))
        // A command of the composer's own goes first.
        .filter(|name| COMMANDS.iter().all(|spec| spec.name != name))
        .collect()
}

/// Reads a trimmed draft, where `skills` are what [`skills`] offers. A known
/// command with a missing or unexpected argument is refused rather than sent
/// as a message; a skill's name sends a message that calls for the skill.
pub fn parse(draft: &str, skills: &[String]) -> Result<Typed, ErrorReport> {
    if let Some(rest) = draft.strip_prefix("//") {
        return Ok(Typed::Send(format!("/{rest}")));
    }
    let Some(rest) = draft.strip_prefix('/') else {
        return Ok(Typed::Send(draft.to_owned()));
    };
    let (name, argument) = match rest.split_once(char::is_whitespace) {
        Some((name, argument)) => (name, argument.trim()),
        None => (rest, ""),
    };
    let Some(spec) = COMMANDS.iter().find(|spec| spec.name == name) else {
        return Ok(Typed::Send(
            match skills.iter().any(|skill| skill == name) {
                true if argument.is_empty() => format!("Use the skill {name}."),
                true => format!("Use the skill {name}.\n\n{argument}"),
                false => draft.to_owned(),
            },
        ));
    };
    match (spec.argument, argument.is_empty()) {
        (Argument::Required(wanted), true) => {
            return Err(refused(&format!("Give the {wanted} after /{}", spec.name)));
        }
        (Argument::None, false) => {
            return Err(refused(&format!(
                "/{} takes no text; send it on its own",
                spec.name
            )));
        }
        _ => {}
    }
    let argument = argument.to_owned();
    let slash = match spec.name {
        "new" | "clear" => Slash::New,
        "fork" => Slash::Fork,
        "rename" => Slash::Rename(argument),
        "compact" => Slash::Compact,
        "stop" => Slash::Stop,
        "pause" => Slash::Pause,
        "resume" => Slash::Resume,
        "mode" => Slash::Mode(argument),
        "model" => Slash::Model(argument),
        "effort" => Slash::Effort((!argument.is_empty()).then_some(argument)),
        "attach" => Slash::Attach(argument),
        "in" | "every" => {
            // The interval is one word, such as `90m` or `1h30m`.
            let Some((interval, text)) = argument.split_once(char::is_whitespace) else {
                return Err(refused(&format!(
                    "Give the message after the interval: /{} 30m message",
                    spec.name
                )));
            };
            let timed = Timed {
                interval: interval.to_owned(),
                text: text.trim().to_owned(),
            };
            if spec.name == "in" {
                Slash::In(timed)
            } else {
                Slash::Every(timed)
            }
        }
        _ => return Ok(Typed::Send(draft.to_owned())),
    };
    Ok(Typed::Run(slash))
}

/// One way to go on with a command being typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// What the composer holds once this is chosen.
    pub text: String,
    /// The command or the choice, as shown.
    pub label: String,
    pub about: String,
    /// Whether `text` is all there is to type, so that it can run.
    pub whole: bool,
}

/// How a draft that is a command being typed can go on: the commands and
/// skills its start matches or, after a command that takes one of a few
/// things, those things. Nothing for any other draft.
pub fn completions(draft: &str, thread: &Thread, snapshot: &Snapshot) -> Vec<Completion> {
    let Some(typed) = draft.strip_prefix('/') else {
        return vec![];
    };
    if let Some((name, argument)) = typed.split_once(char::is_whitespace) {
        return choices(name, argument.trim(), thread, snapshot);
    }
    let commands = COMMANDS.iter().map(|spec| Completion {
        text: spec.completion(),
        label: spec.usage(),
        about: spec.about.to_owned(),
        whole: spec.argument == Argument::None,
    });
    let skills = skills(thread, snapshot).into_iter().map(|name| Completion {
        text: format!("/{name} "),
        label: format!("/{name} [message]"),
        about: "Skill".to_owned(),
        whole: false,
    });
    let mut found: Vec<_> = commands
        .chain(skills)
        .filter(|found| found.text[1..].starts_with(typed))
        .collect();
    // What is typed whole goes before what only begins like it.
    found.sort_by_key(|found| found.text[1..].trim_end() != typed);
    found
}

/// What can follow the command `name`, best match of `typed` first.
fn choices(name: &str, typed: &str, thread: &Thread, snapshot: &Snapshot) -> Vec<Completion> {
    let choice = |argument: &str, label: &str, about: String| Completion {
        text: format!("/{name} {argument}"),
        label: label.to_owned(),
        about,
        whole: true,
    };
    let all: Vec<_> = match name {
        "mode" => Mode::ALL
            .map(|mode| choice(mode.label(), mode.label(), String::new()))
            .into(),
        "model" => arguments(snapshot)
            .into_iter()
            .map(|(model, argument)| {
                let connection = marked(snapshot, model, connection(snapshot, model));
                choice(&argument, &model.name, connection)
            })
            .collect(),
        "effort" => {
            let efforts = efforts(thread, snapshot);
            let automatic = (!efforts.is_empty()).then(|| choice("", "Automatic", String::new()));
            let listed = efforts.iter().map(|e| choice(e, e, String::new()));
            automatic.into_iter().chain(listed).collect()
        }
        _ => vec![],
    };
    let start = name.len() + 2;
    find::filter(all, typed, |found, query| {
        find::rank(&found.label, [found.about.as_str()], query).or_else(|| {
            let argument = found.text[start..].to_lowercase();
            argument.starts_with(query).then_some(u8::MAX)
        })
    })
}

fn refused(message: &str) -> ErrorReport {
    ErrorReport::new(ErrorKind::InvalidRequest, message)
}

fn connection(snapshot: &Snapshot, model: &ModelInfo) -> String {
    snapshot
        .settings
        .providers
        .iter()
        .find(|p| p.id == model.key.provider)
        .map_or_else(|| "Unavailable connection".to_owned(), |p| p.label.clone())
}

/// `argument`, followed outside it by the mark where the model's connection
/// is the main profile's (ENV-018).
fn marked(snapshot: &Snapshot, model: &ModelInfo, argument: String) -> String {
    match snapshot.provider(model.key.provider) {
        Some(provider) if provider.shared => {
            format!("{argument} ({})", words::NOT_SECURED)
        }
        _ => argument,
    }
}

/// The key the model selector stores: unique even when connections share a
/// label or a connection lists two models under one name.
fn key_name(model: &ModelInfo) -> String {
    format!("{}:{}", model.key.provider, model.key.model)
}

fn spelled(snapshot: &Snapshot, model: &ModelInfo) -> String {
    format!("{}/{}", connection(snapshot, model), model.name)
}

/// Every connected model with what selects it and no other: its connection
/// and name where they tell it apart, its key where they do not.
fn arguments(snapshot: &Snapshot) -> Vec<(&ModelInfo, String)> {
    let mut alike: BTreeMap<String, usize> = BTreeMap::new();
    let names: Vec<_> = snapshot
        .models()
        .map(|model| (model, spelled(snapshot, model)))
        .collect();
    for (_, name) in &names {
        *alike.entry(name.to_lowercase()).or_default() += 1;
    }
    names
        .into_iter()
        .map(|(model, name)| match alike[&name.to_lowercase()] {
            1 => (model, name),
            _ => (model, key_name(model)),
        })
        .collect()
}

/// The efforts the conversation's model takes, as its API lists them.
fn efforts<'a>(thread: &Thread, snapshot: &'a Snapshot) -> &'a [String] {
    thread
        .model
        .as_ref()
        .and_then(|key| snapshot.model(key))
        .map(|model| model.reasoning_efforts.as_slice())
        .unwrap_or_default()
}

/// The one model `query` names: an exact name or identifier, optionally
/// after its connection and a `/`, or its `provider:identifier` key, else
/// the only one containing it, ignoring case. A name several models share is
/// refused, listing each by `Connection/name` where that tells them apart
/// and by its key where it does not.
fn find_model<'a>(snapshot: &'a Snapshot, query: &str) -> Result<&'a ModelInfo, ErrorReport> {
    let query = query.to_lowercase();
    let names = |m: &ModelInfo| {
        let connection = connection(snapshot, m);
        [
            m.name.clone(),
            m.key.model.clone(),
            format!("{connection}/{}", m.name),
            format!("{connection}/{}", m.key.model),
            key_name(m),
        ]
        .map(|name| name.to_lowercase())
    };
    let mut found: Vec<_> = snapshot
        .models()
        .filter(|m| names(m).contains(&query))
        .collect();
    if found.is_empty() {
        found = snapshot
            .models()
            .filter(|m| names(m).iter().any(|name| name.contains(&query)))
            .collect();
    }
    match found.as_slice() {
        [one] => Ok(one),
        [] => Err(refused("No connected model matches that name")),
        many => {
            let shown: Vec<_> = arguments(snapshot)
                .into_iter()
                .filter(|(model, _)| many.iter().any(|m| m.key == model.key))
                .map(|(model, argument)| marked(snapshot, model, argument))
                .collect();
            Err(refused(&format!(
                "{} models match; name one of {}",
                many.len(),
                shown.join(", ")
            )))
        }
    }
}

/// A scheduled message to `thread`, named by its message as the Schedules
/// page shows it. The gateway checks the interval's limits and the
/// conversation when it receives the job.
fn schedule(
    thread: &Thread,
    timed: Timed,
    schedule: impl FnOnce(u64) -> Schedule,
) -> Result<Command, ErrorReport> {
    let seconds = parse_interval(&timed.interval).map_err(|error| {
        refused("Give the interval as one word, such as 30m, 6h or 1h30m").caused_by(
            ErrorReport::capture(&error, |_| Some(ErrorKind::InvalidRequest)),
        )
    })?;
    // Short to read, and well inside the gateway's 200-byte name limit
    // whatever the characters.
    const CHARS: usize = 60;
    const BYTES: usize = 120;
    let line = timed.text.lines().next().unwrap_or_default();
    let end = line
        .char_indices()
        .take(CHARS)
        .map(|(start, c)| start + c.len_utf8())
        .take_while(|&end| end <= BYTES)
        .last()
        .unwrap_or_default();
    let name = if end < line.len() {
        format!("{}…", &line[..end])
    } else {
        line.to_owned()
    };
    Ok(Command::ScheduleJob {
        kind: JobKind::Message,
        name,
        thread: thread.id,
        text: timed.text,
        schedule: schedule(seconds),
    })
}

/// What running `slash` in `thread` does, or why it cannot run now.
/// `can_create` is whether the gateway can take a new conversation.
/// Scheduled messages count from when the gateway accepts them, by its clock.
pub fn resolve(
    slash: Slash,
    thread: &Thread,
    snapshot: &Snapshot,
    can_create: bool,
) -> Result<Command, ErrorReport> {
    let running = thread.state == RunState::Running;
    // The mode, model and effort selectors are disabled while a response runs.
    let settled = || {
        if running {
            Err(refused("Wait for the running response, or /stop it, first"))
        } else {
            Ok(())
        }
    };
    match slash {
        Slash::New if can_create => Ok(Command::CreateThread {
            title: "New conversation".into(),
            mode: Mode::Chat,
        }),
        Slash::Fork if can_create => Ok(Command::ForkThread {
            source: thread.id,
            up_to_message: None,
            title: None,
            mode: None,
            cwd: None,
        }),
        Slash::New | Slash::Fork => {
            Err(refused("The gateway cannot start a conversation right now"))
        }
        Slash::Rename(title) => Ok(Command::RenameThread {
            id: thread.id,
            title,
        }),
        Slash::Compact if words::compactable(thread) => {
            Ok(Command::CompactThread { thread: thread.id })
        }
        Slash::Compact => Err(refused(
            "Only a native conversation with a model and no running response can be summarized",
        )),
        Slash::Stop if running => Ok(Command::CancelRun { thread: thread.id }),
        Slash::Stop => Err(refused("Nothing is running in this conversation")),
        // The same conditions as the conversation's own Pause and Resume.
        Slash::Pause if words::pausable(thread) => Ok(Command::PauseRun { thread: thread.id }),
        Slash::Pause if thread.paused => Err(refused("This response is already paused")),
        Slash::Pause => Err(refused(
            "Only a running native response can be paused, and not while it is being summarized",
        )),
        Slash::Resume if words::resumable(thread) => Ok(Command::ResumeRun { thread: thread.id }),
        Slash::Resume => Err(refused("Nothing is paused in this conversation")),
        Slash::Attach(_) => Err(refused("Attach paths from a conversation's composer")),
        Slash::Mode(name) => {
            settled()?;
            let mode = Mode::ALL
                .into_iter()
                .find(|m| m.label().eq_ignore_ascii_case(&name))
                .ok_or_else(|| {
                    refused(&format!(
                        "Choose one of {}",
                        Mode::ALL.map(|m| m.label()).join(", ")
                    ))
                })?;
            Ok(Command::ConfigureThread {
                id: thread.id,
                mode,
                model: thread.model.clone(),
                subagent_models: thread.subagent_models.clone(),
            })
        }
        Slash::Model(query) => {
            settled()?;
            let model = find_model(snapshot, &query)?;
            Ok(Command::ConfigureThread {
                id: thread.id,
                mode: thread.mode,
                model: Some(model.key.clone()),
                subagent_models: thread.subagent_models.clone(),
            })
        }
        Slash::Effort(level) => {
            settled()?;
            // Effort choices come only from the selected model's API listing.
            let efforts = efforts(thread, snapshot);
            if efforts.is_empty() {
                return Err(refused(
                    "The selected model's API reports no reasoning effort choices",
                ));
            }
            // Left out is the only spelling of the automatic effort, so every
            // advertised choice, whatever it is called, stays reachable.
            let effort = match level {
                None => None,
                Some(level) => Some(
                    efforts
                        .iter()
                        .find(|e| e.eq_ignore_ascii_case(&level))
                        // `off` asks for the API's `none` when it lists no `off`.
                        .or_else(|| {
                            efforts
                                .iter()
                                .find(|e| *e == "none" && level.eq_ignore_ascii_case("off"))
                        })
                        .cloned()
                        .ok_or_else(|| {
                            refused(&format!(
                                "Choose one of {}, or send /effort alone for the automatic effort",
                                efforts.join(", ")
                            ))
                        })?,
                ),
            };
            Ok(Command::SetEffort {
                thread: thread.id,
                effort,
            })
        }
        Slash::In(timed) => schedule(thread, timed, |seconds| Schedule::In { seconds }),
        // Anchored by the gateway on acceptance, so the first run is one
        // interval later.
        Slash::Every(timed) => schedule(thread, timed, |seconds| Schedule::Every {
            seconds,
            anchor: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Catalog, ModelKey, ProviderApi, ProviderConfig};
    use uuid::Uuid;

    fn text() -> String {
        format!("t-{}", Uuid::new_v4().simple())
    }

    #[test]
    fn known_commands_run_and_anything_else_is_sent_as_typed() {
        let title = text();
        assert_eq!(parse("/new", &[]), Ok(Typed::Run(Slash::New)));
        assert_eq!(parse("/stop", &[]), Ok(Typed::Run(Slash::Stop)));
        assert_eq!(parse("/compact", &[]), Ok(Typed::Run(Slash::Compact)));
        assert_eq!(
            parse(&format!("/rename   {title} "), &[]),
            Ok(Typed::Run(Slash::Rename(title.clone())))
        );
        let path = format!("/{}/{}", text(), text());
        assert_eq!(parse(&path, &[]), Ok(Typed::Send(path.clone())));
        assert_eq!(parse(&title, &[]), Ok(Typed::Send(title.clone())));
        // Commands match whole names only.
        assert_eq!(parse("/news", &[]), Ok(Typed::Send("/news".into())));
        // A doubled slash sends the command's text itself.
        assert_eq!(parse("//new", &[]), Ok(Typed::Send("/new".into())));
    }

    #[test]
    fn a_known_command_with_the_wrong_text_is_refused_not_sent() {
        let rename = parse("/rename", &[]).expect_err("no title");
        assert_eq!(rename.kind, ErrorKind::InvalidRequest);
        assert!(parse(&format!("/stop {}", text()), &[]).is_err());
        assert!(parse(&format!("/new {}", text()), &[]).is_err());
        for name in ["mode", "model"] {
            assert!(parse(&format!("/{name}"), &[]).is_err());
        }
        // The effort's level may be left out.
        assert_eq!(parse("/effort", &[]), Ok(Typed::Run(Slash::Effort(None))));
        let level = text();
        assert_eq!(
            parse(&format!("/effort {level}"), &[]),
            Ok(Typed::Run(Slash::Effort(Some(level))))
        );
    }

    #[test]
    fn a_command_is_completed_from_its_first_letters() {
        let snapshot = Snapshot::default();
        let thread = Thread::new(text(), Mode::Chat);
        let texts = |draft: &str| -> Vec<String> {
            let found = completions(draft, &thread, &snapshot);
            found.into_iter().map(|found| found.text).collect()
        };
        assert_eq!(texts("/").len(), COMMANDS.len());
        assert_eq!(texts("/mod"), ["/mode ", "/model "]);
        assert_eq!(texts("/s"), ["/stop"]);
        assert_eq!(texts("/re"), ["/rename ", "/resume"]);
        assert!(texts("/x").is_empty());
        // Free text and ordinary messages have nothing to complete.
        assert!(texts("/rename ").is_empty());
        assert!(texts("//").is_empty());
        assert!(texts(&text()).is_empty());
        let usage = |name: &str| COMMANDS.iter().find(|c| c.name == name).unwrap().usage();
        assert_eq!(usage("rename"), "/rename title");
        assert_eq!(usage("effort"), "/effort [level]");
    }

    #[test]
    fn a_command_offers_what_it_can_take() {
        let levels = [text(), text()];
        let first = model(levels.to_vec());
        let mut second = model(vec![]);
        second.name = first.name.clone();
        let third = model(vec![]);
        let snapshot = listing(vec![first.clone(), second.clone(), third.clone()]);
        let mut thread = Thread::new(text(), Mode::Chat);
        // No model yet, so no effort to choose.
        assert!(completions("/effort ", &thread, &snapshot).is_empty());
        thread.model = Some(first.key.clone());
        let efforts = completions("/effort ", &thread, &snapshot);
        let labels: Vec<_> = efforts.iter().map(|found| found.label.as_str()).collect();
        assert_eq!(labels, ["Automatic", &levels[0], &levels[1]]);
        let modes = completions("/mode ", &thread, &snapshot);
        assert_eq!(modes.len(), Mode::ALL.len());
        // Whatever is offered runs, and models of one name are told apart.
        let models = completions("/model ", &thread, &snapshot);
        for (found, model) in models.iter().zip([&first, &second, &third]) {
            assert!(found.whole);
            let Ok(Typed::Run(slash)) = parse(&found.text, &[]) else {
                panic!("{} is a command", found.text);
            };
            let chosen = resolve(slash, &thread, &snapshot, true);
            assert_eq!(configured(chosen).1, Some(model.key.clone()));
            // It is still offered once it is typed whole.
            assert_eq!(
                completions(&found.text, &thread, &snapshot),
                std::slice::from_ref(found)
            );
        }
        let by_part = &third.name[third.name.len() - 12..];
        let found = completions(&format!("/model {by_part}"), &thread, &snapshot);
        assert_eq!(found, models[2..]);
    }

    #[test]
    fn an_approved_skill_is_called_for_by_its_name() {
        let (of_profile, of_project) = (text(), text());
        let mut snapshot = Snapshot::default();
        let root = format!("/{}", text());
        let project = crate::Project {
            id: Uuid::new_v4(),
            name: text(),
            root: root.clone(),
            manager: Uuid::new_v4(),
        };
        let settings = &mut snapshot.settings;
        settings.enabled_skills.insert(of_profile.clone(), text());
        // A name a command has stays the command's.
        settings.enabled_skills.insert("new".into(), text());
        let pins = BTreeMap::from([(of_project.clone(), text())]);
        settings.enabled_project_skills.insert(project.id, pins);
        let mut thread = Thread::new(text(), Mode::Chat);
        thread.project = Some(project.id);
        snapshot.projects.push(project);
        // Without the extension that loads them there are none.
        assert!(skills(&thread, &snapshot).is_empty());
        snapshot.plugins.push(crate::PluginSummary {
            id: SKILLS_EXTENSION.into(),
            name: text(),
            description: text(),
            capabilities: Default::default(),
            enabled: true,
            version: text(),
            granted: Default::default(),
            tools: vec![],
            panels: vec![],
            triggers: vec![],
            hooks: vec![],
            hosts: vec![],
            source: Default::default(),
        });
        assert_eq!(
            skills(&thread, &snapshot),
            std::slice::from_ref(&of_profile)
        );
        // The project's come once it is trusted and may be read.
        let trusted = trust::WorkspaceTrustRecord {
            trusted: true,
            updated_at_ms: 0,
            note: None,
        };
        snapshot.settings.trusted_workspaces.insert(root, trusted);
        thread.grant.capabilities.insert(Capability::ReadWorkspace);
        let both = skills(&thread, &snapshot);
        assert_eq!(both, [of_profile.clone(), format!("project:{of_project}")]);
        let asked = text();
        assert_eq!(
            parse(&format!("/{of_profile} {asked}"), &both),
            Ok(Typed::Send(format!(
                "Use the skill {of_profile}.\n\n{asked}"
            )))
        );
        assert_eq!(
            completions(&format!("/{of_profile}"), &thread, &snapshot).len(),
            1
        );
        // One that is not approved is only text.
        let path = format!("/{}", text());
        assert_eq!(parse(&path, &both), Ok(Typed::Send(path.clone())));
        thread.backend = CodingBackend::Codex;
        assert!(skills(&thread, &snapshot).is_empty());
    }

    #[test]
    fn a_command_runs_only_when_the_conversation_allows_it() {
        let snapshot = Snapshot::default();
        let mut thread = Thread::new(text(), Mode::Chat);
        assert!(resolve(Slash::Stop, &thread, &snapshot, true).is_err());
        assert!(resolve(Slash::Compact, &thread, &snapshot, true).is_err());
        assert!(resolve(Slash::New, &thread, &snapshot, false).is_err());
        assert!(matches!(
            resolve(Slash::New, &thread, &snapshot, true),
            Ok(Command::CreateThread { .. })
        ));
        let title = text();
        assert_eq!(
            resolve(Slash::Rename(title.clone()), &thread, &snapshot, true),
            Ok(Command::RenameThread {
                id: thread.id,
                title
            })
        );
        thread.model = Some(ModelKey {
            provider: Uuid::new_v4(),
            model: text(),
        });
        assert_eq!(
            resolve(Slash::Compact, &thread, &snapshot, true),
            Ok(Command::CompactThread { thread: thread.id })
        );
        thread.state = RunState::Running;
        assert_eq!(
            resolve(Slash::Stop, &thread, &snapshot, true),
            Ok(Command::CancelRun { thread: thread.id })
        );
        assert!(resolve(Slash::Compact, &thread, &snapshot, true).is_err());
        thread.state = RunState::Idle;
        thread.backend = CodingBackend::Codex;
        assert!(resolve(Slash::Compact, &thread, &snapshot, true).is_err());
    }

    #[test]
    fn pause_and_resume_follow_the_running_response() {
        let snapshot = Snapshot::default();
        let mut thread = Thread::new(text(), Mode::Chat);
        assert_eq!(parse("/pause", &[]), Ok(Typed::Run(Slash::Pause)));
        assert_eq!(parse("/resume", &[]), Ok(Typed::Run(Slash::Resume)));
        assert!(parse(&format!("/pause {}", text()), &[]).is_err());
        // Idle: nothing to pause or resume.
        assert!(resolve(Slash::Pause, &thread, &snapshot, true).is_err());
        assert!(resolve(Slash::Resume, &thread, &snapshot, true).is_err());
        thread.state = RunState::Running;
        assert_eq!(
            resolve(Slash::Pause, &thread, &snapshot, true),
            Ok(Command::PauseRun { thread: thread.id })
        );
        assert!(resolve(Slash::Resume, &thread, &snapshot, true).is_err());
        thread.paused = true;
        let twice = resolve(Slash::Pause, &thread, &snapshot, true).expect_err("paused");
        assert_eq!(twice.kind, ErrorKind::InvalidRequest);
        assert_eq!(
            resolve(Slash::Resume, &thread, &snapshot, true),
            Ok(Command::ResumeRun { thread: thread.id })
        );
        // Only native runs pause.
        thread.paused = false;
        thread.backend = CodingBackend::Codex;
        assert!(resolve(Slash::Pause, &thread, &snapshot, true).is_err());
    }

    fn model(efforts: Vec<String>) -> ModelInfo {
        ModelInfo {
            key: ModelKey {
                provider: Uuid::new_v4(),
                model: text(),
            },
            name: text(),
            context_limit: None,
            output_limit: None,
            input_cost_per_token: None,
            output_cost_per_token: None,
            reasoning: None,
            reasoning_efforts: efforts,
            reasoning_object: false,
            image_input: None,
        }
    }

    fn listing(models: Vec<ModelInfo>) -> Snapshot {
        let mut snapshot = Snapshot::default();
        snapshot.catalogs.push(Catalog {
            provider: Uuid::new_v4(),
            source: text(),
            fetched_at: 0,
            expires_at: 0,
            models,
            balance: None,
            balance_currency: None,
            token_balance: None,
        });
        snapshot
    }

    fn configured(command: Result<Command, ErrorReport>) -> (Mode, Option<ModelKey>) {
        match command {
            Ok(Command::ConfigureThread { mode, model, .. }) => (mode, model),
            other => panic!("expected a configuration, got {other:?}"),
        }
    }

    #[test]
    fn mode_is_chosen_by_label_and_keeps_the_model() {
        let snapshot = Snapshot::default();
        let mut thread = Thread::new(text(), Mode::Chat);
        thread.model = Some(model(vec![]).key);
        for mode in Mode::ALL {
            let typed = mode.label().to_uppercase();
            assert_eq!(
                configured(resolve(Slash::Mode(typed), &thread, &snapshot, true)),
                (mode, thread.model.clone())
            );
        }
        assert!(resolve(Slash::Mode(text()), &thread, &snapshot, true).is_err());
        thread.state = RunState::Running;
        let label = Mode::ALL[0].label().to_owned();
        assert!(resolve(Slash::Mode(label), &thread, &snapshot, true).is_err());
    }

    #[test]
    fn model_is_found_by_name_identifier_or_a_unique_part() {
        let first = model(vec![]);
        let second = model(vec![]);
        let snapshot = listing(vec![first.clone(), second.clone()]);
        let thread = Thread::new(text(), Mode::Chat);
        let chosen = |query: &str| {
            configured(resolve(
                Slash::Model(query.to_owned()),
                &thread,
                &snapshot,
                true,
            ))
            .1
        };
        assert_eq!(chosen(&first.name.to_uppercase()), Some(first.key.clone()));
        assert_eq!(chosen(&second.key.model), Some(second.key.clone()));
        // Generated names share the "t-" prefix, so it names both; a tail names one.
        let tail = &first.name[first.name.len() - 12..];
        assert_eq!(chosen(tail), Some(first.key.clone()));
        assert!(resolve(Slash::Model("t-".into()), &thread, &snapshot, true).is_err());
        assert!(resolve(Slash::Model(text()), &thread, &snapshot, true).is_err());
        // The mode is kept.
        assert_eq!(
            configured(resolve(
                Slash::Model(first.name.clone()),
                &thread,
                &snapshot,
                true,
            ))
            .0,
            thread.mode
        );
    }

    #[test]
    fn effort_comes_only_from_the_selected_model_listing() {
        let level = text();
        let listed = model(vec![level.clone(), text()]);
        let plain = model(vec![]);
        let snapshot = listing(vec![listed.clone(), plain.clone()]);
        let mut thread = Thread::new(text(), Mode::Chat);
        let effort = |thread: &Thread, typed: Option<&str>| {
            resolve(
                Slash::Effort(typed.map(str::to_owned)),
                thread,
                &snapshot,
                true,
            )
        };
        // No model selected, or one whose listing has no effort choices.
        assert!(effort(&thread, Some(&level)).is_err());
        thread.model = Some(plain.key);
        assert!(effort(&thread, None).is_err());

        thread.model = Some(listed.key);
        assert_eq!(
            effort(&thread, Some(&level.to_uppercase())),
            Ok(Command::SetEffort {
                thread: thread.id,
                effort: Some(level.clone())
            })
        );
        assert_eq!(
            effort(&thread, None),
            Ok(Command::SetEffort {
                thread: thread.id,
                effort: None
            })
        );
        assert!(effort(&thread, Some(&text())).is_err());
        thread.state = RunState::Running;
        assert!(effort(&thread, Some(&level)).is_err());
    }

    #[test]
    fn a_model_two_connections_list_is_named_by_its_connection() {
        let first = model(vec![]);
        let mut second = model(vec![]);
        second.name = first.name.clone();
        second.key.model = first.key.model.clone();
        let mut snapshot = listing(vec![first.clone(), second.clone()]);
        let labels = [text(), text()];
        for (model, label) in [&first, &second].into_iter().zip(&labels) {
            snapshot.settings.providers.push(ProviderConfig {
                id: model.key.provider,
                label: label.clone(),
                base_url: text(),
                credential: None,
                api: ProviderApi::default(),
                // The second is the main profile's (ENV-018).
                shared: *label == labels[1],
            });
        }
        let thread = Thread::new(text(), Mode::Chat);
        let chosen = |query: String| resolve(Slash::Model(query), &thread, &snapshot, true);
        let shared = chosen(first.name.clone()).expect_err("two connections list it");
        assert!(
            shared
                .message
                .contains(&format!("{}/{} (Not secured)", labels[1], first.name))
        );
        assert_eq!(
            configured(chosen(format!("{}/{}", labels[1], first.name))).1,
            Some(second.key.clone())
        );
        assert_eq!(
            configured(chosen(format!("{}/{}", labels[0], first.key.model))).1,
            Some(first.key.clone())
        );
    }

    /// A local and a shared connection with one name are told apart by key,
    /// and every suggested argument selects its own model.
    #[test]
    fn alike_local_and_shared_connections_suggest_keys() {
        let first = model(vec![]);
        let mut second = model(vec![]);
        second.name = first.name.clone();
        second.key.model = first.key.model.clone();
        let mut snapshot = listing(vec![first.clone(), second.clone()]);
        let label = text();
        for (model, shared) in [(&first, false), (&second, true)] {
            snapshot.settings.providers.push(ProviderConfig {
                id: model.key.provider,
                label: label.clone(),
                base_url: text(),
                credential: None,
                api: ProviderApi::default(),
                shared,
            });
        }
        let thread = Thread::new(text(), Mode::Chat);
        let chosen = |query: String| resolve(Slash::Model(query), &thread, &snapshot, true);
        let refusal = chosen(first.name.clone()).expect_err("two connections list it");
        assert!(
            refusal
                .message
                .contains(&format!("{} (Not secured)", key_name(&second)))
        );
        for model in [&first, &second] {
            assert_eq!(
                configured(chosen(key_name(model))).1,
                Some(model.key.clone())
            );
        }
    }

    #[test]
    fn every_advertised_effort_is_reachable_whatever_it_is_called() {
        let listed = model(vec!["auto".into(), "default".into()]);
        let snapshot = listing(vec![listed.clone()]);
        let mut thread = Thread::new(text(), Mode::Chat);
        thread.model = Some(listed.key);
        let effort = |typed: Option<&str>| {
            resolve(
                Slash::Effort(typed.map(str::to_owned)),
                &thread,
                &snapshot,
                true,
            )
        };
        for level in ["auto", "default"] {
            assert_eq!(
                effort(Some(&level.to_uppercase())),
                Ok(Command::SetEffort {
                    thread: thread.id,
                    effort: Some(level.into())
                })
            );
        }
        assert_eq!(
            effort(None),
            Ok(Command::SetEffort {
                thread: thread.id,
                effort: None
            })
        );
    }

    #[test]
    fn off_asks_for_none_unless_the_listing_has_its_own_off() {
        let off = |efforts: Vec<String>| {
            let listed = model(efforts);
            let snapshot = listing(vec![listed.clone()]);
            let mut thread = Thread::new(text(), Mode::Chat);
            thread.model = Some(listed.key);
            resolve(Slash::Effort(Some("off".into())), &thread, &snapshot, true).map(|command| {
                match command {
                    Command::SetEffort { effort, .. } => effort,
                    _ => unreachable!(),
                }
            })
        };
        assert_eq!(
            off(vec!["none".into(), "high".into()]),
            Ok(Some("none".into()))
        );
        assert_eq!(
            off(vec!["none".into(), "off".into()]),
            Ok(Some("off".into()))
        );
        assert!(off(vec!["high".into()]).is_err());
    }

    #[test]
    fn models_no_label_tells_apart_are_named_by_their_key() {
        let label = text();
        let first = model(vec![]);
        let mut second = model(vec![]);
        second.name = first.name.clone();
        let mut snapshot = listing(vec![first.clone(), second.clone()]);
        for model in [&first, &second] {
            snapshot.settings.providers.push(ProviderConfig {
                id: model.key.provider,
                label: label.clone(),
                base_url: text(),
                credential: None,
                api: ProviderApi::default(),
                shared: false,
            });
        }
        let thread = Thread::new(text(), Mode::Chat);
        let chosen = |query: String| resolve(Slash::Model(query), &thread, &snapshot, true);
        let shared = chosen(format!("{label}/{}", first.name)).expect_err("both match");
        let key = format!("{}:{}", second.key.provider, second.key.model);
        assert!(shared.message.contains(&key));
        assert_eq!(configured(chosen(key)).1, Some(second.key.clone()));
    }

    #[test]
    fn a_message_is_scheduled_for_this_conversation_from_now() {
        let snapshot = Snapshot::default();
        let thread = Thread::new(text(), Mode::Chat);
        // Short enough to be its own name.
        let message = format!("{} {}", text(), "y".repeat(8));
        let Ok(Typed::Run(once)) = parse(&format!("/in 90m {message}"), &[]) else {
            panic!("/in parses");
        };
        assert_eq!(
            resolve(once, &thread, &snapshot, true),
            Ok(Command::ScheduleJob {
                kind: JobKind::Message,
                name: message.clone(),
                thread: thread.id,
                text: message.clone(),
                schedule: Schedule::In { seconds: 90 * 60 },
            })
        );
        let Ok(Typed::Run(repeating)) = parse(&format!("/every 24h {message}"), &[]) else {
            panic!("/every parses");
        };
        // The gateway anchors it, so its first run is one interval later.
        assert!(matches!(
            resolve(repeating, &thread, &snapshot, true),
            Ok(Command::ScheduleJob {
                kind: JobKind::Message,
                schedule: Schedule::Every {
                    seconds: 86_400,
                    anchor: None
                },
                ..
            })
        ));
        // A long message is named by the start of its first line.
        let long = "x".repeat(200);
        let Ok(Command::ScheduleJob {
            kind: JobKind::Message,
            name,
            text: sent,
            ..
        }) = resolve(
            Slash::In(Timed {
                interval: "1h".into(),
                text: format!("{long}\n{}", text()),
            }),
            &thread,
            &snapshot,
            true,
        )
        else {
            panic!("a long message schedules");
        };
        assert_eq!(name, format!("{}…", &long[..60]));
        assert!(sent.starts_with(&long));
        // Wide characters are cut by bytes as well, at a character boundary.
        let wide = "é".repeat(100);
        let Ok(Command::ScheduleJob { name, .. }) = resolve(
            Slash::In(Timed {
                interval: "1h".into(),
                text: wide.clone(),
            }),
            &thread,
            &snapshot,
            true,
        ) else {
            panic!("a wide message schedules");
        };
        assert_eq!(name, format!("{}…", &wide[..120]));
    }

    #[test]
    fn attach_takes_a_path_with_spaces_and_runs_only_in_the_composer() {
        let path = format!("{} {}/notes.md", text(), text());
        assert_eq!(
            parse(&format!("/attach {path}"), &[]).unwrap(),
            Typed::Run(Slash::Attach(path.clone()))
        );
        assert!(parse("/attach", &[]).is_err());
        let snapshot = Snapshot::default();
        let thread = Thread::new(text(), Mode::Chat);
        assert!(resolve(Slash::Attach(path), &thread, &snapshot, true).is_err());
    }

    #[test]
    fn a_schedule_needs_a_readable_interval_and_a_message() {
        let snapshot = Snapshot::default();
        let thread = Thread::new(text(), Mode::Chat);
        assert!(parse("/in 30m", &[]).is_err());
        assert!(parse("/every", &[]).is_err());
        let unreadable = resolve(
            Slash::Every(Timed {
                interval: text(),
                text: text(),
            }),
            &thread,
            &snapshot,
            true,
        )
        .expect_err("not an interval");
        assert_eq!(unreadable.kind, ErrorKind::InvalidRequest);
        // The cause stays inspectable rather than folded into the message.
        assert!(unreadable.causes().next().is_some());
    }
}
