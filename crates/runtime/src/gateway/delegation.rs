//! The narrow gateway handle the subagent tools (`crate::delegation_tool`)
//! use to start and supervise a conversation's subagents.
//!
//! A [`Delegator`] can create a subagent (attenuated by `CreateSubagent`
//! exactly as a user-created one), send it a message, cancel its run and read
//! its state. It offers nothing that changes a grant, a permission, a model
//! set or an approval, so the tools holding it cannot widen any authority.
//!
//! The tool hosts hold the delegator and the gateway holds the tool hosts, so
//! the delegator keeps only a weak reference to them: dropping every gateway
//! still drops the hosts and everything they own. A gateway that gains a tool
//! host gets subagent tools of its own, bound to its own host list, so other
//! clones keep theirs.
//!
//! A subagent run is reserved, as a child of its parent's run token, before
//! the tool call that starts it returns, and only the delegator's own `Send`
//! for that reservation admits the run with it. Cancelling the parent
//! therefore also cancels a subagent whose run has not been admitted yet,
//! while other messages to the subagent neither take nor drop it.
use super::{Gateway, GatewayError, Result, poisoned};
use crate::{error::check, store::Store, tools::ToolHost};
use a206_core::*;
use a206_protocol::Request;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, PoisonError, RwLock, Weak},
};
use tokio_util::sync::CancellationToken;

pub(super) type HostList = Vec<Arc<dyn ToolHost>>;
/// The gateway's current tool hosts, for the delegator to run subagents with.
pub(super) type HostLink = Arc<RwLock<Weak<HostList>>>;
/// Subagent runs reserved by their parent's run and not yet admitted: the
/// subagent and its run token, by reservation.
pub(super) type Reserved = Arc<Mutex<BTreeMap<Reservation, (Id, CancellationToken)>>>;

/// One reserved subagent run, admitted only by the `Send` made for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Reservation(Id);

tokio::task_local! {
    /// The reservation the `Send` running in this task was made for.
    static ADMITTING: Reservation;
}

/// One gateway's subagent tools and the link to the hosts they run with.
#[derive(Clone, Default)]
pub(super) struct Binding {
    link: HostLink,
    host: Option<Arc<dyn ToolHost>>,
}

