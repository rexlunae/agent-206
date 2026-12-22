# Conversations and runs

A conversation is a transcript with one agent. A run is one turn of the model
loop: the gateway sends the conversation to the agent's model, runs the tools
the model calls under policy, and repeats until the model answers without
calling tools, a budget ends it, or it is cancelled. Detailed behavior of the
current engine is in [run-engine.md](../run-engine.md).

## Conversations

- **RUN-001** A conversation MUST belong to one agent (AGT-006) and, unless it is
  outside any project (CON-003), to one project. It MAY belong to a ticket
  (TKT-020), a messenger chat (INT-070) or a parent run as a helper (RUN-050).
- **RUN-002** Conversations MUST only be appended to. Compaction adds a summary
  that later requests use in place of older messages; it MUST NOT delete them.
- **RUN-003** A conversation's messages MUST record their author: the user, the
  agent, a helper, a trigger (with its firing), a ticket event, or another
  gateway.
- **RUN-004** The user MUST be able to search all conversations' messages and to
  rename, pause, resume, cancel and compact a conversation.
- **RUN-005** The user MUST be able to fork or rewind a conversation (`/fork`,
  `/rewind`, `ForkThread`) up to a chosen message (inclusive, or the full
  transcript when omitted), creating a new branched conversation that copies
  messages up to that point, records its source conversation and branch-point
  message, and inherits the agent, project, model, mode and narrowed grants
  while keeping the source conversation strictly unmodified and append-only
  (RUN-002, D-31). A forked coding conversation MAY optionally attach to an
  isolated Git worktree under the user's project, confined under the same
  workspace rules.

## One run

- **RUN-010** A run MUST be started only by a user message, a ticket (AGT-041,
  AGT-042), a trigger (TRG-081) or a parent run for its helper (RUN-050), and
  only one run per conversation at a time.
- **RUN-011** The gateway MUST stream text and reasoning as they arrive and
  journal them while the reply is open, so every client sees the same reply.
- **RUN-012** Reasoning MUST be shown separately from the reply and MUST NOT be
  sent back to a model.
- **RUN-013** A model request that failed before any response arrived
  (connection, timeout, 408, 429, 5xx, 529) MUST be retried to the same model
  with backoff, visibly and cancellably. It MUST NOT fall back to another model.
- **RUN-014** The user MUST be able to steer a running run (a message joins at
  the next round), pause it before its next model round, and cancel it.
  Cancelling a run MUST cancel its helpers' runs.
- **RUN-015** A run MUST end `Complete`, `Cancelled` or `Failed` with a
  structured report, and its usage (provider-reported tokens and cost; unknown
  when not reported) MUST be recorded per request and summed per run.

## Tools

- **RUN-020** Tools MUST come from the native tool set, WASM extensions and MCP
  servers, named `<tool>`, `ext__<extension>__<tool>` and
  `mcp__<server>__<tool>`, each declaring the capabilities it uses and whether it
  changes things outside the conversation.
- **RUN-021** Each call MUST be decided at the moment it is made by AUTH-030 and,
  when the decision is Ask, wait for approval (AUTH-040).
- **RUN-022** The system prompt MUST name tools withheld only for want of a
  permission or grant, with the grants each needs, so the model can tell the
  user what would help.
- **RUN-023** Tool arguments MUST be repaired only where the repair keeps their
  meaning, converted to the declared scalar types, and refused when truncated.
  Repeated identical calls in one run MUST be pointed out to the model from the
  fifth.
- **RUN-024** Tool-call markup a model writes in reply text MUST be removed from
  the reply outside code.
- **RUN-025** A tool needing a capability that the agent's function ceiling or
  `capabilities` excludes MUST NOT be offered or named in the prompt, since no
  grant could enable it for that agent; only tools a grant could enable are
  named by RUN-022.

### Tool results

- **RUN-030** Before a tool result reaches the model or the stored conversation,
  the gateway MUST: shorten it by the output rules that match, recording the rule
  and original size; remove credential-shaped text, recording the kinds; remove
  Unicode tag characters; and mark text that addresses the model, recording the
  kinds.
- **RUN-031** Tool failures and refusals MUST reach the model as result text and
  clients as structured reports.

## Questions and plans

