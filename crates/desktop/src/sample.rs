//! A made-up snapshot that fills every page, for previews and tests. Model
//! names and every id are generated when it is made.
use crate::gateway::{Answers, Gateway};
use crate::gateways::{Profile, SharedProfile};
use crate::vault::{Broker, Place as VaultPlace};
use a206_core::app::{AppRequest, AppRequestState, ChangeRequest, Place, ProposedValue, Setting};
use a206_core::extension::HookEvent;
use a206_core::folders::FolderRequest;
use a206_core::prompts::UserPrompt;
use a206_core::{
    ApprovalRequest, Capability, CodingBackend, HookNote, Id, Message, Mode, ModelKey, PlanStatus,
    PlanStep, Project, ProviderConfig, Role, RunState, Snapshot, Thread,
};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

mod access;
pub mod agents;
mod files;
pub mod gateways;
mod graphs;
mod imports;
mod joshua;
mod library;
mod messengers;
mod providers;
mod schedules;
mod vault;
mod work;

pub use vault::{SampleVault, SharedVault};

const MINUTE: u64 = 60;

/// A sample and the conversations to look for in it.
pub struct Sample {
    pub snapshot: Snapshot,
    /// Runs, and waits on an approval.
    pub approving: Id,
    /// Runs, and waits on two questions, a folder and a change to the app.
    pub asking: Id,
    /// Finished, so it takes a message.
    pub finished: Id,
    /// What the gateway would answer when a page asks.
    pub answers: Answers,
    /// The vault of its gateway.
    pub vault: SharedVault,
    /// The gateways this computer knows.
    pub profile: SharedProfile,
}

fn id() -> Id {
    Id::new_v4()
}

fn name(prefix: &str) -> String {
    format!("{prefix}-{}", &id().simple().to_string()[..6])
}

/// An id as chat services number theirs.
fn digits() -> String {
    let (number, ..) = id().as_fields();
    number.to_string()
}

fn message(role: Role, text: &str, at: u64) -> Message {
    Message::new(role, text.to_owned(), at, CodingBackend::default())
}

