//! Triggers (TRG-001): rules that perform an action for their target agent
//! when their source fires. A clock source comes due on its schedule, read
//! by the same scheduler as jobs; an open-ticket action opens a ticket the
//! target agent owns, or comments on the one it opened last while that is
//! still open. A trigger carries no authority: each firing is checked
//! against the target agent's staffing as it is when it fires, and refused
//! with the reason when that does not allow it (TRG-002). A firing is saved
//! in the same transaction as the ticket it opened or updated (TRG-090).
use super::{
    Gateway, GatewayError, Result, check,
    tickets::{Changer, check_party, entries, staffed, stored, validate_draft},
};
use crate::{
    provider::now,
    schedule,
    store::{Fired, QueuedChange, Store, StoredTicket, TicketWrite, TriggerWrite},
};
use a206_core::{
    Capability, Command, Id, Reply, RunState,
    extension::Args,
    schedule::{Delivery, MAX_TRIGGER_TEXT},
    tickets::Requester,
    tickets::{Actor, Party, Ticket, TicketDraft, TicketEvent},
    triggers::{
        FIRED_AGAIN, Firing, FiringOutcome, HEARTBEAT_ASK, MAX_AGENT_TRIGGERS, MAX_CHAIN,
        MAX_MESSAGE, MAX_TRIGGERS, MESSAGE_HEADER, TicketChangeKind, Trigger, TriggerAction,
        TriggerAuthor, TriggerCursor, TriggerDraft, TriggerPage, TriggerSource, trigger_message,
    },
};
use a206_protocol::Request;
use serde_bytes::ByteBuf;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

/// Room a ticket-event trigger's brief leaves for the change it reports,
/// so the ticket it opens always fits [`a206_core::tickets::MAX_BRIEF`].
const EVENT_ROOM: usize = 1024;
/// The most a change's description takes, leaving room for its heading.
const MAX_DESCRIPTION: usize = EVENT_ROOM - 64;

/// Room a send-message action's text leaves in a conversation's 128 KiB
/// message for the line naming the trigger and what a ticket change reports.
const MESSAGE_ROOM: usize = 2048;
/// Room an open-ticket action's brief leaves for what a heartbeat or
/// extension check reports; the report is cut to what is left.
const CHECK_ROOM: usize = 4 * 1024;
/// Heading over what a heartbeat reports (TRG-070).
const HEARTBEAT_HEADING: &str = "From HEARTBEAT.md";
/// Heading over what an extension check reports (TRG-070).
const EXTENSION_HEADING: &str = "From the extension check";
/// Most clock triggers fired in one pass (TRG-013).
pub const FIRE_BURST: usize = 4;
/// Seconds between passes while more clock triggers are due than one pass
/// fires (TRG-013).
pub const FIRE_SPREAD: u64 = 2;
/// How soon a due trigger whose check is still running, and whose schedule
/// stopped resolving, is looked at again.
const CHECK_RECHECK: u64 = 60;

/// Encoded bytes a page of triggers stops before: well inside one reply
/// frame, with room for the reply around it.
const TRIGGER_PAGE: usize = 3 * 1024 * 1024;

const MAX_NAME: usize = 200;
/// Longest extension or extension trigger ID an extension check names.
const MAX_EXTENSION_ID: usize = 64;
const MAX_AGENT_ID: usize = 64;
/// Longest link target a ticket filter matches, as a ticket's links are.
const MAX_LINK: usize = 2048;
/// Queued ticket changes looked at in one pass.
const CHANGES_PER_PASS: u32 = 64;

/// A send-message firing's claim on its conversation, from when it fires
/// until its run's reply is back.
#[derive(Debug, Clone)]
pub(super) struct RunClaim {
    firing: Id,
    /// The ticket-event firings behind it, ending with its own; empty for
    /// a clock firing.
    pub(super) chain: Vec<Id>,
    /// The conversation's message count when it was claimed: once the
    /// conversation is idle with more, the claimed run has ended, though
    /// its reply may not be back yet.
    messages: usize,
}

/// A send-message firing's run, sent in the background.
struct Sending {
    trigger: Id,
    firing: Id,
    conversation: Id,
    message: String,
    /// Whether it is a heartbeat's, so a reply of exactly `HEARTBEAT_OK`
    /// ends it quiet (TRG-022).
    heartbeat: bool,
    /// For an extension check, the cursor it keeps once the run is not
    /// refused, with the check it was read for (TRG-032).
    kept: Option<Kept>,
}

/// A cursor an extension check returned, kept once the firing acts, for
/// the trigger as it was when the check read it.
#[derive(Debug, Clone)]
struct Kept {
    cursor: Option<ByteBuf>,
    check: CheckIdentity,
}

/// What an extension check's cursor belongs to: the extension, the check
/// and its arguments, for the project and agent the trigger targets. A
/// schedule-only edit keeps the cursor; any other change starts afresh.
#[derive(Debug, Clone, PartialEq)]
struct CheckIdentity {
    project: Id,
    agent: String,
    extension: String,
    check: String,
    /// The arguments as encoded, so a float compares by its bits and an
    /// unchanged NaN argument is the same check.
    args: Vec<u8>,
}

impl CheckIdentity {
    fn of(project: Id, agent: &str, source: &TriggerSource) -> Option<Self> {
        match source {
            TriggerSource::ExtensionCheck {
                extension,
                check,
                args,
                ..
            } => Some(Self {
                project,
                agent: agent.to_owned(),
                extension: extension.clone(),
                check: check.clone(),
                args: encoded(args),
            }),
            TriggerSource::Clock { .. }
            | TriggerSource::Heartbeat { .. }
            | TriggerSource::TicketEvent { .. } => None,
        }
    }

    fn of_trigger(trigger: &Trigger) -> Option<Self> {
        Self::of(trigger.project, &trigger.agent, &trigger.source)
    }
}

/// What fired a trigger.
#[derive(Debug, Clone, Default)]
struct Spark {
    /// The time a clock source was due; none for any other firing.
    due: Option<u64>,
    /// For a clock firing, the time its next one is counted after: when
    /// its pass found it due, which may be earlier than when it fires if
    /// the pass was spread (TRG-013). Times it missed before then are
    /// fired once (TRG-012); later ones still fire.
    advance_from: Option<u64>,
    /// What the source reports, appended to the ticket it opens or the
    /// comment it adds (TRG-070).
    text: Option<(String, String)>,
    /// The ticket-event firings that led to this one (TRG-041).
    chain: Vec<Id>,
    /// The queued ticket change it answers, with its number.
    answers: Option<(i64, QueuedChange)>,
}
impl Spark {
    fn by_hand(&self) -> bool {
        self.due.is_none() && self.answers.is_none()
    }
}

impl Gateway {
    /// See [`a206_core::Command::Triggers`]. A page holds at least one
    /// trigger and stops before [`TRIGGER_PAGE`] encoded bytes, so every
    /// page fits one reply however long the triggers' texts are.
    pub(super) fn list_triggers(
        &self,
        project: Option<Id>,
        after: Option<TriggerCursor>,
    ) -> Result<TriggerPage> {
        let all = self.lock()?.triggers(project)?;
        Ok(page_of(all, after, TRIGGER_PAGE))
    }

    /// `draft`, refused when its extension check does not name an
    /// installed extension's declared trigger with arguments matching its
    /// parameters exactly (TRG-030).
    fn checked_source(&self, draft: TriggerDraft) -> Result<TriggerDraft> {
        if let TriggerSource::ExtensionCheck {
            extension,
            check: name,
            args,
            ..
        } = &draft.source
        {
            self.extensions.trigger_args(extension, name, args)?;
        }
        Ok(draft)
    }

    /// See [`a206_core::Command::TriggerFirings`].
    pub(super) fn trigger_firings(&self, id: Id) -> Result<Vec<Firing>> {
        let store = self.lock()?;
        found(&store, id)?;
        Ok(store.trigger_firings(id)?)
    }

    /// Add a trigger (TRG-001). Its target must be an agent staffed on its
    /// project; whether that still holds is checked again at each firing.
    pub(super) fn add_trigger(
        &self,
        draft: TriggerDraft,
        author: TriggerAuthor,
    ) -> Result<Trigger> {
        self.add_trigger_from(draft, author, None)
    }

