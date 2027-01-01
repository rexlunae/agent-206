//! What the user can ask of the app from anywhere: through the search
//! dialog, the menus and the keyboard. Each does what a control on some page
//! does, and is offered only while that control would be.
use crate::chat::actions;
use crate::gateway::Gateway;
use crate::pages::Shell;
use crate::places::Place;
use crate::settings::gateway_page;
use crate::vault::{self, setup, unlock};
use crate::{
    agents, environments, extensions, gateways, graphs, helpers, imports, messengers, providers,
    schedules, start,
};
use a206_core::{Command, GatewayAction, Id, Thread, words};
use future_css_gpui::IconName;
use gpui_kit::{App, Entity, SharedString, Window};

/// Something to do, wherever the user is.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    Go(Place),
    /// Find a conversation, a message, a page or one of these.
    Search,
    New(New),
    /// To the conversation that is open.
    Talk(Talk),
    /// Show another gateway of the profile.
    Switch(String),
    Gateway(GatewayAction),
    AddGateway,
    Vault(OfVault),
    /// Open the window of a sealed environment.
    Environment(Id),
    LockEnvironments,
    /// Lock the environment this window shows.
    LockThis,
    Import,
    GetStarted,
    ToggleSidebar,
    About,
}

/// Something to make or add.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum New {
    Chat,
    Project,
    Agent,
    StarterAgents,
    Graph,
    Trigger,
    ScheduledMessage,
    Provider,
    Messenger,
    McpServer,
    Extension,
    Environment,
}

impl New {
    pub const ALL: [Self; 12] = [
        Self::Chat,
        Self::Project,
        Self::Agent,
        Self::StarterAgents,
        Self::Graph,
        Self::Trigger,
        Self::ScheduledMessage,
        Self::Provider,
        Self::Messenger,
        Self::McpServer,
        Self::Extension,
        Self::Environment,
    ];

    /// Whether a window has it, as [`Place::is_in`].
    pub fn is_in(self, sealed: bool) -> bool {
        let main_only = [
            Self::Agent,
            Self::StarterAgents,
            Self::Extension,
            Self::Environment,
        ];
        !(sealed && main_only.contains(&self))
    }

    fn label(self) -> &'static str {
        match self {
            Self::Chat => "New chat",
            Self::Project => "New project…",
            Self::Agent => "New agent…",
            Self::StarterAgents => "Add starter agents…",
            Self::Graph => "New graph…",
            Self::Trigger => "New trigger for an agent…",
            Self::ScheduledMessage => "Schedule a message…",
            Self::Provider => "Add a provider…",
            Self::Messenger => "Add a messenger…",
            Self::McpServer => "Add an MCP server…",
            Self::Extension => "Install an extension…",
            Self::Environment => "New sealed environment…",
        }
    }

    /// What else someone may call it.
    fn also(self) -> &'static str {
        match self {
            Self::Chat => "conversation",
            Self::Project => "folder",
            Self::Agent => "",
            Self::StarterAgents => "team planner coder reviewer researcher manager",
            Self::Graph => "workflow",
            Self::Trigger | Self::ScheduledMessage => "schedule",
            Self::Provider => "model api key",
            Self::Messenger => "telegram matrix discord slack irc signal beeper",
            Self::McpServer => "tools",
            Self::Extension => "plugin",
            Self::Environment => "incognito private",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Chat => IconName::Plus,
            Self::Project => Place::Projects.icon(),
            Self::Agent | Self::StarterAgents => Place::Agents.icon(),
            Self::Graph => Place::Graphs.icon(),
            Self::Trigger | Self::ScheduledMessage => Place::Schedules.icon(),
            Self::Provider => IconName::Sparkles,
            Self::Messenger => IconName::Mail,
            Self::McpServer => IconName::Terminal,
            Self::Extension => IconName::Download,
            Self::Environment => IconName::Lock,
        }
    }
}