- **RUN-040** A model MAY ask the user a question with suggested answers and
  optional free text (`ask_user`). The run MUST wait for the answer, which only
  the user gives, bound to that conversation; cancelling, revoking or restarting
  expires it.
- **RUN-041** In a conversation driven by a messenger chat, `ask_user` MUST be
  denied by default, since the chat cannot show the question.
- **RUN-042** A model MAY keep a checklist plan on its conversation
  (`plan_update`), shown to the user. In a ticket conversation, the plan is the
  agent's working notes; the ticket's acceptance is the contract (TKT-040).
- **RUN-043** A model MAY read its own conversation's status (`session_status`):
  model and API-reported limits, permissions, budgets, usage, helpers and the
  gateway clock, and nothing of other conversations.

## Helpers

Helpers are short-lived conversations an agent starts inside its own run for
parallel or isolated work: searching, reading, trying an approach. They are
today's subagents, kept separate from tickets (decision D-05).

- **RUN-050** A helper MUST be a conversation whose parent is the run's
  conversation, of the same agent unless it borrows another agent's definition
  (RUN-053). It MUST NOT appear on the ticket board.
- **RUN-051** A helper's model MUST be one of its agent's `helper_models`; its
  capabilities MUST be the parent's ∩ the requested ∩ the borrowed agent's
  function ceiling and `capabilities`; its tool permissions and budgets MUST be
  bounded by every ancestor's at each decision.
- **RUN-052** Helpers MUST NOT start helpers unless the user allows it on the
  helper, a helper chain MUST be at most 3 deep, and at most 8 helpers of one
  conversation MAY run at once.
- **RUN-053** A run MAY start a helper borrowing another agent's role,
  personality, function and instructions, but only an agent in its routes
  (AGT-050). Borrowing MUST only narrow (RUN-051) and MUST NOT touch the
  borrowed agent's inbox or memory.
- **RUN-056** Starting a helper MUST name the capabilities and tools it needs
  (INV-011). Omitted means none: a helper MUST NOT receive the parent's
  capabilities or tool permissions by default. It gets the named ones,
  narrowed by RUN-051, each at the parent's permission or narrower.
- **RUN-057** The helper tool's description MUST tell the model to request the
  least the task needs, and clients MUST show, for each helper, what it was
  given beside what its parent held.
- **RUN-054** Helper tools (`helper_spawn`, `helper_send`, `helper_wait`,
  `helper_status`, `helper_cancel`, `helper_pause`, `helper_resume`,
  `helper_list`) MUST address only the calling conversation's direct helpers.
  Starting, steering, pausing, resuming and cancelling change things (default
  Ask).
- **RUN-058** Every agent, whatever its function, MUST be able to start helpers
  unless its own `capabilities` leave out SpawnAgent (D-18): SpawnAgent is in
  every function's ceiling and needs no grant. An agent without `helper_models`
  MUST offer its helpers its own model. Starting a helper MUST give it a title
  of at most 80 bytes saying what it is for, which clients show.
- **RUN-059** A helper MUST be able to report its status to the conversation
  that started it (`helper_report`: one line, optional detail and progress),
  without being named the tool (RUN-056). The latest report MUST be stored on
  the helper and shown to its parent by `helper_status`, `helper_list` and
  `helper_wait`, which MAY return as soon as a new report arrives. The parent
  MUST be able to steer (`helper_send`), pause, resume and cancel each helper;
  pausing holds the helper and its own helpers before their next model
  request.
- **RUN-055** Work a helper finds that needs an owner MUST be turned into a
  ticket by the parent agent with `ticket_create`; helpers themselves MUST NOT
  have ticket-creating tools.

## Context

- **RUN-060** Project instruction files (`AGENTS.md`, `CLAUDE.md`, `PROJECT.md`,
  `TOOLS.md`) MUST be read at the start of each run only when the agent may read
  the project, through the confined reader, at most 32 KiB each and 64 KiB in
  all, skipping duplicates, and recorded with their digests.
- **RUN-061** `USER.md`, `MEMORY.md`, `HEARTBEAT.md`, daily memory files,
  `SOUL.md` and `IDENTITY.md` MUST NOT be read into the prompt (AGT-024, AGT-062).
- **RUN-062** When the context nears the model's API-reported limit, the
  gateway MUST compact older messages into a visible summary, after offering
  the agent one chance to save notes to memory. Unknown limits MUST NOT be
  guessed; compaction then happens only on request.
