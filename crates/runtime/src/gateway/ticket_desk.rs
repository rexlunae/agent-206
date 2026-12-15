//! The gateway as an agent's ticket tools reach it (docs/spec/tickets.md,
//! "Agent tools"). Each call is checked against the gateway's state when it
//! is made, not against what the model was told (TKT-060): the calling
//! agent must still be its conversation's agent, enabled and staffed on the
//! conversation's project, and the ticket must be of that project. What an
//! agent may change is decided by its place on the ticket as it is written
//! ([`agent_may`]).
use super::{Gateway, GatewayError, Result, check, tickets::Changer};
use crate::store::Store;
use a206_core::{
    Id,
    tickets::{
        Actor, Link, MAX_PAGE, Party, Requester, StatusChange, Ticket, TicketChange, TicketEdit,
        TicketKind, TicketPage, TicketQuery, TicketStatus, TicketView, WaitingOn,
    },
};
use std::collections::BTreeSet;

/// Most a ticket read gives the model, well under a tool result's limit,
/// so a long ticket is read in parts rather than refused whole.
pub const READ_BUDGET: usize = 48 * 1024;
/// What a ticket's criteria, and its links, share of a read; each line
/// gets an equal part, and never less than [`LINE`].
const CRITERIA_BUDGET: usize = 16 * 1024;
const LINKS_BUDGET: usize = 4 * 1024;
const LINE: usize = 256;
/// Longest history entry a read shows.
const ENTRY: usize = 2 * 1024;
/// Room kept for the line pointing to older history.
const MORE: usize = 128;
/// History entries a read shows at most.
const HISTORY_PAGE: u32 = 64;
/// Room a read keeps for its history after the brief: its heading, one
/// whole entry and the line pointing to older ones, so a read always moves
/// its history on.
const HISTORY_ROOM: usize = 64 + ENTRY + MORE;
/// Pages of tickets one search looks through at most before it says where
/// to go on.
const SEARCH_PAGES: usize = 4;
/// Room kept for the mark ending a brief cut short.
const BRIEF_MARK: usize = 80;

/// How far up a helper's ancestors the agent's conversation is looked for;
/// helpers nest far less deep than this.
const MAX_ANCESTORS: usize = 64;

/// The gateway, as the ticket tools reach it.
#[derive(Clone)]
pub struct TicketDesk {
    /// The gateway without its tool hosts, so holding it forms no cycle.
    base: Gateway,
}
impl Gateway {
    pub fn ticket_desk(&self) -> TicketDesk {
        let mut base = self.clone();
        base.tool_hosts = Default::default();
        base.delegation = Default::default();
        TicketDesk { base }
    }
}

/// What `ticket_list` asks for, in the caller's project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeskQuery {
    /// Empty: open tickets only.
    pub statuses: BTreeSet<TicketStatus>,
    pub assignee: Option<Party>,
    pub owner: Option<Party>,
    /// A ticket's key or ID.
    pub parent: Option<String>,
    pub text: Option<String>,
    pub before: Option<u64>,
    pub limit: u32,
}

/// One part of a ticket that `ticket_get` reads whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeskPart {
    /// A criterion, by its ID.
    Criterion(u32),
    /// A link, numbered from 1 as a read lists them.
    Link(usize),
    /// A history entry, by its number.
    Entry(u64),
    /// The brief, from this byte of it as a read shows it on.
    Brief(usize),
}

/// The fields `ticket_update` changes; the rest stay as they are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeskEdit {
    pub title: Option<String>,
    pub brief: Option<String>,
    pub priority: Option<a206_core::tickets::TicketPriority>,
    pub links: Option<Vec<a206_core::tickets::Link>>,
}

/// What `ticket_create` opens: a task in the caller's project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeskTicket {
    pub title: String,
    pub brief: String,
    pub acceptance: Vec<String>,
    pub priority: a206_core::tickets::TicketPriority,
    pub owner: Party,
    /// A child of the ticket the conversation works.
    pub child: bool,
    pub links: Vec<Link>,
}

impl TicketDesk {
    /// Whether `conversation` is a helper: one with a parent. Helpers
    /// report what needs an owner to their agent, which opens the ticket
    /// (RUN-055).
    pub fn is_helper(&self, conversation: Id) -> Result<bool> {
        Ok(self.base.lock()?.thread(conversation)?.parent.is_some())
    }