/// Something to do to a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Talk {
    Stop,
    Pause,
    Resume,
    Compact,
    Details,
    Pin,
    Organize,
    Fork,
    Schedule,
    Helper,
    Archive,
    Delete,
}

impl Talk {
    pub const ALL: [Self; 12] = [
        Self::Stop,
        Self::Pause,
        Self::Resume,
        Self::Compact,
        Self::Details,
        Self::Pin,
        Self::Organize,
        Self::Fork,
        Self::Schedule,
        Self::Helper,
        Self::Archive,
        Self::Delete,
    ];

    fn suits(self, thread: &Thread) -> bool {
        match self {
            Self::Stop => thread.state.is_active(),
            Self::Pause => words::pausable(thread),
            Self::Resume => words::resumable(thread),
            Self::Compact => words::compactable(thread),
            Self::Helper => helpers::may_start(thread),
            _ => true,
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Stop => IconName::Stop,
            Self::Pause => IconName::Pause,
            Self::Resume => IconName::Play,
            Self::Compact => IconName::Minimize,
            Self::Details => IconName::Info,
            Self::Pin => IconName::Pin,
            Self::Organize => IconName::Bookmark,
            Self::Fork => IconName::GitBranch,
            Self::Schedule => IconName::Calendar,
            Self::Helper => IconName::User,
            Self::Archive => IconName::Folder,
            Self::Delete => IconName::Trash,
        }
    }
}

/// Something to do to the vault, where this window can reach it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfVault {
    Create,
    Unlock,
    Lock,
}

/// What decides which of these can be done.
#[derive(Debug, Clone, PartialEq)]
pub struct Now {
    /// The gateway takes commands.
    ready: bool,
    /// What the open conversation allows; `None` when none is open.
    talk: Option<Open>,
    gateway: Vec<gateway_page::Offer>,
    /// The profile's gateways the window does not show.
    pub others: Vec<String>,
    /// Whether the profile can name more gateways.
    adds: bool,
    vault: Option<OfVault>,
    /// The environments whose keys the vault holds: each one's name, and
    /// whether it is unlocked.
    pub environments: Vec<(Id, String, bool)>,
    /// The window is an environment's.
    pub sealed: bool,
    pub sidebar_open: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Open {
    allows: Vec<Talk>,
    pinned: bool,
    archived: bool,
}

impl Now {
    pub fn of(shell: &Shell, open: Option<Id>, sidebar_open: bool, cx: &App) -> Self {
        let gateway = shell.gateway.read(cx);
        let ready = gateway.ready();
        let thread = open.and_then(|id| gateway.snapshot.thread(id));
        let talk = thread.map(|thread| Open {
            allows: Talk::ALL
                .into_iter()
                .filter(|talk| ready && talk.suits(thread))
                .collect(),
            pinned: gateway.settings().pinned_threads.contains(&thread.id),
            archived: thread.annotations.archived,
        });
        let vault = shell.vault.read(cx);
        let status = vault.status.as_ref().filter(|_| !vault.busy);
        let environments = vault.environments.iter().flatten();
        let environments = environments.flat_map(|known| known.iter());
        Self {
            ready,
            talk,
            gateway: match gateway.busy {
                Some(_) => vec![],
                None => gateway_page::offers(gateway),
            },
            others: gateway.others(),
            adds: gateway.known.iter().any(|known| known.default),
            vault: status.map(|status| match (status.exists, status.unlocked) {
                (false, _) => OfVault::Create,
                (true, false) => OfVault::Unlock,
                (true, true) => OfVault::Lock,
            }),
            environments: environments
                .map(|known| {
                    let name = known.record.draft.name.clone();
                    (known.record.id, name, known.unlocked)
                })
                .collect(),
            sealed: gateway.is_sealed(),
            sidebar_open,
        }
    }