/// Why the delegator could not act.
#[derive(Debug, thiserror::Error)]
pub enum DelegatorError {
    #[error("the gateway is shutting down")]
    Closed,
    #[error("the conversation's run has ended")]
    NotRunning,
    #[error(transparent)]
    Gateway(#[from] GatewayError),
}
impl crate::error::Classified for DelegatorError {
    fn kind(&self) -> Option<ErrorKind> {
        match self {
            Self::Closed => Some(ErrorKind::Unavailable),
            Self::NotRunning => Some(ErrorKind::Conflict),
            Self::Gateway(error) => crate::error::classify(error),
        }
    }
}

/// A conversation that may delegate, as of one read.
#[derive(Debug, Clone)]
pub struct Caller {
    pub mode: Mode,
    pub model: Option<ModelKey>,
    pub subagent_models: BTreeSet<ModelKey>,
    pub capabilities: BTreeSet<Capability>,
    /// How many conversations it was delegated from.
    pub ancestors: usize,
    /// The team it coordinates or works for, if any.
    pub team: Option<Box<ThreadTeam>>,
    /// The agent whose run it is part of, if any: its helpers work as that
    /// agent, or borrow one of `routes` (RUN-050, RUN-053).
    pub agent: Option<String>,
    /// That agent's routes, as its definition lists them now; empty when it
    /// cannot be read.
    pub routes: Vec<String>,
    /// Whether it may start helpers: an agent's own conversation needs
    /// [`Capability::SpawnAgent`] in what it holds now (RUN-058); any other
    /// conversation needs only the helper models the user gave it.
    pub may_spawn: bool,
    /// Whether it is a helper: it may report its status to its parent
    /// with `helper_report` (RUN-059).
    pub has_parent: bool,
}
impl Caller {
    /// Whether its helpers work as its agent or one of the agent's routes
    /// (`CreateHelper`). A team in an agent's run keeps its member profiles.
    pub fn works_as_agent(&self) -> bool {
        self.agent.is_some() && self.team.is_none()
    }
    /// Whether its subagents start only from its team's member profiles.
    pub fn coordinates(&self) -> bool {
        self.team
            .as_ref()
            .is_some_and(|t| t.role == TeamRole::Coordinator)
    }
}
/// One direct subagent, as of one read.
#[derive(Debug, Clone)]
pub struct Child {
    pub id: Id,
    pub title: String,
    pub mode: Mode,
    pub model: Option<ModelKey>,
    pub state: RunState,
    pub capabilities: BTreeSet<Capability>,
    pub error: Option<ErrorReport>,
    /// The text of its latest assistant message.
    pub reply: Option<String>,
    /// Tool calls waiting for the user's approval.
    pub approvals: usize,
    /// The ID of the agent profile it was started from.
    pub profile: Option<String>,
    /// The tools its delegator named, when a model started it.
    pub tools: Option<BTreeSet<String>>,
    /// The ID of the agent it works as, for an agent's helper.
    pub works_as: Option<String>,
    /// The latest status it reported (RUN-059).
    pub report: Option<HelperReport>,
    /// It is paused, by its parent or the user.
    pub paused: bool,
}
impl Child {
    fn of(thread: &Thread) -> Self {
        Self {
            id: thread.id,
            title: thread.title.clone(),
            mode: thread.mode,
            model: thread.model.clone(),
            state: thread.state.clone(),
            capabilities: thread.grant.capabilities.clone(),
            error: thread.error.clone(),
            reply: thread
                .messages
                .iter()
                .rev()
                .find(|m| m.role == Role::Assistant)
                .map(|m| m.text.clone()),
            approvals: thread.approvals.len(),
            profile: thread.profile.as_ref().map(|p| p.id.clone()),
            tools: thread.named_tools.clone(),
            works_as: thread.works_as.as_ref().map(|a| a.id.clone()),
            report: thread.report.as_deref().cloned(),
            paused: thread.paused,
        }
    }
}

/// The subagent [`Delegator::create`] asks for, as `CreateSubagent` takes it.
#[derive(Debug, Clone)]
pub struct Spawn {
    pub title: String,
    pub mode: Mode,
    pub model: ModelKey,
    pub requested: BTreeSet<Capability>,
    /// The agent profile to start from.
    pub profile: Option<String>,
}

/// Starts and supervises subagents for the subagent tools.
pub struct Delegator {
    /// The gateway without its tool hosts, so holding it forms no cycle.
    base: Gateway,
    hosts: HostLink,
}

/// Threads delegated from `id`, directly or not.
pub(super) fn descendants(store: &Store, id: Id) -> Vec<Id> {
    let mut found = vec![];
    let mut seen = BTreeSet::from([id]);
    let mut next = vec![id];
    while let Some(parent) = next.pop() {
        for thread in &store.state.threads {
            if thread.parent == Some(parent) && seen.insert(thread.id) {
                found.push(thread.id);
                next.push(thread.id);
            }
        }
    }
    found
}

impl Gateway {
    pub(crate) fn delegator(&self) -> Delegator {
        let mut base = self.clone();
        base.tool_hosts = Arc::default();
        base.delegation.host = None;
        Delegator {
            base,
            hosts: self.delegation.link.clone(),
        }
    }
    /// Give this gateway subagent tools bound to its current tool hosts,
    /// replacing any it shares with the gateway it was cloned from.
    pub(super) fn bind_delegation(&mut self) {
        self.delegation.link = HostLink::default();
        let host: Arc<dyn ToolHost> = Arc::new(crate::delegation_tool::DelegationHost::new(
            self.delegator(),
        ));
        let hosts = Arc::make_mut(&mut self.tool_hosts);
        if let Some(old) = self.delegation.host.take() {
            hosts.retain(|h| !std::ptr::addr_eq(Arc::as_ptr(h), Arc::as_ptr(&old)));
        }
        hosts.push(host.clone());
        self.delegation.host = Some(host);
        // The link is new and unshared, so no writer can have poisoned it.
        *self
            .delegation
            .link
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&self.tool_hosts);
    }
}