    /// Open a ticket as the agent, which becomes its requester: for an
    /// owner its routes allow (AGT-050), within the tickets it may open
    /// (TKT-061). `current` is the ticket the conversation works, the
    /// parent of a child.
    pub fn create(
        &self,
        conversation: Id,
        agent: &str,
        current: Option<Id>,
        ticket: DeskTicket,
    ) -> Result<TicketView> {
        let project = {
            let agents = self.base.state_dir(a206_core::agents::DIRECTORY)?;
            let store = self.base.lock()?;
            let (project, holder) = caller(&store, &agents, agent, conversation)?;
            check(
                holder == conversation,
                GatewayError::Denied(
                    "a helper cannot open tickets; tell the agent that started it what needs an owner",
                ),
            )?;
            project
        };
        let parent = if ticket.child {
            Some(current.ok_or(GatewayError::Invalid(
                "child: this conversation works no ticket to be its parent",
            ))?)
        } else {
            None
        };
        let by = Changer::Agent {
            agent: agent.to_owned(),
            conversation,
        };
        let view = self.base.open_ticket_as(
            &by,
            a206_core::tickets::TicketDraft {
                project,
                kind: TicketKind::Task,
                title: ticket.title,
                brief: ticket.brief,
                acceptance: ticket.acceptance,
                priority: ticket.priority,
                owner: ticket.owner,
                parent,
                depends_on: BTreeSet::new(),
                links: ticket.links,
                backlog: false,
            },
            current,
        )?;
        // Its owner may start it now.
        self.base.tickets_changed();
        Ok(view)
    }

    /// A page of the tickets of the caller's project, one line each, as the
    /// model reads it.
    pub fn list(&self, conversation: Id, agent: &str, query: DeskQuery) -> Result<String> {
        let page = self.page(conversation, agent, query)?;
        // Rows are kept within a read's budget, so the run never cuts the
        // page short: the next page starts after the last row shown.
        let mut rows = String::new();
        let mut next = page.next;
        for (n, t) in page.tickets.iter().enumerate() {
            let row = format!(
                "{} [{}, {}] {} (owner {}, assignee {})\n",
                t.key,
                t.status.name(),
                t.priority.name(),
                clean(&t.title),
                t.owner,
                t.assignee
            );
            if n > 0 && rows.len() + row.len() + MORE > READ_BUDGET {
                next = Some(page.tickets[n - 1].number);
                break;
            }
            rows.push_str(&row);
        }
        let mut out = String::new();
        if let Some(next) = next {
            out.push_str(&format!(
                "More tickets: call ticket_list with before {next}.\n"
            ));
        }
        if page.tickets.is_empty() {
            // A search that stopped short has more tickets to look at.
            out.push_str(match next {
                Some(_) => {
                    "None of the tickets looked at so far match; call again as above to go on.\n"
                }
                None => "No tickets match.\n",
            });
        }
        out.push_str(&rows);
        Ok(out)
    }

    fn page(&self, conversation: Id, agent: &str, query: DeskQuery) -> Result<TicketPage> {
        let project = {
            let agents = self.base.state_dir(a206_core::agents::DIRECTORY)?;
            let store = self.base.lock()?;
            caller_project(&store, &agents, agent, conversation)?
        };
        let parent = query
            .parent
            .as_deref()
            .map(|parent| self.find(project, parent))
            .transpose()?;
        let mut filter = TicketQuery {
            project,
            statuses: query.statuses,
            assignee: query.assignee,
            owner: query.owner,
            parent,
            text: None,
            before: query.before,
            limit: query.limit,
        };
        let Some(text) = query.text else {
            return self.base.tickets(filter);
        };
        // A search matches what the model may read, never the credentials
        // cleaning takes out of it, so it is matched here, after cleaning
        // and outside the state lock, over a bounded number of tickets: a
        // page that stops short names where the search goes on.
        check(
            text.len() <= super::tickets::MAX_QUERY_TEXT,
            GatewayError::Invalid("text: a ticket search is at most 256 bytes"),
        )?;
        let text = text.to_lowercase();
        let want = usize::try_from(filter.limit.clamp(1, MAX_PAGE)).unwrap_or(1);
        filter.limit = MAX_PAGE;
        let mut found = TicketPage {
            tickets: vec![],
            next: None,
        };
        for _ in 0..SEARCH_PAGES {
            let page = self.base.tickets(filter.clone())?;
            let last = page.tickets.len();
            for (n, t) in page.tickets.into_iter().enumerate() {
                filter.before = Some(t.number);
                // Whether tickets remain past this one to look at.
                let more = n + 1 < last || page.next.is_some();
                let matches = t.key.to_lowercase().contains(&text)
                    || clean(&t.title).to_lowercase().contains(&text)
                    || {
                        let brief = super::tickets::stored(&*self.base.lock()?, t.id)?
                            .ticket
                            .brief;
                        clean(&brief).to_lowercase().contains(&text)
                    };
                if matches {
                    found.tickets.push(t);
                    if found.tickets.len() == want {
                        found.next = filter.before.filter(|_| more);
                        return Ok(found);
                    }
                }
            }
            if page.next.is_none() {
                return Ok(found);
            }
        }
        found.next = filter.before;
        Ok(found)
    }