    /// [`Self::add_trigger`]; for an agent's own add, `caller` is the
    /// conversation it calls from, checked under the same lock as the save.
    fn add_trigger_from(
        &self,
        draft: TriggerDraft,
        author: TriggerAuthor,
        caller: Option<Id>,
    ) -> Result<Trigger> {
        let created = now();
        let draft = self.checked_source(checked(draft, created)?)?;
        let next = first_due(&draft.source, created)?;
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.lock()?;
        target(&store, &agents, &draft)?;
        check(
            store.trigger_count()? < MAX_TRIGGERS,
            GatewayError::Conflict("a gateway keeps at most 256 triggers; remove one first"),
        )?;
        if let TriggerAuthor::Agent(by) = &author {
            let conversation = caller.ok_or(GatewayError::Denied(
                "an agent adds triggers only from its own conversation",
            ))?;
            agent_may_add(&store, &agents, by, conversation, &draft, &author)?;
        }
        let trigger = Trigger {
            id: Id::new_v4(),
            name: draft.name,
            project: draft.project,
            agent: draft.agent,
            source: draft.source,
            action: draft.action,
            enabled: true,
            author,
            created,
            next,
            last: None,
            opened: None,
            cursor: None,
            revision: 1,
        };
        save(&mut store, &trigger)?;
        drop(store);
        self.jobs_changed.notify_one();
        Ok(trigger)
    }

    /// See [`a206_core::Command::EditTrigger`]. The history, enabled state
    /// and author stay; a new schedule starts from now.
    pub(super) fn edit_trigger(
        &self,
        id: Id,
        expected_revision: u64,
        draft: TriggerDraft,
    ) -> Result<Trigger> {
        let at = now();
        let draft = self.checked_source(checked(draft, at)?)?;
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.lock()?;
        let mut trigger = found(&store, id)?;
        check(
            trigger.revision == expected_revision,
            GatewayError::Conflict("the trigger changed since it was read"),
        )?;
        target(&store, &agents, &draft)?;
        // Only a new schedule must still come due; an unchanged one keeps
        // when it is next due, or that it is done.
        if draft.source != trigger.source {
            let next = first_due(&draft.source, at)?;
            if trigger.enabled {
                trigger.next = next;
            }
        }
        // What an extension kept was for the check as it was; a new
        // schedule alone does not change what it reads (TRG-032).
        if CheckIdentity::of(draft.project, &draft.agent, &draft.source)
            != CheckIdentity::of_trigger(&trigger)
        {
            trigger.cursor = None;
        }
        // A ticket of another project or agent is no longer this trigger's
        // to comment on.
        if draft.project != trigger.project || draft.agent != trigger.agent {
            trigger.opened = None;
        }
        trigger.name = draft.name;
        trigger.project = draft.project;
        trigger.agent = draft.agent;
        trigger.source = draft.source;
        trigger.action = draft.action;
        trigger.revision = next_revision(&trigger)?;
        save(&mut store, &trigger)?;
        drop(store);
        self.jobs_changed.notify_one();
        Ok(trigger)
    }

    /// Enable or disable a trigger. Enabling starts its schedule from now:
    /// times passed while it was disabled are skipped.
    pub(super) fn set_trigger_enabled(&self, id: Id, enabled: bool) -> Result<Trigger> {
        let mut store = self.lock()?;
        let mut trigger = found(&store, id)?;
        trigger.next = if enabled {
            first_due(&trigger.source, now())?
        } else {
            None
        };
        trigger.enabled = enabled;
        trigger.revision = next_revision(&trigger)?;
        save(&mut store, &trigger)?;
        drop(store);
        self.jobs_changed.notify_one();
        Ok(trigger)
    }

    /// Remove a trigger and its history. What it made stays.
    pub(super) fn remove_trigger(&self, id: Id) -> Result<()> {
        let mut store = self.lock()?;
        let trigger = found(&store, id)?;
        let fired = Fired {
            writes: vec![TriggerWrite::Remove(id)],
            ..Fired::default()
        };
        store.persist_triggers(&fired, &[trigger.project], &[], &[])?;
        Ok(())
    }

    /// Fire a trigger now, by hand, leaving its schedule as it is.
    pub(super) fn fire_trigger_now(&self, id: Id) -> Result<Trigger> {
        let trigger = self.fire_trigger(id, now(), Spark::default())?;
        self.tickets_changed();
        Ok(trigger)
    }

    /// Fire every enabled trigger due at `now` once, however many of its
    /// times passed since it last fired (TRG-012), and schedule its next
    /// time. At most [`FIRE_BURST`] fire in one pass, earliest due first;
    /// the rest come due [`FIRE_SPREAD`] seconds later, so many triggers
    /// due at one moment do not start all their runs at once (TRG-013).
    /// Returns when the next trigger is due. Nothing fires while the
    /// gateway drains or stops.
    pub fn fire_due_triggers(&self, now: u64) -> Result<Option<u64>> {
        let Some(_work) = self.begin_background_work()? else {
            return Ok(None);
        };
        // A pass woken early (by a change elsewhere) keeps the spread.
        let (resume, found) = *self
            .triggers_spread
            .lock()
            .map_err(super::poisoned("triggers_spread"))?;
        if now < resume {
            return Ok(Some(resume));
        }
        let mut due: Vec<(u64, Id)> = self
            .lock()?
            .triggers(None)?
            .into_iter()
            .filter(|trigger| trigger.enabled)
            .filter_map(|trigger| Some((trigger.next.filter(|at| *at <= now)?, trigger.id)))
            .collect();
        due.sort_unstable();
        let waiting = due.len() > FIRE_BURST;
        due.truncate(FIRE_BURST);
        // While a spread runs, schedules advance from when its first pass
        // looked, so a time that came due while a trigger waited its turn
        // is fired later rather than skipped.
        let found = if resume == 0 { now } else { found.min(now) };
        *self
            .triggers_spread
            .lock()
            .map_err(super::poisoned("triggers_spread"))? = if waiting {
            (now.saturating_add(FIRE_SPREAD), found)
        } else {
            (0, 0)
        };
        let fired = !due.is_empty();
        for (at, id) in due {
            let spark = Spark {
                due: Some(at),
                advance_from: Some(found.max(at)),
                ..Spark::default()
            };
            if let Err(error) = self.fire_trigger(id, now, spark) {
                crate::error::handle("fire_trigger", &error);
            }
        }
        if fired {
            self.tickets_changed();
        }
        if waiting {
            return Ok(Some(now.saturating_add(FIRE_SPREAD)));
        }
        Ok(self
            .lock()?
            .triggers(None)?
            .iter()
            .filter(|trigger| trigger.enabled)
            .filter_map(|trigger| trigger.next)
            .min())
    }

    /// Fire the ticket-event triggers each queued ticket change matches,
    /// once each (TRG-040), then forget the change. A trigger never fires
    /// on a ticket it opened or on its own change, and a chain of such
    /// firings is refused at its fifth step (TRG-041). Returns whether any
    /// trigger fired, or more changes wait, so the supervisor looks again.
    pub fn answer_ticket_changes(&self) -> Result<bool> {
        let Some(_work) = self.begin_background_work()? else {
            return Ok(false);
        };
        let queued = self.lock()?.queued_ticket_changes(CHANGES_PER_PASS)?;
        // More wait: the next pass takes them.
        let mut fired = queued.len() == CHANGES_PER_PASS as usize;
        for (n, change, answered) in queued {
            let triggers = self.lock()?.triggers(Some(change.ticket.project))?;
            for trigger in triggers {
                if answered.contains(&trigger.id) || !fires_on(&trigger, &change) {
                    continue;
                }
                let spark = Spark {
                    due: None,
                    advance_from: None,
                    text: Some(("From a ticket change".to_owned(), describe(&change))),
                    chain: change.chain.clone(),
                    answers: Some((n, change.clone())),
                };
                self.fire_trigger(trigger.id, now(), spark)?;
                fired = true;
            }
            self.lock()?.forget_ticket_change(n)?;
        }
        if fired {
            self.tickets_changed();
        }
        Ok(fired)
    }