/// Record `thread`'s run as running and return its token: the one reserved
/// for the `Send` in progress, if it was made for one, else a fresh one. The
/// caller holds the store lock, as `cancel_run` does, so a cancellation
/// always finds the token either reserved or running.
pub(super) fn admit(gateway: &Gateway, thread: Id) -> Result<CancellationToken> {
    let mut running = gateway.running.lock().map_err(poisoned("run"))?;
    let token = match ADMITTING.try_with(|r| *r) {
        Ok(reservation) => {
            let mut reserved = gateway.reserved.lock().map_err(poisoned("run"))?;
            match reserved.get(&reservation) {
                Some((child, _)) if *child == thread => reserved.remove(&reservation).map(|r| r.1),
                _ => None,
            }
        }
        Err(_) => None,
    }
    .unwrap_or_default();
    running.insert(thread, token.clone());
    Ok(token)
}

impl Delegator {
    /// The full gateway, while it is open.
    fn gateway(&self) -> Result<Gateway, DelegatorError> {
        let hosts = self
            .hosts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .upgrade()
            .ok_or(DelegatorError::Closed)?;
        let mut gateway = self.base.clone();
        gateway.tool_hosts = hosts;
        Ok(gateway)
    }
    /// Run `body` as a client request would, so it is admitted, journaled and
    /// checked like one; a refusal is the gateway's own report.
    async fn request(&self, body: Command) -> Result<Reply, ErrorReport> {
        let gateway = self.gateway().map_err(|e| crate::error::report(&e))?;
        match gateway
            .request(Request {
                id: Id::new_v4(),
                body,
            })
            .await
            .body
        {
            Reply::Error(report) => Err(report),
            reply => Ok(reply),
        }
    }

    /// The user's agent profiles, as their files are now.
    pub async fn profiles(&self) -> Result<AgentProfiles, ErrorReport> {
        self.base
            .agent_profiles()
            .await
            .map_err(|e| crate::error::report(&DelegatorError::from(e)))
    }
    /// The user's agent profile `id`, as its file is now.
    pub async fn profile(&self, id: String) -> Result<AgentProfile, ErrorReport> {
        self.base
            .agent_profile(id)
            .await
            .map_err(|e| crate::error::report(&DelegatorError::from(e)))
    }
    /// The model of `permitted` that `profile` names, if it names one.
    pub fn profile_model(
        &self,
        profile: &AgentProfile,
        permitted: &BTreeSet<ModelKey>,
    ) -> Result<Option<ModelKey>, ErrorReport> {
        let store = self
            .base
            .lock()
            .map_err(|e| crate::error::report(&DelegatorError::from(e)))?;
        crate::agent_profiles::model(profile, permitted, &store.state.settings.providers)
            .map_err(|e| crate::error::report(&e))
    }

    /// `caller` and its direct subagents.
    pub fn family(&self, caller: Id) -> Result<(Caller, Vec<Child>), ErrorReport> {
        self.read_family(caller)
            .map_err(|e| crate::error::report(&DelegatorError::from(e)))
    }
    fn read_family(&self, caller: Id) -> Result<(Caller, Vec<Child>)> {
        let store = self.base.lock()?;
        let thread = store.thread(caller)?;
        let mut ancestors = 0;
        let mut chain = vec![];
        let mut parent = thread.parent;
        while let Some(id) = parent {
            ancestors += 1;
            check(
                ancestors <= store.state.threads.len(),
                GatewayError::Invalid("conversation delegation is circular"),
            )?;
            let above = store.thread(id)?;
            chain.push(above);
            parent = above.parent;
        }
        let may_spawn = thread.agent.is_none()
            || crate::tools::scope_capabilities(thread, &chain).contains(&Capability::SpawnAgent);
        let agent = super::profiles::carrier(&store, caller)?;
        // Routes only shape what is offered; creating a helper checks them
        // again from the definition then.
        let routes = match &agent {
            Some(id) => {
                let agents = store.root.join(a206_core::agents::DIRECTORY);
                match crate::agents::find(&agents, id) {
                    Ok(found) => found.definition.routes,
                    Err(error) => {
                        crate::error::handle("read_helper_routes", &error);
                        vec![]
                    }
                }
            }
            None => vec![],
        };
        let children = store
            .state
            .threads
            .iter()
            .filter(|t| t.parent == Some(caller))
            .map(Child::of)
            .collect();
        Ok((
            Caller {
                mode: thread.mode,
                model: thread.model.clone(),
                subagent_models: thread.subagent_models.clone(),
                capabilities: thread.grant.capabilities.clone(),
                ancestors,
                team: thread.team.clone(),
                agent,
                routes,
                may_spawn,
                has_parent: thread.parent.is_some(),
            },
            children,
        ))
    }

