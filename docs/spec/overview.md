# Overview

## Purpose

Agent 206 runs a staff of AI agents for one person. Each agent has a purpose,
a personality and a function. People and agents hand each other work as
tickets. Triggers turn time, outside events and events in other gateways into
tickets or messages. The person stays in charge of authority: no agent, ticket,
trigger or remote gateway can give itself more access than the person granted.

Agent 206 is the successor to RustyClaw. It keeps RustyClaw's security model
(encrypted vault, SSH transport, deny-by-default grants) and replaces its
runtime with a small Rust workspace.

## Invariants

These hold everywhere. A feature that cannot meet them is not built.

- **INV-001** The gateway MUST be the only writer of a profile's state. Clients,
  agents, extensions and other gateways change state only through the
  gateway's typed commands.
- **INV-002** Authority MUST only narrow as it passes from the user to an agent,
  a conversation, a helper, a tool, an extension or another gateway. No
  ticket, trigger, message, prompt or event carries authority of its own.
- **INV-003** An agent MUST NOT approve its own request, change a grant, a tool
  permission, an agent definition or a trigger's authority, or unlock the vault.
  It MAY propose such a change for the user to accept. The exceptions all stay
  within what the user allowed: a manager lending a credential (AUTH-085) or
  switching its agents' access on and off (AUTH-097), and an agent generating
  and managing credentials it owns (AUTH-092, AUTH-093).
- **INV-004** Secret values MUST NOT enter model context, extension memory,
  ordinary events, logs, client markup or another gateway. Credentials are
  spent by the vault broker for a bound destination.
- **INV-005** Facts about models (names, limits, capabilities, prices,
  balances) MUST come from provider APIs. Unknown facts MUST be shown as
  unknown, never as zero or a guess. No model name is built in.
- **INV-006** Untrusted code (extensions, MCP servers, coding backends,
  commands an agent runs) MUST run in a separate process under OS isolation.
  A platform without the isolation layer MUST refuse, never run with less.
- **INV-007** Errors MUST reach the client that started the operation as
  structured values (kind, message, cause chain, correlation id) and MUST NOT be
  replaced by generic text or dropped.
- **INV-008** Every state change MUST be journaled before it is published, so
  a client that reconnects sees either the change or a resynchronization, never
  a silent gap.
- **INV-009** Human-authored configuration MUST be TOML; wire formats Agent 206
  owns MUST be versioned, bounded MessagePack; JSON only where an outside
  standard requires it.
- **INV-010** Product surfaces MUST NOT present a placeholder as a finished
  feature or invent activity, statistics or capabilities.
- **INV-011** Every delegation MUST give the least privilege that completes
  its task: a helper, a lease or a handoff carries only the capabilities,
  tools, models and credentials its delegator names as needed for that task,
  never everything the delegator holds by default.

The coding rules that implement these are in [AGENTS.md](../../AGENTS.md).

## Concept model

```mermaid
flowchart LR
    User((User)) -->|defines, grants| Agent
    User -->|files, comments| Ticket
    Trigger -->|opens or updates| Ticket
    Trigger -->|sends| Conversation
    Ticket -->|assigned to| Agent
    Agent -->|works a ticket in| Conversation
    Conversation -->|runs| Run
    Run -->|calls| Tool
    Run -->|starts| Helper[Helper conversation]
    Agent -->|hands off| Ticket
    Remote[Other gateway] -->|event| Trigger
    Messenger -->|chat| Conversation
```

| Concept | One-line definition | Spec |
| --- | --- | --- |
| **Gateway** | The process that owns one profile's state, policy and runs | [gateways.md](gateways.md) |
| **Client** | Desktop, web, terminal UI or CLI; controls one or more gateways | [gateways.md](gateways.md) |
| **Project** | A named workspace root on a gateway; the scope for agents' files, memory and tickets | below |
| **Agent** | A persistent, named worker with a role, personality, function, authority and an inbox | [agents.md](agents.md) |
| **Function** | What kind of work an agent does: its base instructions and capability ceiling (today's modes) | [agents.md](agents.md) |
| **Ticket** | A unit of work with an owner, a status and a history | [tickets.md](tickets.md) |
| **Trigger** | A rule that, when its source fires, opens or updates a ticket or sends a message | [triggers.md](triggers.md) |
| **Conversation** | A transcript with one agent, in which runs happen | [runs.md](runs.md) |
| **Run** | One turn of the model loop answering a message | [runs.md](runs.md) |
| **Helper** | A short-lived conversation an agent starts inside its own run (today's subagents) | [runs.md](runs.md) |
| **Grant** | The capabilities and models the user allows; only narrows | [authority.md](authority.md) |
| **Tool** | Something a model can call: native, extension, MCP | [runs.md](runs.md), [integrations.md](integrations.md) |

### Projects

- **CON-001** A project MUST have a name, a root directory on its gateway, and
  a default agent that answers new conversations in it.
- **CON-002** Tickets, agent memory and project instruction files MUST be
  scoped to one project. A ticket MAY reference a ticket in another project
  or on another gateway by link, never by sharing state.
- **CON-003** A gateway MAY have conversations outside any project. Those
  conversations MUST NOT read a workspace.
- **CON-004** Clients MUST let the user choose a project's root with a folder
  picker over the gateway's disk: the system's own picker where the client
  runs on the gateway's computer, otherwise a picker over folders the gateway
  lists. Creating a project MUST make a root that does not exist yet only when
  the client asks for it, and the picker MUST be able to make a new folder.
- **CON-005** A project root, and every folder a picker lists or makes, MUST NOT
  be inside the gateway's state, a credential store or `/proc`; listings leave
  them out, and a request naming one is refused before anything is made.

## How today's features fold into this model

The spec removes overlap between features that grew separately. Each row is a
structural change; its conformance status is in
[conformance.md](conformance.md#restructuring).

| Today | In the spec | Why |
| --- | --- | --- |
| Modes (Chat, Plan, Code, Review, Research) | **Functions** of an agent | A mode is a capability ceiling and a base prompt; it belongs to *who* is working, not to each conversation |
| Agent profiles | **Agents** | A profile was a preset with no identity or inbox; an agent is the persistent thing a ticket is assigned to |
| Agent teams | An agent whose **routes** name other agents | A team was a coordinator plus members; routing (who may hand tickets to whom) expresses the same and more |
| Project goals | **Tickets** of kind `goal` | A goal is a ticket whose children are the work toward it |
| Work items (operations board) | **Tickets** | Same thing with an assignee, status and history |
| Project manager conversation | The project's **default agent** | |
| Scheduled messages, heartbeat checks, extension trigger checks | **Triggers** with a clock or extension source | One rule shape: source, condition, action, owner |
| Scheduled reply delivery to a messenger | A **watcher** on a ticket or conversation | Delivery is a subscription to outcomes, not part of a schedule |
| Subagents | **Helpers** inside a run (D-05) | Kept for quick parallel work that does not need an owner on the board |
| `SOUL.md`, `IDENTITY.md` project files | An agent's **personality** | Identity belongs to an agent; the files are imported into one |
| Literate-ai work queue (`docs/roadmap/active-work.md`) | Kept **separate**: work items track the project's progress; tickets are work orders that assign agents to it, and link the work items they serve | Decision D-02 |
| One gateway per client profile | A client holds **several gateway connections** | Decision D-06 |

Nothing in the table is removed before its replacement conforms and existing
data is migrated: see the migration requirements in each document.