    /// Fire `id` at `at` for `spark`. The firing and what it changed are
    /// saved together. A heartbeat or extension check is saved running,
    /// then read in the background, and acts once it has read something.
    fn fire_trigger(&self, id: Id, at: u64, spark: Spark) -> Result<Trigger> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        // Taken before the store: a message's run outlives this call, and
        // none starts once the gateway drains.
        let work = self.begin_background_work()?;
        let mut store = self.lock()?;
        let mut trigger = found(&store, id)?;
        // A ticket change is answered only by the trigger as it is now:
        // still enabled, in the ticket's project, matching it, and enabled
        // as it is since before the change was queued.
        if let Some((n, change)) = &spark.answers
            && (!fires_on(&trigger, change) || *n <= store.trigger_cutoff(id)?)
        {
            return Ok(trigger);
        }
        let due = spark.due;
        if let Some(due) = due {
            // Fired already, or changed since it was found due.
            if !trigger.enabled || trigger.next != Some(due) {
                return Ok(trigger);
            }
        }
        // A check still running covers this time too: two checks of one
        // trigger would each judge from the same cursor.
        if still_checking(&trigger) {
            check(
                due.is_some(),
                GatewayError::Conflict(
                    "this trigger's check is still running; fire it again once it ends",
                ),
            )?;
            // A schedule that stopped resolving is looked at again shortly,
            // and paused once the check has ended.
            trigger.next = match schedule_after(&trigger.source, at) {
                Ok(next) => next,
                Err(_) => Some(at.saturating_add(CHECK_RECHECK)),
            };
            trigger.enabled = trigger.next.is_some();
            save(&mut store, &trigger)?;
            return Ok(trigger);
        }
        let firing = Firing {
            id: Id::new_v4(),
            at,
            due,
            by_hand: spark.by_hand(),
            chain: spark.chain.clone(),
            outcome: FiringOutcome::Running,
            ended: None,
            delivery: None,
        };
        let refuse = |store: &mut Store, trigger: Trigger, error: GatewayError| {
            let report = crate::error::handle("fire_trigger", &error);
            finish(
                store,
                trigger,
                &spark,
                &firing,
                at,
                FiringOutcome::Refused(report),
            )
        };
        if due.is_some() {
            match schedule_after(&trigger.source, spark.advance_from.unwrap_or(at)) {
                Ok(next) => {
                    trigger.next = next;
                    trigger.enabled = next.is_some();
                }
                // A schedule that stopped resolving (a time zone removed from
                // the system) is paused with the reason, never retried blindly.
                Err(error) => {
                    trigger.next = None;
                    trigger.enabled = false;
                    return refuse(&mut store, trigger, error);
                }
            }
        }
        // A chain of ticket-event firings stops here (TRG-041).
        if spark.chain.len() >= MAX_CHAIN {
            return refuse(
                &mut store,
                trigger,
                GatewayError::Conflict(
                    "a chain of ticket-event triggers stops after 4 firings; the firing records the chain",
                ),
            );
        }
        // The target agent's staffing decides, as it is now (TRG-002).
        let allowed = check_party(
            &store,
            &agents,
            trigger.project,
            &Party::Agent(trigger.agent.clone()),
        );
        if let Err(error) = allowed {
            return refuse(&mut store, trigger, error);
        }
        if trigger.source.checks() {
            let Some(work) = work else {
                return refuse(&mut store, trigger, GatewayError::Draining);
            };
            trigger.last = Some(firing.clone());
            save(&mut store, &trigger)?;
            drop(store);
            // Detached: `work` keeps a graceful stop waiting for the check
            // and what it starts; a stop before it ends leaves the firing
            // `Unrecorded` (TRG-091).
            drop(tokio::spawn(self.clone().check_then_act(
                trigger.clone(),
                firing,
                spark,
                work,
            )));
            return Ok(trigger);
        }
        self.act(&mut store, &agents, trigger, firing, &spark, work, None, at)
    }

    /// Perform `trigger`'s action for `firing`, which its source fired with
    /// `spark`, at `at`. `kept`, for an extension check, is the cursor it
    /// keeps once the action is not refused (TRG-032): with the ticket it
    /// opens or comments on, or once the run it sends is not refused.
    #[allow(clippy::too_many_arguments)]
    fn act(
        &self,
        store: &mut Store,
        agents: &Path,
        mut trigger: Trigger,
        firing: Firing,
        spark: &Spark,
        work: Option<super::BackgroundWork>,
        kept: Option<Kept>,
        at: u64,
    ) -> Result<Trigger> {
        let refuse = |store: &mut Store, trigger: Trigger, error: GatewayError| {
            let report = crate::error::handle("fire_trigger", &error);
            finish(
                store,
                trigger,
                spark,
                &firing,
                at,
                FiringOutcome::Refused(report),
            )
        };
        // Only for the check the trigger still runs.
        let kept =
            kept.filter(|kept| Some(&kept.check) == CheckIdentity::of_trigger(&trigger).as_ref());
        // The changes this firing makes carry the chain on, when a ticket
        // change fired it.
        let chain = match trigger.source {
            TriggerSource::TicketEvent { .. } => {
                let mut chain = spark.chain.clone();
                chain.push(trigger.id);
                chain
            }
            TriggerSource::Clock { .. }
            | TriggerSource::Heartbeat { .. }
            | TriggerSource::ExtensionCheck { .. } => vec![],
        };
        let answers = spark.answers.as_ref().map(|(n, _)| (*n, trigger.id));
        let report = spark
            .text
            .as_ref()
            .map(|(heading, text)| (heading.as_str(), text.as_str()));
        let (template, coalesce) = match trigger.action.clone() {
            TriggerAction::OpenTicket { template, coalesce } => (template, coalesce),
            TriggerAction::SendMessage {
                conversation, text, ..
            } => {
                // The conversation is still the agent's in the project, and
                // idle: a busy one refuses the firing, never queues it
                // (TRG-080, TRG-081).
                let ready =
                    agent_conversation(store, trigger.project, &trigger.agent, conversation)
                        .and_then(|thread| {
                            check(
                                thread.state != RunState::Running,
                                GatewayError::Conflict(
                                    "the trigger's conversation is already running",
                                ),
                            )?;
                            Ok(thread.messages.as_slice())
                        });
                let ready =
                    ready.and_then(|messages| Ok((messages, work.ok_or(GatewayError::Draining)?)));
                // Claimed with the chain under the store lock, before the
                // send is spawned: of two firings for one idle conversation
                // only the first goes on, and the chain stays its run's
                // until that run ends (TRG-041, TRG-081). A claim whose own
                // run has ended while its reply is still on its way back
                // gives way: the conversation is idle again.
                let ready = ready.and_then(|(messages, work)| {
                    let mut claims = self
                        .run_chains
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let claim = RunClaim {
                        firing: firing.id,
                        chain: chain.clone(),
                        messages: messages.len(),
                    };
                    claim_conversation(&mut claims, conversation, messages, claim)?;
                    Ok(work)
                });
                let work = match ready {
                    Ok(work) => work,
                    Err(error) => return refuse(store, trigger, error),
                };
                trigger.last = Some(firing.clone());
                let fired = Fired {
                    writes: vec![TriggerWrite::Save(Box::new(trigger.clone()))],
                    chain: vec![],
                    answers,
                };
                if let Err(error) = store.persist_triggers(&fired, &[trigger.project], &[], &[]) {
                    self.release_conversation(conversation, firing.id);
                    return Err(error.into());
                }
                // A heartbeat's own message asks for the checklist to be
                // worked through, unless the trigger says what to do.
                let heartbeat = matches!(trigger.source, TriggerSource::Heartbeat { .. });
                let text = if heartbeat && text.trim().is_empty() {
                    HEARTBEAT_ASK
                } else {
                    text.as_str()
                };
                let message = trigger_message(&trigger, firing.id, text, report);
                let gateway = self.clone();
                // Detached: the run belongs to the conversation, where the
                // user sees and can cancel it; `work` keeps a graceful stop
                // waiting until its reply is posted.
                drop(tokio::spawn(gateway.send_triggered(
                    Sending {
                        trigger: trigger.id,
                        firing: firing.id,
                        conversation,
                        message,
                        heartbeat,
                        kept,
                    },
                    work,
                )));
                return Ok(trigger);
            }
        };
        // Kept in the same transaction as the ticket it opens or comments
        // on; a refusal saves the trigger as it was.
        let unkept = trigger.cursor.clone();
        if let Some(kept) = kept {
            trigger.cursor = kept.cursor;
        }
        // While the ticket it opened last is open, a coalescing trigger
        // comments on it; once it closed or is gone, it opens another.
        if let Some(ticket) = trigger.opened.filter(|_| coalesce)
            && let Ok(StoredTicket { ticket, number }) = stored(store, ticket)
            && ticket.status.is_open()
        {
            let line = format!("{FIRED_AGAIN}{}", trigger.name);
            let text = match report {
                Some((_, text)) => {
                    let room = a206_core::tickets::MAX_COMMENT.saturating_sub(line.len() + 2);
                    format!("{line}\n\n{}", fit(text, room))
                }
                None => line,
            };
            let fired = Fired {
                chain,
                answers,
                ..Fired::default()
            };
            return comment(store, trigger, firing, at, ticket, number, text, fired);
        }
        let brief = match report {
            Some((heading, text)) => {
                let head = format!("{}\n\n## {heading}\n\n", template.brief);
                let room = a206_core::tickets::MAX_BRIEF.saturating_sub(head.len());
                format!("{head}{}", fit(text, room))
            }
            None => template.brief,
        };
        let draft = TicketDraft {
            project: trigger.project,
            kind: template.kind,
            title: template.title,
            brief,
            acceptance: template.acceptance,
            priority: template.priority,
            owner: Party::Agent(trigger.agent.clone()),
            parent: template.parent,
            depends_on: Default::default(),
            links: template.links,
            backlog: false,
        };
        let mut saved = None;
        let opened = self.open_ticket_locked(
            store,
            agents,
            &Changer::Trigger(trigger.id),
            draft,
            None,
            |ticket: &Ticket| {
                let mut next = trigger.clone();
                next.opened = Some(ticket.id);
                next.last = Some(Firing {
                    outcome: FiringOutcome::Opened { ticket: ticket.id },
                    ended: Some(at),
                    ..firing.clone()
                });
                saved = Some(next.clone());
                Fired {
                    writes: vec![TriggerWrite::Save(Box::new(next))],
                    chain,
                    answers,
                }
            },
        );
        match (opened, saved) {
            (Ok(_), Some(saved)) => Ok(saved),
            (Ok(_), None) => Err(GatewayError::Invalid("the trigger's ticket was not saved")),
            (Err(error), _) => {
                trigger.cursor = unkept;
                refuse(store, trigger, error)
            }
        }
    }

    /// Read what `trigger`'s heartbeat or extension check reports for
    /// `firing`, then act on it, or record it `Quiet` when there is nothing
    /// to act on, or `Refused` with the reason (TRG-021, TRG-032).
    async fn check_then_act(
        self,
        trigger: Trigger,
        firing: Firing,
        spark: Spark,
        work: super::BackgroundWork,
    ) {
        let read = match &trigger.source {
            TriggerSource::Heartbeat { .. } => self
                .read_heartbeat(&trigger)
                .await
                .map(|checklist| (checklist.map(|c| (HEARTBEAT_HEADING, c)), None)),
            TriggerSource::ExtensionCheck { .. } => {
                self.run_extension_check(&trigger)
                    .await
                    .map(|(report, cursor)| {
                        let kept =
                            CheckIdentity::of_trigger(&trigger).map(|check| Kept { cursor, check });
                        (report.map(|r| (EXTENSION_HEADING, r)), kept)
                    })
            }
            TriggerSource::Clock { .. } | TriggerSource::TicketEvent { .. } => Err(
                GatewayError::Invalid("only a heartbeat or extension check reads before acting"),
            ),
        };
        let at = now();
        let acted = match read {
            Ok((Some((heading, text)), kept)) => {
                let spark = Spark {
                    text: Some((heading.to_owned(), text)),
                    ..spark
                };
                self.act_after_check(&trigger, firing.clone(), &spark, work, kept, at)
            }
            Ok((None, kept)) => {
                self.settle_check(&trigger, &firing, FiringOutcome::Quiet, kept, at)
            }
            Err(error) => {
                let report = crate::error::handle("fire_trigger", &error);
                self.settle_check(&trigger, &firing, FiringOutcome::Refused(report), None, at)
            }
        };
        if let Err(error) = acted {
            crate::error::handle("fire_trigger", &error);
            // Recorded as refused rather than left running.
            let report = crate::error::report(&error);
            if let Err(error) =
                self.settle_check(&trigger, &firing, FiringOutcome::Refused(report), None, at)
            {
                crate::error::handle("fire_trigger", &error);
            }
        }
        self.tickets_changed();
    }

    /// Act on a check's report, if `trigger` is still as it was when
    /// `firing` started and its agent's staffing still allows it (TRG-002).
    fn act_after_check(
        &self,
        fired: &Trigger,
        firing: Firing,
        spark: &Spark,
        work: super::BackgroundWork,
        kept: Option<Kept>,
        at: u64,
    ) -> Result<()> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.lock()?;
        // Removed meanwhile: its history went with it.
        let Some(trigger) = store.trigger(fired.id)? else {
            return Ok(());
        };
        let refusal = if trigger.revision != fired.revision {
            Some(GatewayError::Conflict(
                "the trigger changed while its check ran; the next firing acts on it as it is now",
            ))
        } else {
            check_party(
                &store,
                &agents,
                trigger.project,
                &Party::Agent(trigger.agent.clone()),
            )
            .err()
        };
        if let Some(error) = refusal {
            drop(store);
            let report = crate::error::handle("fire_trigger", &error);
            return self.settle_check(fired, &firing, FiringOutcome::Refused(report), None, at);
        }
        self.act(
            &mut store,
            &agents,
            trigger,
            firing,
            spark,
            Some(work),
            kept,
            at,
        )?;
        Ok(())
    }

    /// End a check's `firing` with `outcome` at `at`, keeping `kept` as the
    /// trigger's cursor while the firing is its latest.
    fn settle_check(
        &self,
        trigger: &Trigger,
        firing: &Firing,
        outcome: FiringOutcome,
        kept: Option<Kept>,
        at: u64,
    ) -> Result<()> {
        let mut store = self.lock()?;
        let Some(mut current) = store.trigger(trigger.id)? else {
            return Ok(());
        };
        match &mut current.last {
            Some(last) if last.id == firing.id => {
                last.outcome = outcome;
                last.ended = Some(at);
                // A cursor kept for a check that has since changed is not
                // the new check's.
                keep(&mut current, kept);
                save(&mut store, &current)
            }
            _ => {
                let Some(mut earlier) = store
                    .trigger_firings(trigger.id)?
                    .into_iter()
                    .find(|earlier| earlier.id == firing.id)
                else {
                    return Ok(());
                };
                earlier.outcome = outcome;
                earlier.ended = Some(at);
                let fired = Fired {
                    writes: vec![TriggerWrite::Firing {
                        trigger: trigger.id,
                        firing: Box::new(earlier),
                    }],
                    ..Fired::default()
                };
                store.persist_triggers(&fired, &[current.project], &[], &[])?;
                Ok(())
            }
        }
    }

    /// The project root and capabilities `agent`'s staffing grants it on
    /// `project` now, within its ceiling; refused once it is no longer
    /// staffed there, or disabled.
    fn staffed_scope(&self, project: Id, agent: &str) -> Result<(PathBuf, BTreeSet<Capability>)> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let store = self.lock()?;
        check_party(&store, &agents, project, &Party::Agent(agent.to_owned()))?;
        let staffing = store
            .state
            .staffing
            .iter()
            .find(|s| s.project == project && s.agent == agent)
            .ok_or(GatewayError::Conflict(
                "the agent is not staffed on the trigger's project",
            ))?;
        let definition = crate::agents::find(&agents, agent)?;
        let root = store
            .state
            .projects
            .iter()
            .find(|p| p.id == project)
            .map(|p| PathBuf::from(&p.root))
            .ok_or(GatewayError::NotFound("project: no such project"))?;
        Ok((root, definition.holds(&staffing.capabilities)))
    }

    /// The checklist in `HEARTBEAT.md` at the trigger's project root, read
    /// as its agent's staffing allows now, or `None` when it is blank
    /// (TRG-020, TRG-021).
    async fn read_heartbeat(&self, trigger: &Trigger) -> Result<Option<String>> {
        let readable = |capabilities: &BTreeSet<Capability>| {
            check(
                crate::instructions::permitted(capabilities),
                GatewayError::Denied(
                    "the agent's staffing does not let it read the project, so not HEARTBEAT.md",
                ),
            )?;
            check(
                super::trust::is_project_trusted(&*self.lock()?, trigger.project),
                GatewayError::Trust(super::trust::TrustError::Restricted {
                    reason: "HEARTBEAT.md is suppressed in Workspace Trust Restricted Mode; trust this workspace first",
                }),
            )
        };
        let (root, capabilities) = self.staffed_scope(trigger.project, &trigger.agent)?;
        readable(&capabilities)?;
        let checklist =
            tokio::task::spawn_blocking(move || crate::instructions::heartbeat(root)).await?;
        // The grant may have been withdrawn while the file was read.
        readable(&self.staffed_scope(trigger.project, &trigger.agent)?.1)?;
        match checklist.map_err(GatewayError::Heartbeat)? {
            None => Err(GatewayError::NotFound("the project has no HEARTBEAT.md")),
            Some(checklist) if checklist.trim().is_empty() => Ok(None),
            Some(checklist) => Ok(Some(checklist)),
        }
    }

    /// Ask the trigger's extension whether its check fired, in the confined
    /// worker under the agent's staffing (TRG-031): its report, made safe to
    /// pass on (TRG-033), and what the extension keeps for the next check.
    async fn run_extension_check(
        &self,
        trigger: &Trigger,
    ) -> Result<(Option<String>, Option<ByteBuf>)> {
        let TriggerSource::ExtensionCheck {
            extension,
            check: name,
            args,
            ..
        } = &trigger.source
        else {
            return Err(GatewayError::Invalid(
                "this trigger runs no extension check",
            ));
        };
        let (root, capabilities) = self.staffed_scope(trigger.project, &trigger.agent)?;
        let gateway = self.clone();
        let (project, agent) = (trigger.project, trigger.agent.clone());
        let scope = crate::extension_host::Scope {
            workspace: Some(root),
            ceiling: Some(capabilities),
            // Nobody watches the check, so each of its host calls is held
            // to the staffing as it stands at that moment.
            current: Some(crate::extension_host::CurrentCeiling::new(move || {
                gateway
                    .staffed_scope(project, &agent)
                    .ok()
                    .map(|(_, capabilities)| capabilities)
            })),
            project_skills: None,
            folders: None,
            // A trigger check runs for no conversation; nothing it may call
            // spends a credential.
            use_for: None,
        };
        let output = self
            .extensions
            .check_trigger(
                extension,
                name,
                trigger.id,
                args.clone(),
                trigger.cursor.clone(),
                scope,
            )
            .await?;
        let report = output
            .fired
            .map(|report| super::schedules::extension_report(extension, name, report));
        Ok((report, output.cursor))
    }
}

