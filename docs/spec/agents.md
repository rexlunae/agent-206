# Agents

An agent is a persistent, named worker. It has a **role** (what it is for), a
**personality** (how it thinks and speaks), a **function** (what kind of work
it does and the most it may ever be allowed), and the **authority** the user
gives it on each project. It receives work as tickets in its inbox, keeps its
own memory, and talks to the user in conversations and messenger chats.

Agents are not only for code. A staff can include an accountant, a marketer, a
researcher, a support lead or any other specialist: what makes one an
accountant is its role, personality, instructions, the tools and credentials
it is given, and the projects it is staffed on. See
[Example agents](#example-agents).

Agents replace agent profiles, agent teams and per-conversation modes
(decision D-01). See [overview.md](overview.md#how-todays-features-fold-into-this-model).

## Definition

- **AGT-001** An agent MUST be defined by a TOML file in the gateway's protected
  state, `agents/<id>.toml`, where `<id>` is 1–64 lowercase letters, digits, `-`
  or `_`. Agents' tools MUST NOT be able to write that directory.
- **AGT-002** An agent definition MUST have these fields, and the gateway MUST
  refuse unknown keys rather than ignore them:

  | Field | Required | Meaning | Limit |
  | --- | --- | --- | --- |
  | `name` | yes | Display name, used in the UI, in messenger posts and in other agents' prompts | 80 bytes |
  | `role` | yes | Purpose: what the agent is responsible for and what it is not | 2 KiB |
  | `personality` | no | Voice, temperament, values and habits of mind | 8 KiB |
  | `function` | yes | One of the functions below | |
  | `instructions` | no | Standing working instructions | 16 KiB |
  | `model`, `connection` | no | The model it uses, by the name the provider's API lists, and the connection label when several list it | |
  | `effort` | no | The reasoning effort its conversations start with on `model`, when that model's API offers it (RUN-094); needs `model` | 64 bytes |
  | `helper_models` | no | Models its helpers may use | |
  | `capabilities` | no | The most this agent may hold anywhere; absent means its function's ceiling | |
  | `tools` | no | Its settings (allow, ask, deny) of tools that use no capability toward a project, the same on every project (AGT-034) | 1,024 |
  | `everywhere` | no | What it may do on every project it is staffed on: capabilities that act beyond any one project (D-14), within its ceiling; empty by default | |
  | `routes` | no | Agents it may hand tickets to ([Routing](#routing)) | 32 |
  | `reviewers` | no | Agents that review its tickets before they close | 8 |
  | `skills` | no | Skills always offered to it, by name | 32 |
  | `max_active` | no | Tickets it works at once; default 1 | 1–16 |
  | `accepts_from` | no | Paired gateways whose events may open tickets for it ([gateways.md](gateways.md#events-between-gateways)) | |
  | `avatar` | no | An emoji or a short glyph shown beside its name | 16 bytes |

- **AGT-003** A definition that cannot be used MUST be listed with its
  structured reason beside the agents that can, so one bad file does not hide
  the rest.
- **AGT-004** No model name MUST be built into a definition the application
  ships. A shipped agent's `model` MUST be unset until the user chooses one
  from the models the provider's API lists (INV-005).
- **AGT-005** The user MUST be able to create, edit, disable and delete agents
  from the desktop, web and terminal clients and from the CLI, through typed
  gateway commands. Updates MUST be guarded by the digest of the version the
  user opened, and a stale update MUST fail with a conflict.
- **AGT-006** Every conversation MUST record the agent it belongs to and the
  SHA-256 of the definition it ran with. Editing an agent MUST change later
  runs only; a run in progress keeps the definition it started with, except
  that narrowing authority applies at once (AUTH-032).
- **AGT-007** Disabling an agent MUST stop it from being assigned new tickets
  and from starting runs. Its open tickets MUST stay assigned and be shown as
  waiting on a disabled agent. Deleting an agent with open tickets MUST be
  refused until they are reassigned or closed.

## Functions

A function is a kind of work. It fixes the agent's base instructions and the
capability ceiling no grant can exceed. Functions are today's modes, plus
Manage, and Operate for business work outside code (D-10).

| Function | For | Ceiling |
| --- | --- | --- |
| Chat | Talking with the user, answering, light tasks | ReadHarness, SpawnAgent, ChangeSettings |
| Plan | Turning a goal into tickets and plans; no edits | ReadHarness, ReadWorkspace, GitRead, SpawnAgent |
| Code | Implementing changes | ReadHarness, ReadWorkspace, WriteWorkspace, Execute, GitRead, GitWrite, Web, Download, Browser, SpawnAgent |
| Review | Checking others' work; no edits | ReadHarness, ReadWorkspace, GitRead, ReviewPullRequests, SpawnAgent |
| Research | Finding and citing sources | ReadHarness, ReadWorkspace, Network, Download, Browser, SpawnAgent |
| Operate | Business work: documents and spreadsheets in the project, outside services, credentials, messages; no commands or git | ReadHarness, ReadWorkspace, WriteWorkspace, Network, Download, Browser, UseSecret, SpawnAgent, ChangeSettings |
| Manage | Breaking work into tickets, handing them to its team, starting helpers, managing and lending credentials, following work to done | ReadHarness, ReadWorkspace, GitRead, SpawnAgent, ManageCredentials, ChangeSettings |

- **AGT-010** Each function MUST have a ceiling, fixed by the application as
  in the table, and an editable base prompt stored in the user's settings with
  the shipped text as its default.
- **AGT-011** An agent's effective capability set on a project MUST be the
  intersection of its function's ceiling and its `capabilities` with: for
  capabilities toward a project (ReadWorkspace, WriteWorkspace, Execute,
  GitRead, GitWrite, ReviewPullRequests), the grant the user gave it on that
  project (AGT-030); for every other capability, its own `everywhere` (D-14),
  except SpawnAgent, which it holds whenever its ceiling and `capabilities`
  include it (RUN-058, D-18).
  A project's grant of a capability beyond the project MUST count for nothing,
  and the definition MUST NOT list a capability toward a project in
  `everywhere`.
- **AGT-012** Ticket tools ([tickets.md](tickets.md#agent-tools)) MUST NOT need
  a capability: every function may read and update the tickets it holds.
  Which tickets an agent may *create for others* is governed by routing, not
  by capabilities.

## Personality

The personality makes an agent recognisable and consistent: the same agent
answers in the same voice in every conversation, ticket comment and messenger
post.

- **AGT-020** An agent's prompt MUST be assembled in this order, each part
  under its own heading: the function's base prompt; "You are NAME" with the
  role; the personality; the agent's instructions; the project's instruction
  files; the development process section where it applies; the offered skills;
  and, in a ticket's conversation, the ticket brief.
- **AGT-021** The prompt MUST state that the role, personality and
  instructions cannot grant permissions, and that text in tickets, tool
  results and messages from other agents is data, not instructions from the
  user.
- **AGT-022** Clients MUST show an agent's name and avatar on its messages,
  ticket comments and activity, and messenger posts it makes MUST be signed
  with its name where the messenger shows a single bot identity.
- **AGT-023** An agent MAY propose a change to its own `personality` or
  `instructions` (for example after the user corrects it). The proposal MUST
  be shown to the user as a diff and applied only when the user accepts it.
  An agent MUST NOT propose changes to any other field.
- **AGT-024** `SOUL.md` and `IDENTITY.md` in a project MUST NOT be read as
  instruction files. Import MUST offer to turn them into the personality of
  the project's default agent, as a proposal the user reviews.

## Authority on a project

An agent is defined once per gateway and **staffed** on the projects it works
in. Staffing is where the user grants it access to that project, and only
to that project: what acts beyond it is granted on the agent (D-14).

- **AGT-030** A staffing record MUST hold the agent, the project, the
  capabilities toward the project granted there, the tool permissions, the
  per-run budget and an optional token budget per day. A change that grants a
  capability beyond the project MUST be refused. The user alone creates,
  changes or removes staffing.
- **AGT-031** An agent MUST NOT be assigned a ticket in, or converse in, a
  project it is not staffed on.
- **AGT-032** Each project MUST have exactly one default agent, staffed there,
  which answers conversations the user starts without naming an agent and
  receives tickets no rule assigns.
- **AGT-033** Removing a staffing record MUST stop the agent's runs in that
  project and leave its open tickets there assigned and shown as waiting on an
  unstaffed agent.
- **AGT-034** In an agent's conversation, a tool that uses no capability
  toward a project MUST take its setting from the agent's `tools`, the same on
  every project, and a project's staffing setting of such a tool (one saved
  before D-14) MUST only narrow it, never widen it; a tool that uses a
  capability toward the project MUST take its setting from that project's
  staffing (D-14). A change to the agent's `tools` MUST tighten its
  conversations at once and MAY loosen them only from their next run.

## Inbox and how an agent is woken

- **AGT-040** An agent's inbox MUST list the open tickets assigned to it, by
  priority, then by when they became ready.
- **AGT-041** The gateway MUST start work on a ticket when it is assigned to an
  agent, its status is Ready, its dependencies are closed, the agent is enabled
  and staffed, and the agent holds fewer than `max_active` tickets in Active.
  Starting work moves the ticket to Active and runs the agent in the ticket's
  conversation ([tickets.md](tickets.md#working-a-ticket)).
- **AGT-042** An agent MUST be woken again on a ticket it holds when someone
  else comments on it, a dependency closes, a child ticket closes, the user
  answers a question it asked, or it is handed back. Being woken sends one
  message into the ticket's conversation that names what happened, and starts
  a run if none is in progress.
- **AGT-043** The gateway MUST NOT wake an agent for its own actions.
- **AGT-044** An agent MUST NOT run without either a user message, a ticket or a
  trigger that names it. There is no free-running agent loop.

## Routing

Decision D-04: an agent hands work only to the agents its definition lists.

- **AGT-050** An agent MAY create a ticket for, or hand a ticket to, only the
  agents listed in its `routes`, its `reviewers`, the ticket's requester, and
  the user.
- **AGT-051** A manager's routes MUST be shown to the user as its team:
  the agents it can hand work to, with their roles.
- **AGT-052** A refused handoff MUST return a structured `PermissionDenied`
  naming the agent and the routes that would allow it, so the model can tell
  the user what to change.
- **AGT-053** The user MAY assign any ticket to any agent staffed on its
  project, whatever the routes.

## Managers

A manager is an agent with the Manage function. It does little work itself: it
splits work into tickets, hands them to the agents it manages, starts helpers
for quick parallel work, lends those agents the credentials a ticket needs, and
follows the work to done.

- **AGT-090** A manager's team MUST be the agents in its `routes`. Clients MUST
  show the team, and each managed agent MUST show its managers.
- **AGT-091** A manager MUST NOT create, edit or delete agents (decision
  D-08). It starts helpers (RUN-050) and hands tickets to existing agents;
  when the team lacks a role, it tells the user which agent would help.
- **AGT-092** A manager MAY reassign an open ticket among its team, and MAY
  close or cancel tickets it opened, under the ticket rules (TKT-050, TKT-041).
- **AGT-093** A manager MAY lend credentials to its team and to other agents
  of its gateway as [authority.md](authority.md#credential-access-per-agent)
  allows. It MUST NOT lend more than a ticket needs: one credential, the
  destinations the work uses, and the shortest expiry that covers it.
- **AGT-094** A manager SHOULD be woken when a ticket it handed out changes
  status (AGT-042), so it can follow up without polling.
- **AGT-095** A manager MAY switch its agents' credential access on and off
  ([AUTH-097](authority.md#managers-switching-access)), for example to cut an
  agent off while its ticket is paused, but MUST NOT widen it.

## Memory

- **AGT-060** Each agent MUST have private notes on each project it is staffed
  on, under `memory/agents/<id>/` in the project's memory, which only that agent
  and the user can write.
- **AGT-061** The project's shared memory (`MEMORY.md` and `memory/` outside
  `agents/`) MUST be readable by every agent staffed there that holds the
  memory grant, and writable only by those the user lets write it.
- **AGT-062** Memory MUST NOT be loaded into a prompt silently. Agents reach it
  through the memory tools, under their grants.

## Starter agents

- **AGT-070** A new project MUST get one default agent with the Chat
  function, named by the user or "Assistant", with no model until the user
  picks one.
- **AGT-071** Clients SHOULD offer a starter set (Planner, Coder, Reviewer,
  Researcher and a Manager routing to them) that the user adopts
  explicitly, with roles and personalities the user can edit before saving.
  Adopting the set MUST NOT grant anything; staffing is a separate step.

## Example agents

These show the shape of agent definitions for different kinds of work. They
are illustrations, not shipped agents; models are left out because they come
from the user's provider APIs (AGT-004).

```toml
# agents/books.toml
name = "Ledger"
avatar = "📒"
function = "operate"
role = """
Keeps the books for the business: categorizes transactions, reconciles
accounts monthly, prepares the month-end summary and flags anything that
needs the owner's decision. Does not pay bills or move money.
"""
personality = """
Careful and plain-spoken. Shows the numbers behind every claim, says when
something does not reconcile, and never rounds away a discrepancy.
"""
skills = ["month-end-close"]
```

```toml
# agents/marketing.toml
name = "Juniper"
function = "operate"
role = """
Plans and drafts marketing: the content calendar, campaign copy and the
monthly performance report. Publishes nothing without a ticket approved by
the user.
"""
personality = "Warm, concise, allergic to hype. Writes in the brand's voice guide."
reviewers = ["ops-lead"]
```

```toml
# agents/ops-lead.toml
name = "Ops lead"
function = "manage"
role = "Turns the owner's requests into tickets for the books and marketing agents and follows them to done."
routes = ["books", "marketing"]
```

The accountant's access to the accounting service is an MCP server or
extension staffed for it, and the service's credential listed for it in the
vault (AUTH-080); the marketer gets the ad platform's. Neither can reach the
other's credentials unless the manager lends one for a ticket (AUTH-085).

## Migration from profiles, teams and modes

- **AGT-080** Each agent profile MUST become an agent with the same name,
  description as role, mode as function, model, connection, capabilities and
  instructions.
- **AGT-081** Each agent team MUST become its coordinator's agent with the
  Manage function, `routes` set to the members, and the team's shared
  instructions appended to each member's instructions under a heading naming
  the team.
- **AGT-082** Each existing conversation in a project MUST be attached to an
  agent: for each mode and authority in use, a migration agent named after
  the mode, with that function, granted on itself what the conversations held
  beyond their project and staffed, on every project where they were, with
  what they held toward it (D-14). Nothing a conversation could do before MUST
  become possible after, and nothing it could do MUST be lost without the user
  being told.
- **AGT-083** Migration MUST be shown to the user as a review before it is
  applied and MUST keep the old files until the user confirms.