    /// When everything can be done, beside the gateways `others`.
    #[cfg(test)]
    pub fn all(others: Vec<String>) -> Self {
        Self {
            ready: true,
            talk: Some(Open {
                allows: Talk::ALL.into(),
                pinned: false,
                archived: false,
            }),
            gateway: gateway_page::Offer::all(),
            others,
            adds: true,
            vault: Some(OfVault::Lock),
            environments: vec![(Id::new_v4(), Id::new_v4().simple().to_string(), true)],
            sealed: false,
            sidebar_open: true,
        }
    }

    /// Whether this window has `act` at all, be it only at other times.
    pub fn has(&self, act: &Act) -> bool {
        match act {
            Act::Go(place) => place.is_in(self.sealed),
            Act::New(new) => new.is_in(self.sealed),
            // An environment's gateway and vault start and stop with it.
            Act::Import
            | Act::Switch(_)
            | Act::Gateway(_)
            | Act::AddGateway
            | Act::Vault(_)
            | Act::Environment(_)
            | Act::LockEnvironments => !self.sealed,
            Act::LockThis => self.sealed,
            Act::Search | Act::Talk(_) | Act::GetStarted | Act::ToggleSidebar | Act::About => true,
        }
    }

    /// Whether `act` can be done.
    pub fn allows(&self, act: &Act) -> bool {
        self.has(act) && self.allows_now(act)
    }

    fn allows_now(&self, act: &Act) -> bool {
        match act {
            Act::Go(_)
            | Act::Search
            | Act::GetStarted
            | Act::ToggleSidebar
            | Act::About
            | Act::LockThis => true,
            // Their keys are in the vault.
            Act::New(New::Environment) => self.vault == Some(OfVault::Lock),
            Act::Environment(id) => self.environments.iter().any(|(known, ..)| known == id),
            Act::LockEnvironments => self.environments.iter().any(|(.., unlocked)| *unlocked),
            Act::New(_) | Act::Import => self.ready,
            Act::Talk(talk) => self.talk.as_ref().is_some_and(|t| t.allows.contains(talk)),
            Act::Switch(name) => self.others.contains(name),
            Act::Gateway(action) => self.offer(*action).is_some(),
            Act::AddGateway => self.adds,
            Act::Vault(of) => self.vault == Some(*of),
        }
    }

    fn offer(&self, action: GatewayAction) -> Option<gateway_page::Offer> {
        let mut offers = self.gateway.iter().copied();
        offers.find(|offer| offer.action == action)
    }

    /// Everything that can be done now but going to a page, what it is most
    /// likely wanted for first.
    pub fn acts(&self) -> Vec<Act> {
        let talk = Talk::ALL.map(Act::Talk);
        let new = New::ALL.map(Act::New);
        let vault = [OfVault::Create, OfVault::Unlock, OfVault::Lock].map(Act::Vault);
        let gateway = self.gateway.iter().map(|offer| Act::Gateway(offer.action));
        let mut acts: Vec<Act> = talk.into_iter().chain(new).collect();
        acts.push(Act::Import);
        acts.push(Act::LockThis);
        acts.extend(
            self.environments
                .iter()
                .map(|(id, ..)| Act::Environment(*id)),
        );
        acts.push(Act::LockEnvironments);
        acts.extend(vault);
        acts.extend(self.others.iter().cloned().map(Act::Switch));
        acts.extend(gateway);
        acts.extend([
            Act::AddGateway,
            Act::GetStarted,
            Act::ToggleSidebar,
            Act::About,
        ]);
        acts.retain(|act| self.allows(act));
        acts
    }