impl Gateway {
    /// End `firing`'s claim on `conversation`, and with it the chain its
    /// run's ticket changes carried; a later firing's claim stays. The map
    /// changes one whole entry at a time, so a poisoned lock is used as is.
    fn release_conversation(&self, conversation: Id, firing: Id) {
        let mut claims = self
            .run_chains
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        release_claim(&mut claims, conversation, firing);
    }

    /// Send a send-message firing's `message` into `conversation` as if the
    /// user typed it, record how its run ended, and post its reply to the
    /// trigger's messenger destination, if it has one (TRG-081, TRG-083).
    async fn send_triggered(self, sending: Sending, work: super::BackgroundWork) {
        let Sending {
            trigger,
            firing,
            conversation,
            message,
            heartbeat,
            kept,
        } = sending;
        // A conversation's messages are only ever added to, so the message
        // is the first with its text from here on.
        let from = self
            .lock()
            .and_then(|store| Ok(store.thread(conversation)?.messages.len()))
            .unwrap_or(0);
        // The ticket changes the run makes carry this firing's chain on, so
        let reply = self
            .request_admitted(
                Request {
                    id: Id::new_v4(),
                    body: Command::Send {
                        thread: conversation,
                        text: message.clone(),
                        attachments: vec![],
                        images: vec![],
                    },
                },
                &work,
            )
            .await;
        self.release_conversation(conversation, firing);
        let (outcome, reply) = match reply.body {
            Reply::Thread(thread) => (
                ran(&thread, heartbeat),
                super::schedules::run_reply(&thread, &message, from),
            ),
            Reply::Error(report) => (FiringOutcome::Refused(report), None),
            _ => (
                FiringOutcome::Failed(crate::error::handle(
                    "fire_trigger",
                    &GatewayError::Invalid("the conversation answered with something else"),
                )),
                None,
            ),
        };
        let posts = reply.is_some() && outcome == FiringOutcome::Complete;
        // A refused run never saw the report: the next check reads it again.
        let kept = kept.filter(|_| !matches!(outcome, FiringOutcome::Refused(_)));
        let ended = now();
        let to = self.update_firing(trigger, firing, kept, |to, last| {
            let to = to.filter(|_| posts);
            last.outcome = outcome;
            last.ended = Some(ended);
            last.delivery = to.as_ref().map(|_| Delivery::Posting);
            to
        });
        self.tickets_changed();
        let to = match to {
            Ok(to) => to.flatten(),
            Err(error) => {
                crate::error::handle("fire_trigger", &error);
                None
            }
        };
        let (Some(to), Some(reply)) = (to, reply) else {
            return;
        };
        let delivery = self.deliver(&to, &reply).await;
        if let Err(error) = self.update_firing(trigger, firing, None, |_, last| {
            last.delivery = Some(delivery)
        }) {
            crate::error::handle("trigger_delivery", &error);
        }
        drop(work);
    }

