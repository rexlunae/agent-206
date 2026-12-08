# Triggers

A trigger is a rule: when its **source** fires and its **condition** holds,
the gateway performs its **action** for its **target agent**. Each trigger's
action is one of two kinds, chosen per trigger (decision D-03):

- **Open ticket**: open a ticket for the target agent, or update the open
  ticket this trigger opened last time.
- **Send message**: send a message into one of the target agent's
  conversations, as a scheduled message does today.

Triggers replace scheduled messages, heartbeat checks and extension trigger
checks, which become sources of one rule shape.

## Definition

- **TRG-001** A trigger MUST have: an ID; a name (1–200 bytes); a project; a
  target agent staffed on that project; a source; an optional condition; an
  action; whether it is enabled; who added it (the user, or the agent it
  targets, TRG-060); and its firing history.
- **TRG-002** A trigger MUST carry no authority (INV-002). Every firing MUST be
  authorized against the target agent's staffing as it is at that moment, and a
  firing the staffing does not allow MUST be recorded `Refused` with the
  structured reason, without performing the action.
- **TRG-003** The gateway MUST keep at most 256 triggers per profile and refuse
  more with a report naming the limit.

## Sources

| Source | Fires | Today |
| --- | --- | --- |
| Clock | At a time, on an interval, or on a cron expression in an IANA zone | Scheduled message timing |
| Heartbeat | On a clock, after reading the project's `HEARTBEAT.md` checklist | Heartbeat check |
| Extension check | On a clock, when an extension's declared trigger reports it fired | Extension trigger check |
| Ticket event | When a ticket in the project changes as the condition describes | New |
| Remote event | When a paired gateway sends an event the trigger accepts | New ([gateways.md](gateways.md#events-between-gateways)) |

### Clock

- **TRG-010** A clock source MUST accept a one-time instant, an interval of
  60 seconds to ten years with an optional anchor, or a cron expression with an
  optional IANA zone, and MUST reject a time already past.
- **TRG-011** Daylight-saving changes MUST move a skipped local time forward by
  the gap and take the later of a repeated one.
- **TRG-012** Firings missed while the gateway was stopped MUST fire at most once
  when it starts, and the history MUST say the firing was late and by how much.
- **TRG-013** Many triggers due at the same moment SHOULD be spread over a short
  jitter window so they do not start all runs at once.

### Heartbeat

- **TRG-020** A heartbeat source MUST read `HEARTBEAT.md` at the project root
  (at most 32 KiB, through the confined project reader, only if the target
  agent's staffing includes ReadWorkspace at that moment) and pass its text to
  the action.
- **TRG-021** A missing file, a missing grant, or a file whose read part is blank
  but whose rest was not read MUST record `Refused` with the reason. An empty or
  blank file MUST record `Quiet` and perform no action, so a checklist is paused
  by emptying it.
- **TRG-022** With a send-message action, a reply of exactly `HEARTBEAT_OK`
  (surrounding whitespace aside) MUST record `Quiet`; any other reply records
  `Complete`, shown as needing attention.

### Extension check

- **TRG-030** An extension check MUST name an installed extension, one of its
  manifest's declared triggers, and arguments matching that trigger's declared
  parameters exactly; anything else MUST be refused when the trigger is saved.
- **TRG-031** Each check MUST run once in the confined extension worker with
  the limits of any tool call, authorized like a tool call by the target agent:
  the extension enabled, every capability the trigger declares granted to the
  extension by the user and present in the agent's staffing.
- **TRG-032** A check that did not fire MUST record `Quiet` and perform no
  action. The extension MAY keep a cursor of at most 4 KiB between checks,
  saved only when the check completes.
- **TRG-033** An extension's report MUST be cut to 32 KiB at a character
  boundary, have credential-shaped text and Unicode tag characters removed, and
  be marked as extension output, not instructions, before it reaches an action.

### Ticket event

- **TRG-040** A ticket-event source MUST name the events it fires on (opened,
  status changed to a named status, closed, commented) and MAY filter by
  assignee, owner, kind, priority, parent or link.
- **TRG-041** A ticket-event trigger MUST NOT fire on a ticket its own action
  opened or updated, and a chain of ticket-event firings MUST stop after 4
  steps, recording `Refused` with the chain, so triggers cannot loop.

### Remote event

- **TRG-050** A remote-event source MUST name the paired gateway it accepts and
  the event names it fires on. Events from other gateways, or from a gateway
  whose pairing was removed, MUST NOT fire it.
- **TRG-051** A remote event's payload MUST be treated like an extension report
  (TRG-033): bounded, scanned and marked as data from that gateway.

## Actions

### Open ticket

- **TRG-070** An open-ticket action MUST carry a ticket template: title, brief,
  acceptance, priority, optional parent and links. The firing's text (the
  heartbeat checklist, extension report or event payload) MUST be appended to
  the brief under a heading naming its source.
- **TRG-071** The opened ticket's requester MUST be the trigger and its owner
  and assignee the target agent, Ready, so the agent starts by AGT-041.
- **TRG-072** With `coalesce` set (the default), a firing while the ticket this
  trigger opened last is still open MUST add a comment with the firing's text to
  that ticket and wake its owner (AGT-042) instead of opening another.
- **TRG-073** The firing MUST record `Opened { ticket }` or
  `Updated { ticket }`; the ticket's later outcome is on the ticket.

### Send message

- **TRG-080** A send-message action MUST name a conversation of the target
  agent, and its text (1–128 KiB, or empty for heartbeats and extension checks,
  whose text comes from the source).
- **TRG-081** The message MUST be admitted, journaled and run like a message the
  user typed, under the conversation's state when it fires. A conversation
  already running MUST make the firing record `Refused` with a conflict; the
  firing is not queued.
- **TRG-082** The message MUST name the trigger and the firing ID, so the
  conversation and a restarted gateway can tell which firing sent it.
- **TRG-083** The user MAY give a send-message trigger a messenger destination.
  When its run completes, the reply MUST be posted through the outbox
  (TKT-081), recording `Posting`, then `Sent` or `Failed`; a post interrupted by
  a stop MUST become `Unrecorded` and MUST NOT be resent.

## History and commands

- **TRG-090** The gateway MUST keep each trigger's latest 50 firings in the same
  transaction as the state that shows them: started, ended, outcome (`Quiet`,
  `Opened`, `Updated`, `Complete`, `Failed`, `Cancelled`, `Refused`,
  `Unrecorded`), the report for failures and refusals, and delivery.
- **TRG-091** A firing still running when the gateway stops MUST become
  `Unrecorded` on restart unless its end can be read from the conversation or
  ticket.
- **TRG-092** Commands MUST cover: add, edit, enable/disable, fire now (leaving
  the schedule as it is), remove (its history with it; tickets and conversations
  keep what it made), and list firings. Clients MUST offer a Triggers page and
  the CLI a `trigger` command over them.

## Agent-added triggers

- **TRG-060** An agent MAY add, list and remove triggers whose target is itself,
  with clock or ticket-event sources only. Each add MUST wait for the user's
  approval of that exact call, even where the tool is allowed.
- **TRG-061** An agent MUST NOT hold more than 16 triggers it added, and MUST
  NOT see, change or remove triggers the user added except to list them.
- **TRG-062** Agents MUST NOT set messenger destinations, extension or remote
  sources, or another agent as target.

## Migration from schedules

- **TRG-100** Each scheduled job MUST become a trigger with a send-message action
  into the same conversation, keeping its schedule, kind (as a clock, heartbeat
  or extension-check source), text, delivery, author, enabled state and run
  history. Its target agent is the agent that conversation is attached to
  (AGT-082).