impl Sample {
    pub fn new() -> Self {
        let now = a206_core::now_millis() / 1000;
        let provider = ProviderConfig {
            id: id(),
            label: "Local models".to_owned(),
            base_url: "http://127.0.0.1:9/v1".to_owned(),
            credential: None,
            api: Default::default(),
            shared: false,
        };
        let model = name("model");
        let key = ModelKey {
            provider: provider.id,
            model: model.clone(),
        };
        let catalog: a206_core::Catalog = serde_json::from_value(serde_json::json!({
            "provider": provider.id,
            "source": "sample",
            "fetched_at": now,
            "expires_at": now + 60 * MINUTE,
            "models": [{
                "key": { "provider": provider.id, "model": model },
                "name": model,
                "context_limit": 131_072,
                "output_limit": null,
                "input_cost_per_token": null,
                "output_cost_per_token": null,
                "reasoning": true,
                "reasoning_efforts": ["low", "medium", "high"]
            }],
            "balance": null,
            "balance_currency": null
        }))
        .unwrap_or_else(broken);
        let project = Project {
            id: id(),
            name: "agent-206".to_owned(),
            root: "/home/me/src/agent-206".to_owned(),
            manager: id(),
        };

        let site = Project {
            id: id(),
            name: "Website".to_owned(),
            root: "/home/me/src/website".to_owned(),
            manager: id(),
        };
        let mut approving = approving(now);
        approving.project = Some(project.id);
        approving.grant.capabilities = approving.mode.ceiling();
        approving.subagent_models = BTreeSet::from([key.clone()]);
        approving.plan = [
            ("Appearance", PlanStatus::Done),
            ("Gateway", PlanStatus::InProgress),
            ("Vault & security", PlanStatus::Pending),
        ]
        .map(|(text, status)| PlanStep {
            text: text.to_owned(),
            status,
        })
        .to_vec();
        let asking = asking(now);
        let finished = thread_in("Plan the release", RunState::Complete, now - 40 * MINUTE);
        let ids = (approving.id, asking.id, finished.id);
        let mut threads = vec![approving, asking, finished];
        threads.extend(work::crew(&project, &threads[0], now));
        for (hours, (title, state)) in (1u64..).zip([
            ("Why does CI queue for hours?", RunState::Failed),
            ("Summarize this week's tickets", RunState::Idle),
            ("Draft the changelog", RunState::Running),
            ("Clean up old branches", RunState::Cancelled),
        ]) {
            threads.push(thread_in(title, state, now - hours * 60 * MINUTE));
        }
        for thread in &mut threads {
            thread.model = Some(key.clone());
        }
        for (title, group, tags) in [
            ("Plan the release", Some("Release"), &["release"][..]),
            ("Draft the changelog", Some("Release"), &["release", "docs"]),
            ("Why does CI queue for hours?", None, &["ci"]),
        ] {
            if let Some(thread) = threads.iter_mut().find(|thread| thread.title == title) {
                thread.annotations.group_id = group.map(str::to_owned);
                thread.annotations.tags = tags.iter().map(|tag| (*tag).to_owned()).collect();
                thread.annotations.starred = group.is_none();
            }
        }
        let (hosted, prices) = providers::hosted(now);
        let (messengers, messenger_statuses) = messengers::all(&key, &mut threads[0], now);
        let mut settings = a206_core::Settings {
            providers: vec![provider, hosted],
            search_services: vec![providers::search()],
            backends: vec![providers::coding_agent()],
            default_model: Some(key.clone()),
            pinned_threads: vec![ids.0],
            mcp_servers: library::servers(&project),
            messengers,
            ..Default::default()
        };
        access::add(&mut settings, &project, ids.0, now);
        let goals = work::goals(&project);
        let engines = joshua::engines(&key);
        let mut downloads = library::downloads();
        downloads.push(joshua::download(&engines));
        let mut snapshot = Snapshot {
            settings,
            staffing: work::staffing(&project),
            work_items: work::items(&project, &goals),
            goals,
            jobs: vec![work::job(ids.2, now), schedules::paused(ids.2, now)],
            plugins: library::plugins()
                .into_iter()
                .chain([schedules::plugin()])
                .collect(),
            extension_proposals: vec![library::proposal(ids.2, now)],
            mcp_servers: library::server_statuses(),
            messengers: messenger_statuses,
            downloads,
            joshua_instances: engines,
            threads,
            projects: vec![project, site],
            catalogs: vec![catalog, prices],
            last_event: 1,
            ..a206_core::Snapshot::default()
        };
        // With the project's default agent, whom schedules can write to in it.
        let staffed = agents::staffed(&snapshot);
        let project = snapshot.projects[0].id;
        let mut threads = snapshot.threads.iter_mut();
        if let Some(thread) = threads.find(|thread| thread.title == "Draft the changelog") {
            thread.agent = staffed;
            thread.project = Some(project);
        }
        let agents = agents::answers(&snapshot);
        let (ticket, work) = work::answers(&snapshot, now);
        snapshot.user_tickets = work::for_user(&work, project);
        let schedules = schedules::answers(&snapshot, ticket, now);
        let graphs = graphs::answers(&snapshot, now);
        let library = library::answers(project);
        let files = files::answers(project, snapshot.projects[1].id);
        let joshua = joshua::answers();
        let imports = imports::answers(&snapshot);
        let answers = Rc::new(move |command: &_| {
            agents(command)
                .or_else(|| work(command))
                .or_else(|| schedules(command))
                .or_else(|| graphs(command))
                .or_else(|| library(command))
                .or_else(|| files(command))
                .or_else(|| joshua(command))
                .or_else(|| imports(command))
        });
        Self {
            snapshot,
            answers,
            vault: Rc::new(RefCell::new(
                SampleVault::new("rae").lend("rae", "ivo", ticket, now),
            )),
            profile: gateways::profile(),
            approving: ids.0,
            asking: ids.1,
            finished: ids.2,
        }
    }

    /// A gateway that shows this sample.
    pub fn gateway(self) -> Gateway {
        let runs = self.snapshot.threads.iter();
        let runs = runs.filter(|thread| thread.state == RunState::Running);
        let report = gateways::report(runs.count());
        let mut gateway = Gateway::preloaded(self.snapshot, self.answers);
        gateway.report = Some(report);
        gateway.vault = VaultPlace::Here(Broker::Sample(self.vault));
        let profile = Profile::Sample(self.profile);
        gateway.known = profile.gateways().unwrap_or_default();
        gateway.name = gateway
            .known
            .iter()
            .find(|known| known.default)
            .map(|known| known.name.clone());
        gateway.profile = Some(profile);
        gateway
    }