    /// Apply `change` to firing `firing` of `trigger`, given the trigger's
    /// messenger destination: to its latest firing while it is that one,
    /// else to its row in the history. `None` when either is gone. `kept`
    /// becomes the trigger's cursor while the firing is its latest.
    fn update_firing<T>(
        &self,
        trigger: Id,
        firing: Id,
        kept: Option<Kept>,
        change: impl FnOnce(Option<String>, &mut Firing) -> T,
    ) -> Result<Option<T>> {
        let mut store = self.lock()?;
        let Some(mut current) = store.trigger(trigger)? else {
            return Ok(None);
        };
        let to = match &current.action {
            TriggerAction::SendMessage { deliver_to, .. } => deliver_to.clone(),
            TriggerAction::OpenTicket { .. } => None,
        };
        let write = match &mut current.last {
            Some(last) if last.id == firing => {
                let result = change(to, last);
                keep(&mut current, kept);
                (result, TriggerWrite::Save(Box::new(current.clone())))
            }
            _ => {
                let Some(mut earlier) = store
                    .trigger_firings(trigger)?
                    .into_iter()
                    .find(|earlier| earlier.id == firing)
                else {
                    return Ok(None);
                };
                let result = change(to, &mut earlier);
                (
                    result,
                    TriggerWrite::Firing {
                        trigger,
                        firing: Box::new(earlier),
                    },
                )
            }
        };
        let (result, write) = write;
        let fired = Fired {
            writes: vec![write],
            ..Fired::default()
        };
        store.persist_triggers(&fired, &[current.project], &[], &[])?;
        Ok(Some(result))
    }
}

/// How a send-message firing's run ended, from its conversation.
fn ran(thread: &a206_core::Thread, heartbeat: bool) -> FiringOutcome {
    match thread.state {
        // Messages steered too late for the run follow its reply.
        RunState::Complete
            if heartbeat
                && thread
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m.role == a206_core::Role::Assistant)
                    .is_some_and(|m| a206_core::schedule::is_heartbeat_ok(&m.text)) =>
        {
            FiringOutcome::Quiet
        }
        RunState::Complete => FiringOutcome::Complete,
        RunState::Cancelled => FiringOutcome::Cancelled,
        _ => FiringOutcome::Failed(thread.error.clone().unwrap_or_else(|| {
            crate::error::handle(
                "fire_trigger",
                &GatewayError::Invalid("the trigger's run did not complete"),
            )
        })),
    }
}