    pub fn label(&self, act: &Act) -> SharedString {
        let open = self.talk.as_ref();
        match act {
            Act::Go(Place::Settings(section)) => section.label().into(),
            Act::Go(place) => place.label().into(),
            Act::Search => "Search…".into(),
            Act::New(new) => new.label().into(),
            Act::Talk(talk) => match talk {
                Talk::Stop => "Stop the reply",
                Talk::Pause => "Pause the reply",
                Talk::Resume => "Resume the reply",
                Talk::Compact => "Summarize earlier messages",
                Talk::Details => "Conversation details…",
                Talk::Pin if open.is_some_and(|open| open.pinned) => "Unpin the conversation",
                Talk::Pin => "Pin the conversation",
                Talk::Organize => "Group and tags…",
                Talk::Fork => "Fork the conversation",
                Talk::Schedule => "Schedule a message here…",
                Talk::Helper => "Start a helper…",
                Talk::Archive if open.is_some_and(|open| open.archived) => {
                    "Take the conversation out of the archive"
                }
                Talk::Archive => "Archive the conversation",
                Talk::Delete => "Delete the conversation…",
            }
            .into(),
            Act::Switch(name) => format!("Switch to {name}").into(),
            Act::Gateway(action) => match action {
                GatewayAction::Status => "Check the gateway",
                GatewayAction::Start => "Start the gateway",
                GatewayAction::Stop => "Stop the gateway…",
                GatewayAction::Restart => "Restart the gateway…",
                GatewayAction::RestartWhenIdle => "Restart the gateway when idle",
                GatewayAction::CancelRestart => "Let the gateway take new work",
                GatewayAction::Reconnect => "Reconnect to the gateway",
            }
            .into(),
            Act::AddGateway => "Add a gateway…".into(),
            Act::Vault(OfVault::Create) => "Create the vault…".into(),
            Act::Vault(OfVault::Unlock) => "Unlock the vault…".into(),
            Act::Vault(OfVault::Lock) => "Lock the vault".into(),
            Act::Environment(id) => {
                let mut known = self.environments.iter();
                let named = known.find(|(known, ..)| known == id);
                let name = named.map(|(_, name, _)| name.as_str()).unwrap_or_default();
                format!("Open {name}").into()
            }
            Act::LockEnvironments => "Lock all environments".into(),
            Act::LockThis => "Lock this environment".into(),
            Act::Import => "Import settings…".into(),
            Act::GetStarted => "Get started…".into(),
            Act::ToggleSidebar if self.sidebar_open => "Collapse sidebar".into(),
            Act::ToggleSidebar => "Expand sidebar".into(),
            Act::About => "About Agent 206".into(),
        }
    }

    /// What else someone may call `act`.
    pub fn also(act: &Act) -> &'static str {
        match act {
            Act::New(new) => new.also(),
            Act::Talk(Talk::Stop) => "cancel response",
            Act::Talk(Talk::Compact) => "compact context",
            Act::Talk(Talk::Helper) => "subagent team delegate",
            Act::Import => "rustyclaw claude code codex",
            Act::ToggleSidebar => "menu icons rail",
            Act::About => "version",
            Act::Switch(_) => "gateway",
            Act::Vault(_) => "password keys",
            Act::Environment(_) | Act::LockEnvironments => "sealed environment",
            _ => "",
        }
    }

    pub fn icon(&self, act: &Act) -> IconName {
        match act {
            Act::Go(Place::Settings(section)) => section.icon(),
            Act::Go(place) => place.icon(),
            Act::Search => IconName::Search,
            Act::New(new) => new.icon(),
            Act::Talk(talk) => talk.icon(),
            Act::Switch(_) | Act::AddGateway => IconName::Globe,
            Act::Gateway(action) => {
                let offer = self.offer(*action);
                offer.map_or(IconName::Globe, |offer| offer.icon)
            }
            Act::Vault(_) | Act::Environment(_) | Act::LockEnvironments | Act::LockThis => {
                IconName::Lock
            }
            Act::Import => IconName::Upload,
            Act::GetStarted => IconName::Star,
            Act::ToggleSidebar => IconName::Sidebar,
            Act::About => IconName::Info,
        }
    }
}