    /// One ticket of the caller's project, by its key or ID, as the model
    /// reads it: within [`READ_BUDGET`], with long criteria and links
    /// clipped and its history, newest first, in pages from
    /// `history_before`.
    pub fn read(
        &self,
        conversation: Id,
        agent: &str,
        ticket: &str,
        history_before: Option<u64>,
    ) -> Result<String> {
        let agents = self.base.state_dir(a206_core::agents::DIRECTORY)?;
        let store = self.base.lock()?;
        let project = caller_project(&store, &agents, agent, conversation)?;
        let id = find_in(&store, project, ticket)?;
        let ticket = super::tickets::stored(&store, id)?.ticket;
        // Only the tickets it names are looked up, never the project's
        // whole history.
        // A ticket no longer stored is named by its ID; a failed lookup
        // fails the read.
        let key = |id: &Id| -> Result<String> {
            Ok(store
                .ticket(*id)?
                .map_or_else(|| id.to_string(), |t| t.ticket.key))
        };
        let mut out = format!(
            "{} {}\nrevision: {}\nkind: {}\nstatus: {}\npriority: {}\nowner: {}\nassignee: {}\nrequester: {}\n",
            ticket.key,
            clean(&ticket.title),
            ticket.revision,
            match ticket.kind {
                TicketKind::Task => "task",
                TicketKind::Goal => "goal",
            },
            ticket.status.name(),
            ticket.priority.name(),
            ticket.owner,
            ticket.assignee,
            match &ticket.requester {
                Requester::User => "the user".to_owned(),
                Requester::Agent(agent) => agent.clone(),
                Requester::Trigger(trigger) => format!("trigger {trigger}"),
            },
        );
        if let Some(waiting) = &ticket.waiting {
            out.push_str(&match waiting {
                WaitingOn::User => "waiting on: the user\n".to_owned(),
                WaitingOn::Outside(what) => format!("waiting on: {}\n", clean(what)),
                WaitingOn::Tickets(ids) => format!(
                    "waiting on: {}\n",
                    ids.iter().map(key).collect::<Result<Vec<_>>>()?.join(", ")
                ),
            });
        }
        if let Some(parent) = &ticket.parent {
            out.push_str(&format!("parent: {}\n", key(parent)?));
        }
        if !ticket.depends_on.is_empty() {
            let keys = ticket
                .depends_on
                .iter()
                .map(key)
                .collect::<Result<Vec<_>>>()?;
            out.push_str(&format!("depends on: {}\n", keys.join(", ")));
        }
        let mut children: Vec<(TicketStatus, u32)> = vec![];
        for child in store.ticket_children(id)? {
            match children.iter_mut().find(|(s, _)| *s == child.status) {
                Some((_, n)) => *n += 1,
                None => children.push((child.status, 1)),
            }
        }
        if !children.is_empty() {
            let counts: Vec<_> = children
                .iter()
                .map(|(status, n)| format!("{} {n}", status.name()))
                .collect();
            out.push_str(&format!("children: {}\n", counts.join(", ")));
        }
        // Criteria and links are each bounded; the brief takes the room they
        // and one page of history leave, and is read on from where it is
        // cut.
        let mut sections = String::new();
        if !ticket.acceptance.is_empty() {
            sections.push_str("\n## Acceptance\n");
            let each = (CRITERIA_BUDGET / ticket.acceptance.len()).max(LINE);
            for c in &ticket.acceptance {
                let whole = format!("criterion {}", c.id);
                sections.push_str(&clip_line(criterion_line(c), each, &whole));
            }
        }
        if !ticket.links.is_empty() {
            sections.push_str("\n## Links\n");
            let each = (LINKS_BUDGET / ticket.links.len()).max(LINE);
            for (n, link) in (1..).zip(&ticket.links) {
                let whole = format!("link {n}");
                sections.push_str(&clip_line(link_line(n, link), each, &whole));
            }
        }
        let heading = "\n## Brief\n";
        let room = READ_BUDGET
            .saturating_sub(out.len() + heading.len() + 1 + sections.len() + HISTORY_ROOM);
        out.push_str(heading);
        out.push_str(&brief_from(&clean(&ticket.brief), 0, room)?);
        out.push('\n');
        out.push_str(&sections);
        out.push_str("\n## History, newest first\n");
        let page = store.ticket_history(id, history_before, HISTORY_PAGE + 1)?;
        let mut shown = 0;
        let mut last = None;
        for entry in page.iter().take(HISTORY_PAGE as usize) {
            let whole = format!("entry {}", entry.seq);
            let line = clip_line(entry_line(entry), ENTRY, &whole);
            if out.len() + line.len() + MORE > READ_BUDGET {
                break;
            }
            out.push_str(&line);
            shown += 1;
            last = Some(entry.seq);
        }
        if shown < page.len()
            && let Some(last) = last.or(history_before)
        {
            out.push_str(&format!(
                "Older entries: call ticket_get with history_before {last}.\n"
            ));
        }
        Ok(out)
    }