- **RUN-063** Context used MUST be the last request's provider-reported input
  usage, never an estimate presented as fact.

## Attachments

- **RUN-070** A user message MAY carry up to 8 UTF-8 text documents (128 KiB
  combined with the message) and up to 4 PNG, JPEG, GIF or WebP images of 2 MiB
  each, sent only to models whose API reports image input.
- **RUN-071** PDF and audio attachments SHOULD be supported where a provider
  API accepts them, through format adapters; until then they MUST be refused
  with a structured reason.
- **RUN-072** The user MUST be able to attach files and folders on the
  gateway's computer by path (D-20): a relative path is in the conversation's
  project, `~` is the gateway's home directory. The gateway reads them when they
  are attached, not the client, so a browser or a remote client never handles
  their contents first.
- **RUN-073** An attached file MUST become a text document (UTF-8 without NUL)
  or, when its bytes are a PNG, JPEG, GIF or WebP image, a staged image under
  RUN-070's limits; anything else MUST be refused with a structured reason.
- **RUN-074** An attached folder MUST become one text document: its listing in
  path order, leaving out `.git` and what git ignores (the rules of the git work
  tree holding it, even above the project, never above the home directory), then the text of as many of
  its files as fit what the message leaves of RUN-070's 128 KiB, in path order.
  Each file left out (binary, image, too large, over the budget) MUST be marked
  as such in the listing, and a listing cut to fit MUST end saying so. The
  document MUST record its canonical path, how many files it includes and leaves
  out, and whether the listing was cut short. A folder whose listing heading
  does not fit MUST be refused.
- **RUN-074a** Credential-shaped text (the kinds tool results are cleaned of)
  MUST be removed from every text attachment before it is stored or sent,
  whether the gateway read it from a path or a client read it, and the
  attachment MUST record the kinds removed; clients MUST say so. A path's text
  MUST still fit its room after removal.
- **RUN-075** Attaching MUST refuse the gateway's state directory, the
  credential paths sandboxes hide and `/proc`, whatever symlink names them, and
  a folder that holds the home directory, the state directory or one of those
  paths.
- **RUN-076** Path completion offered to the composer MUST list only entries
  RUN-075 allows, MUST NOT list `.git`, and SHOULD hide dot entries unless the
  typed name starts with a dot.
- **RUN-077** The model MUST see each attached document under its kind and
  canonical path (`Attached file "…"`, `Attached folder "…"`), and clients MUST
  show attached folders apart from files, with what they include and leave out.
- **RUN-078** Attaching a folder outside the conversation's project MUST grant
  the conversation read access to it, as the user's own answer "this
  conversation" to a folder request would (FILE spec, D-19); attaching a single
  file MUST NOT grant anything, its parent included.

## Timing

- **RUN-080** The gateway MUST record, on each reply message, when its model
  request was sent, when its first text or reasoning arrived, when the
  response ended however it ended, and the output tokens its provider
  reported. Times are milliseconds since the Unix epoch by the gateway's clock.
- **RUN-081** The gateway MUST record when each tool call started running and
  when it ended. A call that never ran (denied, refused, skipped) records none.
- **RUN-082** While a run waits on a model response or a coding backend's run,
  the conversation MUST say when that request was sent, so clients can time the
  wait before any output arrives.
- **RUN-083** A user message that starts a run MUST record when the run was
  admitted and when it ended. Steered messages start no run and record none.
- **RUN-084** Clients MUST show each message's time (with its date when it is
  not today), a live elapsed time for the running step and the whole run, and
  "ran for" times on finished replies, tool calls and runs, taken from the
  gateway's record. Output speed MUST be the provider-reported output tokens
  over the time from first output to the end of the response; a speed shown
  while a reply streams MUST be marked as an estimate. A coding backend's run
  reports one token total over its tool use as well, so it shows no speed.

## Reasoning