/// Do `act`, which [`Now::allows`], where `open` is the conversation that is
/// open. What only the window itself can do is left to it.
pub fn perform(shell: &Shell, act: Act, open: Option<Id>, window: &mut Window, cx: &mut App) {
    match act {
        Act::Go(place) => shell.go(place, window, cx),
        Act::New(new) => make(shell, new, window, cx),
        Act::Talk(talk) => {
            if let Some(id) = open {
                to(shell, talk, id, window, cx);
            }
        }
        Act::Switch(name) => shell.switch(&name, Place::Home, window, cx),
        Act::Gateway(action) => control(&shell.gateway, action, window, cx),
        Act::AddGateway => gateways::add(shell, None, window, cx),
        Act::Vault(OfVault::Create) => setup::create(&shell.vault, window, cx),
        Act::Vault(OfVault::Unlock) => unlock::open(&shell.vault, None, window, cx),
        Act::Vault(OfVault::Lock) => vault::lock(&shell.vault, window, cx),
        Act::Environment(id) => environments::open(&shell.vault, id, cx),
        Act::LockEnvironments => environments::lock_all(&shell.vault, window, cx),
        Act::LockThis => {
            if let Some(seal) = shell.gateway.read(cx).seal.clone() {
                seal.lock(&shell.gateway, cx);
            }
        }
        Act::Import => imports::open(shell, window, cx),
        Act::GetStarted => start::open(shell, window, cx),
        Act::About => start::about(shell, window, cx),
        Act::Search | Act::ToggleSidebar => {}
    }
}

fn make(shell: &Shell, new: New, window: &mut Window, cx: &mut App) {
    match new {
        New::Chat => crate::chat::new(shell, window, cx),
        New::Project => crate::pages::new_project(shell, window, cx),
        New::Agent => shell.new_agent(window, cx),
        New::StarterAgents => agents::starters::open(shell, window, cx),
        New::Graph => graphs::new(shell, window, cx),
        New::Trigger => schedules::new_trigger(shell, window, cx),
        New::ScheduledMessage => schedules::schedule_message(shell, None, window, cx),
        New::Provider => providers::add(shell, window, cx),
        New::Messenger => messengers::add(shell, window, cx),
        New::McpServer => extensions::add_server(shell, window, cx),
        New::Extension => extensions::install::open(shell, window, cx),
        New::Environment => environments::create(&shell.vault, window, cx),
    }
}

fn to(shell: &Shell, talk: Talk, id: Id, window: &mut Window, cx: &mut App) {
    let send = |doing, command, cx: &mut App| shell.send(doing, command, cx);
    match talk {
        Talk::Stop => send("Stopping", Command::CancelRun { thread: id }, cx),
        Talk::Pause => send("Pausing", Command::PauseRun { thread: id }, cx),
        Talk::Resume => send("Resuming", Command::ResumeRun { thread: id }, cx),
        Talk::Compact => send("Compacting", Command::CompactThread { thread: id }, cx),
        Talk::Details => crate::details::open(shell, id, window, cx),
        Talk::Pin => actions::pin(shell, id, cx),
        Talk::Organize => actions::organize(shell, id, window, cx),
        Talk::Fork => actions::fork(shell, id, None, window, cx),
        Talk::Schedule => schedules::schedule_message(shell, Some(id), window, cx),
        Talk::Helper => helpers::start::open(shell, id, window, cx),
        Talk::Archive => {
            let snapshot = &shell.gateway.read(cx).snapshot;
            let archived = snapshot.thread(id).is_some_and(|t| t.annotations.archived);
            actions::archive(shell, id, !archived, cx);
        }
        Talk::Delete => actions::delete(shell, id, window, cx),
    }
}

fn control(gateway: &Entity<Gateway>, action: GatewayAction, window: &mut Window, cx: &mut App) {
    let offers = gateway_page::offers(gateway.read(cx));
    if let Some(offer) = offers.into_iter().find(|offer| offer.action == action) {
        gateway_page::perform(gateway, offer, window, cx);
    }
}
