//! Agents: the persistent, named workers the user defines (docs/spec/agents.md).
//! The Agents page lists them; each has a page of its own with what it is,
//! the projects it is staffed on and its queue of tickets. Agents are files
//! in the gateway's profile, read fresh rather than from the snapshot.
use crate::{
    State, call,
    error::ErrorNotice,
    fresh::{Fresh, unexpected, use_fresh},
    route::Route,
};
use a206_core::{AgentSummary, Agents, Command, ErrorReport, Function, Reply};
use fc_dioxus::prelude::*;

mod editor;
mod page;
mod queue;
mod staffing;

pub(crate) use editor::AgentDialog;
pub(crate) use page::Agent;

fn decode_agents(reply: Reply) -> Result<Agents, ErrorReport> {
    match reply {
        Reply::Agents(agents) => Ok(agents),
        Reply::Error(report) => Err(report),
        _ => Err(unexpected("a list of agents")),
    }
}

fn decode_agent(reply: Reply) -> Result<a206_core::Agent, ErrorReport> {
    match reply {
        Reply::Agent(agent) => Ok(*agent),
        Reply::Error(report) => Err(report),
        _ => Err(unexpected("an agent")),
    }
}

/// Every agent the gateway can read. A hook.
pub(crate) fn use_agents() -> Fresh<Agents> {
    use_fresh(false, || Command::Agents, decode_agents)
}

/// What a function is for, in a line.
pub(crate) fn purpose(function: Function) -> &'static str {
    match function {
        Function::Chat => "Talks with you, answers questions and does light tasks.",
        Function::Plan => "Turns goals into tickets and plans; makes no edits.",
        Function::Code => "Implements changes in the project.",
        Function::Review => "Checks others' work; makes no edits.",
        Function::Research => "Finds and cites sources.",
        Function::Operate => {
            "Business work: documents, outside services, credentials and messages; no commands or git."
        }
        Function::Manage => {
            "Breaks work into tickets, hands them to its team and follows them to done."
        }
    }
}

/// An agent's avatar: its own glyph, or its initials.
#[component]
pub(crate) fn AgentAvatar(
    name: String,
    avatar: Option<String>,
    #[props(default)] size: AvatarSize,
) -> Element {
    rsx! { Avatar { name, initials: avatar, size, alt: Alt::Decorative } }
}

/// The agents on the Agents page, with any file that could not be used.
#[component]
pub(crate) fn AgentsCard() -> Element {
    let agents = use_agents();
    let mut creating = use_signal(|| false);
    let navigator = use_navigator();
    let staffed = crate::use_snapshot(|snapshot| {
        snapshot
            .staffing
            .iter()
            .map(|staffing| staffing.agent.clone())
            .collect::<Vec<_>>()
    });
    let listed = agents.value.read().clone();
    rsx! {
        crate::forms::PageSection { title: "Agents",
            note: "Named workers with a role, a personality and a function. An agent works only on the projects it is staffed on, with the access you give it there.",
            actions: rsx! {
                Button { variant: ButtonVariant::Primary, aria_haspopup: "dialog", aria_label: "New agent", onclick: move |_| creating.set(true),
                    Icon { name: IconName::Plus, size: IconSize::Sm } "New agent" }
            },
            if let Some(report) = (agents.failure)() {
                ErrorNotice { report, title: "Agents unavailable".to_string() }
                Cluster { Button { variant: ButtonVariant::Secondary, onclick: move |_| agents.reload(), "Try again" } }
            }
            match listed {
                None if (agents.failure)().is_some() => rsx! {},
                None => rsx! { Text { tone: TextTone::Muted, "Reading agents…" } },
                Some(listed) if listed.agents.is_empty() && listed.problems.is_empty() => rsx! {
                    EmptyState { compact: true,
                        icon: rsx! { Icon { name: IconName::User } },
                        title: rsx! { "No agents yet" },
                        body: rsx! { "Create an agent, then staff it on a project so it can take tickets and conversations there." },
                    }
                },
                Some(listed) => rsx! {
                    List { divided: true,
                        for agent in listed.agents.iter().cloned() {
                            AgentRow { key: "{agent.id}", projects: staffed.read().iter().filter(|id| **id == agent.id).count(), agent }
                        }
                    }
                    crate::agent_files::Problems { problems: listed.problems }
                },
            }
        }
        if creating() {
            AgentDialog { initial: None, onclose: move |_| creating.set(false),
                onsaved: move |id: String| {
                    creating.set(false);
                    agents.reload();
                    navigator.push(Route::Agent { id });
                } }
        }
    }
}