/// `conversation`, while it is one of `trigger`'s target agent's in the
/// trigger's project (TRG-080).
fn agent_conversation<'a>(
    store: &'a Store,
    trigger_project: Id,
    agent: &str,
    conversation: Id,
) -> Result<&'a a206_core::Thread> {
    let thread = store
        .thread(conversation)
        .map_err(|_| GatewayError::NotFound("conversation: no such conversation"))?;
    check(
        thread.project == Some(trigger_project)
            && thread
                .agent
                .as_ref()
                .is_some_and(|own| own.id == agent && !own.deleted),
        GatewayError::Invalid(
            "conversation: a trigger's message goes to a conversation of its agent in its project",
        ),
    )?;
    Ok(thread)
}

/// Save `firing`, ended at `at` without changing a ticket.
fn finish(
    store: &mut Store,
    mut trigger: Trigger,
    spark: &Spark,
    firing: &Firing,
    at: u64,
    outcome: FiringOutcome,
) -> Result<Trigger> {
    trigger.last = Some(Firing {
        outcome,
        ended: Some(at),
        ..firing.clone()
    });
    let fired = Fired {
        writes: vec![TriggerWrite::Save(Box::new(trigger.clone()))],
        chain: vec![],
        answers: spark.answers.as_ref().map(|(n, _)| (*n, trigger.id)),
    };
    store.persist_triggers(&fired, &[trigger.project], &[], &[])?;
    Ok(trigger)
}

/// Whether `trigger` fires on `change` (TRG-040): it listens for one of
/// the ways the ticket changed and the ticket matches its filter, and the
/// ticket is not one it opened, nor the change its own (TRG-041).
fn fires_on(trigger: &Trigger, change: &QueuedChange) -> bool {
    let TriggerSource::TicketEvent { on, filter } = &trigger.source else {
        return false;
    };
    trigger.enabled
        && change.ticket.project == trigger.project
        && change.ticket.requester != Requester::Trigger(trigger.id)
        && change.chain.last() != Some(&trigger.id)
        && change.changes.iter().any(|kind| on.contains(kind))
        && filter.matches(&change.ticket)
}