    /// One part of a ticket whole, for a line a read cut short: a
    /// criterion with its evidence, a link, or a history entry. Each is far
    /// smaller than a read's budget.
    pub fn read_part(
        &self,
        conversation: Id,
        agent: &str,
        ticket: &str,
        part: DeskPart,
    ) -> Result<String> {
        let agents = self.base.state_dir(a206_core::agents::DIRECTORY)?;
        let store = self.base.lock()?;
        let project = caller_project(&store, &agents, agent, conversation)?;
        let id = find_in(&store, project, ticket)?;
        let ticket = super::tickets::stored(&store, id)?.ticket;
        let line = match part {
            DeskPart::Criterion(want) => ticket
                .acceptance
                .iter()
                .find(|c| c.id == want)
                .map(criterion_line)
                .ok_or(GatewayError::NotFound("criterion: no such criterion"))?,
            DeskPart::Link(n) => n
                .checked_sub(1)
                .and_then(|i| ticket.links.get(i))
                .map(|link| link_line(n, link))
                .ok_or(GatewayError::NotFound("link: no such link"))?,
            DeskPart::Entry(seq) => store
                .ticket_history(id, seq.checked_add(1), 1)?
                .into_iter()
                .find(|entry| entry.seq == seq)
                .map(|entry| entry_line(&entry))
                .ok_or(GatewayError::NotFound("entry: no such history entry"))?,
            DeskPart::Brief(from) => format!(
                "brief from {from}:\n{}\n",
                brief_from(&clean(&ticket.brief), from, READ_BUDGET - 256)?
            ),
        };
        Ok(format!(
            "{} (revision {})\n{line}",
            ticket.key, ticket.revision
        ))
    }

    /// Make `changes` to a ticket of the caller's project as the agent,
    /// all or none of them; `note` goes with a handoff to the user.
    pub async fn change(
        &self,
        conversation: Id,
        agent: &str,
        ticket: &str,
        revision: Option<u64>,
        changes: Vec<TicketChange>,
        note: Option<String>,
    ) -> Result<TicketView> {
        let id = self.find_for(conversation, agent, ticket)?;
        let by = Changer::Agent {
            agent: agent.to_owned(),
            conversation,
        };
        let view = self
            .base
            .change_ticket_as(&by, id, revision, changes, note)
            .await?;
        Ok(view)
    }

    /// Change the title, brief, priority or links of a ticket as the agent,
    /// keeping its other content as of `revision`, and add `criteria`, all
    /// in one change. A ticket changed since that revision is refused when
    /// the change is written, so nothing read here is written over.
    pub async fn edit(
        &self,
        conversation: Id,
        agent: &str,
        ticket: &str,
        revision: u64,
        edit: DeskEdit,
        criteria: Vec<String>,
    ) -> Result<TicketView> {
        let id = self.find_for(conversation, agent, ticket)?;
        let mut changes = vec![];
        if edit != DeskEdit::default() {
            let current = super::tickets::stored(&*self.base.lock()?, id)?.ticket;
            let next = TicketEdit {
                title: edit.title.unwrap_or_else(|| current.title.clone()),
                brief: edit.brief.unwrap_or_else(|| current.brief.clone()),
                priority: edit.priority.unwrap_or(current.priority),
                parent: current.parent,
                depends_on: current.depends_on.clone(),
                links: edit.links.unwrap_or_else(|| current.links.clone()),
            };
            // Fields named as they are, as the writer reads them, change
            // nothing: with criteria to add they are left out, once checked
            // as the writer would; alone they are refused as changing
            // nothing.
            super::tickets::validate_edit(&next)?;
            if criteria.is_empty() || !super::tickets::edited_fields(&current, &next).is_empty() {
                changes.push(TicketChange::Edit(next));
            }
        }
        changes.extend(criteria.into_iter().map(TicketChange::AddCriterion));
        let by = Changer::Agent {
            agent: agent.to_owned(),
            conversation,
        };
        let view = self
            .base
            .change_ticket_as(&by, id, Some(revision), changes, None)
            .await?;
        Ok(view)
    }

    /// A ticket's ID, by its key or ID, in the caller's project. Checked
    /// again when the change is written.
    pub fn find_ticket(&self, conversation: Id, agent: &str, ticket: &str) -> Result<Id> {
        self.find_for(conversation, agent, ticket)
    }