    /// Create a subagent of `caller` exactly as `CreateSubagent` does, then
    /// give it only the tools `caller` named for its task (INV-011): each
    /// named tool keeps `caller`'s own setting, every other tool it is not
    /// set on is denied, and `withheld` is denied outright. Effective
    /// permissions are the minimum along the delegation chain, so a named
    /// tool never runs with more than `caller` has.
    pub async fn create(
        &self,
        caller: Id,
        spawn: Spawn,
        named: BTreeSet<String>,
        withheld: &[&str],
    ) -> Result<Child, ErrorReport> {
        let command = match spawn.profile {
            Some(profile) => Command::CreateProfileSubagent {
                parent: caller,
                title: spawn.title,
                mode: spawn.mode,
                model: spawn.model,
                requested: spawn.requested,
                profile,
            },
            None => Command::CreateSubagent {
                parent: caller,
                title: spawn.title,
                mode: spawn.mode,
                model: spawn.model,
                requested: spawn.requested,
            },
        };
        let reply = self.request(command).await?;
        let Reply::Thread(thread) = reply else {
            return Err(crate::error::report(&GatewayError::Invalid(
                "unexpected reply to CreateSubagent",
            )));
        };
        self.inherit(caller, thread.id, named, withheld)
            .map_err(|e| crate::error::report(&DelegatorError::from(e)))
    }
    /// Create a helper of `caller`, an agent's run, as `CreateHelper` does,
    /// then give it only the tools `caller` named, as [`Delegator::create`]
    /// does.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_helper(
        &self,
        caller: Id,
        title: String,
        model: ModelKey,
        requested: BTreeSet<Capability>,
        borrow: Option<String>,
        named: BTreeSet<String>,
        withheld: &[&str],
    ) -> Result<Child, ErrorReport> {
        let reply = self
            .request(Command::CreateHelper {
                parent: caller,
                title,
                model,
                requested,
                borrow,
            })
            .await?;
        let Reply::Thread(thread) = reply else {
            return Err(crate::error::report(&GatewayError::Invalid(
                "unexpected reply to CreateHelper",
            )));
        };
        self.inherit(caller, thread.id, named, withheld)
            .map_err(|e| crate::error::report(&DelegatorError::from(e)))
    }
    fn inherit(
        &self,
        caller: Id,
        child: Id,
        mut named: BTreeSet<String>,
        withheld: &[&str],
    ) -> Result<Child> {
        named.retain(|tool| !withheld.contains(&tool.as_str()));
        let mut store = self.base.lock()?;
        // The caller's settings of the named tools, the strictest of its
        // staffing's and its agent's where both set one: the caller's own
        // setting still caps the helper's at every call.
        let caller_thread = store.thread(caller)?;
        let mut permissions: BTreeMap<String, ToolPermission> = named
            .iter()
            .filter_map(|tool| {
                caller_thread
                    .strictest_tool_setting(tool)
                    .map(|permission| (tool.clone(), permission))
            })
            .collect();
        // Withheld tools stay denied even if the user later widens the list.
        for tool in withheld {
            permissions.insert((*tool).to_owned(), ToolPermission::Deny);
        }
        let thread = store.thread_mut(child)?;
        thread.tool_permissions = permissions;
        thread.named_tools = Some(named);
        let summary = Child::of(thread);
        store.persist(Some(EventKind::ThreadChanged { id: child }))?;
        Ok(summary)
    }

    /// Send `text` to `child` and wait for its run to end, as `Send` does,
    /// admitting the run with `reservation`'s token.
    pub async fn send(
        &self,
        child: Id,
        text: String,
        reservation: Reservation,
    ) -> Result<(), ErrorReport> {
        let send = self.request(Command::Send {
            thread: child,
            text,
            attachments: vec![],
            images: vec![],
        });
        ADMITTING.scope(reservation, send).await.map(drop)
    }

    /// Reserve `child`'s next run as part of `caller`'s current run, so
    /// cancelling `caller` cancels it even before it is admitted.
    pub fn reserve(&self, caller: Id, child: Id) -> Result<Reservation, ErrorReport> {
        self.reserve_run(caller, child)
            .map_err(|e| crate::error::report(&e))
    }
    fn reserve_run(&self, caller: Id, child: Id) -> Result<Reservation, DelegatorError> {
        let running = self.base.running.lock().map_err(poisoned("run"))?;
        let parent = running.get(&caller).ok_or(DelegatorError::NotRunning)?;
        let reservation = Reservation(Id::new_v4());
        self.base
            .reserved
            .lock()
            .map_err(poisoned("run"))?
            .insert(reservation, (child, parent.child_token()));
        Ok(reservation)
    }
    /// Drop `reservation` if its run was never admitted.
    pub fn release(&self, reservation: Reservation) {
        // A map of tokens is valid whatever a panicking writer left.
        self.base
            .reserved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&reservation);
    }

    /// Add `text` to `child`'s running native run.
    pub async fn steer(&self, child: Id, text: String) -> Result<(), ErrorReport> {
        self.request(Command::Steer {
            thread: child,
            text,
        })
        .await
        .map(drop)
    }
    /// Pause or resume `child`'s work and its own subagents', as the
    /// user's `PauseRun` and `ResumeRun` do.
    pub async fn pause(&self, child: Id, paused: bool) -> Result<(), ErrorReport> {
        let command = if paused {
            Command::PauseRun { thread: child }
        } else {
            Command::ResumeRun { thread: child }
        };
        self.request(command).await.map(drop)
    }
    /// Record `status` as the latest report of helper `helper` to the
    /// conversation that started it (RUN-059). It changes only the
    /// helper's own conversation.
    pub fn report(
        &self,
        helper: Id,
        status: String,
        detail: Option<String>,
        progress: Option<u8>,
    ) -> Result<HelperReport, ErrorReport> {
        self.record_report(helper, status, detail, progress)
            .map_err(|e| crate::error::report(&DelegatorError::from(e)))
    }
    fn record_report(
        &self,
        helper: Id,
        status: String,
        detail: Option<String>,
        progress: Option<u8>,
    ) -> Result<HelperReport> {
        let mut store = self.base.lock()?;
        let thread = store.thread_mut(helper)?;
        check(
            thread.parent.is_some(),
            GatewayError::Invalid("only a helper reports to a parent"),
        )?;
        let report = HelperReport {
            status,
            detail,
            progress,
            at: crate::provider::now(),
            number: thread.report.as_ref().map_or(1, |r| r.number + 1),
        };
        thread.report = Some(Box::new(report.clone()));
        store.persist(Some(EventKind::ThreadChanged { id: helper }))?;
        Ok(report)
    }
    /// Cancel `child`'s run and its own subagents' runs.
    pub async fn cancel(&self, child: Id) -> Result<(), ErrorReport> {
        self.request(Command::CancelRun { thread: child })
            .await
            .map(drop)
    }
}

