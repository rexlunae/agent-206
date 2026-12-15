# Design decisions

Decisions that shape the spec. Each records the question, the answer and when it
was decided. A requirement that depends on an open decision says so. Changing a
decision needs the project owner's agreement, recorded here with the date.

| ID | Question | Decision | Decided |
| --- | --- | --- | --- |
| D-01 | What is an "agent"? | Persistent named agents with role, personality, function, ticket inbox and memory. Agent profiles, agent teams and per-conversation modes fold into the agent definition. | 2026-12-08 |
| D-02 | Where do tickets live, given the literate-ai work queue? | Two systems kept apart. Literate-ai work items (repo queue or external tracker) track the progress of work on the project; gateway tickets are work orders that assign agents to that work. They are related and agents must understand both; tickets link work items by ID or URL, and nothing is synced. | 2026-12-08 |
| D-03 | What does a trigger do when it fires? | Either open/update a ticket or send a message to a conversation, chosen per trigger. | 2026-12-08 |
| D-04 | Which agents may an agent hand tickets to? | Only the agents its definition's `routes` and `reviewers` list, plus the ticket's requester and the user. | 2026-12-08 |
| D-05 | Should subagent delegation become child tickets? | Keep both. Subagents stay as helpers inside a run, untracked on the board; tickets are for handoffs that need an owner and history. | 2026-12-08 |
| D-06 | Multiple gateways | One client must be able to control multiple gateways and backends, and gateways can send events to each other. | 2026-12-08 |
| D-07 | What may one gateway do to another? | Open tickets for agents the receiving user lists as accepting from that paired gateway, and exchange events; remote events carry no authority. | 2026-12-08 |
| D-08 | When a manager "spawns other agents", what does it create? | Helpers only: a manager starts helpers and hands tickets to existing agents; only the user creates agents. | 2026-12-08 |
| D-09 | May a manager lend a credential to an agent the vault does not list? | Yes, with the user's approval of that lend, its business case shown; listed agents get it on the manager's say. | 2026-12-08 |
| D-10 | How do functions fit business roles (accountants, marketers)? | Add a fixed Operate function for business work (documents, network, credentials, messages; no commands or git). Roles differ by role, personality, tools and credentials. | 2026-12-08 |
| D-11 | May agents store secrets they obtained elsewhere (for example an API key from a signup)? | Yes, but as a permission (ManageCredentials) that managers hold and specialists such as coders do not, so specialists' context carries no credential-management tools. | 2026-12-08 |
| D-12 | How much authority does a spawned helper get? | The least its task needs: the spawner names capabilities and tools, and nothing is inherited by default. | 2026-12-08 |
| D-14 | Which permissions are tied to a project? | Only permissions toward that project: reading and writing its files, running its commands, its git and its pull requests, with the settings of tools that use them, are granted on the agent's staffing there. Everything else (network, downloads, browser, credentials, managing credentials, starting helpers, reading harness state, and other tools' settings) is granted once, on the agent. Budgets stay per project. | 2026-12-12 |
| D-13 | Should ACP agents run under the vendor's own sign-in, kept outside the vault? | Offer both, per agent: an ACP agent may run under its vendor's own sign-in, completed in the vendor's flow and kept in a private profile the application never reads (vendor terms forbid apps from holding those tokens); agents that accept a custom endpoint may also run on an application provider. | 2026-12-08 |
| D-15 | How should a secure (incognito) mode keep its work apart? | Each environment is a sealed profile with its own encrypted vault holding its chats, skills, artifacts and other state, and optionally its own API keys. Its keys are held in the main vault, and no environment can read another's. Each opens in its own window with its own name, icon and visual indicators, and locks after inactivity with a prompt to unlock. | 2026-12-14 |
| D-19 | How do agents get file access outside a project, without an unrestricted mode? | Folder grants. The user grants folders, reading or also writing, for a while, for one conversation or always (to an agent or to the user's own conversations), in Settings or the CLI, and revokes them there. Agents ask with `request_folder_access` and wait for the answer in the conversation. | 2026-12-14 |
| D-16 | Which renderer draws environment windows? | The Dioxus desktop renderer for now, as extra windows of the desktop app. They move to the gpui renderer in fc-dioxus (future-css-gpui) once it has text input, dialogs and chat; today it has only its theme and a divider. | 2026-12-14 |
| D-17 | What of the application may agents see and change? | Most of it: every page and setting is visible to agents, who may open any of it in the user's app through the router. The vault and every setting that governs what agents themselves may do are security-controlled: agents may open them and ask the user for a change, never make it themselves. Changes agents make themselves are limited to the user's own view (theme, pins, default model) and ask until the user allows them. | 2026-12-14 |
| D-18 | Which agents may start helpers? | Every agent, whatever its function, unless its own capabilities turn it off; SpawnAgent joins every function's ceiling. A helper never holds more than its parent, so this widens no authority; it spends budget, and starting one asks by default. Without helper models, an agent's helpers use its own model. | 2026-12-14 |
| D-20 | How do files and folders get into a prompt, and what does attaching them allow? | The user attaches paths on the gateway's computer (composer `@` completion, `/attach`, and on a desktop beside its gateway a folder picker and drag and drop); the gateway reads them, so the browser never handles them first. A folder arrives as a listing plus as much text as fits the message, without what git ignores. Attaching is the user's consent: a folder outside the project grants the conversation read access to it, as answering a folder request "this conversation" does (D-19); a single file is read once and grants nothing. | 2026-12-14 |
| D-21 | How can a coding agent run commands without the user approving each one? | Per conversation, the user picks an approval mode from the chat window: Ask every time, Ask before changes (default), Auto-approve edits, Auto-approve edits and commands, or Don't ask. Modes lower prompts only for tools the user has not set; the user's own settings, hosts that always ask (push, merge, messages), credential tools and the grant still apply, and commands always run sandboxed. A command whose sandbox would share the network keeps asking below Don't ask. | 2026-12-14 |
| D-22 | How should agents reuse procedures they repeat (the guarded decision reuse tactic of Harness Minus Minus)? | Agents save decision graphs: tool steps with arguments, branches on each result and a finish. The gateway walks a graph without model requests between steps, deciding every step exactly as the model's own call (grants, Ask approvals, budgets, redaction), and hands back to the model on anything unplanned, a refusal included. Graphs live in the gateway's database per agent (else project, else gateway), never in files; a step's output reaches later arguments only through a pattern capture. | 2026-12-14 |
| D-23 | May a sealed environment use the main profile's model providers? | Yes. Environments may use the main profile's providers, whose keys stay in the main vault and are used through the main vault broker; the interface marks each such provider as not secured with an open padlock icon and a label, since its traffic leaves the environment's seal. | 2026-12-15 |

## Choices made while drafting

These were not put to the project owner as questions. Each is a reasonable default that a
later decision can change.

| Choice | Where | Reason |
| --- | --- | --- |
| Agents are defined per gateway and **staffed** on projects; grants toward a project live on the staffing (D-14) | AGT-030 | Workspace capabilities mean something only for a project; one agent can serve several projects with different access |
| Functions keep today's mode names and add **Manage** | AGT-010 | Least churn; a manager agent type was requested (D-08, D-09) |
| Tickets have an `owner` and an `assignee` | TKT-001 | Review and questions to the user move who must act without moving who is responsible |
| Ticket tools need no capability and default to Allow | AGT-012, TKT-060 | Routing and per-tool settings bound them; Ask on every handoff would stall autonomous work |
| Messenger chats are conversations bound to an agent, not triggers | INT-070 | A chat is interactive; the agent opens tickets from it when work needs an owner |
| `SOUL.md` and `IDENTITY.md` stop being instruction files and import as personality | AGT-024, RUN-061 | Identity belongs to an agent; a project file would give every agent the same voice |
| Scheduled reply delivery becomes ticket **watchers** for ticket actions; send-message triggers keep their own destination | TKT-080, TRG-083 | A ticket's outcome is the natural thing to report |
| A folder grant may not be the home folder itself or contain the gateway's data; helpers hold only grants made to them | FILE-002, FILE-003 | Granted files are reachable with no further check, so a grant over the gateway's own state would let an agent rewrite its own grants; least privilege for helpers (D-12) |
| Handoff loops stop after 16 handoffs; ticket-event chains after 4 steps | TKT-053, TRG-041 | Agents and triggers cannot ping-pong work forever |
| Stored values come only from redacted tool output, through an opaque handle | AUTH-099 | Keeps the value out of model context (INV-004); a value a model saw is entered by the user instead |
| Deleting an agent transfers its credentials to the user | AUTH-095 | Keys registered with outside services stay recoverable |
| Gateway-to-gateway transport is SSH with a peer role | FED-002 | Keeps the SSH-based gateway protocol chosen 2026-10-16 |
| Each environment is its own profile, gateway and broker | ENV-001 | The gateway and broker already isolate one profile; no process ever holds two environments' state |
| Lock period 1 to 240 minutes, default 10; only user input counts | ENV-021 | Agent activity must not keep a sealed environment open while nobody is at it |
| Locking pauses running work, resuming is offered on unlock | ENV-022 | The store key must leave memory, so work cannot continue; pausing keeps it recoverable |
| Credentials are copied into an environment, never shared live | ENV-015 | A live share would link an environment's use to the main profile and to other environments |
| Unlock needs the main vault unlocked plus a step-up | ENV-020 | Keys live in the main vault; a step-up keeps an unattended unlocked main window from opening environments |
| Environments are local only; the web client never shows them | ENV-007 | The browser never handles vault passwords; remote hosting would put keys on another machine |
| Output speed is measured from the first streamed output, not the request | RUN-084 | Waiting for the first token is latency, not writing speed; a response with no streamed text is measured from its request |
| Live elapsed times use the client's clock | RUN-084 | Finished steps carry the gateway's own times; only a running step needs "now", and the client's is the one it has |
| Gemini 2 effort maps to thinking budgets of 1024, 8192 and 24576 tokens; later Gemini models get only `low` and `high` | RUN-091, RUN-092 | Gemini 2 takes a budget, not a level; `low` and `high` are the levels every later Gemini model accepts |
| Joshua lists only the efforts that change what a model does; a template with only an on/off switch lists `none` and `high` | RUN-095 | Listing `low` or `medium` where the template ignores them would offer choices that do nothing |
| Project workspaces are not sealed | ENV-005 | Tools and builds need ordinary files; encrypted volumes are platform-specific and left for later |