    fn find_for(&self, conversation: Id, agent: &str, ticket: &str) -> Result<Id> {
        let agents = self.base.state_dir(a206_core::agents::DIRECTORY)?;
        let store = self.base.lock()?;
        let project = caller_project(&store, &agents, agent, conversation)?;
        find_in(&store, project, ticket)
    }

    fn find(&self, project: Id, ticket: &str) -> Result<Id> {
        find_in(&*self.base.lock()?, project, ticket)
    }
}

fn actor(by: &Actor) -> String {
    match by {
        Actor::User => "the user".to_owned(),
        Actor::Agent(agent) => agent.clone(),
        Actor::Gateway => "the gateway".to_owned(),
    }
}

/// `text` without hidden text and with any credential redacted, and how
/// much hidden text there was. Credentials are looked for both before and
/// after hidden text goes: a tag character inside one hides it until it
/// is removed, and one beside it may be all that set it apart from the
/// text before it.
pub(super) fn scrub(text: &str) -> (String, u64) {
    let text = a206_leak_scan::redact(text).map_or_else(|| text.to_owned(), |r| r.text);
    let (text, hidden) = a206_injection_scan::remove_hidden(text);
    (
        a206_leak_scan::redact(&text).map_or(text, |r| r.text),
        hidden,
    )
}

/// `text` with hidden characters and credentials removed. Each piece of
/// a read is cleaned on its own before the read is put together, so a
/// credential the scanner reads to the end of its input (a private key
/// with no footer) takes only its own piece, and a cut can never split one
/// into a shape the run's own pass would miss (a URL's password without
/// its `@`). The run still cleans the whole result as for any tool.
///
/// A piece that held hidden text keeps one tag character, [`HIDDEN`], at
/// its start: the run removes it again and counts it, so the model is
/// still told the result holds text addressed to it, once per such piece.
pub(super) fn clean(text: &str) -> String {
    let (text, hidden) = scrub(text);
    if hidden == 0 {
        return text;
    }
    format!("{HIDDEN}{text}")
}

/// The tag character standing for a piece's removed hidden text.
const HIDDEN: char = '\u{E0001}';

/// A cleaned brief from byte `from` on (moved back to a character
/// boundary), at most `max` bytes, ending with how to read the rest when it
/// is cut short.
fn brief_from(brief: &str, from: usize, max: usize) -> Result<String> {
    if from > 0 && from >= brief.len() {
        return Err(GatewayError::NotFound(
            "brief_from: the brief ends before it",
        ));
    }
    let mut from = from;
    while !brief.is_char_boundary(from) {
        from -= 1;
    }
    let rest = &brief[from..];
    if rest.len() <= max {
        return Ok(rest.to_owned());
    }
    let kept = cut(rest, max.saturating_sub(BRIEF_MARK));
    let next = from + kept.len();
    Ok(format!(
        "{kept}\n[cut; read the rest with ticket_get brief_from {next}]"
    ))
}