- **RUN-090** The user MUST be able to choose, per conversation, a reasoning
  effort among those the selected model's API offers, or leave it automatic
  (the provider's own default). Choosing another model MUST clear it.
- **RUN-091** Effort choices MUST come from the provider's model listing:
  `supported_reasoning_efforts`, `effort.supported_levels` or
  `reasoning.supported_efforts` on an OpenAI-compatible API, and the effort
  capabilities on Anthropic's. OpenRouter's `reasoning` object with
  `supported_efforts: null` offers every level it maps, and one without the
  list offers none. When that object says reasoning is `mandatory`, `none`
  MUST NOT be offered, whatever the list says. A listing that says only that a model reasons (a
  `reasoning` entry in `supported_parameters` alone, or Gemini's `thinking`)
  MUST offer the levels that API documents for it: `low`, `medium` and `high`
  on an OpenAI-compatible API and on Gemini 2 models, `low` and `high` on
  later Gemini models. A model whose listing says neither offers no choice,
  and the gateway MUST refuse an effort its model does not offer.
- **RUN-092** The chosen effort MUST reach the model the way its API takes it:
  `reasoning_effort` on an OpenAI-compatible API, or `reasoning: {effort}`
  when its listing described reasoning as an object (OpenRouter);
  `output_config.effort` on Anthropic's; on Gemini, a thinking budget for
  Gemini 2 models (1024, 8192 or 24576 tokens for `low`, `medium`, `high`) and
  `thinkingLevel` otherwise, always asking for thought summaries, and its
  thought tokens MUST count as output for budgets and usage. A coding
  backend MUST pass the effort to its runtime. A conversation's effort that
  its model's current listing no longer offers (a Joshua model that was
  unloaded lists none) MUST be left out of the request or runtime call, not
  refused, so the provider's or runtime's own default applies.
- **RUN-093** Where a listing offers `none`, clients MUST show it as turning
  reasoning off, and `/effort off` MUST choose it unless the listing has its
  own `off`.
- **RUN-094** An agent MUST be able to name a default effort for its model
  (AGT-002 `effort`). A conversation that starts on that model, or moves to
  it when the agent's model changes, MUST start at that effort when the
  model's listing offers it and at the provider's default otherwise; a
  conversation that keeps its model keeps the effort it chose.
- **RUN-095** Joshua's model listing MUST report, for each loaded model,
  whether it reasons and the efforts that change what it does, from its chat
  template (`none` when thinking can be turned off, then the levels the
  template tells apart), so Joshua models get the same choice as hosted ones.

## Wire format

- **RUN-100** A model request to an OpenAI-compatible API, sent directly or
  through the vault broker to a loopback endpoint (a token-protected server,
  local or forwarded over SSH), MUST ask for a MessagePack reply through
  ordinary content negotiation: `Accept: application/msgpack,
  application/json;q=0.9` for a one-shot request and `Accept:
  application/msgpack, text/event-stream;q=0.9` for a stream. A server that
  does not offer MessagePack answers JSON or SSE as before. Brokered calls to
  hosted APIs do not negotiate: they gain nothing from it.
- **RUN-101** A reply MUST be decoded by the `Content-Type` it carries
  (`application/msgpack`, `application/x-msgpack` or
  `application/vnd.msgpack`), never by what was asked for; error bodies too.
- **RUN-102** A MessagePack stream MUST be read as concatenated MessagePack
  values, one per event, each the value that event's SSE `data` would hold
  as JSON, with OpenAI's terminal `[DONE]` as the string `"[DONE]"`. Values
  split across reads MUST be reassembled and decoded once, a single value
  MUST be bounded like an SSE event however the reads fall, and values completed before a malformed one MUST still be
  applied, as with SSE.
- **RUN-103** A request body MUST be sent as MessagePack only to an endpoint
  that answered in MessagePack earlier in the gateway's lifetime, and MUST be
  sent as JSON again once that endpoint answers in anything else.
- **RUN-104** When an endpoint refuses a MessagePack body as unreadable (HTTP
  415, 400 or 422) with an error that is not itself MessagePack (a server
  replaced by an older version), the gateway MUST send the same request once
  more as JSON, whatever other requests learned meanwhile, before reporting a
  failure. Every other failure, a rate limit included, MUST take the ordinary
  retry path, with the `Retry-After` its transport carries.
- **RUN-105** The vault broker MUST relay the negotiation of a brokered call
  (broker v41, `ProviderCall::msgpack`): it sends the `Accept` header and the
  body's MessagePack `Content-Type`, and reports whether the reply was
  MessagePack in `Reply::Provider` and `Reply::ProviderHead`, error replies
  included, though it still relays no error body. A gateway MUST NOT ask an
  older broker to negotiate, since it would label a MessagePack body as JSON.