    /// The gateway of a sealed environment that holds this sample.
    #[cfg(unix)]
    pub fn within(self, seal: crate::environments::Seal) -> Gateway {
        self.vault.borrow_mut().environments.clear();
        let mut gateway = self.gateway();
        gateway.seal = Some(seal);
        gateway.known.clear();
        gateway.name = None;
        gateway
    }
}

fn thread_in(title: &str, state: RunState, at: u64) -> Thread {
    let mut thread = Thread::new(title.to_owned(), Mode::Chat);
    thread.state = state;
    thread.messages.push(message(Role::User, title, at));
    thread
}

fn approving(now: u64) -> Thread {
    let mut thread = Thread::new("Port the settings pages".to_owned(), Mode::Code);
    thread.state = RunState::Running;
    thread.messages.push(message(
        Role::User,
        "Move the **Appearance** and **Gateway** settings to the new window, and keep the labels short.",
        now - 9 * MINUTE,
    ));
    let arguments = r#"{"command":"cargo build -p a206-desktop"}"#;
    let mut reply = message(
        Role::Assistant,
        "I'll start with Appearance. The plan:\n\n1. List every design with a preview.\n2. Save the choice on the gateway at once.\n3. Follow the system scheme when *System* is picked.\n\n```rust\ntheme::apply(chosen, Some(window), cx);\n```",
        now - 8 * MINUTE,
    );
    reply.reasoning = "The theme comes from the gateway's settings, so a save must reach it before the window repaints.".to_owned();
    reply.tool_calls = vec![
        tool_call(
            "read_file",
            r#"{"path":"crates/ui/src/settings.rs"}"#,
            "succeeded",
            Some("412 lines"),
        ),
        tool_call("execute_command", arguments, "awaiting_approval", None),
    ];
    reply.tool_calls[1].hook_notes = vec![HookNote {
        extension: "agent206.lint".to_owned(),
        hook: "before-commands".to_owned(),
        event: HookEvent::PreToolUse,
        message: "escalated to Ask: a build writes outside the project".to_owned(),
    }];
    thread.approvals.push(ApprovalRequest {
        id: id(),
        message: reply.id,
        call: reply.tool_calls[1].id.clone(),
        tool: "execute_command".to_owned(),
        arguments: arguments.to_owned(),
        digest: name("digest"),
        capabilities: BTreeSet::from([Capability::Execute]),
        requested_at: now - 7 * MINUTE,
    });
    thread.messages.push(reply);
    thread
}

fn asking(now: u64) -> Thread {
    let mut thread = thread_in(
        "Set up the new laptop",
        RunState::Running,
        now - 30 * MINUTE,
    );
    let question = |question: &str, choices: &[&str], other| UserPrompt {
        id: id(),
        call: name("call"),
        question: question.to_owned(),
        choices: choices.iter().map(|choice| (*choice).to_owned()).collect(),
        other,
        requested_at: now - 28 * MINUTE,
    };
    thread.prompts = vec![
        question(
            "Which shell should I set up?",
            &["zsh", "fish", "bash"],
            false,
        ),
        question("What should the laptop be called?", &[], true),
    ];
    thread.folder_requests = vec![FolderRequest {
        id: id(),
        call: name("call"),
        path: "/home/me/dotfiles".into(),
        write: true,
        reason: "Your shell settings live there.".to_owned(),
        agent: None,
        helper: false,
        requested_at: now - 27 * MINUTE,
    }];
    thread.app_requests = vec![AppRequest {
        id: id(),
        call: name("call"),
        at: now - 26 * MINUTE,
        request: ChangeRequest {
            place: Place::Appearance.name().to_owned(),
            id: None,
            why: "You asked for dark everywhere.".to_owned(),
            changes: vec![ProposedValue {
                setting: Setting::ThemeScheme.name().to_owned(),
                value: "dark".into(),
            }],
            details: None,
        },
        state: AppRequestState::Open,
    }];
    thread
}

fn tool_call(
    tool: &str,
    arguments: &str,
    state: &str,
    output: Option<&str>,
) -> a206_core::ToolCall {
    serde_json::from_value(serde_json::json!({
        "id": name("call"),
        "tool": tool,
        "arguments": arguments,
        "digest": name("digest"),
        "state": state,
        "output": output,
    }))
    .unwrap_or_else(broken)
}

/// The sample itself is wrong: its JSON no longer fits the types.
fn broken<T>(error: impl std::fmt::Debug) -> T {
    panic!("sample: {error:?}")
}
