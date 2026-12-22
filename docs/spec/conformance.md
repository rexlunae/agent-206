# Conformance

Where the code at `5c8b7e5` (main, 2026-12-08) does and does not meet the spec.
Update a row in the pull request that changes it (see [README.md](README.md#how-to-implement-from-this-spec)).

Status words:

- **Conforms**: the behavior exists and is tested as the requirement states.
- **Partial**: some of it exists; the note says what is missing.
- **Missing**: nothing implements it yet.
- **Conflicts**: the code does something the requirement forbids or replaces.
  These need a change to existing behavior, usually a migration.

## Summary

The foundation conforms: the single-writer gateway, the wire protocol, the
vault broker, OS isolation, the run engine, tool permissions, approvals,
budgets, extensions, MCP, skills, messengers and setup largely meet the spec as
written, because the spec documents them. The gaps are concentrated in the new
structure:

| Area | Conforms | Partial | Missing | Conflicts |
| --- | ---: | ---: | ---: | ---: |
| Invariants, concepts | 13 | 3 | 0 | 0 |
| Agents | 22 | 16 | 2 | 2 |
| Tickets | 22 | 15 | 8 | 0 |
| Triggers | 25 | 5 | 2 | 1 |
| Runs | 34 | 3 | 1 | 1 |
| Authority | 34 | 9 | 3 | 0 |
| Folders outside projects | 12 | 0 | 0 | 0 |
| Gateways, clients | 16 | 7 | 7 | 0 |
| Events between gateways | 0 | 2 | 11 | 0 |
| Integrations | 34 | 6 | 12 | 0 |
| Environments | 14 | 14 | 4 | 0 |
| The application as agents see it | 13 | 0 | 0 | 0 |
| Decision graphs | 20 | 0 | 1 | 0 |

## Restructuring

The structural changes in [overview.md](overview.md#how-todays-features-fold-into-this-model):

| Change | State today |
| --- | --- |
| Modes become agent functions | Partial: `Mode` has Operate and Manage, which only an agent's conversation (or its helpers) runs in (`Mode::agent_only`; plain conversations, subagents and messenger chats are refused them), and each function runs in its own mode (`Function::mode`). Profiles, teams and conversations without an agent move over through a reviewed migration (AGT-080..083). Plain conversations still choose a mode in the composer instead of an agent |
| Agent profiles become agents | Partial: profiles exist as protected TOML with mode, model, capabilities and instructions (`agent_profiles.rs`), but have no identity, personality, inbox, memory or staffing |
| Teams become routes | Partial: a team restricts a coordinator to member profiles (`agent_teams.rs`); no per-agent routes |
| Goals and work items become tickets | Partial: `operations.rs` has goals and work items with status, priority, assignee and revision, started as a delegated conversation; no history, acceptance, handoff, review or agent tools |
| Project manager becomes default agent | Partial: `Project::manager` is a conversation, not an agent |
| Schedules, heartbeats, extension checks become triggers | Partial: one job model with three kinds already (`Job`, `JobKind`); target is a conversation, action is always send-message |
| Delivery becomes watchers | Missing for tickets; send-message delivery conforms (TRG-083) |
| Subagents become helpers | Partial: behavior matches; names (`subagent_*`) and the profile-borrowing rule differ |
| `SOUL.md`/`IDENTITY.md` become personality | Partial: neither is read as instructions; `agent206 agents personality` offers them to the project's default agent for review; import and the app do not offer them yet |
| Literate-ai work items kept separate from tickets | Conforms: the worklog extension is independent of the operations board; nothing explains the difference to agents yet (TKT-101) |
| One client, many gateways | Missing: a profile saves one gateway target (`connection.toml`); `--remote` overrides it for one CLI invocation |

## Invariants and concepts

| ID | Status | Evidence or gap |
| --- | --- | --- |
| INV-001 | Conforms | Profile lock and socket ownership ([architecture.md](../architecture.md#single-writer-and-process-ownership)) |
| INV-002 | Conforms | `Grant::attenuate`, profile/team narrowing, schedules run under the conversation's current grants |
| INV-003 | Conforms | No agent tool changes grants, permissions, profiles or the vault; `extension_propose` and `schedule_add` need the user |
| INV-004 | Conforms | Broker-held credentials; `leak-scan` on tool results |
| INV-005 | Conforms | API-only catalogs; no model names in tests (AGENTS.md rule) |
| INV-006 | Conforms | `a206-sandbox` (bubblewrap + Landlock, Seatbelt); refuses on other platforms |
| INV-007 | Conforms | `ErrorReport` through replies, runs and lifecycle |
| INV-008 | Conforms | Journal written before events publish |
| INV-009 | Conforms | |
| INV-011 | Partial | A model-started subagent gets only the capabilities and tools it names (RUN-056); leases and handoffs do not exist yet, and a team or ticket the user starts still copies the parent's tool settings |
| INV-010 | Conforms | Policy in AGENTS.md; status.md distinguishes tested from built |
| CON-001 | Partial | Projects have a name, root and a manager *conversation*, not a default agent |
| CON-002 | Partial | Memory and work items are per project; there are no tickets yet |
| CON-003 | Conforms | Conversations without a project have no workspace |
| CON-004 | Conforms | New project dialog: rfd folder picker in a desktop window with a local gateway, `ListFolders`/`CreateFolder` browser otherwise; `CreateProject { create }`, CLI `project --create` |
| CON-005 | Conforms | `gateway/browse.rs` `Fence`: same protected set as program directories (hidden home paths, state root, `/proc`), checked on canonical paths before creating |

## Agents

| ID | Status | Evidence or gap |
| --- | --- | --- |
| AGT-001 | Conforms | Agents are protected TOML in `agents/<id>.toml` (`crates/runtime/src/agents.rs`), written only by typed gateway commands; profiles stay in `agent-profiles/` until migration (AGT-080) |
| AGT-002 | Conforms | Every field with its limit; unknown keys refused; `capabilities` above the function's ceiling refused, and `everywhere` naming a capability toward a project or one above the ceiling or the agent's own `capabilities` refused (`agents::tests`) |
| AGT-003 | Conforms | Unusable agent and profile files are listed with their reasons |
| AGT-004 | Conforms | No shipped agents or profiles; models typed by the user |
| AGT-005 | Partial | Typed `Agents` (summaries), `Agent`, `SaveAgent` (create, edit, disable) and `DeleteAgent` commands with digest guards (gateway test); `agent206 agents` lists, shows, creates and edits (from a file or in `$EDITOR`, guarded by the digest of the version shown), disables, enables and deletes them (`crates/app/tests/agents.rs`); the desktop and web app create (a step-by-step dialog), edit, disable and delete agents on the Agents page and each agent's page (UI tests); the terminal client does not; delete is refused while the agent is staffed or owns or holds an open ticket |
| AGT-006 | Partial | `StartAgentConversation` records the agent's ID, name, SHA-256, role, personality and instructions on the conversation (`Thread::agent`, gateway test); a ticket resuming in its conversation takes the agent as edited since (definition, model, staffing authority; ticket_work test); other conversations keep the record taken at start |
| AGT-007 | Conforms | A disabled agent starts no conversations and no runs: sending to or compacting its conversations, or a helper under one, is refused (`staffing::check_staffed` reads the definition at admission); it takes no new tickets and its open tickets stay assigned, shown as waiting on a disabled agent; deleting it is refused while it has open tickets |
| AGT-010 | Partial | `Function` has the seven functions and their ceilings (`crates/core/src/agents.rs`, through `Mode::ceiling`), Manage's with ManageCredentials, and each function's conversations run in its mode with that mode's prompt; Operate and Manage use their shipped prompt (`Mode::default_prompt`) unless settings hold one, and the settings prompt editor does not show them yet |
| AGT-011 | Conforms | `Agent::holds` (`crates/core/src/agents.rs`): within the ceiling and `capabilities`, the staffing's grant for capabilities toward the project (`Capability::toward_project`) and the agent's `everywhere` for the rest, so a staffing's grant beyond its project counts for nothing (core test); an agent's conversations take it when they start and at each run's start; saving the agent narrows them at once and widens them from their next run (AGT-006), and the gateway narrows every agent conversation to it when it opens, so one saved under the older rule keeps nothing its agent no longer holds (`project_permissions` test, `agent_conversations_narrow_at_once_and_widen_only_when_they_run`); trigger checks use it |
| AGT-012 | Conforms | The ticket tools (`ticket_tool.rs`) declare no capability and are allowed unless the user sets them otherwise; they are offered in every agent's conversation, whatever the agent's function, and to a helper by default only when its delegator names them (INV-011), though the user may set one on a helper within its ancestors' permissions (RUN-056) (ticket_work test `an_agent_works_its_ticket_through_the_ticket_tools`) |
| AGT-020 | Partial | An agent's conversation gets its mode's prompt, then "You are NAME" with the role, its personality and its instructions (`ThreadAgent::prompt`), then the project instruction files and the development process, then the skills the agent lists that the user approved and the conversation may read, under "Offered skills" (`run::offered_skills`, tool_loop `an_agents_listed_skills_are_offered_in_its_prompt`), each under its own heading; the ticket brief is not in the prompt |
| AGT-021 | Partial | Project files are stated not to grant permissions; tool data is marked; an agent's conversation states that its role, personality and instructions grant nothing and that other agents' text is data (`ThreadAgent::prompt`); conversations without an agent have no such statement |
| AGT-022 | Missing | |
| AGT-023 | Missing | |
| AGT-024 | Partial | `SOUL.md` and `IDENTITY.md` are never read as instructions; a run lists them as not read, naming the offer (`instructions::PERSONALITY`, runtime context test); `PersonalityProposal` reads them through the confined reader and `agent206 agents personality` shows them beside the default agent's personality and saves them only on the user's yes, guarded by its digest (`crates/app/tests/agents.rs`); RustyClaw import lists them as personality and `import rustyclaw --apply --personality-project P` offers them the same way (`a_rustyclaw_soul_is_offered_to_a_projects_default_agent_on_import`); the app's import review and agent pages do not offer them yet |
| AGT-030 | Conforms | Staffing records (`Snapshot::staffing`, `gateway/staffing.rs`) hold the agent, project, grant within the agent's ceiling, tool settings, run budget and daily token budget, changed only by the user's `SetStaffing`/`RemoveStaffing` with stale-record conflicts (gateway test), a grant beyond the project refused (`project_permissions` test), from `agent206 staffing` (list, `set` changing only the options given, `remove`; CLI test) and from each agent's page in the desktop and web app, with grants chosen within the agent's ceiling (UI tests); an agent's conversations take their grant, tool settings and run budget from it and cannot change them themselves (gateway test); the daily budget holds back the agent's runs on the project once used up (AUTH-052) |
| AGT-031 | Partial | An agent's conversation starts and runs only while the agent is staffed on its project, and never again once the agent is deleted, even if a new agent with its ID is staffed (`ThreadAgent::deleted`, gateway test); an agent is not deleted while it owns or holds an open ticket (tickets test); tickets do not exist |
| AGT-032 | Conflicts | Each staffed project has exactly one default staffing record (first staffed, moved by `default`, removable only last), but the project manager is still a conversation in Chat mode, not an agent |
| AGT-033 | Partial | Removing staffing cancels the agent's running conversations on the project and refuses further runs there; tickets do not exist |
| AGT-034 | Conforms | Agent files' `tools` (`AgentDraft::tool_permissions`) reach its conversations as `Thread::agent_tool_permissions`; `Thread::tool_setting` takes a tool's setting from the agent unless the tool uses a capability toward the project, an older staffing's Deny or Ask of it only narrowing (`tools::tests::an_agents_tool_beyond_the_project_takes_the_agents_setting`); saving the agent, saving its staffing or migrating a conversation tightens the agent settings at once (`staffing::tighten`: a new Allow or a loosened setting waits, a removed Allow falls back to the tool's default) and the run's start installs them exactly (`agent_tool_settings_tighten_at_once_and_never_loosen_before_a_run`, staffing unit test, `project_permissions` test); a helper copying settings takes the strictest of both |
| AGT-040 | Partial | `AgentQueue` (and `agent206 agent queue`) lists an agent's Ready tickets by priority, then by when they became ready, and the gateway starts them in that order (`gateway/ticket_work.rs`); clients do not show an agent inbox yet |
| AGT-041 | Partial | The gateway starts a Ready ticket assigned to an enabled agent staffed on its project, with its dependencies closed, while the agent has fewer than `max_active` Active tickets (`Gateway::work_ready_tickets`, run by `supervise_tickets` when a ticket, staffing record, agent or ticket run changes, and every minute). Nothing starts while the gateway drains. Work items still start on an explicit user "Start" |
| AGT-042 | Partial | When the user comments on, edits or changes the acceptance of an Active ticket an agent works, or a ticket it depends on or a child of it closes, the news is queued with the change (`ticket_wakes`) and sent into the ticket's conversation as one message that starts a run once no run works there, never steered into a run under way, whose last permitted round it could fail (`Gateway::deliver_wakes`, `gateway/ticket_work.rs`). News for a ticket that left Active is dropped, as its next brief carries its history and how the tickets it depends on and its children stand, with a closed one's reason; an answer from the user returns the ticket to Ready, and its next brief carries the answer. Hand-backs wait on the agent ticket tools (TKT-052), and a Waiting ticket is not woken by a comment |
| AGT-043 | Conforms | Nothing a ticket's own agent does is news to it, and nothing the gateway records about a run is news (`ticket_work::wake_with`) |
| AGT-044 | Conforms | Runs start only from a user message, a job or a parent's tool |
| AGT-050 | Conforms | `ticket_create` and `ticket_handoff` name as owner only an agent in the caller's `routes` or `reviewers`, the ticket's requester (the caller itself, for a ticket it opens) or the user, read from the agent's definition under the state lock (`tickets::routed`; ticket_work test `an_agent_passes_work_only_along_its_routes`); team coordinators still spawn only member profiles |
| AGT-051 | Partial | Teams are shown with members in the Agents page |
| AGT-052 | Conforms | A refusal is `GatewayError::NotRouted`, a PermissionDenied naming the agent, the agent it named, and its routes and reviewers, telling the model the user may add the agent to its routes or assign the ticket (same test) |
| AGT-053 | Conforms | The user's `Assign` makes any enabled agent staffed on the project the owner and assignee, whatever the routes (tickets test) |
| AGT-060 | Missing | Memory is project-wide only |
| AGT-061 | Partial | Memory read and write are separate extension grants; no per-agent areas |
| AGT-062 | Conforms | Memory is reached only through tools |
| AGT-070 | Conflicts | A new project gets a manager conversation, not an agent |
| AGT-071 | Missing | No starter set; teams doc says no built-in templates |
| AGT-080 | Conforms | `Command::MigrationPlan` plans each profile as an agent with its ID and name, description as role (its name when there is none), mode as function (Chat, with a note, when it names none), model, connection, capabilities and instructions (`crates/runtime/src/gateway/migration.rs`). A profile whose ID an agent already has, or had before it was deleted, is left as it is, with a note. Each planned agent is checked as a whole before anything is written: capabilities its final function does not allow are dropped (noted), and an agent that would be invalid or does not fit is not created (noted) |
| AGT-081 | Conforms | A team makes its coordinator's agent Manage, routing to the members, and appends the team's instructions under `# Team <name>` to the coordinator's and each member's; a member with no profile is left out, with a note |
| AGT-082 | Partial | Top-level conversations without an agent are attached to a migration agent named after their mode (`code`, "Code") with that function, one for each mode and authority (capabilities, tool settings, run budget) in use, whatever the project: it is granted on itself what they held beyond their project and staffed on every project where they were with what they held toward it (migration test `one_agent_carries_the_same_authority_on_every_project_and_holds_what_acts_beyond_them`). Conversations that held different authority get one agent each instead of one with the union, so nothing becomes possible that was not before. Conversations outside any project, and those of a project already staffing its most agents, stay without an agent and the plan says so |
| AGT-083 | Conforms | The plan is reviewed before anything changes (`agent206 agents migrate`); `ApplyMigration` applies only the plan named by its digest. Profile and team files stay, marked with the digest they had when migrated (`<id>.migrated`), until `ConfirmMigration` removes exactly those, again by the reviewed plan's digest; a file changed since, one whose agent no longer exists, or one that unstarted work items still read is kept, and the plan says why. The Agents page offers the same review in a dialog while there is something to move or old files to remove |
| AGT-090 | Partial | A team's coordinator is shown with its members |
| AGT-091 | Conforms | No agent tool creates profiles or teams |
| AGT-092 | Conforms | A Manage agent hands on, with `ticket_handoff`, a Ready ticket that an agent of its routes owns and holds, to another agent of its routes, not to its reviewers or the ticket's requester (`ticket_desk::team`, `agent_may`, the handoff's team check); never one a run works or one in review, and no other function's agent moves a ticket it does not hold (unit test in `gateway/ticket_desk.rs`, test `a_manager_moves_waiting_work_among_its_team`). It cancels the tickets it opened as their requester; closing as Done stays with the agent working the ticket (TKT-050) |
| AGT-093 | Partial | A manager listed `lend` lends with `credential_lend` (AUTH-085): one credential per lease, destinations a non-empty subset of the credential's, an expiry of at most 7 days that also ends when the ticket closes, for the open ticket it works on. A ticket holds one open lease of a credential per recipient, so leases cannot pile up: a second lend is refused until the first ends or is revoked (`LeaseRefusal::AlreadyLent`, broker v36; older gateways are told `AlreadyExists`, and the gateway sends no lend to a broker older than v36, test `a_lend_is_never_sent_to_a_broker_that_would_lend_twice`; vault-types test `only_a_lender_lends_within_the_credentials_terms`, broker test `a_lease_lets_its_recipient_use_a_credential_for_one_ticket_until_revoked`). The tool tells the manager to lend only the destinations the work uses for the shortest time that covers it, but which destinations and how long a ticket's work needs is the manager's judgment, not checked |
| AGT-094 | Conforms | A Manage agent that opens a ticket for another agent (`ticket_create`), or hands one off (`ticket_handoff`), while working a ticket follows it: `ticket_handed_out` records the manager and that ticket, and every write that changes the handed-out ticket's status, made by anyone but the manager, queues news on the manager's ticket while it is Active and the manager's (`store/tickets.rs` `handed_out_news`, in the write's transaction, so starts, reviews and returns by the gateway count too). A close it already hears of as requester, parent or dependent (TKT-054, AGT-042) is told once; the latest manager to hand it out follows it (unit test `a_manager_hears_of_work_it_handed_out_moved_by_others`, test `a_manager_hears_how_the_work_it_handed_out_moves`) |
| AGT-095 | Conforms | `credential_access` switches only entries of agents the manager routes to, off or back on; it cannot add entries, raise levels or re-enable what the user disabled (AUTH-097, AUTH-098). Manage agents' conversations are offered it while they hold ManageCredentials and the user has a vault |

## Tickets

| ID | Status | Evidence or gap |
| --- | --- | --- |
| TKT-001 | Partial | `Ticket` has every field but `watchers` (step 7); a requester cannot yet be an agent on another gateway. Goals and work items remain beside tickets until the migration (TKT-110) |
| TKT-002 | Conforms | Drafts, edits and queries refuse unknown fields; every limit is checked by the gateway and reported as `InvalidRequest` naming the field |
| TKT-003 | Partial | Tickets carry no authority, and an agent owner must be staffed on the project; work items with `requested_capabilities` remain until the migration (TKT-112) |
| TKT-004 | Conforms | Parent chains, counting a moved ticket's descendants, are at most 8 deep; parents and dependencies cannot form cycles |
| TKT-010 | Conforms | |
| TKT-011 | Conforms | Waiting on the user hands the ticket to the user; a ticket waiting on tickets returns to Ready, as the gateway, when they all close |
| TKT-012 | Conforms | No command moves a ticket to Active; only the gateway does, when it starts work (AGT-041), and only for an agent assignee |
| TKT-013 | Conforms | Each change appends history entries (who, when, what) in the transaction that writes the ticket and publishes its event |
| TKT-014 | Conforms | `goal` tickets close without criteria and show their children by status; the gateway never starts a run on one |
| TKT-020 | Conforms | Starting work creates the agent's conversation for the ticket (titled with its key), recorded on the ticket; work resumes there while the agent still has it |
| TKT-021 | Conforms | The first message names the key, title, priority, requester, parent and goal, brief, acceptance, links and the newest history lines that fit in 8 KiB, between two lines carrying a random marker, introduced as ticket content that is data and grants nothing; hidden text is removed |
| TKT-022 | Conforms | A run that ends without changing the ticket leaves it Active with a gateway comment saying how it ended; a failed run, or one that could not start, moves it to Waiting on the user with the report |
| TKT-023 | Conforms | The linked conversation is an ordinary conversation |
| TKT-024 | Missing | |
| TKT-040 | Conforms | |
| TKT-041 | Conforms | Cancelling needs a reason |
| TKT-042 | Partial | The user adds and removes criteria, removal kept in the history; an agent that owns or requested the ticket adds them with `ticket_update`; a requesting agent cannot remove one |
| TKT-050 | Conforms | `ticket_handoff` makes another agent the owner and assignee with a note, recorded as a handoff in the history; a ticket being worked returns to Ready, so the gateway starts it in the new owner's own conversation, whose brief carries the note (ticket_work test `an_agent_passes_work_only_along_its_routes`); the old owner's run goes on until it returns |
| TKT-051 | Conforms | `ticket_submit` (or the user's `Submit`) moves a Ready or Active ticket its owner holds to Review, held by the owner's first reviewer that is staffed and enabled, else by its requester if that is another such agent, else by the user (`tickets::reviewer_for`); the gateway starts an agent reviewer once for each sending, in its own conversation for the ticket, with a brief asking for its verdict, outside its `max_active`; a review run that ends, fails or stops without a verdict sends the ticket to the user (ticket_work tests `a_reviewer_returns_or_approves_the_work`, `without_a_reviewer_the_requester_reviews`) |
| TKT-052 | Conforms | `ticket_review` (or the user's `Review`) approves, moving the ticket to Done only when TKT-041 holds, or requests changes with a comment, which returns it to its owner through Ready so the gateway starts the owner in its conversation with the comment in the brief; returns count toward TKT-053 (same test) |
| TKT-053 | Conforms | Handoffs and returns are counted back to the user's latest entry on the ticket; the 17th moves the ticket to Waiting on the user, held by them, with the latest handoffs in the note, and the tool says so (ticket_work test `work_passed_in_a_loop_goes_to_the_user`) |
| TKT-054 | Partial | When a ticket an agent opened closes, the agent is woken on the ticket it was working when it opened it (`ticket_asking` table), unless it closed it itself or already hears as that ticket's parent or dependent, and the asking ticket's brief lists the tickets opened from it with how each ended, for news that came while it was not worked; a user requester hears only through a watcher (TKT-080), as there is no inbox yet (TKT-070) |
| TKT-060 | Partial | `ticket_list`, `ticket_get`, `ticket_comment`, `ticket_update`, `ticket_check`, `ticket_wait`, `ticket_handoff`, `ticket_submit`, `ticket_review` and `ticket_close` check, under the state lock that writes the change, that the caller is still its conversation's agent, enabled and staffed on the conversation's project, that the ticket is of that project, and its place on the ticket (`gateway/ticket_desk.rs`, `agent_may`); one call's changes are written whole or not at all; reads stay within 48 KiB, cutting long criteria and links and paging history; a call from the ticket's own run, or a helper under it, does not stop that run, while one from another conversation does. `ticket_create` checks the caller and its routes under the same lock |
| TKT-061 | Conforms | `ticket_create` is refused, with what to do instead, once the agent has 64 open tickets it opened in any project (counted from `ticket_requesters`) or its run, known by its first message, opened 32 (ticket_work test `an_agent_opens_a_bounded_number_of_tickets`) |
| TKT-062 | Conforms | Ticket tool results go through the run's result cleaning like every tool result: hidden text removed, credentials redacted, text addressing the model marked (ticket_work test reads a ticket holding a pasted credential) |
| TKT-070 | Partial | The Waiting page lists pending approvals and questions; no tickets |
| TKT-071 | Conforms | Approvals and questions are bound to their run |
| TKT-080 – TKT-082 | Conforms | `AddWatcher`/`Watchers`/`RemoveWatcher` and `agent206 ticket watch` add a messenger destination on one ticket, an agent's tickets (owner or assignee) or a project's, with any of closed, waiting on the user, failed (a run that failed or could not start sent it to the user) and review requested; entries are queued in the transaction that writes them (`watch_queue`, only while a watcher exists), each watcher posts once about entries written after it was added, through the outbox `send_message` uses, recorded `Posting` and then `Sent`/`Failed` (`Unrecorded` after a restart) per history entry, returned with `TicketHistory::posts`; a failed post leaves the ticket alone; no agent tool reaches watchers (store watcher tests, send_message and ticket_work tests). The app does not show watchers or posts yet |
| TKT-090 | Partial | The Work board's Tickets tab groups a project's open tickets (closed ones on request) by status, a page at a time with older pages on request, refreshed as the gateway records changes; a ticket opens in a dialog with its status, holder, requester, brief, acceptance, links, children's statuses and recent history (UI tests); its conversations open only from the trail, older history pages are not offered, and agent queues are pages rather than inboxes |
| TKT-093 | Conforms | `TicketTrail` returns every holder with how and when each took it, its note, how long it held it and its conversation; the ticket dialog shows them in order as vertical steps, each holder's conversation opening from its step, and reads the trail again whenever the gateway records a change (UI tests, readable-text check) |
| TKT-094 | Partial | The Work board's In motion tab lists every open ticket not in the backlog under its current holder (read on its own, so the backlog and closed tickets never crowd it out), with whose ticket it is, what it waits on and its last handoff (how, from whom and when, from `last_held`), filterable by holder (UI tests); there is no filter by manager's team |
| TKT-095 | Partial | `AgentQueue` groups an agent's tickets; each agent's page in the desktop and web app shows them as Active, Ready in order, Waiting with its reason, In review, Reviewing and Recently closed, with `max_active`, how many it holds, each ticket's priority, requester and time in its status (UI tests); tickets in review name their reviewer and tickets it reviews name their owner, and each ticket opens in its dialog (UI tests); the page opens from the Agents list only, not from an agent's name wherever it appears |
| TKT-096 | Partial | From a queue (or the board) a ticket opens in its dialog, which changes its priority, hands it to another owner (only agents that take tickets: staffed and enabled), moves it to Ready, Backlog, Waiting on you or Done, checks an acceptance criterion with its evidence (Done waits until a task's are all checked), cancels it with a reason, reopens it and takes comments, each against the revision read (UI tests); Ready tickets are ordered by priority but not reordered by hand from the queue |
| TKT-097 | Conforms | `agent queue AGENT` and `ticket trail TICKET` print TOML |
| TKT-091 | Conforms | `agent206 ticket list\|show\|history\|trail\|new\|comment\|assign\|status\|close\|check\|criterion` |
| TKT-092 | Conforms | Tickets and their history live in their own tables, read in pages; at most 4,096 open per project |
| TKT-100 | Partial | Tickets carry typed work-item links and the gateway never follows them; clients do not show them yet |
| TKT-101 – TKT-103 | Missing | |
| TKT-110 – TKT-112 | Missing | |

## Triggers

| ID | Status | Evidence or gap |
| --- | --- | --- |
| TRG-001 | Partial | Triggers (`a206_core::triggers`, `gateway/triggers.rs`, kept in the `triggers` table) carry an ID, a 1–200 byte name, a project, a target agent that must exist and be staffed on it when saved, a source, an action, enabled, author and history; no condition yet, and jobs still target a conversation until TRG-100 |
| TRG-002 | Conforms | Each job run is authorized against the conversation's current grants; each trigger firing against the target agent's staffing and enabled state as they are then, else recorded `Refused` with the report and nothing opened (triggers test) |
| TRG-003 | Conforms | 256 jobs; 256 triggers, the 257th refused with a conflict naming the limit (triggers test) |
| TRG-010, TRG-011 | Conforms | `schedule.rs`, `parse_local` |
| TRG-012 | Partial | A missed trigger time fires once, its firing recording when it was due (`Firing::due`, `late_by`); a missed job runs once on start but its lateness is not recorded |
| TRG-013 | Conforms | One scheduler pass fires at most `FIRE_BURST` (4) due clock triggers, earliest due first; while more wait, no pass fires before `FIRE_SPREAD` (2) seconds later, even one woken early. Their firings record when they were due, so the delay shows as lateness. Jobs are not spread |
| TRG-020 – TRG-022 | Conforms | `TriggerSource::Heartbeat` reads `HEARTBEAT.md` (32 KiB, confined reader) only while the target agent's staffing holds ReadWorkspace, checked before and after the read; missing file, missing grant or blank-then-unread records `Refused`, blank `Quiet`; a send-message reply of exactly `HEARTBEAT_OK` is `Quiet` (trigger_messages test). Jobs behave the same ([schedules.md](../schedules.md#heartbeat-checks)) |
| TRG-030 – TRG-033 | Conforms | `TriggerSource::ExtensionCheck` names an extension, a declared trigger and arguments, checked against the manifest when saved; it runs in the confined worker held to the agent's staffing at each host call; not fired is `Quiet`; the 4 KiB cursor is saved unless the firing was refused, including a message its conversation refused, and kept across schedule or action edits but dropped when the extension, check, arguments, project or agent change; the report is scrubbed, cut to 32 KiB and marked as extension output (extension_tools test). Jobs behave the same |
| TRG-040 | Conforms | `TriggerSource::TicketEvent` names the changes it fires on (opened, status changed to a named status, closed, commented) and filters by assignee, owner, kind, priority, parent or link target. Every ticket write queues its change (`ticket_changes`) in its own transaction; the ticket supervisor fires each matching trigger once per change, noted in the firing's transaction (triggers test) |
| TRG-041 | Conforms | A trigger never fires on a ticket it opened or on a change its own firing made; each firing carries the chain of ticket-event firings before it (`Firing::chain`), and the fifth step is recorded `Refused` with the chain (triggers test) |
| TRG-050, TRG-051 | Missing | |
| TRG-060 | Conforms | `trigger_add`, `trigger_list` and `trigger_remove` (`trigger_tool.rs`) reach triggers targeting the calling agent in its conversation's project, clock or ticket-event sources only; each add asks for the user's approval of that call even where the staffing allows the tool (trigger_messages test). `schedule_add` remains for jobs until TRG-100 |
| TRG-061 | Conforms | An agent holds at most 16 triggers it added, counted under the state lock; it lists the user's triggers that target it and removes only its own (trigger_messages test). Jobs: 16 per conversation until TRG-100 |
| TRG-062 | Conforms | Tools cannot set delivery or other targets; the gateway refuses an agent-authored trigger for another agent, with another source or with a messenger destination (`agent_may_add`) |
| TRG-070 | Conforms | An open-ticket action carries a template (kind, title, brief, acceptance, priority, parent, links), checked against ticket bounds when saved; a ticket change's description, the heartbeat checklist or the extension report is appended to the brief under a heading naming its source, or to a coalescing comment, cut to fit the ticket's bounds |
| TRG-071 | Conforms | The opened ticket's requester is `Requester::Trigger`, its owner and assignee the target agent, Ready (triggers test) |
| TRG-072 | Conforms | With `coalesce` (the default), a firing while the ticket it opened last is open adds a gateway comment beginning `FIRED_AGAIN` and wakes the agent working it; that comment is never read as a run's outcome (`outcome_recorded`); once the ticket closes the next firing opens another |
| TRG-073 | Conforms | Firings record `Opened { ticket }` or `Updated { ticket }`, saved in the same transaction as the ticket |
| TRG-080 | Partial | A trigger's send-message action names a conversation of its target agent in its project, checked when saved and at each firing, with 1–126 KiB of text (2 KiB is left for the line naming the trigger and what a ticket change reports), or empty to 64 KiB for heartbeats and extension checks, whose report follows it; jobs still target any conversation until TRG-100 |
| TRG-081 | Conforms | Jobs and send-message triggers run like a typed message; a busy conversation makes a trigger firing `Refused` with a conflict, never queued (trigger_messages test) |
| TRG-082 | Partial | A send-message trigger's message names the trigger and the firing ID (`triggers::trigger_message`); heartbeat and extension-check jobs name the run; plain job messages do not |
| TRG-083 | Conforms | Job delivery ([schedules.md](../schedules.md#posting-replies-to-a-messenger)); a send-message trigger's `deliver_to` posts its run's reply the same way, recording `Posting`, then `Sent` or `Failed` on the firing, and `Unrecorded` after a restart |
| TRG-090, TRG-091 | Conforms | 50 runs in `job_runs`; Unrecorded on restart. 50 firings per trigger in `trigger_firings`, written with the trigger and any ticket it changed; open-ticket firings end within their transaction, and a send-message firing, or a heartbeat or extension check still reading, still running, or posting, when the gateway stops ends `Unrecorded` when it starts again |
| TRG-092 | Partial | Commands `Triggers` (paged to fit one reply), `AddTrigger`, `EditTrigger` (by revision), `SetTriggerEnabled`, `FireTrigger`, `RemoveTrigger`, `TriggerFirings`, and the `agent206 trigger` CLI over them; the Schedules page's Triggers tab lists triggers with their latest firing and history and adds, pauses, resumes, fires and removes them, but does not edit one yet |
| TRG-100 | Conflicts | Migration not written; jobs are the live model |

## Runs

| ID | Status | Evidence or gap |
| --- | --- | --- |
| RUN-001 | Partial | No agent or ticket on conversations |
| RUN-002 | Conforms | Append-only; compaction adds summaries |
| RUN-003 | Partial | Roles are user/assistant/tool; triggers and tickets are named in message text only |
| RUN-004 | Conforms | |
| RUN-005 | Missing | Conversation `/fork` and `/rewind` (`ForkThread`) and optional isolated Git worktrees (D-31) |
| RUN-010 | Conforms | |
| RUN-011 – RUN-015 | Conforms | [run-engine.md](../run-engine.md); not tested against real vendor APIs |
| RUN-020 – RUN-024 | Conforms | |
| RUN-025 | Conflicts | The withheld-tools note (`tools::withheld`) names tools whose missing grant the mode ceiling excludes |
| RUN-030, RUN-031 | Conforms | Output rules, `leak-scan`, `injection-scan` |
| RUN-040 – RUN-043 | Conforms | |
| RUN-050 | Conforms | In an agent's run, `helper_spawn` creates a helper (`Command::CreateHelper`) whose parent is the calling conversation and that works as the agent (`Thread::works_as`, in its prompt); whose work it is stays the ancestor that carries the agent. Helpers are conversations, never tickets |
| RUN-051 | Conforms | An agent conversation's helper models are its definition's `helper_models`; a helper's capabilities are the parent's ∩ requested ∩ the ceiling of the agent it works as; tool permissions and budgets take the minimum along the chain |
| RUN-052 | Conforms | Depth 3, 8 concurrent, no further delegation unless configured |
| RUN-053 | Conforms | `helper_spawn`'s `agent` offers only the agent's routes and the gateway refuses any other (`NotRouted`); the borrowed role, personality, instructions and function shape the helper, which never acts as that agent |
| RUN-054 | Conforms | `helper_spawn`/`send`/`wait`/`status`/`cancel`/`pause`/`resume`/`list` address only the caller's direct helpers; spawn, send, pause, resume and cancel change things (default Ask); permissions saved under the old `subagent_*` names apply to the new ones (`tools::RENAMED_TOOLS`) |
| RUN-055 | Conforms | Helpers are not offered `ticket_create`, and the gateway refuses one from a helper (`TicketDesk::create`), as it refuses a helper's `trigger_add` that would open tickets |
| RUN-056 | Conforms | `helper_spawn` gives no capabilities or tools unless named; a named tool keeps the caller's setting, any other tool is denied unless the user sets it on the subagent (`Thread::named_tools`, `tools::decide`) |
| RUN-057 | Conforms | `helper_spawn` tells the model to request the least the task needs; conversation details list, under the helper tree, what each helper was given (capabilities, named tools) beside what its parent held, and badge the agent it works as (`ui/src/subagents.rs`) |
| RUN-058 | Conforms | `Mode::ceiling` holds SpawnAgent in every function; `Agent::holds` gives it unless the agent's own `capabilities` leave it out (`Agent::starts_helpers`), and an agent's conversation is offered the helper tools only while it holds it (`Caller::may_spawn`). Without `helper_models`, an agent conversation's helper models are its own model, stored once (`Thread::helper_models_set`): when it starts, or at the first run that holds SpawnAgent if helpers were off then, it predates them or it had no model yet (`staffing::set_helper_models_once`), so clients show it, other models add to it, and a model the user removes stays removed; any change the user makes to its helper models also counts as set; there is no startup backfill (staffing test `helper_models_are_set_from_the_agent_once`, ticket_work tests `an_agent_without_helper_models_lends_its_own_model_until_removed` and `an_agent_without_a_model_waits_for_one_and_the_users_choice_sticks`). `CreateHelper` refuses an agent conversation without SpawnAgent. `helper_spawn` requires a one-line `title` of at most 80 bytes (tool_loop test `a_helper_reports_its_status_and_its_parent_pauses_and_resumes_it`) |
| RUN-059 | Conforms | Every helper is offered `helper_report`, which a delegator's task scope never leaves out (`tools::task_scope`), so helpers started before it existed may report too; reports are stored as `Thread::report` with a count, shown by `helper_status`, `helper_list` and `helper_wait` (`until: "report"` returns on a new one); `helper_pause`/`helper_resume` send `PauseRun`/`ResumeRun` (same tool_loop test) |
| RUN-060 | Conforms | `AGENTS.md`, `CLAUDE.md`, `PROJECT.md`, `TOOLS.md` (`instructions::FILES`) |
| RUN-061 | Conforms | None of them is read into the prompt; `SOUL.md`/`IDENTITY.md` are listed as not read (AGT-024) |
| RUN-062, RUN-063 | Conforms | Compaction at 75% of an API-reported limit; memory flush |
| RUN-070 | Conforms | |
| RUN-071 | Partial | PDF and audio are not accepted |
| RUN-072 | Conforms | `AttachPaths`, read in `runtime/src/attach.rs`; composer `@` completion, `/attach PATH`, and on a desktop whose gateway runs on the same computer a folder picker and drop by path (elsewhere dropped files are read by the client as before) |
| RUN-073, RUN-074 | Conforms | `attach::read`; folders walk with the extension host's confined, ignore-aware walk (`walk_attached`) |
| RUN-074a | Conforms | `attach::redact` with `a206-leak-scan`, on path reads and again in `Send` for every attachment; chips say "credentials removed". The request journal still records a client's `Send` before it is cleaned, as it records every request |
| RUN-075, RUN-076 | Conforms | `attach::Rules::check`, `attach::suggest` |
| RUN-077 | Conforms | `provider::text_content`; folder chips in the composer and on sent messages |
| RUN-078 | Conforms | `Gateway::grant_attached_folders` in `Send`, before the message is stored: a read grant held by the conversation, no expiry; a folder inside the project, a file, or a folder the conversation already holds for writing or for good grants nothing new (provider_flow test) |
| RUN-080 | Conforms | `Message::timing` set by `PartialReply` for native rounds and coding-backend runs (tool_loop test `each_step_of_a_run_records_when_it_started_and_ended`) |
| RUN-081 | Conforms | `ToolCall::timing`, stamped when a call starts running and when it settles (`run::stamp`) |
| RUN-082 | Conforms | `Thread::model_started`, cleared when the response ends and on restart |
| RUN-083 | Conforms | The run's first message gets `Timing` at `Send` and its end in `finish_turn` |
| RUN-084 | Conforms | Message times with dates, `AgentStatus` step and run clocks, "Responded in … · N tokens/s" and "Ran for" lines, tool call durations and the composer's latest speed (`ui/src/conversation/timing.rs`). Live times use the client's clock, so a skewed clock skews them; finished times do not |
| RUN-090 | Conforms | Composer effort selector and `/effort`; `switch_model` clears `Thread::effort` |
| RUN-091 | Conforms | `provider::parse_model`; `validate_effort` refuses an unlisted level (provider test `catalogs_report_reasoning_controls_the_way_each_api_takes_them`) |
| RUN-092 | Conforms | `provider::openai_effort`, `gemini_thinking`, Anthropic `output_config`; `provider::offered_effort` leaves out an effort the current listing no longer offers, for native requests and coding backends alike; Codex and Claude backends pass `effort`. Not tested against real Gemini or OpenRouter |
| RUN-093 | Conforms | "No reasoning" label in the composer; slash test `off_asks_for_none_unless_the_listing_has_its_own_off` |
| RUN-094 | Conforms | `AgentDraft::effort`, set in the agent editor beside its model from that model's listing; `staffing::agent_thread` and `take_agent` apply it through `offered_effort` (staffing tests `an_agents_effort_applies_only_where_its_model_offers_it`, `take_agent` test; agents test `an_effort_goes_with_a_model`). Agent profiles, which migrate into agents, name none |
| RUN-095 | Conforms | Joshua's `/v1/models` reports `supports_reasoning` and `supported_reasoning_efforts` for loaded models (joshua#302); a model not yet loaded reports none |
| RUN-100 | Conforms | `provider::Negotiation` sets `msgpack::ACCEPT_JSON` / `ACCEPT_STREAM` on direct and loopback brokered OpenAI-compatible calls (test `a_json_only_server_is_spoken_to_in_json`) |
| RUN-101 | Conforms | `provider::response_json`, `error_code` and `stream_direct` check `msgpack::is_msgpack_reply` (tests in `runtime/tests/msgpack_providers.rs`) |
| RUN-102 | Conforms | `msgpack::Frames`, `StreamedReply::frame` (msgpack tests `a_stream_split_anywhere_yields_each_value_once`, `values_before_a_malformed_one_are_kept`, `a_value_is_bounded_however_the_reads_fall`, `every_kind_of_item_is_walked_to_its_end`) |
| RUN-103 | Conforms | `msgpack::ENDPOINTS` (tests `a_server_that_offers_messagepack_gets_it_both_ways`, `a_messagepack_catalog_is_read_and_teaches_the_endpoint`). Tested against a mock with Joshua's negotiation rules, not a real Joshua |
| RUN-104 | Conforms | `Negotiation::answered` resends once as JSON on 400/415/422 (tests `a_server_that_offers_messagepack_gets_it_both_ways`, `a_rate_limit_is_never_taken_for_a_format_refusal`, `a_messagepack_error_keeps_its_code_and_nothing_else`). The broker relays no `Retry-After` (as before MessagePack), so a brokered rate limit waits by the retry policy's own backoff |
| RUN-105 | Conforms | Broker v41 (`MSGPACK_VERSION`, `MsgPack`); `Negotiation::for_config` needs a loopback endpoint, a v41 broker and no shared environment call (tests `a_token_protected_local_server_negotiates_through_the_broker` through a real broker, `messagepack_is_negotiated_only_where_it_can_help_and_be_relayed`; broker test `provider_calls_relay_messagepack_negotiation`) |

## Authority

| ID | Status | Evidence or gap |
| --- | --- | --- |
| AUTH-001 | Partial | `Capability::changes_things`, ManageCredentials among the capabilities that change things |
| AUTH-002 | Partial | Intersection exists per conversation and ancestor; staffing and agent terms missing |
| AUTH-003, AUTH-004 | Conforms | |
| AUTH-030 – AUTH-032 | Conforms | Defaults since #214; withdrawal stops calls |
| AUTH-035 – AUTH-038 | Conforms | `ApprovalMode` on each conversation (`Thread::approval_mode`), set by `SetApprovalMode` from the chat window's Approvals dropdown or `agent206 approvals mode`; applied to unset tools in `tools::unset_in`, every ancestor decided under its own mode; command tools' host Ask lifted only by a mode (`tools::mode_lifts_host`), and only such a command reaches its host approved (`tools::lifted_by_mode`); pending approvals re-decided on change and released as `Approved`, a decision already sent winning. External backends decide within the grants and ignore the mode |
| AUTH-039 | Missing | Workspace Trust / Restricted Mode suppressing project skills, hooks, project MCP, instruction files and commands until canonical path is trusted (D-31) |
| AUTH-040, AUTH-041 | Conforms | |
| AUTH-042 | Missing | Attenuating extension lifecycle hooks strictly narrowing AUTH-030 decisions (`Continue`/`Annotate`/`Ask`/`Deny`, fail-closed) (D-30) |
| AUTH-050 | Conforms | A staffing bounds rounds, calls and tokens per run and tokens per day (`Staffing::daily_tokens`); a helper's run budget is the smallest of its own and its ancestors', and its tokens count against its agent's day |
| AUTH-051 | Conforms | |
| AUTH-052 | Conforms | Each model response's tokens are added to the agent's count on the conversation's project for the day (`store/day_tokens.rs`), in the zone of the computer the gateway runs on, which stands for the user's. Once the count reaches `daily_tokens`, a message, compaction or ticket news to that agent there is refused (news waits), and a Ready ticket it would start goes to Waiting on the user with the reason. Summaries count like replies. A response that reports no token figures fails the run under way and leaves the day unmeasured, which counts as used up (as AUTH-051 fails an unmeasured run); a request that ended without a response is not counted. A count that cannot be saved fails the run rather than leave the day short |
| AUTH-060 – AUTH-062 | Conforms | Remote events do not exist yet |
| AUTH-070 – AUTH-072 | Conforms | Windows refuses |
| AUTH-073 | Conforms | `Capability::Web`; only the `web_fetch` and `web_search` host calls require it, and command and MCP sandboxes read only Network; `Capability::implied` applied to stored grants on load, to agents' `everywhere` and own capabilities, to mode defaults, to backend grants as set, and to every ceiling the run engine and extension host check; `Capability::toggle_in` withdraws Network with Web |
| FILE-001 | Conforms | `Settings::folder_grants` (`a206_core::folders`); `SaveSettings` keeps the stored grants; `GrantFolder`, `AnswerFolderRequest`, `RevokeFolder` change them |
| FILE-002 | Conforms | `folders::Protected` (hidden home paths, state root, `/proc`, home and state not inside), test `grants_never_cover_credentials_or_gateway_data_nor_contain_home` |
| FILE-003, FILE-004 | Conforms | `folders::accessible`, test `each_holder_reaches_only_its_own_conversations`; expired and orphaned grants are pruned on the next change |
| FILE-010, FILE-011 | Conforms | `folder_tool.rs`; extension_tools test `an_agent_asks_for_a_folder_and_the_user_grants_it`; requests are cleared on restart |
| FILE-020 | Conforms | `FolderRequest::check`, `folder_tool::grant`; chat and Inbox card `folders::PendingFolderRequest` |
| FILE-030 | Conforms | Settings, Commands & git lists, grants and revokes (desktop and web share the page; agents read it as the `folder_grants` setting, a user-only one, and open it with `app_open`); `agent206 folders`, `folders grant`, `folders revoke` |
| FILE-031 | Conforms | Each host call reads the grants again (`HostCalls::route`); revoking also rescopes running work |
| FILE-040, FILE-041 | Conforms | `extension_host/folders.rs` routes paths; folders opened with cap-std like projects; extension_tools test `a_granted_folder_is_reachable_without_the_project`. Commands (`execute_command`) and coding backends do not reach granted folders yet |
| FILE-042 | Conforms | `folders::note` in each round's system prompt |
| AUTH-080 | Partial | Each credential has an agent access list with use/lease/lend levels, kept encrypted in the vault beside it and deleted with it; empty lets no agent use it. Tool uses made for an agent check it (AUTH-081). Deleting an agent leaves the vault alone and marks its id retired; creating an agent with a retired id first asks the broker whether any list still names it or any open lease is given by or to it (`AgentNamed`, gateway role, v26) and is refused until the user takes it off with `agent206 vault forget-agent` (`ForgetAgent`, user role with step-up, which also ends those leases) |
| AUTH-081 | Partial | Switch, enabled flag, destination and policy are checked (`CredentialMeta::authorize`). A use that names an agent also needs the agent listed `use` or `lend` with its entry enabled and the credential's policy to pass (`Vault::check_agent_use`); no approval, authentication, skill or trigger travels with an agent's use yet, so only `Always` credentials pass; `lease`, or an agent not on the list, needs a live lease for the use's ticket and destination (`a206_vault_types::may_use`); a disabled entry refuses even a leased use. A gateway too old to name agents may not use a credential whose list names any agent |
| AUTH-082 | Partial | Provider, git and SSH-agent requests made by a tool for an agent's conversation carry `UseFor` (agent, conversation, and the open ticket that agent holds and works in the conversation carrying it; broker v26) and the broker records it. No conversation is started for a ticket yet (TKT-020), so no use names a ticket in practice and no leased use succeeds until one is; an agent's `send_message` has the broker check and record its use of the messenger credential, and that the messenger still goes to a destination bound to it, before each part (`AgentUse`, v26). Model calls, scheduled replies and messenger connections are the gateway's own uses and name no agent |
| AUTH-083 | Conforms | Only a stepped-up user connection changes a list (`SetAgentList`, broker v25), naming the list it read; the gateway role can neither read nor change one |
| AUTH-084 | Conforms | `credential_list` (UseSecret) shows an agent only the credentials it could use now (agent access on, credential and entry enabled, policy passing, listed `use`/`lend` or holding a live lease): name, kind, the destinations it may use and the leases it holds, never values, labels or descriptions (`a206_vault_types::agent_view`, broker v29 `AgentCredentials`, gateway role only). An Operate agent's conversation holding UseSecret is offered it while the user has a vault (gateway test). Credentials the agent owns are marked `owned` and listed even while it cannot use them (disabled, entry off), with no level, so it knows what it holds |
| AUTH-085 | Partial | The broker makes leases with every term checked (`Request::Lend`, broker v27; `a206_vault_types::lend`), stored encrypted in the vault, and ends a ticket's leases on `EndTicketLeases`. The gateway sends it when a change closes the ticket (Done or Cancelled) and records, for that closure, whether the broker confirmed it. Unconfirmed (the vault was locked, the gateway unpaired or the broker unreachable), the failure is logged and the close stands: the gateway never names a closed ticket on a use, so its leases cannot be spent, and they end at their own time limit. Reopening then sends `EndTicketLeases` again first and is refused while it cannot be confirmed; after a confirmed closure, reopening does not contact the broker. An agent lends through `credential_lend`, for the open ticket assigned to it that it works in the calling conversation, only to agents of this gateway; the broker call runs in its own task until the broker answers, even when the tool call is dropped; meanwhile a close of the ticket is not confirmed and it cannot reopen. The gateway names each lease's ID (`Lend.id`, broker v28); after a call that ended without the broker's answer it sends `WithdrawLease` for that ID, and the broker ends a lease made with it and refuses a lend naming it that runs later (it remembers the last 1024 withdrawn IDs, checked under the vault lock every lend holds), so a lend still running in a session the broker dropped cannot leave a lease behind. A withdrawal that fails is retried with the ticket's next `EndTicketLeases`, at its close or before it reopens; until then the closure is not confirmed and the ticket cannot reopen. Known limit: the gateway keeps unanswered lend IDs in memory, so a gateway that exits before a withdrawal succeeded forgets them; a lease the broker makes for one afterwards cannot be spent once its ticket closes (the gateway never names a closed ticket on a use) and ends at its time limit, at the ticket's next close, or when the user revokes it |
| AUTH-086 | Partial | A lease to a listed recipient is live at once; any other waits, and `vault leases` shows lender, recipient, ticket, destinations, expiry and business case; `vault lease approve` (step-up) or `refuse` decides it. No desktop view or notification yet |
| AUTH-087 | Conforms | A lease makes no one able to lend: lending needs the lender's own `lend` entry. Leases live in one gateway's vault |
| AUTH-088 | Partial | The user (`vault lease revoke`) and the lender (`RevokeLease` naming it) revoke at once; uses after are refused; removing a lender's `lend`, or disabling its entry, ends its leases in the same vault write. An agent revokes the leases it gave through `credential_revoke` |
| AUTH-089 | Partial | Leases, approvals, refusals, revocations and leased uses (with the lease's id, lender and business case) are recorded in the broker's structured log, as is each lease a ticket close, list change or agent removal ends,, not yet a vault audit log; `vault leases --credential/--agent/--ticket` lists them as TOML, leaving out those ended over 7 days ago; a spent lease ages from its last use |
| AUTH-090 | Conforms | `credential_lend`, `credential_leases` and `credential_revoke` (`crates/runtime/src/credential_tool.rs`) need ManageCredentials, ask before each call until the user sets them, and are listed only for an agent's conversation holding ManageCredentials while the user has a vault, so other conversations never see them named. Only Manage's ceiling has ManageCredentials, so only Manage agents' conversations are offered them. `credential_list` needs UseSecret and is offered to any agent's conversation holding it while the user has a vault (AUTH-084); `credential_access` needs ManageCredentials (AUTH-097), as do `credential_generate`, `credential_rotate`, `credential_destinations`, `credential_delete` and `credential_store` (AUTH-092, AUTH-093, AUTH-099), which declare side effects |
| AUTH-091 | Conforms | Every credential has an owner: the user (no record) or one agent, kept under a reserved vault key so RustyClaw metadata keeps its shape. The user keeps full access to every credential through the broker (see, edit, disable, delete, access list, reveal with step-up) and moves ownership with broker v32 `SetOwner` after step-up (`agent206 vault owner NAME --agent ID|--user`); `vault list` and the desktop Security panel show each agent-owned credential's owner (`Owners`, `CredentialPage::origins`) |
| AUTH-092 | Conforms | `credential_generate` (ManageCredentials) has the broker (v33 `ChangeOwned`, gateway role) generate a credential owned by the agent or one it routes to: a random token of 16–256 characters from a chosen alphabet (OS CSPRNG, rejection-sampled), which no one is shown, or an Ed25519 SSH key, whose public key alone it receives. It is created in one vault write with its owner, the owner's enabled `lend` entry and the shape it was made in, under the default per-use approval policy (`Vault::change_owned`, vault test `an_agent_owns_what_the_vault_generates_for_it_and_rotates_it`, broker test `the_gateway_changes_an_agents_own_credentials_without_seeing_a_value`). `credential_store` stores a value obtained elsewhere by its handle (AUTH-099) |
| AUTH-099 | Conforms | In an agent's conversation holding ManageCredentials, each credential-shaped value the gateway removes from a tool result is held in the gateway's memory for that run (`gateway/held.rs`, at most 32, each at most 16 KiB) and its marker names a random handle, `[redacted KIND, handle held-…]` (`a206_leak_scan::redact_holding`); no other conversation holds anything, and a credential the call's own arguments contain (credential-shaped or as a bare word), a private key or an undecodable URL password gets no handle (`only_a_credential_managing_agent_gets_handles`). `credential_store` takes a handle, never a value: the gateway checks the owner like the other owned-credential tools, reads the value from this run's memory and sends it to the broker (v34 `StoreOwned`); a handle of another run names nothing (`only_a_held_value_of_this_run_is_stored`). Held values go when the run ends (`end_run`) |
| AUTH-100 | Conforms | A stored credential starts with no destinations, as a token owned by the agent named, under the default per-use approval policy, and the vault records which agent stored it (`Vault::stored_by`; vault test `a_stored_value_starts_unbound_and_records_who_stored_it`, broker test `the_gateway_stores_a_value_an_agent_obtained_and_it_starts_unbound`); the broker logs each store. `vault list` shows each credential's destinations, its owner and the agent that stored it (broker v35 `StoredBy`, user role only; broker test above), and the desktop Security panel's credential page carries each entry's owner and storing agent (`CredentialPage::origins`, shown under the credential's name: `credentials::origin`; origins are left out of a page only they would overflow, broker test `origins_never_make_a_readable_credential_unreachable`; UI tests `origins_name_the_owning_and_storing_agents_only` and `pages_reject_unknown_schema_bad_order_and_fabricated_cursors`) |
| AUTH-093 | Conforms | An owning agent gets an enabled `lend` entry on the credential's list, so it uses and lends it like any `lend` agent. `credential_destinations`, `credential_rotate` (only for a value the vault generated; a value the user puts is no longer one) and `credential_delete` change credentials the agent or one it routes to owns: the gateway checks the route (`an_agent_changes_only_its_own_and_its_teams_credentials`), the broker checks the owner and normalizes destinations like the user's. No change reaches a policy, an access list or a value; a rotated SSH key returns only its new public key |
| AUTH-094 | Conforms | The vault refuses a 33rd owned credential for one agent (`TooManyOwned`), whether the user gives it or the agent generates it. `credential_generate`, `credential_rotate` and `credential_delete` declare side effects, so each asks until the user allows it, and the broker records every change an agent asks for, refused or not, with the credential, change, owner, asking agent and destinations, never a value |
| AUTH-095 | Conforms | Before an agent is disabled (from enabled) or deleted, the gateway asks the broker (v32 `DisableOwned`, gateway role) to disable every credential it owns; deleting also hands them to the user in the same vault write, never deleting them. While the vault exists but cannot answer (locked, unpaired), the change is refused and the agent stays as it was. `vault forget-agent` also hands any it still owns to the user, disabled (gateway test `disabling_or_deleting_an_agent_disables_what_it_owns_first`) |
| AUTH-096 | Conforms | A list names any number of agents. The desktop and web Security panel shows, per credential, each agent on its list with its level and whether its entry is on (or which manager turned it off, and why), and adds any number of the gateway's agents at once at one level, saved in one stepped-up write that names the list it read (`vault/agent_lists.rs`; encrypted-panel `AgentList`/`SetAgentList`, broker v37; broker test `the_panel_shows_and_replaces_a_credentials_agents`, UI tests in `agent_lists.rs`). `agent206 vault agents` prints a list as TOML and `vault agent` changes one agent; a list longer than the panel carries (24 KiB encoded) is changed there |
| AUTH-097 | Partial | Entries have a disabled flag recording whether the user or a manager (with its reason) set it; a disabled entry refuses use and ends the leases it gave. A manager switches its team's entries with `credential_access` (ManageCredentials): the gateway checks the agent is in the manager's `routes`, the broker (`SwitchAgentEntries`, v30) applies `a206_vault_types::switch_entry` to one credential or every list naming the agent in one vault write, ends the agent's leases of the switched credentials, and logs the manager, reason and result. An owning agent's entry on its own credential is an ordinary entry, so its manager switches it too |
| AUTH-098 | Conforms | A manager's only change is `switch_entry`: an entry the user disabled stays disabled and is reported as kept by the user, levels, policies and destinations are untouched, and only the user's stepped-up `SetAgentList` adds entries. The entry records whether the user or a manager disabled it |

## Gateways and clients

| ID | Status | Evidence or gap |
| --- | --- | --- |
| GW-001 – GW-007 | Conforms | |
| GW-008 | Partial | Clients poll snapshots every two seconds; Activity is paged, conversation history is not |
| GW-009 | Missing | Thread annotations (`archived`, `starred`, `tags`, `group_id`), cursor-paginated `ListThreads`, policy-gated `DeleteThread`, `RunState::Cancelling` and pushed `Subscribe` event cursors (D-29) |
| GW-010 – GW-012 | Conforms | |
| GW-013 | Conforms | Desktop and web: `crates/ui/src/keyboard.js`, installed once per window, focuses a dialog's first field (or its usable default action) after the dialog opens, and a field marked `autofocus` that appears while nothing has focus (the vault card's password, web sign-in's code). UI test `dialogs_and_groups_take_focus_and_run_their_default_action_on_enter`. The terminal client has no dialogs of its own |
| GW-014 | Conforms | Same script: Enter in a one-line field presses the dialog's button marked `data-a206-default-action`, else its only primary button, or a page group's (`data-a206-default-scope`, e.g. messenger draft fields, the vault card); fields in a `<form>` use the form's own submission. Sub-forms are marked `data-a206-default-scope` (the New folder row, the budget row, the API key and destination forms, the vault import, a ticket's cancel reason, the rename popover, memory search). Tested for a marked row inside a form dialog, with its button enabled and disabled, a step flow's step buttons beside the field, a disabled action, two primaries, a field handling Enter itself and a multi-line field (`enter_in_a_multiline_field_submits_nothing`) |
| GW-015 | Conforms | fc-dioxus `Dialog` opens with `showModal`; the native cancel event on Escape calls its `onclose`, the same handler as Cancel |
| GW-016 | Conforms | The script acts on every dialog by its markup; the tests run in headless Chrome with real components. WebKit (the macOS desktop app) is not run in CI |
| GW-020 | Partial | The profile (`connection.toml`) holds a default gateway and others by name, each local or SSH with its host key verified into the profile's known_hosts, one local at most; `gateway setup --name`, `list`, `default` and `forget`. The desktop and terminal clients switch between them on the Gateway page ("Gateways in this profile"), reading the chosen gateway afresh from Home; a window talks to one gateway at a time and reads the others for the Inbox and Running pages (GW-022), and the web bridge talks to its default |
| GW-021 | Partial | Every command already targets the one connected gateway |
| GW-022 | Partial | The Inbox and Running pages list, below the gateway in use, what waits on the user and what runs on each of the profile's other gateways, in a card per gateway with each entry labeled; opening one switches the window to its gateway (answering stays on the gateway that asked, GW-026). When the profile has several gateways, the gateway in use labels its own entries there too. Other gateways are read by attaching to them every 20 seconds while one of those pages is shown, never starting one. Every view's header names the gateway it shows ("Gateway NAME") when the profile has more than one, so each conversation, agent, ticket board and approval a window shows is labeled with its gateway; a ticket dialog sits over such a view. The sidebar's count is the gateway in use only, and the web client, which has one gateway, labels nothing |
| GW-023 | Partial | On the Inbox and Running pages, another gateway that cannot be read keeps what it showed last, marked unreachable and stale, while the rest keep working; one never read says it is not connected. The gateway in use is still shown by its own connection status rather than this |
| GW-024 | Partial | Conversation and agent addresses carry the gateway they were opened on: its name in the profile and the id the gateway made once for its data directory (`?gateway=NAME~ID`, `GatewayInfo::identity`). A link for another gateway in the profile shows what it is for and offers to switch there; one for a gateway the profile lacks says so; one whose name now points at a different gateway (another id, or a gateway too old to report one) is not opened. None opens on the wrong gateway. Tickets open in a dialog over the current page, not at an address of their own, so they have no link to carry it yet; the web client, which talks to one gateway, writes no gateway into its links |
| GW-025 | Partial | `--gateway NAME` selects a named gateway for every command-line client command (unknown names refused, listing the known ones), defaulting to the profile's default, and so do the desktop and terminal launchers; the web bridge refuses it until it can switch gateways |
| GW-026 | Conforms | Trivially, with one gateway per client |
| GW-027 | Conforms | A finished `helper_spawn` call shows the helper's card in the parent's conversation (`subagents::HelperCard`, from `tools::views::ToolView`): title, state (paused and waiting on you outrank running), latest report with detail and progress, and a disclosure with its last four messages and a field to steer a running helper or send a finished one more; Pause/Resume/Stop and Open conversation below. Read through a memo of the snapshot. Tests: `subagents::tests::a_helper_shows_a_card_where_its_parent_started_it`; the readable fixture's chat carries one, so every design's readability checks cover it |
| GW-030 | Missing | Opt-in Antigravity Connect HTTP+JSON compatibility listener (`ConversationService`, `/healthz`, read-only `LanguageServerService`) (D-27) |
| GW-031 | Missing | 5-byte Connect envelope framing for `GetSidecarLogs` and structured Connect JSON error mapping (D-27) |
| GW-032 | Missing | Loopback `Host`, `Origin`, `Content-Type` and constant-time CSRF/bearer checks on the compatibility listener (D-27) |
| GW-033 | Missing | Off-loopback HTTPS, strict `Host` and vault TOTP/`CheckInbound` authentication on the compatibility listener (D-27) |
| GW-034 | Missing | Sealed-environment `failed_precondition` refusal (ENV-007) and narrowly scoped shell compatibility tokens (D-27) |
| GW-035 | Missing | API-catalog-only model alias resolution on the compatibility listener with zero hardcoded models (INV-005, D-27) |
| FED-001 | Partial | The user pairs a gateway on this one by name and its `ssh-ed25519` public key, and the pairing is refused unless the fingerprint the user confirmed (`SHA256:…`, as OpenSSH shows it) is the key's; one gateway per name and one name per key (`agent206 peer pair NAME --key … --fingerprint …`, `peer`, `peer unpair`). This gateway has no identity key of its own in the vault to give the other side yet |
| FED-002 | Missing | No peer connection or peer role yet |
| FED-003 | Partial | Unpairing removes the pairing; with no peer connections or remote tickets yet, there is nothing else to refuse, move or stop |
| FED-010 – FED-033 | Missing | No peer commands, remote tickets or outbox |

## Integrations

| ID | Status | Evidence or gap |
| --- | --- | --- |
| INT-001 – INT-003 | Conforms | |
| INT-004 | Conforms | No fallback exists |
| INT-010 | Partial | Backend chosen per conversation, not per agent |
| INT-011, INT-012 | Conforms | Not tested against real vendor runtimes |
| INT-013 | Missing | |
| INT-014 – INT-016 | Conforms | Mock agent in the real sandbox; not tested with vendor releases or real sign-ins |
| INT-017 | Conforms | Streams replies, thoughts and tool calls; approvals become permission requests bound to the call's digest; images and text resources accepted; agents' questions are answered in the app |
| INT-018 | Missing | Full multi-session ACP v1 server (`session/list\|load\|resume\|fork\|close`, modes/models/config, elicitation, multimodal, slash commands) (D-27) |
| INT-019 | Missing | Headless CLI NDJSON (`stream-json`, `--json-schema`) and optional `agent206 localharness` SDK bridge (D-27) |
| INT-020 – INT-023 | Conforms | |
| INT-024 | Missing | Bundled `agent206.swarm` WASM extension: shared message board, roster/task status and overview panel (D-28) |
| INT-025 | Missing | Bundled `agent206.viewers` WASM extension: `.ipynb`, CSV/TSV and PDF readers and workspace documents panel (D-28, INT-122) |
| INT-026 | Missing | Bundled `agent206.browser` WASM extension over gated isolated CDP driver with exact-origin vault injection and CAPTCHA/payment stops (D-28, INT-082) |
| INT-027 | Missing | Attenuating WASM `hooks` ABI (`PreToolUse`, `PostToolUse`, `RunStop`), disabled by default, strictly narrowing (D-30, AUTH-042) |
| INT-030 | Conforms | |
| INT-031 | Conforms | Remote servers are `[mcp_servers.http]` entries (URL and an optional vault credential sent by the broker as a bearer token for the URL's exact origin, broker v31 `McpStream`), started and called like stdio servers with network authority only, an agent's call needing the vault's leave to use the credential (`AgentUse`), added from the Extensions page or settings files; the server's standing event stream is not opened, so server-initiated messages are not received |
| INT-032 | Conforms | |
| INT-033 | Missing | Standing `GET` SSE notifications, MCP resources and prompts, and policy-gated sampling and elicitation on the MCP client |
| INT-034 | Missing | Vault-broker-stored OAuth 2.0 + PKCE for remote MCP servers (AUTH-060) |
| INT-035 | Missing | SEP-1865 MCP Apps (`ui://`) rendered only in a unique-origin CSP-sandboxed iframe/webview with mediated `postMessage` bridge |
| INT-040 – INT-042 | Conforms | An agent's `skills` are offered in its prompt on every run, as the definition listed them when the conversation started, each only while its approval holds (AGT-020); other approved skills stay reachable through `skill_list` and `skill_info` |
| INT-050 | Partial | No per-agent areas |
| INT-060, INT-061 | Conforms | Beeper does not keep positions across restarts |
| INT-070 | Partial | Each chat gets one conversation; no agent |
| INT-071 | Conforms | |
| INT-080, INT-081 | Conforms | Brave, Exa and SearXNG (keyless, asked directly; a bearer token through the broker when set); `web_search` is a tool of `agent206.web`, which asks through the `web_search` host call (`HostRequest::WebSearch`, refused to any other extension and to installed packages under its id); the gateway checks it against the chosen service and sends it through the broker naming the conversation's agent (`Scope::use_for`) |
| INT-083 | Conforms | `agent206.web` declares `web` for `web_search`, `fetch_url`, `read_web_page` and `page_changed`; bundled extensions start enabled with their capabilities granted, and an earlier `network` grant carries to `web` (`store::bundled_plugins`); `Mode::ceiling` and `Mode::default_capabilities` include Web; the old native `web_search` setting moves to `ext__agent206_web__web_search` (`RENAMED_TOOLS`) |
| INT-084 | Conforms | `agent206.web` `download_file` declares `web` and `write_workspace`; host call `web_download` (`extension_host/download.rs`) stages the temporary file before any request, streams chunks to it from a blocking writer, publishes only a complete non-206 2xx body of at most 32 MiB, and only before the deadline while the call still waits (checked under the write lock), and reports size, type and SHA-256; paths routed by `folders::route`, folders stand in only for file capabilities (`tools::folder_tool`); `store::bundled_plugins` grants capabilities a bundled update newly declares, except Web, and keeps withheld ones withheld |
| INT-082 | Missing | |
| INT-090 – INT-092 | Conforms | |
| INT-100, INT-101, INT-103 | Conforms | |
| INT-102 | Partial | RustyClaw's `SOUL.md`/`IDENTITY.md` are offered as the personality of a project's default agent on import (AGT-024); RustyClaw agents and swarms are not imported |
| INT-110 | Conforms | |
| INT-111 | Conforms | `Command::JoshuaOptions` returns `joshua::serve_cli::catalog()` of the embedded engine (`a206_joshua::option_catalog`); `JoshuaServeOptions::flags` beside the managed fields (`MANAGED_JOSHUA_FLAGS`), one `serve_flags` list for both modes; `validate_serve_options` refuses managed, malformed and NUL-carrying flags and shell-active text for SSH; `a206_joshua::check` parses an embedded instance's flags with `serve_cli::parse_flags(.., false)` (and finds the NPU shim for an isolated plugin), `check_daemon` an external one's, letting unknown flags through; `lora`/`lora-scaled` are managed (refused); local and SSH launches unset `JOSHUA_MODEL_PATH`/`JOSHUA_TLS_CERT`/`JOSHUA_TLS_KEY`; Settings → Joshua → All Joshua options (`joshua_options.rs`). External instances are offered the embedded build's catalog, not their own binary's |
| INT-112 | Conforms | `a206-joshua` enables joshua `pull`, `tls`, `distributed`, `vulkan`, `sycl` (and `metal` on macOS); the agent206 default `gpu` feature adds `cuda` and `opencl` off macOS through `a206-joshua-linked`; `install_args` adds `distributed,tls`; Compile features panel |
| INT-113 | Conforms | `JoshuaInstanceConfig::expose` (`JoshuaExposure`: listen, apis, credential, tls; `validate` refuses plain HTTP off loopback; runtime refuses it for non-embedded instances); broker v42 `Request::CheckInbound` (gateway role, `use_for_destination` at the exposure's origin, digests compared, `Reply::Inbound`); `a206_joshua::EmbeddedServer::expose` serves `joshua::server::create_router_with` of the same state behind `KeyCheck` (401 / 503, key and cache-scope headers stripped); gateway `VaultKeyCheck`, opened in `start_joshua_locked` (stops the instance on failure), `JoshuaInstanceState::exposed` with the certificate fingerprint; Settings → Joshua → Serve to outside tools (`joshua_exposure.rs`) |
| INT-120 | Partial | MCP servers and extensions exist; credentials are not per agent |
| INT-121 | Missing | No email messenger |
| INT-122 | Partial | Text documents and previews only; no spreadsheet or office-format extension |

## Environments

Environment records, keys, brokers, sealed gateways, the inactivity lock and
each environment's own window, and the main window's list and creation dialog
exist; sealing the files the gateway keeps beside its database and copying
credentials in do not. The order to build the rest is step 13 below.

| ID | Status | Evidence or gap |
| --- | --- | --- |
| ENV-001 | Conforms | Unlocking starts the environment's own broker, then its own gateway (`agent206 gateway --daemon --sealed`, pairing token on stdin), each in the environment's directory (`a_sealed_gateway_encrypts_its_state_and_stops_on_lock` in `crates/app/tests/vault.rs`) |
| ENV-002 | Conforms | Directories are `env/<16 hex of a random id>` (`environment_directory`); names, icons and colours live only in the main vault |
| ENV-003 | Partial | The database (SQLCipher, keyed by the store key, temporary tables in memory) and staged images (`Images::sealed`, keyed file names) are sealed, and the sealed gateway discards its log output; an environment's directory carries a marker (`ENVIRONMENT_MARKER`) so an unsealed gateway refuses to open there (`StoreError::Environment`); agent, profile and team files, extensions, coding backends, imports, downloads and local models are refused in a sealed gateway (`unsealed_writes`) until they are sealed too; the environment broker's own log is not sealed |
| ENV-004 | Partial | A sealed gateway refuses every command that would write those files in the clear; `$EDITOR` hand-offs are not yet refused, since no CLI command targets an environment yet |
| ENV-005 | Missing | No client adds projects to an environment yet |
| ENV-006 | Conforms | SQLCipher pages and XChaCha20-Poly1305 files with fresh random nonces; a wrong key or a damaged file is reported (`StoreError::Sealed`, `SealError::Corrupted`), never read as empty (`sealed_state_is_encrypted_and_opens_only_with_its_key`, `sealed::tests`) |
| ENV-007 | Conforms | `agent206 environments` refuses `--gateway` and `--remote`; environments start only beside the local main broker, and the web client reaches only the main gateway |
| ENV-010, ENV-011, ENV-012 | Conforms | `Vault::create_environment` keeps records and 256-bit keys under reserved `__a206_` keys (`a206-vault` environments tests); the main broker writes the key only to the environment's own broker on its stdin pipe (`server/environments.rs`; `crates/broker/tests/environments.rs`, `crates/app/tests/vault.rs` with real processes) |
| ENV-013 | Conforms | The store key is made in the environment's vault on first open and given only to that environment's paired gateway (`Request::StoreKey`, refused by the main broker and to users); the sealed gateway asks for it at start and holds it only in memory (`provider::sealed_store_key`) |
| ENV-014 | Missing | Isolation profiles do not yet exclude other environments' and the main profile's directories |
| ENV-015 | Partial | An environment holds its own credentials: the main broker, after a step-up there, vouches for one step-up on the environment's broker (`VouchEnvironment`, `VouchedStepUp`, one use, 60 seconds, failures throttled; `a_vouched_step_up_lets_an_environment_hold_its_own_keys`), so `agent206 vault --environment NAME add …` works; copying a credential from the main vault is missing |
| ENV-016 | Partial | Delete locks, forgets the keys, then removes the directory; leftovers of an interrupted delete are not yet offered for removal |
| ENV-017 | Partial | Broker v40: the environment's broker relays a shared provider's calls to the main broker on a connection opened with a token from the private pipe, which may only list the main profile's providers and call each with its own credential for its own origin, as the user's own use, while the main vault and the environment stay unlocked; the sealed gateway lists them on each catalog pass and settings edits keep them as listed. No per-environment off switch yet |
| ENV-018 | Partial | "Not secured" mark with its reason on Settings connections (no edit or removal there), the chat's provider choices and badge, and subagent models. The icon set has no open padlock yet, so a warning sign stands in; the CLI lists no providers to mark |
| ENV-020 | Partial | Unlock needs the main vault unlocked and a step-up, and unlocks only that environment; the step-up window is the broker's usual 120 seconds, not a fresh one per environment |
| ENV-021 | Conforms | The main broker locks an environment once its lock period passes without `EnvironmentInput` (broker v39), counting time asleep through the wall clock (`Moment`, `idle_tests`), and applies a changed period at once (`input_restarts_the_lock_period`); an environment's window reports only key, pointer, wheel and touch input, at most every 5 seconds (`EnvironmentChrome` in `crates/ui/src/environment.rs`) |
| ENV-022 | Partial | On lock the sealed gateway records each conversation whose run was in progress (`Thread::stopped_by_lock`, `Gateway::record_lock`), then stops, and the environment's vault locks; the flag survives the restart and clears only when the conversation's next run starts (`a_lock_records_the_runs_it_stops`). Runs stop at once rather than at their next round, since the broker their rounds need is gone; no client offers to resume yet |
| ENV-023 | Conforms | `Environments` reports seconds until each unlocked environment locks (`locks_in`, shown by `environments list`); the window's band warns in the last 30 seconds with a Stay unlocked button that counts as input, and the lock still happens if it is ignored (`the_band_warns_only_near_the_lock`, `the_band_shows_name_lock_and_warning`) |
| ENV-024 | Conforms | Locking the main vault (or the main broker exiting) closes every environment broker's pipe, which locks it, and the sealed gateway shuts down when its broker's socket closes (`service::stop_when_locked`); lock one or all from the CLI, from its own window's band, or one or all from the main window's Security page (`EnvironmentsCard`) |
| ENV-025 | Missing | No sleep or screen-lock hook |
| ENV-026 | Partial | Unlocking an environment requires a step-up, which shares the main vault's throttle; the unlock itself is not counted separately |
| ENV-030 | Conforms | `agent206 environments open NAME` starts a desktop process of its own for that environment (`agent206 environment-window ID`, hidden), whose client attaches only to that environment's gateway and never starts one (`configure_environment`); it writes no log (D-16: Dioxus desktop for now) |
| ENV-031 | Partial | Every page of an environment's window carries its band (`EnvironmentBand`: lock icon, name, Lock button, in a feedback tone chosen from the environment's colour), drawn by the shell, never by extension or model content; the window cannot start, stop or restart its gateway, which only an unlock starts (`sealed_may`); the window title shows the name but not the icon, the band shows the lock icon rather than the environment's own, and a modal dialog may cover the band |
| ENV-032 | Partial | `environments create` and `change` take name, icon and colour; names are 1 to 64 characters and unique ignoring case (`EnvironmentDraft::check`, `same_name`); the main window's dialog offers only icons from the app's icon set and colours the band paints (`offered_icons_and_colours_are_real`); the CLI does not yet check icon and colour names against those sets, and an unknown colour paints a neutral band |
| ENV-033 | Conforms | While its environment is locked, a window renders only the band and an unlock form, before the router, and never reads content (`EnvironmentGate`); once an unlocked window sees its environment lock, or cannot learn from the main broker that it is unlocked (the main vault locked), it starts a fresh window process and exits, so nothing it read stays in memory (`reopen_locked`); its dialogs stay inside the window rather than in native secondary windows (`desktop_windows::secondary`) |
| ENV-034 | Missing | Windows do not ask to be excluded from capture |
| ENV-035 | Partial | Security lists each environment by icon, name, colour and lock state with the time left, read from the main broker only (`EnvironmentsCard`, `rows_say_how_long_until_the_lock`), never on the web or in the terminal; Open starts its window process, but a second Open starts a second window rather than focusing the first |
| ENV-036 | Partial | New environment is a step-by-step dialog: name, icon and colour; lock period; then a step-up on the main vault, which creates, unlocks and opens it (`CreateEnvironment`, `the_dialog_makes_a_checked_draft`); copying credentials in is missing |
| ENV-040 | Partial | `agent206 environments list/create/change/unlock/open/lock/lock-all/delete` (docs/cli.md); `--environment` on gateway commands waits for sealed gateways |
| ENV-041 | Conforms | Broker v38 (`ENVIRONMENTS_VERSION`) and v39 (`INACTIVITY_VERSION`); older greetings are refused the requests (`drafts_names_and_versions`, `input_restarts_the_lock_period`) and the CLI names the recovery |

## The application as agents see it

| ID | Status | Evidence or gap |
| --- | --- | --- |
| APP-001 | Conforms | `a206_core::app::Place`; `Route::of_place` and `Route::place` match every place and route exhaustively (UI test `every_place_opens_its_route`, which also checks each place's heading is its route's) |
| APP-002 | Conforms | `app_read` (`crates/runtime/src/app_tool.rs`); `Setting::read` shows credential names and an MCP server's environment names only (core test `reading_leaves_out_program_environment_values`) |
| APP-003 | Conforms | `app_read` reads conversations, the inbox (with open change requests), running work, projects, staffing, extensions, downloads, Joshua instances and messenger status from the snapshot; Activity's newest events (`AppDesk::activity`, leaving out events scoped to an owner such as decision graphs, `shown_to_agents`), agents and an agent's definition (`AppDesk::agents`/`agent`, leaving out personality and instructions; an unusable file says why, first line of each cause only), and Files & git's projects with a pointer to the file and git tools (runtime test `reading_covers_activity_agents_and_files`); tickets, schedules and memory point to their own tools |
| APP-010 | Conforms | `app_change` needs ChangeSettings (in Chat, Operate and Manage ceilings, no default grant) and declares side effects (runtime test `only_changing_needs_change_settings_and_asks`); only `Guard::Agent` settings change (core test `agents_change_only_their_users_view`). Design and palette names are those the toolkit offers (`THEME_DESIGNS`/`THEME_PALETTES`, UI test `agent_theme_names_are_the_toolkits`), and the app applies a saved theme whenever it changes, not only on its first snapshot |
| APP-011 | Conforms | `AppDesk::change` applies one setting to a copy at the revision it read and saves it through `save_settings`, the user's path |
| APP-020 | Conforms | `app_change` refuses every other setting with `PermissionDenied` and nothing changes (runtime test `an_agent_cannot_change_what_only_the_user_changes`); no app tool reaches the vault, agents, staffing or permissions |
| APP-021 | Conforms | `app_request` checks place, settings and shapes, changes nothing and returns at once (runtime test `a_request_is_checked_kept_and_changes_nothing`) |
| APP-022 | Conforms | `Thread::app_requests` (`a206_core::app::AppRequest`), recorded by `AppDesk::record` (8 open at most), settled by `Command::SettleAppRequest`, the 16 newest settled kept; `app_read` lists `your_requests` with their states (runtime tests `a_request_is_checked_kept_and_changes_nothing`, `the_user_settles_a_request`, `the_latest_settled_requests_are_kept`: settled requests are kept in the order they were settled) |
| APP-023 | Conforms | `Setting::user_applies`/`apply_for_user`; `Gateway::settle_app_request` applies to a copy and saves through `save_settings`, refusing a request with any other setting or with details in words (runtime tests `the_user_settles_a_request`, `a_request_with_words_is_not_applied`); the request is checked again and settled under the settings' own lock and transaction (`save_settings_with`, test `a_request_settled_meanwhile_applies_nothing`) |
| APP-030 | Conforms | `app_open`; the conversation shows a link that the router opens (UI test `an_opening_links_to_the_place`) |
| APP-031 | Conforms | The conversation's card links to the place and settles nothing (UI test `a_request_shows_the_proposal_and_opens_the_place`); `app_requests::RequestCard` lists open requests in the Inbox, on pages (`PageFrame`) and in Settings sections, offers Apply only when the gateway can apply every value, with a confirming step and whole values (UI tests `a_page_lists_only_its_own_open_requests_oldest_first`, `only_values_the_app_can_apply_are_offered_for_applying`, `inbox::tests::a_change_request_waits_in_the_inbox`) |
| APP-032 | Conforms | `RequestsAt` shows the place's open requests above its controls: pages through `PageFrame` or `RequestsOnPage` and the shell's `PlaceHere` (Home, Chat, agent pages included), the work board for the project it shows, Settings sections, Appearance and the Import dialog directly (UI tests `home_lists_its_requests`, `the_default_work_board_lists_its_projects_requests`) |
| APP-033 | Conforms | Rendered as text by `tools/views/app.rs` under the agent's tool call, titled as the agent's suggestion or request |

## Decision graphs

| ID | Status | Evidence or gap |
| --- | --- | --- |
| GRF-001 | Conforms | `a206_core::graphs` (`GraphDraft`, `Node`, `Condition`, `valid_name`); core test `a_graph_round_trips_through_messagepack_and_json` |
| GRF-002 | Conforms | `graph::validate` (`crates/runtime/src/graph.rs`); runtime tests `targets_reachability_nesting_and_patterns_are_checked`, `placeholders_must_name_declared_inputs_and_captures` |
| GRF-003 | Conforms | Bounds in `a206_core::graphs` (`MAX_NODES` … `MAX_STEPS`), checked by `graph::validate`, `GatewayError::Conflict` at 64 graphs and `HandBack::StepLimit` |
| GRF-004 | Conforms | `graph::holds` evaluated on the step record's output after redaction, injection marking and output rules (runtime test `conditions_all_hold_or_the_branch_is_not_taken`) |
| GRF-010 | Conforms | `graphs`/`graph_runs` tables (`store/graphs.rs`), reached only through `GraphDesk` and `Command::*Graph*`; owner from `Gateway::graph_owner` (scope agent, else project, else gateway) |
| GRF-011 | Conforms | `Gateway::save_graph` raises the revision and keeps `enabled` and counts; runs are kept |
| GRF-012 | Conforms | `SetGraphEnabled`/`DeleteGraph` commands and `agent206 graph enable\|disable\|delete`; `start_graph` refuses a disabled graph (tool-loop test `denied_tools_unplanned_results_and_disabled_graphs_hand_back`) |
| GRF-020 | Conforms | `graph_run` (`graph_tool.rs`) is decided like any call, then run by `run::graph_run` from `decide_call`; it declares no side effects |
| GRF-021 | Conforms | Each step goes through `decide_call` with the run's catalog and output rules and counts against the tool-call budget (tool-loop tests `a_graph_runs_its_steps_without_asking_the_model_in_between`, `a_graph_step_asks_like_a_call_and_a_refusal_hands_back`) |
| GRF-022 | Conforms | Both steps run before the next provider request (tool-loop test `a_graph_runs_its_steps_without_asking_the_model_in_between`) |
| GRF-023 | Conforms | A Denied step hands back with `HandBack::Refused`, even with a branch that always holds (tool-loop test `a_graph_step_asks_like_a_call_and_a_refusal_hands_back`) |
| GRF-024 | Conforms | `{{NODE.output}}` is refused in arguments at save (runtime test `a_step_output_never_reaches_later_arguments_except_through_a_capture`); arguments are parsed and coerced as a model's |
| GRF-025 | Conforms | `graph::capture` (runtime test `captures_come_only_from_successful_steps_and_are_bounded`) |
| GRF-026 | Conforms | Steps are `ToolCall::steps` of the `graph_run` call; providers replay only the parent (tool-loop test checks the step is not replayed) |
| GRF-027 | Conforms | `graph_run::report` names where and why, lists the steps and quotes the last output with its injection marks (tool-loop test `denied_tools_unplanned_results_and_disabled_graphs_hand_back`) |
| GRF-028 | Conforms | Refused at save (`GraphError::Nested`) and treated as unavailable at run time |
| GRF-040 | Conforms | `put_graph_run` keeps 50 runs and the counts; a restart settles running ones as cancelled (store test `only_the_newest_runs_are_kept_and_a_restart_cancels_running_ones`); `graph_show` reports them |
| GRF-050 | Conforms | `graph_save`/`graph_delete` declare side effects and ask by default; `graph_list`/`graph_show` read |
| GRF-060 | Conforms | The Graphs page (`crates/ui/src/graphs.rs`, place `graphs`) lists graphs by owner with state, revision and run counts, opens each one's steps, branches and runs, and disables, enables and deletes (UI test `graphs_show_by_owner_with_their_steps_and_runs`, readable in light and dark); `agent206 graph list\|show\|save\|enable\|disable\|delete` |
| GRF-061 | Conforms | `ToolTrace` nests the steps, open while one waits, each with its own approval card from `thread.approvals` (UI test `a_graph_run_shows_its_steps_and_its_report`) |
| GRF-070 | Missing | Triggers do not name graphs yet |

## Path to conformance

Ordered so each step builds on the last and nothing is removed before its
replacement works. Each step is one or more pull requests.

1. **Agents and staffing** (AGT-001–AGT-012, AGT-030–AGT-034, AUTH-002):
   the agent type and files, functions with Manage and Operate, staffing records, and
   conversations attached to agents. Profiles keep working, read as agents.
2. **Prompt assembly and personality** (AGT-020–AGT-024, RUN-060, RUN-061):
   role and personality sections; stop reading `SOUL.md`/`IDENTITY.md` once
   import offers them as personality.
3. **Migration from profiles, teams and modes** (AGT-080–AGT-083): the reviewed
   migration, then the composer chooses an agent instead of a mode.
4. **Tickets** (TKT-001–TKT-024, TKT-040–TKT-042, TKT-090–TKT-097): the store,
   statuses, history, acceptance, board, trail, agent queues and CLI, migrating goals and work items
   (TKT-110–TKT-112).
5. **Inbox and automatic work** (AGT-040–AGT-044, TKT-070): agents start Ready
   tickets and are woken by events; the combined inbox.
6. **Agent ticket tools and routing** (TKT-050–TKT-062, AGT-050–AGT-053): the
   ticket tools, handoff, review and loop limits.
7. **Triggers** (TRG-001, TRG-040–TRG-041, TRG-070–TRG-073, TRG-100): jobs become
   triggers targeting agents, with the open-ticket action and ticket-event
   sources; watchers (TKT-080–TKT-082).
8. **Helpers** (RUN-050–RUN-059, GW-027, INV-011): rename subagent tools, helper
   models on the agent, borrowing limited to routes, and each helper's grant
   shown beside its parent's. Least-privilege spawning, helpers for every
   agent, titles, reports, parent control and the helper card in the
   parent's conversation (GW-027) are done.
9. **Per-agent credentials** (AUTH-080–AUTH-098, AGT-093, AGT-095): owners, agent
   lists and enable flags in the vault, agent identity on brokered requests,
   agent-generated keys, then leases and managers switching access.
10. **Many gateways in one client** (GW-020–GW-026): named connections, gateway
   in routes, combined inbox and Running page.
11. **Events between gateways** (FED-001–FED-033, TRG-050–TRG-051): pairing, the
    peer role, the outbox, remote tickets.
12. **Remaining gaps**: per-day budgets (AUTH-052, done), trigger jitter (TRG-013, done),
    pushed events (GW-008), HTTP MCP (INT-031, done), PDF and audio (RUN-071),
    backend ticket tools (INT-013), RustyClaw agent import (INT-102), business
    services, email and office documents (INT-120–INT-122).
13. **Environments** (ENV-001–ENV-041, decision D-15): environment records and
    keys in the main vault behind a new broker version, with the environment
    broker started on a private pipe (ENV-010–ENV-016, ENV-041); sealed gateway
    state, with an encrypted SQLite database and sealed profile files
    (ENV-001–ENV-007); unlock, inactivity lock and the main vault lock cascade
    (ENV-020–ENV-026); the CLI (ENV-040); then environment windows, band and
    unlock dialog (ENV-030–ENV-036), as Dioxus desktop windows (D-16).
14. **The application as agents see it** (APP-001–APP-033, decision D-17):
    places, `app_read`, `app_open`, `app_change` and `app_request`; requests
    kept until the user settles them, listed on their page and in the Inbox;
    reading Activity, files and agent definitions (done).
15. **Decision graphs** (GRF-001–GRF-070, decision D-22): storage, `graph_*`
    tools, the runner, the CLI and the app's Graphs page (done); then
    triggers that run a graph (GRF-070).
16. **Antigravity compatibility and extension-first capability expansion**
    (GW-009, GW-030–GW-035, RUN-005, AUTH-039, AUTH-042, INT-018–INT-019,
    INT-024–INT-027, INT-033–INT-035; decisions D-27–D-31): core gateway
    foundations (thread annotations, cursor-paginated `ListThreads`,
    policy-gated `DeleteThread`, `RunState::Cancelling`, pushed `Subscribe`,
    `ForkThread` / `/fork` & `/rewind`); opt-in Connect HTTP+JSON compatibility
    listener with loopback/HTTPS+TOTP/sealed-env/catalog-only guards, full
    multi-session ACP v1, headless NDJSON and optional `localharness`; bundled
    WASM extensions (`agent206.swarm`, `agent206.viewers`, `agent206.browser`
    over isolated CDP); Workspace Trust (Restricted Mode) and attenuating WASM
    lifecycle hooks; complete MCP client (standing SSE notifications,
    resources/prompts/sampling/elicitation, brokered OAuth 2.0 + PKCE) and
    sandboxed SEP-1865 MCP Apps.