/// What a ticket change says to the agent its firing serves.
fn describe(change: &QueuedChange) -> String {
    let what: Vec<String> = change
        .changes
        .iter()
        .map(|kind| match kind {
            TicketChangeKind::Opened => "was opened".to_owned(),
            TicketChangeKind::StatusChanged(status) => format!("moved to {}", status.label()),
            TicketChangeKind::Closed => "closed".to_owned(),
            TicketChangeKind::Commented => "was commented on".to_owned(),
        })
        .collect();
    let by = match &change.by {
        Actor::User => "the user".to_owned(),
        Actor::Agent(agent) => format!("agent {agent}"),
        Actor::Gateway => "the gateway".to_owned(),
    };
    let mut text = format!(
        "Ticket {} ({}), \"{}\", {}, by {by}. Its status is now {}.",
        change.ticket.key,
        change.ticket.id,
        change.ticket.title,
        what.join(", "),
        change.ticket.status.label(),
    );
    if text.len() > MAX_DESCRIPTION {
        let mut end = MAX_DESCRIPTION - '…'.len_utf8();
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    text
}

/// Comment on `ticket`, the open ticket `trigger` opened last, and wake the
/// agent working it (TRG-072), saving the firing with it.
#[allow(clippy::too_many_arguments)]
fn comment(
    store: &mut Store,
    mut trigger: Trigger,
    firing: Firing,
    at: u64,
    ticket: Ticket,
    number: u64,
    text: String,
    mut fired: Fired,
) -> Result<Trigger> {
    let mut next = ticket.clone();
    next.revision = next
        .revision
        .checked_add(1)
        .ok_or(GatewayError::Conflict("the ticket's revision is exhausted"))?;
    let first = store.last_ticket_entry(ticket.id)? + 1;
    let written = entries(first, at, &Actor::Gateway, vec![TicketEvent::Comment(text)]);
    let wakes: Vec<_> =
        super::ticket_work::wake_for(&next, &Actor::Gateway, &written, &|id| id.to_string())
            .into_iter()
            .collect();
    trigger.last = Some(Firing {
        outcome: FiringOutcome::Updated { ticket: ticket.id },
        ended: Some(at),
        ..firing
    });
    let write = TicketWrite {
        entries: written,
        ticket: next,
        number,
        new: false,
        closure: None,
        asked_from: None,
        handed_out: None,
        failure: false,
    };
    fired.writes = vec![TriggerWrite::Save(Box::new(trigger.clone()))];
    store.persist_triggers(
        &fired,
        &[trigger.project],
        std::slice::from_ref(&write),
        &wakes,
    )?;
    Ok(trigger)
}

fn save(store: &mut Store, trigger: &Trigger) -> Result<()> {
    let fired = Fired {
        writes: vec![TriggerWrite::Save(Box::new(trigger.clone()))],
        ..Fired::default()
    };
    store.persist_triggers(&fired, &[trigger.project], &[], &[])?;
    Ok(())
}

fn found(store: &Store, id: Id) -> Result<Trigger> {
    store
        .trigger(id)?
        .ok_or(GatewayError::NotFound("trigger: no such trigger"))
}

fn next_revision(trigger: &Trigger) -> Result<u64> {
    trigger
        .revision
        .checked_add(1)
        .ok_or(GatewayError::Conflict(
            "the trigger's revision is exhausted",
        ))
}

/// The draft with its name trimmed and its schedule resolved against
/// `now`; refused when out of bounds.
fn checked(mut draft: TriggerDraft, now: u64) -> Result<TriggerDraft> {
    draft.name = draft.name.trim().to_owned();
    check(
        !draft.name.is_empty() && draft.name.len() <= MAX_NAME,
        GatewayError::Invalid("name: a trigger name is 1–200 bytes"),
    )?;
    check(
        !draft.agent.is_empty() && draft.agent.len() <= MAX_AGENT_ID,
        GatewayError::Invalid("agent: an agent id is 1–64 bytes"),
    )?;
    match &draft.action {
        TriggerAction::OpenTicket { template, .. } => validate_draft(&TicketDraft {
            project: draft.project,
            kind: template.kind,
            title: template.title.clone(),
            brief: template.brief.clone(),
            acceptance: template.acceptance.clone(),
            priority: template.priority,
            owner: Party::Agent(draft.agent.clone()),
            parent: template.parent,
            depends_on: Default::default(),
            links: template.links.clone(),
            backlog: false,
        })?,
        // The message also carries a line naming the trigger and firing,
        // and what a ticket change reports, within what a conversation
        // takes.
        // A check's report follows its text, so the text is shorter and
        // may be left out.
        TriggerAction::SendMessage { text, .. } if draft.source.checks() => check(
            text.len() <= MAX_TRIGGER_TEXT,
            GatewayError::Invalid(
                "text: a heartbeat or extension check's message is at most 64 KiB before what it reports",
            ),
        )?,
        TriggerAction::SendMessage { text, .. } => check(
            !text.trim().is_empty() && text.len() <= MAX_MESSAGE - MESSAGE_ROOM,
            GatewayError::Invalid("text: a trigger's message is 1–126 KiB"),
        )?,
    }
    if let TriggerAction::OpenTicket { template, .. } = &draft.action
        && draft.source.checks()
    {
        check(
            template.brief.len() <= a206_core::tickets::MAX_BRIEF - CHECK_ROOM,
            GatewayError::Invalid(
                "brief: a heartbeat or extension check's brief is at most 12 KiB, leaving room for what it reports",
            ),
        )?;
    }
    // Relative schedules count from now by this clock, not the client's.
    draft.source = match draft.source {
        TriggerSource::Clock { schedule } => TriggerSource::Clock {
            schedule: schedule::resolve(schedule, now)?,
        },
        TriggerSource::Heartbeat { schedule } => TriggerSource::Heartbeat {
            schedule: schedule::resolve(schedule, now)?,
        },
        TriggerSource::ExtensionCheck {
            schedule,
            extension,
            check: name,
            mut args,
        } => {
            check(
                [&extension, &name]
                    .iter()
                    .all(|id| !id.is_empty() && id.len() <= MAX_EXTENSION_ID),
                GatewayError::Invalid(
                    "source: an extension check names an extension and one of its triggers, each 1–64 bytes",
                ),
            )?;
            // An empty value is no value, as a call reads it.
            args.retain(|_, value| *value != a206_core::extension::Value::Nil);
            TriggerSource::ExtensionCheck {
                schedule: schedule::resolve(schedule, now)?,
                extension,
                check: name,
                args,
            }
        }
        TriggerSource::TicketEvent { on, filter } => {
            check(
                !on.is_empty(),
                GatewayError::Invalid("on: a ticket-event trigger names the changes it fires on"),
            )?;
            let brief = match &draft.action {
                TriggerAction::OpenTicket { template, .. } => template.brief.len(),
                TriggerAction::SendMessage { .. } => 0,
            };
            check(
                brief <= a206_core::tickets::MAX_BRIEF - EVENT_ROOM,
                GatewayError::Invalid(
                    "brief: a ticket-event trigger's brief is at most 15 KiB, leaving room for the change it reports",
                ),
            )?;
            check(
                filter
                    .link
                    .as_ref()
                    .is_none_or(|link| !link.trim().is_empty() && link.len() <= MAX_LINK),
                GatewayError::Invalid("filter: a link target is 1–2,048 bytes"),
            )?;
            check(
                [&filter.assignee, &filter.owner]
                    .into_iter()
                    .flatten()
                    .all(|party| {
                        party
                            .agent()
                            .is_none_or(|a| !a.is_empty() && a.len() <= MAX_AGENT_ID)
                    }),
                GatewayError::Invalid("filter: an agent id is 1–64 bytes"),
            )?;
            TriggerSource::TicketEvent { on, filter }
        }
    };
    Ok(draft)
}

/// The project exists, and the target agent exists and is staffed on it.
fn target(store: &Store, agents: &Path, draft: &TriggerDraft) -> Result<()> {
    check(
        store.state.projects.iter().any(|p| p.id == draft.project),
        GatewayError::NotFound("project: no such project"),
    )?;
    crate::agents::find(agents, &draft.agent)?;
    check(
        staffed(store, draft.project, &draft.agent),
        GatewayError::Conflict("the agent is not staffed on the trigger's project"),
    )?;
    match &draft.action {
        TriggerAction::OpenTicket { template, .. } => {
            if let Some(parent) = template.parent {
                let StoredTicket { ticket, .. } = stored(store, parent)?;
                check(
                    ticket.project == draft.project,
                    GatewayError::Invalid(
                        "parent: the parent is a ticket of the trigger's project",
                    ),
                )?;
            }
        }
        TriggerAction::SendMessage {
            conversation,
            deliver_to,
            ..
        } => {
            agent_conversation(store, draft.project, &draft.agent, *conversation)?;
            if let Some(to) = deliver_to {
                check(
                    a206_core::messengers::post_destinations(&store.state.settings.messengers)
                        .contains(to),
                    GatewayError::Invalid(
                        "deliver_to: post to a webhook, or to an allowed chat of a messenger that can post, by its name or name/chat",
                    ),
                )?;
            }
        }
    }
    Ok(())
}

/// When a timed source is first due; a ticket-event source is not timed.
fn first_due(source: &TriggerSource, now: u64) -> Result<Option<u64>> {
    match source.schedule() {
        Some(schedule) => Ok(Some(schedule::first(schedule, now)?)),
        None => Ok(None),
    }
}

fn schedule_after(source: &TriggerSource, now: u64) -> Result<Option<u64>> {
    match source.schedule() {
        Some(schedule) => Ok(schedule::next_after(schedule, now)?),
        None => Ok(None),
    }
}

/// Whether `trigger` is a heartbeat or extension check whose latest firing
/// has not ended.
fn still_checking(trigger: &Trigger) -> bool {
    trigger.source.checks()
        && trigger
            .last
            .as_ref()
            .is_some_and(|last| last.outcome == FiringOutcome::Running)
}

/// `args` as MessagePack: an ordered map of plain values, which always
/// encodes (were it ever to fail, it would read as no arguments).
fn encoded(args: &Args) -> Vec<u8> {
    rmp_serde::to_vec_named(args).unwrap_or_default()
}

/// Keep `kept` as `trigger`'s cursor if it was read for the check the
/// trigger runs now (TRG-032).
fn keep(trigger: &mut Trigger, kept: Option<Kept>) {
    if let Some(kept) = kept
        && Some(&kept.check) == CheckIdentity::of_trigger(trigger).as_ref()
    {
        trigger.cursor = kept.cursor;
    }
}

/// `text`, cut at a character boundary to fit `room` bytes with a note
/// saying so.
fn fit(text: &str, room: usize) -> String {
    const CUT: &str = "\n[cut to fit; the rest was left out]";
    if text.len() <= room {
        return text.to_owned();
    }
    let mut end = room.saturating_sub(CUT.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{CUT}", &text[..end])
}

/// The triggers of `all` (in listing order) after `after`, up to `budget`
/// encoded bytes and at least one.
fn page_of(all: Vec<Trigger>, after: Option<TriggerCursor>, budget: usize) -> TriggerPage {
    let cursor = |trigger: &Trigger| TriggerCursor {
        created: trigger.created,
        id: trigger.id,
    };
    let mut triggers = vec![];
    let mut used = 0;
    let mut rest = all
        .into_iter()
        .filter(|trigger| after.is_none_or(|after| cursor(trigger) > after))
        .peekable();
    while let Some(trigger) = rest.peek() {
        // A trigger that cannot be encoded is counted as filling the page.
        let size = rmp_serde::to_vec_named(trigger).map_or(budget, |bytes| bytes.len());
        if !triggers.is_empty() && used + size > budget {
            break;
        }
        used += size;
        triggers.extend(rest.next());
    }
    let next = rest.peek().and(triggers.last()).map(cursor);
    TriggerPage { triggers, next }
}

/// What an agent may add for itself (TRG-060 – TRG-062): a trigger that
/// targets it, with a clock or ticket-event source, no messenger
/// destination, within the triggers it may hold. Checked under the state
/// lock, so two adds never both take the last place.
fn agent_may_add(
    store: &Store,
    agents: &Path,
    agent: &str,
    conversation: Id,
    draft: &TriggerDraft,
    author: &TriggerAuthor,
) -> Result<()> {
    check(
        draft.agent == agent,
        GatewayError::Denied("an agent adds triggers only for itself"),
    )?;
    // Still the agent's conversation, enabled and staffed, as it is now.
    let (project, holder) = super::ticket_desk::caller(store, agents, agent, conversation)?;
    check(
        draft.project == project,
        GatewayError::Denied("an agent adds triggers only in its conversation's project"),
    )?;
    check(
        matches!(
            draft.source,
            TriggerSource::Clock { .. } | TriggerSource::TicketEvent { .. }
        ),
        GatewayError::Denied("an agent's triggers fire on a clock or a ticket change only"),
    )?;
    if let TriggerAction::SendMessage {
        deliver_to,
        conversation,
        ..
    } = &draft.action
    {
        check(
            deliver_to.is_none(),
            GatewayError::Denied("only the user gives a trigger a messenger destination"),
        )?;
        check(
            *conversation == holder,
            GatewayError::Denied("an agent's trigger sends only into the conversation it holds"),
        )?;
    }
    let held = store
        .triggers(None)?
        .iter()
        .filter(|trigger| trigger.author == *author)
        .count();
    check(
        held < MAX_AGENT_TRIGGERS,
        GatewayError::Conflict("an agent holds at most 16 triggers it added; remove one first"),
    )
}

/// The gateway, as an agent's trigger tools reach it (TRG-060 – TRG-062).
/// Each call is checked against the gateway's state when it is made: the
/// calling agent must still hold its conversation, enabled and staffed on
/// the conversation's project.
#[derive(Clone)]
pub struct TriggerDesk {
    /// The gateway without its tool hosts, so holding it forms no cycle.
    base: Gateway,
}

/// What an agent's trigger does when it fires.
#[derive(Debug, Clone)]
pub enum AgentAction {
    /// Send this text into the conversation the agent holds.
    Message(String),
    /// Open a ticket for the agent, or comment on the one it opened last
    /// while that is open.
    Ticket {
        title: String,
        brief: String,
        priority: a206_core::tickets::TicketPriority,
    },
}

impl Gateway {
    /// The trigger tools' view of this gateway.
    pub fn trigger_desk(&self) -> TriggerDesk {
        let mut base = self.clone();
        base.tool_hosts = Default::default();
        base.delegation = Default::default();
        TriggerDesk { base }
    }
}

impl TriggerDesk {
    /// The caller's project and the conversation it holds.
    fn caller(&self, conversation: Id, agent: &str) -> Result<(Id, Id)> {
        let agents = self.base.state_dir(a206_core::agents::DIRECTORY)?;
        let store = self.base.lock()?;
        super::ticket_desk::caller(&store, &agents, agent, conversation)
    }

    /// Add a trigger for `agent` in its conversation's project; a message
    /// goes into the conversation the agent holds.
    pub fn add(
        &self,
        conversation: Id,
        agent: &str,
        name: String,
        source: TriggerSource,
        action: AgentAction,
    ) -> Result<Trigger> {
        let (project, holder) = self.caller(conversation, agent)?;
        // A helper opens no tickets, now or by a trigger later (RUN-055).
        check(
            holder == conversation || !matches!(action, AgentAction::Ticket { .. }),
            GatewayError::Denied(
                "a helper cannot open tickets; tell the agent that started it what needs an owner",
            ),
        )?;
        let action = match action {
            AgentAction::Message(text) => TriggerAction::SendMessage {
                conversation: holder,
                text,
                deliver_to: None,
            },
            AgentAction::Ticket {
                title,
                brief,
                priority,
            } => TriggerAction::OpenTicket {
                template: a206_core::triggers::TicketTemplate {
                    kind: a206_core::tickets::TicketKind::Task,
                    title,
                    brief,
                    acceptance: vec![],
                    priority,
                    parent: None,
                    links: vec![],
                },
                coalesce: true,
            },
        };
        let draft = TriggerDraft {
            name,
            project,
            agent: agent.to_owned(),
            source,
            action,
        };
        self.base.add_trigger_from(
            draft,
            TriggerAuthor::Agent(agent.to_owned()),
            Some(conversation),
        )
    }

    /// The triggers of the caller's project that target it, whoever added
    /// them, in listing order.
    pub fn list(&self, conversation: Id, agent: &str) -> Result<Vec<Trigger>> {
        let agents = self.base.state_dir(a206_core::agents::DIRECTORY)?;
        let store = self.base.lock()?;
        let (project, _) = super::ticket_desk::caller(&store, &agents, agent, conversation)?;
        Ok(store
            .triggers(Some(project))?
            .into_iter()
            .filter(|trigger| trigger.agent == agent)
            .collect())
    }

    /// Remove a trigger the caller added in its project; the user's stay.
    pub fn remove(&self, conversation: Id, agent: &str, id: Id) -> Result<()> {
        let agents = self.base.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.base.lock()?;
        // Checked under the same lock as the removal.
        let (project, _) = super::ticket_desk::caller(&store, &agents, agent, conversation)?;
        let trigger = found(&store, id)?;
        check(
            trigger.project == project && trigger.agent == agent,
            GatewayError::NotFound("no such trigger of yours in this project"),
        )?;
        check(
            trigger.author == TriggerAuthor::Agent(agent.to_owned()),
            GatewayError::Denied("an agent removes only triggers it added"),
        )?;
        let fired = Fired {
            writes: vec![TriggerWrite::Remove(id)],
            ..Fired::default()
        };
        store.persist_triggers(&fired, &[trigger.project], &[], &[])?;
        Ok(())
    }
}

type Claims = std::collections::HashMap<Id, RunClaim>;

/// Claim idle `conversation`, holding `messages`, for `claim`'s firing,
/// unless another firing holds it and has not run yet: its own message is
/// not among those added since its claim. Another run that came and went
/// in between leaves the claim held.
fn claim_conversation(
    claims: &mut Claims,
    conversation: Id,
    messages: &[a206_core::Message],
    claim: RunClaim,
) -> Result<()> {
    let ran = |held: &RunClaim| {
        let own = format!("fired, firing {}.", held.firing);
        messages.get(held.messages..).is_some_and(|added| {
            added.iter().any(|message| {
                message.role == a206_core::Role::User
                    && message.text.starts_with(MESSAGE_HEADER)
                    && message.text.contains(&own)
            })
        })
    };
    check(
        claims.get(&conversation).is_none_or(ran),
        GatewayError::Conflict("the trigger's conversation is already running"),
    )?;
    claims.insert(conversation, claim);
    Ok(())
}

/// End `firing`'s claim on `conversation`; another firing's stays.
fn release_claim(claims: &mut Claims, conversation: Id, firing: Id) {
    if claims
        .get(&conversation)
        .is_some_and(|claim| claim.firing == firing)
    {
        claims.remove(&conversation);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{Message, Role};

    #[test]
    fn a_check_is_itself_even_with_a_nan_argument() {
        let source = |threshold: f64| TriggerSource::ExtensionCheck {
            schedule: a206_core::Schedule::In { seconds: 60 },
            extension: "test.watch".into(),
            check: "changed".into(),
            args: [(
                "threshold".to_owned(),
                a206_core::extension::Value::Float(threshold),
            )]
            .into(),
        };
        let (project, agent) = (Id::new_v4(), "a");
        let of = |threshold| CheckIdentity::of(project, agent, &source(threshold));
        assert!(of(f64::NAN).is_some());
        assert_eq!(of(f64::NAN), of(f64::NAN));
        assert_ne!(of(f64::NAN), of(1.0));
        assert_ne!(
            of(1.0),
            CheckIdentity::of(Id::new_v4(), agent, &source(1.0))
        );
    }

    fn claim(messages: usize) -> RunClaim {
        RunClaim {
            firing: Id::new_v4(),
            chain: vec![Id::new_v4()],
            messages,
        }
    }

    fn said(role: Role, text: String) -> Message {
        Message::new(role, text, 0, Default::default())
    }

    /// The message `held`'s firing sends, as `trigger_message` writes it.
    fn sent(held: &RunClaim) -> Message {
        let trigger = Id::new_v4();
        said(
            Role::User,
            format!(
                "{MESSAGE_HEADER}\"{}\" ({trigger}) fired, firing {}.\n\n{}",
                Id::new_v4(),
                held.firing,
                Id::new_v4()
            ),
        )
    }

    /// TRG-081: a claim holds the conversation until its own run has been
    /// added to it; another run coming and going in between leaves it held.
    /// Then the next firing takes it over, and the first firing's late
    /// release leaves the new claim and its chain alone (TRG-041).
    #[test]
    fn a_claim_gives_way_once_its_own_run_has_ended() {
        let mut claims = Claims::new();
        let conversation = Id::new_v4();
        let mut messages: Vec<Message> = (0..3)
            .map(|_| said(Role::User, Id::new_v4().to_string()))
            .collect();
        let first = claim(messages.len());
        claim_conversation(&mut claims, conversation, &messages, first.clone()).unwrap();
        // Not run yet.
        let refused = claim_conversation(&mut claims, conversation, &messages, claim(3));
        assert!(refused.is_err());
        // Another run came and went: still not the claimed one.
        messages.push(said(Role::User, Id::new_v4().to_string()));
        messages.push(said(Role::Assistant, Id::new_v4().to_string()));
        let refused = claim_conversation(&mut claims, conversation, &messages, claim(5));
        assert!(refused.is_err());
        assert_eq!(claims[&conversation].firing, first.firing);
        // Its own run ended; its reply is not back yet.
        messages.push(sent(&first));
        messages.push(said(Role::Assistant, Id::new_v4().to_string()));
        let next = claim(messages.len());
        claim_conversation(&mut claims, conversation, &messages, next.clone()).unwrap();
        release_claim(&mut claims, conversation, first.firing);
        assert_eq!(claims[&conversation].firing, next.firing);
        assert_eq!(claims[&conversation].chain, next.chain);
        release_claim(&mut claims, conversation, next.firing);
        assert!(claims.is_empty());
    }
}