/// One agent in the list: a link to its page.
#[component]
fn AgentRow(agent: AgentSummary, projects: usize) -> Element {
    let staffed = match projects {
        0 => "Not staffed on a project".to_owned(),
        1 => "Staffed on 1 project".to_owned(),
        n => format!("Staffed on {n} projects"),
    };
    rsx! { ListItem {
        leading: rsx! { AgentAvatar { name: agent.name.clone(), avatar: agent.avatar.clone() } },
        headline: rsx! { "{agent.name}" },
        supporting: rsx! { "{agent.function.label()} · {staffed}" },
        trailing: rsx! { if agent.disabled { Badge { tone: BadgeTone::Warning, "Disabled" } } },
        action: ListAction::Link(Route::Agent { id: agent.id.clone() }.to_string()),
    } }
}

/// Sends a change to an agent as the app's own, so it is seen through even
/// if its page or dialog is left before the answer. While that is still shown, it
/// learns how it went (`busy` and `failure`) and `done` runs on success;
/// once it is gone, a refusal goes to the shell's error notice instead.
pub(super) fn send(
    mut state: State,
    command: Command,
    mut busy: Signal<bool>,
    mut failure: Signal<Option<ErrorReport>>,
    done: impl FnOnce() + 'static,
) {
    dioxus::core::spawn_forever(async move {
        let outcome = match call(command).await {
            Ok(Reply::Error(report)) | Err(report) => Err(report),
            Ok(_) => Ok(()),
        };
        let shown = busy.try_write().map(|mut busy| *busy = false).is_ok();
        match outcome {
            Ok(()) if shown => done(),
            Ok(()) => {}
            Err(report) => {
                let told = failure
                    .try_write()
                    .map(|mut failure| *failure = Some(report.clone()))
                    .is_ok();
                if !told {
                    state.error.set(Some(report));
                }
            }
        }
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::route::tests::Live;
    use a206_core::{
        Agent, AgentDraft, AgentQueue, AgentSummary, Agents, Command, Function, Project, Reply,
        Snapshot, Staffing, ToolBudget,
        tickets::{
            AgentBlock, Party, TicketKind, TicketPriority, TicketStatus, TicketSummary, WaitingOn,
            WaitingTicket,
        },
    };
    use uuid::Uuid;

    pub(crate) fn agent(id: &str, name: &str) -> Agent {
        Agent {
            definition: AgentDraft {
                id: id.into(),
                name: name.into(),
                role: format!("{name} ships the releases."),
                personality: Some("Calm and exact.".into()),
                function: Function::Code,
                instructions: "Run the checks before handing work on.".into(),
                model: None,
                helper_models: Vec::new(),
                capabilities: None,
                routes: Vec::new(),
                reviewers: Vec::new(),
                skills: Vec::new(),
                max_active: 2,
                accepts_from: Vec::new(),
                avatar: None,
                disabled: false,
            },
            digest: format!("digest-{}", Uuid::new_v4()),
        }
    }

    pub(crate) fn ticket(
        project: Uuid,
        number: u64,
        title: &str,
        status: TicketStatus,
    ) -> TicketSummary {
        TicketSummary {
            id: Uuid::new_v4(),
            key: format!("SHIP-{number}"),
            project,
            number,
            kind: TicketKind::Task,
            title: title.into(),
            status,
            priority: TicketPriority::High,
            owner: Party::Agent("rae".into()),
            assignee: Party::Agent("rae".into()),
            parent: None,
            depends_on: Default::default(),
            waiting: None,
            // Two hours in its status.
            status_since: crate::catalogs::now().saturating_sub(7_200),
            revision: 1,
        }
    }

    /// A project with Rae staffed on it as its default agent.
    pub(crate) fn staffed() -> (Snapshot, Uuid) {
        let mut snapshot = crate::empty_snapshot();
        // A provider, so first-run setup does not open over the page.
        snapshot.settings.providers.push(a206_core::ProviderConfig {
            id: Uuid::new_v4(),
            label: "Local".into(),
            base_url: "http://127.0.0.1:11434".into(),
            credential: None,
            api: Default::default(),
        });
        let project = Uuid::new_v4();
        snapshot.projects.push(Project {
            id: project,
            name: "Shipyard".into(),
            root: "/tmp/shipyard".into(),
            manager: Uuid::new_v4(),
        });
        snapshot.staffing.push(Staffing {
            agent: "rae".into(),
            project,
            capabilities: Function::Code.ceiling(),
            tool_permissions: Default::default(),
            budget: ToolBudget::default(),
            daily_tokens: None,
            default: true,
        });
        (snapshot, project)
    }

    /// The gateway's answers for Rae and its queue.
    pub(crate) fn answers(project: Uuid) -> impl Fn(&Command) -> Option<Reply> + 'static {
        let rae = agent("rae", "Rae Lindqvist");
        move |command| match command {
            Command::Agents => Some(Reply::Agents(Agents {
                agents: vec![AgentSummary::from(&rae)],
                problems: Vec::new(),
            })),
            Command::Agent { id } if id == "rae" => Some(Reply::Agent(Box::new(rae.clone()))),
            Command::AgentQueue { agent } if agent == "rae" => {
                Some(Reply::AgentQueue(Box::new(AgentQueue {
                    agent: "rae".into(),
                    max_active: 2,
                    active_count: 1,
                    active: vec![ticket(project, 3, "Tag the release", TicketStatus::Active)],
                    ready: vec![ticket(
                        project,
                        4,
                        "Write the changelog",
                        TicketStatus::Ready,
                    )],
                    waiting: vec![WaitingTicket {
                        ticket: ticket(project, 5, "Sign the installer", TicketStatus::Waiting),
                        on: Some(WaitingOn::User),
                        blocked: None::<AgentBlock>,
                    }],
                    in_review: Vec::new(),
                    reviewing: Vec::new(),
                    recently_closed: Vec::new(),
                })))
            }
            _ => None,
        }
    }

    #[test]
    fn the_agents_page_lists_each_agent_with_a_link_to_its_own_page() {
        let (snapshot, project) = staffed();
        let mut app = Live::app_answering("/agents", snapshot, answers(project));
        app.work();
        let html = app.html();
        assert!(html.contains("Rae"), "{html}");
        assert!(html.contains("href=\"/agents/rae\""), "{html}");
        assert!(html.contains("Staffed on 1 project"), "{html}");
        assert!(html.contains("New agent"), "{html}");
    }

    #[test]
    fn an_agents_page_shows_its_queue_projects_and_definition() {
        let (snapshot, project) = staffed();
        let mut app = Live::app_answering("/agents/rae", snapshot, answers(project));
        app.work();
        let html = app.html();
        assert!(html.contains("Rae Lindqvist ships the releases."), "{html}");
        // Its queue, grouped as it works the tickets.
        assert!(
            html.contains("Working 1 of at most 2 tickets at once"),
            "{html}"
        );
        assert!(html.contains("Tag the release"), "{html}");
        assert!(html.contains("Write the changelog"), "{html}");
        assert!(html.contains("Waiting on you"), "{html}");
        // Where it works, and what it is.
        assert!(html.contains("Shipyard"), "{html}");
        assert!(html.contains(">Default<"), "{html}");
        assert!(html.contains("Not chosen yet"), "{html}");
    }

    #[test]
    fn a_missing_agent_says_so_and_offers_the_list() {
        let (snapshot, project) = staffed();
        let mut app = Live::app_answering("/agents/nobody", snapshot, answers(project));
        app.work();
        let html = app.html();
        assert!(html.contains("Agent nobody unavailable"), "{html}");
        assert!(html.contains("href=\"/agents\""), "{html}");
    }

    #[test]
    fn new_agent_opens_its_steps_in_a_dialog() {
        let (snapshot, project) = staffed();
        let mut app = Live::app_answering("/agents", snapshot, answers(project));
        app.work();
        app.click_named("New agent");
        app.settle();
        let html = app.html();
        assert!(html.contains("aria-label=\"Agent steps\""), "{html}");
        assert!(html.contains("Who it is"), "{html}");
        assert!(html.contains("How it works"), "{html}");
    }
}