/// `text` cut to `max` bytes on a character boundary.
fn cut(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A line, cleaned, cut to `max` bytes and marked as cut with how to read
/// it whole (`whole`, the `ticket_get` argument naming it).
fn clip_line(line: String, max: usize, whole: &str) -> String {
    let line = clean(&line);
    if line.len() <= max {
        return line;
    }
    let mark = format!(" [cut; read it whole with ticket_get {whole}]\n");
    format!("{}{mark}", cut(&line, max.saturating_sub(mark.len())))
}

fn criterion_line(c: &a206_core::tickets::Criterion) -> String {
    match &c.check {
        Some(check) => format!(
            "- [x] {}: {}\n  evidence ({}): {}\n",
            c.id,
            c.text,
            actor(&check.by),
            check.evidence
        ),
        None => format!("- [ ] {}: {}\n", c.id, c.text),
    }
}

fn link_line(n: usize, link: &Link) -> String {
    let kind = match link {
        Link::WorkItem(_) => "work item",
        Link::PullRequest(_) => "pull request",
        Link::Commit(_) => "commit",
        Link::Url(_) => "url",
    };
    format!("- {n}. {kind}: {}\n", link.target())
}

fn entry_line(entry: &a206_core::tickets::TicketEntry) -> String {
    format!("- #{} {}\n", entry.seq, super::ticket_work::describe(entry))
}

/// A ticket of `project` by its key (`API-12`, any case) or ID.
fn find_in(store: &Store, project: Id, ticket: &str) -> Result<Id> {
    const MISSING: GatewayError = GatewayError::NotFound("ticket: no such ticket in this project");
    let ticket = ticket.trim();
    let found = if let Ok(id) = ticket.parse::<Id>() {
        store.ticket(id)?
    } else {
        let number = ticket
            .rsplit_once('-')
            .and_then(|(_, n)| n.parse::<u64>().ok())
            .ok_or(MISSING)?;
        store
            .ticket_numbered(project, number)?
            .filter(|t| t.ticket.key.eq_ignore_ascii_case(ticket))
    };
    found
        .filter(|t| t.ticket.project == project)
        .map(|t| t.ticket.id)
        .ok_or(MISSING)
}

/// Whether `conversation` is `root` or a helper under it.
pub(super) fn within(store: &Store, conversation: Id, root: Id) -> bool {
    let mut current = Some(conversation);
    for _ in 0..MAX_ANCESTORS {
        match current {
            Some(id) if id == root => return true,
            Some(id) => current = store.thread(id).ok().and_then(|t| t.parent),
            None => return false,
        }
    }
    false
}

/// The project whose tickets `agent` reaches from `conversation`: the
/// project of the conversation that `agent` holds, the conversation itself
/// or, for a helper, its nearest ancestor with an agent. Refused unless
/// that agent is `agent`, not deleted, enabled and staffed on the project.
pub(super) fn caller_project(
    store: &Store,
    agents: &std::path::Path,
    agent: &str,
    conversation: Id,
) -> Result<Id> {
    caller(store, agents, agent, conversation).map(|(project, _)| project)
}

/// [`caller_project`], with the conversation `agent` holds: `conversation`
/// itself or, for a helper, the ancestor its run is part of.
pub(super) fn caller(
    store: &Store,
    agents: &std::path::Path,
    agent: &str,
    conversation: Id,
) -> Result<(Id, Id)> {
    const NOT_AN_AGENT: GatewayError =
        GatewayError::Denied("ticket tools work only in an agent's conversation in a project");
    let mut current = Some(conversation);
    let mut holder = None;
    for _ in 0..MAX_ANCESTORS {
        let Some(id) = current else { break };
        let thread = store.thread(id).map_err(|_| NOT_AN_AGENT)?;
        if thread.agent.is_some() {
            holder = Some(thread);
            break;
        }
        current = thread.parent;
    }
    let thread = holder.ok_or(NOT_AN_AGENT)?;
    let held = thread.agent.as_ref().ok_or(NOT_AN_AGENT)?;
    check(held.id == agent && !held.deleted, NOT_AN_AGENT)?;
    let project = thread.project.ok_or(NOT_AN_AGENT)?;
    // Staffing, disabling and deletion are read under the state lock, as
    // run admission reads them (AGT-007, AGT-033).
    super::staffing::check_staffed(&store.state, thread, agents)?;
    Ok((project, thread.id))
}

/// The agents whose tickets a manager may move among them (AGT-092): a
/// Manage agent's routes; nobody's for any other agent.
pub(super) fn team(definition: Option<&a206_core::AgentDraft>) -> &[String] {
    match definition {
        Some(definition) if definition.function == a206_core::Function::Manage => {
            &definition.routes
        }
        _ => &[],
    }
}

/// Whether `agent` may make `change` to `ticket` as it stands (the "who
/// may" column of the agent tools). Status moves the user makes, such as
/// reopening or reassigning, are not an agent's. A manager may also hand
/// off a Ready ticket that an agent of its `team` holds (AGT-092); whom to
/// is checked against its routes like any handoff.
pub(super) fn agent_may(
    ticket: &Ticket,
    agent: &str,
    change: &TicketChange,
    team: &[String],
) -> Result<()> {
    let me = Party::Agent(agent.to_owned());
    let owner = ticket.owner == me;
    let assignee = ticket.assignee == me;
    let requester = ticket.requester == Requester::Agent(agent.to_owned());
    let (allowed, refusal) = match change {
        TicketChange::Comment(_) => (
            owner || assignee || requester,
            "only the ticket's owner, assignee or requester comments on it",
        ),
        TicketChange::Edit(edit) => {
            check(
                edit.parent == ticket.parent && edit.depends_on == ticket.depends_on,
                GatewayError::Denied(
                    "an agent changes a ticket's title, brief, priority and links only",
                ),
            )?;
            (
                owner || requester,
                "only the ticket's owner or requester changes it",
            )
        }
        TicketChange::AddCriterion(_) => (
            owner || requester,
            "only the ticket's owner or requester adds criteria",
        ),
        TicketChange::Check { .. } => (owner, "only the ticket's owner checks its criteria"),
        TicketChange::Status(StatusChange::Wait(_)) => (
            owner && assignee && ticket.status == TicketStatus::Active,
            "only the ticket's owner, while it works the ticket, moves it to Waiting",
        ),
        // A goal is never worked by a run (TKT-014): its owner closes it
        // whenever it is open.
        TicketChange::Status(StatusChange::Done) if ticket.kind == TicketKind::Goal => {
            (owner, "only the goal's owner closes it as Done")
        }
        TicketChange::Status(StatusChange::Done) => (
            owner && assignee && ticket.status == TicketStatus::Active,
            "only the ticket's owner, while it works the ticket, closes it as Done",
        ),
        TicketChange::Status(StatusChange::Cancel { .. }) => (
            owner || requester,
            "only the ticket's owner or requester cancels it",
        ),
        TicketChange::Submit => (
            owner && assignee && ticket.status == TicketStatus::Active,
            "only the ticket's owner, while it works the ticket, sends it for review",
        ),
        TicketChange::Review(_) => (
            assignee && ticket.status == TicketStatus::Review,
            "only the ticket's reviewer, while it is in review, reviews it",
        ),
        TicketChange::HandOff { .. } => {
            let teammate = |party: &Party| matches!(party, Party::Agent(a) if team.contains(a));
            (
                (owner
                    && assignee
                    && matches!(ticket.status, TicketStatus::Ready | TicketStatus::Active))
                    || (teammate(&ticket.owner)
                        && ticket.owner == ticket.assignee
                        && ticket.status == TicketStatus::Ready),
                "only the ticket's owner, while it holds the ticket, Ready or Active, hands it off, or its manager while it waits Ready",
            )
        }
        TicketChange::Assign { .. }
        | TicketChange::RemoveCriterion(_)
        | TicketChange::Status(
            StatusChange::Backlog | StatusChange::Ready | StatusChange::Reopen,
        ) => (false, "only the user makes that change"),
    };
    check(allowed, GatewayError::Denied(refusal))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An agent's change, with no team to manage.
    fn may(ticket: &Ticket, agent: &str, change: &TicketChange) -> Result<()> {
        agent_may(ticket, agent, change, &[])
    }
    use a206_core::tickets::TicketPriority;
    use std::collections::BTreeMap;

    fn ticket(owner: &str, assignee: &str, requester: Requester, status: TicketStatus) -> Ticket {
        Ticket {
            id: Id::new_v4(),
            key: "API-1".into(),
            project: Id::new_v4(),
            kind: TicketKind::Task,
            title: "t".into(),
            brief: String::new(),
            acceptance: vec![],
            next_criterion: 1,
            status,
            waiting: None,
            priority: TicketPriority::Normal,
            owner: Party::Agent(owner.into()),
            assignee: Party::Agent(assignee.into()),
            requester,
            parent: None,
            depends_on: BTreeSet::new(),
            links: vec![],
            conversations: BTreeMap::new(),
            last_held: None,
            opened_at: 0,
            status_since: 0,
            revision: 1,
        }
    }

    #[test]
    fn each_tool_is_for_its_place_on_the_ticket() {
        let comment = TicketChange::Comment("note".into());
        let wait = TicketChange::Status(StatusChange::Wait(WaitingOn::User));
        let done = TicketChange::Status(StatusChange::Done);
        let cancel = TicketChange::Status(StatusChange::Cancel {
            reason: "not needed".into(),
        });
        let check_one = TicketChange::Check {
            criterion: 1,
            evidence: "ran it".into(),
        };
        let add = TicketChange::AddCriterion("works".into());
        let active = ticket(
            "coder",
            "coder",
            Requester::Agent("lead".into()),
            TicketStatus::Active,
        );
        // The owner working it may do all of these.
        for change in [&comment, &wait, &done, &cancel, &check_one, &add] {
            assert!(may(&active, "coder", change).is_ok(), "{change:?}");
        }
        // The requester comments, adds criteria and cancels, nothing else.
        for change in [&comment, &cancel, &add] {
            assert!(may(&active, "lead", change).is_ok(), "{change:?}");
        }
        for change in [&wait, &done, &check_one] {
            assert!(may(&active, "lead", change).is_err(), "{change:?}");
        }
        // Another agent does nothing.
        for change in [&comment, &wait, &done, &cancel, &check_one, &add] {
            assert!(may(&active, "other", change).is_err(), "{change:?}");
        }
        // Not working it, the owner neither waits nor closes it as Done.
        let review = ticket("coder", "reviewer", Requester::User, TicketStatus::Review);
        assert!(may(&review, "coder", &done).is_err());
        assert!(may(&review, "coder", &wait).is_err());
        // A goal's owner closes it as Done though no run ever works it.
        let mut goal = ticket("coder", "coder", Requester::User, TicketStatus::Ready);
        goal.kind = TicketKind::Goal;
        assert!(may(&goal, "coder", &done).is_ok());
        assert!(may(&goal, "lead", &done).is_err());
        // The assignee comments.
        assert!(may(&review, "reviewer", &comment).is_ok());
        // Only the owner holding it hands it off.
        let handoff = TicketChange::HandOff {
            to: Party::Agent("other".into()),
            note: "over to you".into(),
        };
        assert!(may(&active, "coder", &handoff).is_ok());
        assert!(may(&active, "lead", &handoff).is_err());
        assert!(may(&review, "coder", &handoff).is_err());
        assert!(may(&review, "reviewer", &handoff).is_err());
        // A manager moves a Ready ticket its team member holds (AGT-092),
        // never one a run works, one in review, or one outside its team.
        let team = ["coder".to_owned()];
        let ready = ticket("coder", "coder", Requester::User, TicketStatus::Ready);
        assert!(agent_may(&ready, "lead", &handoff, &team).is_ok());
        assert!(agent_may(&ready, "lead", &handoff, &[]).is_err());
        assert!(agent_may(&ready, "lead", &handoff, &["other".to_owned()]).is_err());
        assert!(agent_may(&active, "lead", &handoff, &team).is_err());
        assert!(agent_may(&review, "lead", &handoff, &team).is_err());
        let held = ticket("coder", "reviewer", Requester::User, TicketStatus::Ready);
        assert!(agent_may(&held, "lead", &handoff, &team).is_err());
        // The team lets a manager do nothing else to the ticket.
        for change in [&comment, &wait, &done, &cancel, &check_one, &add] {
            assert!(
                agent_may(&ready, "lead", change, &team).is_err(),
                "{change:?}"
            );
        }
        // Only a Manage agent has a team.
        let mut lead = a206_core::AgentDraft {
            id: "lead".into(),
            name: "Lead".into(),
            role: "Runs the team.".into(),
            personality: None,
            function: a206_core::Function::Code,
            instructions: String::new(),
            model: None,
            helper_models: vec![],
            capabilities: None,
            everywhere: Default::default(),
            tool_permissions: Default::default(),
            routes: team.to_vec(),
            reviewers: vec![],
            skills: vec![],
            max_active: 1,
            effort: None,
            accepts_from: vec![],
            avatar: None,
            disabled: false,
        };
        assert!(super::team(Some(&lead)).is_empty());
        lead.function = a206_core::Function::Manage;
        assert_eq!(super::team(Some(&lead)), team);
        assert!(super::team(None).is_empty());
        // The owner working it sends it for review; its reviewer decides.
        let verdict = TicketChange::Review(a206_core::tickets::Verdict::Approve);
        assert!(may(&active, "coder", &TicketChange::Submit).is_ok());
        assert!(may(&active, "lead", &TicketChange::Submit).is_err());
        assert!(may(&review, "coder", &TicketChange::Submit).is_err());
        assert!(may(&review, "reviewer", &verdict).is_ok());
        assert!(may(&review, "coder", &verdict).is_err());
        assert!(may(&active, "coder", &verdict).is_err());
        // The user's own moves are never an agent's.
        for change in [
            TicketChange::Status(StatusChange::Reopen),
            TicketChange::Status(StatusChange::Ready),
            TicketChange::RemoveCriterion(1),
            TicketChange::Assign {
                to: Party::Agent("lead".into()),
            },
        ] {
            assert!(may(&active, "coder", &change).is_err(), "{change:?}");
        }
    }

    #[test]
    fn a_cut_never_leaves_part_of_a_credential() {
        let password = Id::new_v4().simple().to_string();
        let line = format!(
            "- see https://deploy:{password}@example.invalid/{}\n",
            "x".repeat(200)
        );
        // Cut just after the password, before the `@` that marks it.
        let at = line.find('@').unwrap();
        let whole = "link 1";
        let mark = " [cut; read it whole with ticket_get link 1]\n".len();
        let cut = clip_line(line.clone(), at + mark, whole);
        assert!(!cut.contains(&password), "{cut}");
        assert!(cut.ends_with("ticket_get link 1]\n"), "{cut}");
        // A line that fits is not cut, but is cleaned all the same.
        let kept = clip_line(line.clone(), line.len(), whole);
        assert!(!kept.contains(&password), "{kept}");
        assert!(kept.ends_with(&format!("{}\n", "x".repeat(200))), "{kept}");
    }

    #[test]
    fn an_agent_edits_no_relations() {
        let t = ticket("coder", "coder", Requester::User, TicketStatus::Active);
        let mut edit = TicketEdit {
            title: "new".into(),
            brief: t.brief.clone(),
            priority: t.priority,
            parent: t.parent,
            depends_on: t.depends_on.clone(),
            links: t.links.clone(),
        };
        assert!(may(&t, "coder", &TicketChange::Edit(edit.clone())).is_ok());
        edit.parent = Some(Id::new_v4());
        assert!(may(&t, "coder", &TicketChange::Edit(edit)).is_err());
    }
}
