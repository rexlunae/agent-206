# Tickets

A ticket is a unit of work with an owner, a status and a history. People,
agents, triggers and other gateways open tickets; agents work them in their own
conversations, hand them to each other, send them for review and close them
with evidence. The ticket board is how the user sees what the staff is doing.

Tickets are **work orders**: they record which agent is assigned to do what,
and track that assignment until it is done. They are not the project's record
of its work. In the literate-ai process, the progress of work on a project is
tracked as **work items**: issues in the project's tracker, kept in the repo's
work queue (`docs/roadmap/active-work.md`) or an external issue tracker. A work
item says what the project needs and how far it has got; a ticket says which
agent is assigned to a piece of it now. The two are related and agents must
understand both, but they are different records, never synced (decision D-02).
See [Work items and tickets](#work-items-and-tickets).

Tickets replace project goals and work items (the operations board).

## Fields

- **TKT-001** A ticket MUST have:

  | Field | Meaning |
  | --- | --- |
  | `id` | Gateway-generated UUID |
  | `key` | Human key `<PROJECT>-<n>`, unique in its project, never reused |
  | `project` | The project it belongs to (CON-002) |
  | `kind` | `task` or `goal` |
  | `title` | Up to 160 bytes |
  | `brief` | What is wanted and why, Markdown, up to 16 KiB |
  | `acceptance` | Checklist of criteria, each closed only with its evidence (TKT-040) |
  | `status` | See [Status](#status) |
  | `priority` | Low, Normal, High or Urgent |
  | `owner` | The agent responsible for finishing it, or the user |
  | `assignee` | Who must act now: the owner, a reviewer, or the user |
  | `requester` | Who opened it: the user, an agent, a trigger, or an agent on another gateway |
  | `parent` | Optional parent ticket in the same project |
  | `depends_on` | Tickets that must close before this one is Ready |
  | `links` | Typed links: literate-ai queue item ID, pull request, commit, URL, a ticket on another gateway |
  | `watchers` | Messenger destinations told about its changes ([Watchers](#watchers)) |
  | `revision` | Incremented on every change; updates name the revision they read |

- **TKT-002** Unknown fields in a command MUST be refused. Limits MUST be
  enforced by the gateway and reported as `InvalidRequest` naming the field.
- **TKT-003** A ticket MUST carry no authority (INV-002). Its fields MUST NOT
  name capabilities, models, tool permissions or budgets; the assignee works
  under its own staffing (AGT-030).
- **TKT-004** A ticket's `parent` chain MUST be at most 8 deep and MUST NOT form
  a cycle; neither may `depends_on`.

## Status

```mermaid
stateDiagram-v2
    [*] --> Backlog
    [*] --> Ready
    Backlog --> Ready
    Ready --> Active: gateway starts work (AGT-041)
    Active --> Waiting: blocked / question / child ticket
    Waiting --> Ready: cause resolved
    Active --> Review: submitted
    Review --> Active: changes requested
    Review --> Done: approved
    Active --> Done: closed (no reviewers)
    Backlog --> Cancelled
    Ready --> Cancelled
    Active --> Cancelled
    Waiting --> Cancelled
    Review --> Cancelled
    Done --> Ready: reopened
    Cancelled --> Ready: reopened
```

- **TKT-010** A ticket MUST have exactly one assignee at a time, and exactly one
  status from: Backlog (not yet to be worked), Ready, Active (a run may be
  working it), Waiting (with a reason), Review, Done, Cancelled.
- **TKT-011** Waiting MUST record its reason: on the user (assignee becomes the
  user), on other tickets (named), or on something outside (free text). A
  ticket waiting on tickets MUST return to Ready by itself when they all close.
- **TKT-012** Only the gateway moves a ticket from Ready to Active, and only by
  starting work (AGT-041). A ticket MUST NOT be Active without an assignee that
  is an agent.
- **TKT-013** Every change of status, assignee, owner or content MUST be
  appended to the ticket's history with who made it and when, and journaled
  (INV-008). History entries MUST NOT be edited or deleted.
- **TKT-014** A `goal` ticket MUST NOT be worked by a run itself. Its children
  carry the work; clients MUST show its progress as the count of its children
  by status. Its owner or the user closes it.

## Working a ticket

- **TKT-020** Each ticket MUST have one conversation per agent that has held it,
  owned by that agent. Work starts or resumes in the assignee's conversation.
- **TKT-021** The first message of a ticket conversation MUST be the brief: the
  ticket's key, title, brief, acceptance, parent and goal titles, links, and the
  latest history entries that fit in 8 KiB, marked as ticket content rather than
  user instructions (AGT-021).
- **TKT-022** When a run in a ticket conversation ends without the agent
  changing the ticket's status, the ticket MUST stay Active and the gateway MUST
  add a history entry with the run's outcome. A failed run MUST move the ticket
  to Waiting on the user with the failure report.
- **TKT-023** The user MUST be able to open any ticket conversation and talk to
  the agent there; those messages are added to the conversation like any user
  message.
- **TKT-024** Helpers an agent starts during a ticket run ([runs.md](runs.md#helpers))
  MUST belong to that ticket's conversation and MUST NOT appear on the board
  as tickets.

## Acceptance and evidence

- **TKT-040** An acceptance criterion MUST be checked only with evidence text
  (what was run or seen, and its result), stored beside the check with who
  checked it.
- **TKT-041** A task ticket MUST NOT move to Done while any acceptance criterion
  is unchecked. Cancelling needs a reason instead.
- **TKT-042** The requester, the owner and the user MAY add criteria. Only the
  user and the requester MAY remove one; removal is recorded in the history.

## Handoffs and review

- **TKT-050** Handing off MUST change the owner and the assignee to another
  agent, with a note, subject to routing (AGT-050). The new owner starts in its
  own conversation (TKT-020) with the brief and the note.
- **TKT-051** Submitting for review MUST move the ticket to Review and assign it
  to the first of the owner's `reviewers` staffed on the project, or to the
  requester when the owner has none. If the requester is the user, the user
  reviews it.
- **TKT-052** A reviewer MUST either approve, which moves the ticket to Done
  when TKT-041 holds, or request changes with a comment, which returns it to
  its owner, Active.
- **TKT-053** A ticket MUST NOT be handed off or returned more than 16 times
  without the user's involvement. The 17th attempt MUST move it to Waiting on
  the user with the history of handoffs, so agents cannot pass work in a loop.
- **TKT-054** When a ticket closes (Done or Cancelled), its requester MUST be
  told: an agent requester is woken on the ticket that asked for it, if any
  (AGT-042); the user is notified through their inbox and watchers.

## Agent tools

These native tools are offered to every agent run in a project. They need no
capability (AGT-012). Their defaults are Allow; the user may set any of them to
Ask or Deny per staffing.

| Tool | Does | Who may |
| --- | --- | --- |
| `ticket_list` | Lists tickets by status, assignee, owner, parent or text, in pages | Any agent staffed on the project |
| `ticket_get` | One ticket with acceptance, links and recent history | Same |
| `ticket_create` | Opens a ticket, optionally as a child of the current one, assigned per routing | Routing (AGT-050) |
| `ticket_comment` | Adds a comment to a ticket's history | Owner, assignee, requester |
| `ticket_update` | Changes title, brief, priority, links or adds criteria | Owner, requester |
| `ticket_check` | Checks a criterion with evidence | Owner |
| `ticket_wait` | Moves to Waiting with a reason | Owner, when Active |
| `ticket_handoff` | Hands off to another agent with a note | Owner, per routing |
| `ticket_submit` | Sends to review | Owner |
| `ticket_review` | Approves or requests changes | Assignee in Review |
| `ticket_close` | Done (TKT-041) or Cancelled with a reason | Owner, or requester for Cancelled |

- **TKT-060** Each tool MUST check its "who may" column against the gateway's
  state at the time of the call, not against what the model was told.
- **TKT-061** An agent MUST NOT hold more than 64 open tickets it created, and
  MUST NOT create more than 32 tickets in one run. Exceeding either MUST be
  refused with a report the model can read.
- **TKT-062** Ticket tool results MUST pass through the same credential removal
  and injection marking as other tool results ([runs.md](runs.md#tool-results)),
  because ticket text may come from triggers and other gateways.

## The user's inbox

- **TKT-070** Clients MUST show the user one inbox holding, newest first: tickets
  assigned to the user (questions, reviews, failures, tickets waiting on the
  user), pending tool approvals and pending `ask_user` questions. Each entry
  links to the conversation or ticket to act in.
- **TKT-071** Approvals and `ask_user` questions MUST remain bound to their run
  and answered with their own commands (AUTH-040); the inbox shows them, it does
  not turn them into tickets.

## Watchers

- **TKT-080** The user MAY add messenger destinations as watchers on a ticket,
  on all tickets of an agent, or on all tickets of a project, with the events
  to post: closed, waiting on the user, failed, review requested.
- **TKT-081** A watcher post MUST go through the same outbox as `send_message`
  (the messenger enabled, the chat still allowed, the credential spent by the
  broker) and MUST record its delivery result on the history entry. A failed
  post MUST NOT change the ticket.
- **TKT-082** Agents MUST NOT add or remove watchers.

## Board and commands

- **TKT-090** Clients MUST offer a board per project grouped by status, a page
  per ticket with its history, acceptance, links and conversations, and an
  inbox per agent.
- **TKT-091** The CLI MUST offer `ticket list|show|new|comment|assign|status|close`
  over the same gateway commands.
- **TKT-092** The gateway MUST keep at most 4,096 open tickets per project and
  page history and closed tickets rather than hold them in the snapshot.
- **TKT-093** Each ticket's page MUST show its **trail**: every agent (and the
  user) that has held it, in order, with when each took it, how it arrived
  (assigned, handed off, sent for review, returned, asked the user), the note
  that came with it, how long each held it, and a link to each holder's ticket
  conversation. The trail MUST update as the ticket moves, without a reload.
- **TKT-094** Clients MUST offer a view of tickets in motion across a project:
  each open ticket with its current holder and its last handoff, filterable by
  agent and by manager's team, so the user can follow work as it passes from
  agent to agent.
- **TKT-095** Each agent MUST have a **queue** page the user can open from the
  agent's name anywhere it appears. It MUST show the agent's tickets grouped as
  Active, Ready (in the order the agent will take them, AGT-040), Waiting (with
  each reason), In review (its tickets with reviewers, and tickets it is
  reviewing), and recently closed; the agent's `max_active` and how many it
  holds; and, for each ticket, its priority, requester and time in its status.
- **TKT-096** The user MUST be able to reorder an agent's Ready tickets by
  priority, reassign a ticket, move it back to Backlog, or open its conversation
  from the queue page, through the same commands as elsewhere.
- **TKT-097** The CLI MUST offer `agent queue AGENT` and `ticket trail TICKET`
  printing the same information as TOML.

## Work items and tickets

| | Work item (literate-ai) | Ticket (Agent 206) |
| --- | --- | --- |
| Records | Progress of work on the project | Assignment of an agent to work |
| Lives in | The project's tracker: repo work queue or external issue tracker | The gateway |
| Answers | What does the project need, and how far has it got? | Who is doing what now, and is it done? |
| Closed when | Its evidence passes and the change lands | The assigned agent's part is done |
| Changed by | The development process (`work_*` tools, `litai`, the tracker) | Ticket tools and commands |

One work item can have several tickets over time (implement it, review it,
research a question it raised), and one ticket can touch several work items.

- **TKT-100** A ticket MAY link work items: a literate-ai queue item by its ID
  (for example `API-012`) or an issue in an external tracker by URL. Clients
  MUST show the links. The gateway MUST NOT read or write the queue or the
  tracker on the ticket's behalf; agents change work items only through the
  development process's own tools, under their grants.
- **TKT-101** In a project with a work queue or tracker, the process section of
  an agent's prompt MUST explain the difference above and tell the agent: find
  or record the work item a ticket serves before changing code, link it with
  `ticket_update`, keep the work item's progress current as the process
  requires, and close the ticket when its own assignment is done, which does
  not by itself close the work item.
- **TKT-102** A ticket's brief (TKT-021) MUST list its linked work items, so the
  assigned agent knows which records of progress to read and update.
- **TKT-103** Closing a work item MUST NOT close tickets, and closing a ticket
  MUST NOT close work items. A client MAY show, beside a work item link, the
  linked tickets' statuses.

## Migration from goals and work items

- **TKT-110** Each project goal MUST become a `goal` ticket with its title,
  outcome as brief, and status (Active → Ready, Paused → Backlog, Achieved →
  Done), and its nesting as parents.
- **TKT-111** Each work item MUST become a task ticket: Backlog → Backlog, To do
  → Ready, In progress → Active, Blocked → Waiting on something outside with
  its reason, Done → Done, Cancelled → Cancelled. Its goal becomes its parent
  (or a link when it already has a parent), its profile or team assignee becomes
  the migrated agent (AGT-080, AGT-081), and its linked conversation becomes its
  ticket conversation.
- **TKT-112** A work item's requested capabilities MUST be shown to the user in
  the migration review, since tickets no longer carry them (TKT-003), and MUST
  NOT be added to any staffing without the user choosing to.