/// Cancel `thread`'s run and those of every thread delegated from it,
/// including runs reserved and not yet admitted, transitioning running threads
/// through [`RunState::Cancelling`] until they settle (GW-009).
pub(super) fn cancel_run(gateway: &Gateway, thread: Id) -> Result<Reply> {
    let mut store = gateway.lock()?;
    cancel_locked(gateway, &mut store, thread)
}

/// Transition every running thread in `ids` to [`RunState::Cancelling`] and
/// persist the change so clients see cancellation in progress (GW-009).
fn mark_cancelling(store: &mut Store, ids: &[Id]) -> Result<()> {
    let ts = crate::provider::now();
    let mut changed = Vec::new();
    for &id in ids {
        if let Ok(t) = store.thread_mut(id)
            && t.state == a206_core::RunState::Running
        {
            t.state = a206_core::RunState::Cancelling;
            t.updated_at = ts;
            changed.push(EventKind::ThreadChanged { id });
        }
    }
    if !changed.is_empty() {
        store.persist_all(changed)?;
    }
    Ok(())
}

/// Cancel `thread`'s running run only if `message` started it, and the runs
/// delegated from it; a run the conversation reserved for a later message is
/// not this one. The store lock is held from the check to the cancellation,
/// as it is when a run is admitted and its message recorded; a run's
/// message is forgotten when it ends and when compaction takes the
/// conversation, so no other work can be stopped in between.
pub(super) fn cancel_run_of(gateway: &Gateway, thread: Id, message: Id) -> Result<Reply> {
    let mut store = gateway.lock()?;
    let started = gateway
        .origins
        .lock()
        .map_err(poisoned("run"))?
        .get(&thread)
        .is_some_and(|origin| *origin == message);
    let not_running = || GatewayError::NotFound("that message's run is not running");
    check(started, not_running())?;
    let mut cancelled = vec![thread];
    {
        let running = gateway.running.lock().map_err(poisoned("run"))?;
        running.get(&thread).ok_or_else(not_running)?.cancel();
        let reserved = gateway.reserved.lock().map_err(poisoned("run"))?;
        for id in descendants(&store, thread) {
            let mut hit = false;
            if let Some(token) = running.get(&id) {
                token.cancel();
                hit = true;
            }
            for (_, token) in reserved.values().filter(|(child, _)| *child == id) {
                token.cancel();
                hit = true;
            }
            if hit {
                cancelled.push(id);
            }
        }
    }
    mark_cancelling(&mut store, &cancelled)?;
    Ok(Reply::Ok)
}

pub(super) fn cancel_locked(gateway: &Gateway, store: &mut Store, thread: Id) -> Result<Reply> {
    let mut cancelled = Vec::new();
    {
        let running = gateway.running.lock().map_err(poisoned("run"))?;
        let reserved = gateway.reserved.lock().map_err(poisoned("run"))?;
        let tokens = |id: Id| {
            running.get(&id).into_iter().chain(
                reserved
                    .values()
                    .filter(move |(child, _)| *child == id)
                    .map(|(_, token)| token),
            )
        };
        let mut found = false;
        for token in tokens(thread) {
            token.cancel();
            found = true;
        }
        check(found, GatewayError::NotFound("thread is not running"))?;
        cancelled.push(thread);
        for id in descendants(store, thread) {
            let mut hit = false;
            for token in tokens(id) {
                token.cancel();
                hit = true;
            }
            if hit {
                cancelled.push(id);
            }
        }
    }
    mark_cancelling(store, &cancelled)?;
    Ok(Reply::Ok)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cancel_run_of_tests {
    use super::*;

    fn gateway() -> (tempfile::TempDir, Gateway, Id) {
        let directory = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(directory.path()).unwrap();
        let thread = a206_core::Thread::new("editor".into(), a206_core::Mode::Code);
        let id = thread.id;
        let mut store = gateway.lock().unwrap();
        store.state.threads.push(thread);
        store.persist(None).unwrap();
        drop(store);
        (directory, gateway, id)
    }

    #[test]
    fn only_the_run_a_message_started_is_cancelled_by_it() {
        let (_directory, gateway, thread) = gateway();
        let message = Id::new_v4();
        let run = CancellationToken::new();
        gateway.running.lock().unwrap().insert(thread, run.clone());
        gateway.origins.lock().unwrap().insert(thread, message);
        // Another message's run is not this one.
        assert!(cancel_run_of(&gateway, thread, Id::new_v4()).is_err());
        assert!(!run.is_cancelled());
        assert_eq!(cancel_run_of(&gateway, thread, message).unwrap(), Reply::Ok);
        assert!(run.is_cancelled());
    }

    #[test]
    fn a_late_cancel_leaves_compaction_and_reservations_alone() {
        let (_directory, gateway, thread) = gateway();
        let message = Id::new_v4();
        gateway
            .running
            .lock()
            .unwrap()
            .insert(thread, CancellationToken::new());
        gateway.origins.lock().unwrap().insert(thread, message);
        // The run ends; the app then compacts the conversation, as
        // `compact_now` registers its token.
        gateway.end_run(thread).unwrap();
        let compaction = CancellationToken::new();
        gateway
            .running
            .lock()
            .unwrap()
            .insert(thread, compaction.clone());
        assert!(cancel_run_of(&gateway, thread, message).is_err());
        assert!(!compaction.is_cancelled());
        // A run reserved for the conversation's next message is not the
        // ended one either.
        gateway.running.lock().unwrap().remove(&thread);
        gateway.origins.lock().unwrap().insert(thread, message);
        let reservation = CancellationToken::new();
        gateway
            .reserved
            .lock()
            .unwrap()
            .insert(Reservation(Id::new_v4()), (thread, reservation.clone()));
        assert!(cancel_run_of(&gateway, thread, message).is_err());
        assert!(!reservation.is_cancelled());
    }
}
