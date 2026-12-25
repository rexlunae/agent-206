# Integrations

Everything outside the gateway that agents work through. Each section states
the contract; the feature documents linked give the current detail.

## Model providers ([architecture.md](../architecture.md#provider-presets-and-optional-coding-backends))

- **INT-001** The application MUST ship a library of provider presets (identity,
  protocol, official endpoint, setup instructions) that enable nothing and grant
  nothing until the user adds an account. Users MUST be able to add, override and
  hide presets in TOML and in the shared Connections page, preserved across
  upgrades.
- **INT-002** Native adapters MUST cover OpenAI-compatible, Anthropic and Gemini
  APIs: catalogs (bounded pagination, source, retrieval time and expiry), streamed
  text, reasoning and tool calls.
- **INT-003** Provider credentials MUST be spent by the vault broker (AUTH-060).
- **INT-004** A provider routing or fallback policy, if added, MUST be explicit,
  user-configured and visible on each run; nothing MAY fall back silently
  (RUN-013).

## Coding backends ([coding-backends.md](../coding-backends.md))

- **INT-010** Codex (app-server) and Claude Agent (ACP) MAY be selected per agent
  as the engine that runs its Code-function conversations, separate from model
  providers.
- **INT-011** A backend MUST run per turn as an isolated child (AUTH-070) with a
  private home and cleared environment; it MUST NOT inherit the user's settings,
  hooks, plugins or credentials. A backend on an Agent 206 provider MUST reach
  only a loopback proxy that accepts the run's capability and the agent's model.
- **INT-012** A backend run MUST be bounded by the agent's grants on the
  project; its own approval logic MUST NOT be treated as the security boundary.
- **INT-013** Backend runs SHOULD receive the ticket brief, the agent's prompt
  (AGT-020) and the ticket tools through scoped MCP, so tickets work the same
  whichever engine runs the agent.

- **INT-014** ACP agents the user installed (Claude Code, Codex, Gemini CLI,
  Antigravity, Copilot CLI, Cline, OpenCode and others) MAY be configured as
  backends that run under their vendor's own sign-in (D-13), launched unmodified
  from their installation in ACP mode, with the application as the ACP client.
- **INT-015** An ACP agent's sign-in MUST complete in the vendor's own program and
  live in a private profile only that agent's sandbox mounts; the application
  MUST NOT read, copy, store or forward it, offer the vendor's login itself, or
  let one sign-in serve anyone but its owner. The vendor's terms for each bundled
  agent MUST be summarized in [acp-agents.md](../acp-agents.md).
- **INT-016** An ACP agent MUST reach only its listed vendor hosts, through a
  tunnel proxy that refuses every other destination, and every address that is
  not public, and reports what it refused; its permission requests MUST be
  decided by the agent's grants. Its sign-in program MUST run sandboxed, writing
  only the profile. A conversation bound to a messenger chat or delegated from
  another MUST NOT run on an ACP agent's sign-in.
- **INT-017** `agent206 acp` SHOULD let an ACP client such as an editor drive one
  conversation, streaming the reply and tool activity and forwarding approvals,
  within that conversation's grants.
- **INT-018** Complementing INT-017, `agent206 acp` MUST support full
  multi-session ACP v1 over stdio: `session/list`, `session/load`,
  `session/resume`, `session/fork` (RUN-005) and `session/close`; mode, model
  and configuration option updates bounded by the agent's permitted API-catalog
  models and grants (AUTH-003, INV-005); interactive elicitation; multimodal
  inputs within RUN-070 limits; and slash commands. Every action MUST execute
  through the gateway with tool calls decided under AUTH-030 and approvals
  forwarded without bypassing gateway policy (D-27).
- **INT-019** The CLI SHOULD provide a headless NDJSON mode (`stream-json` input
  and output, plus `--json-schema` structured output validation) backed by
  ordinary gateway commands and event streams. An optional
  `agent206 localharness` subcommand MAY bridge the documented Apache-2.0
  `antigravity.localharness` protocol (stdio 4-byte little-endian protobuf
  bootstrap and per-session-token-authenticated loopback WebSocket `protojson`
  events) to the gateway while preserving all gateway policy, vault and
  sealed-environment boundaries (ENV-007, D-27).

## Extensions ([plugin-api.md](../plugin-api.md))

- **INT-020** Most tools MUST be WASM extensions under ABI v2: a TOML manifest
  declaring tools, triggers, panels, capabilities and network hosts, validated
  before install; bundled extensions MUST follow the same grants as installed ones.
- **INT-021** Installed packages MUST be stored by SHA-256, verified on every
  load, arrive disabled with nothing granted, and be audited before install.
- **INT-022** Agents MAY prepare extension packages (`extension_propose`);
  installing, enabling and granting MUST be user operations.
- **INT-023** Extension UI MUST be typed panel descriptions rendered by trusted
  components, never HTML, script or CSS.
- **INT-024** Shared multi-agent coordination MUST ship as the bundled WASM
  extension `agent206.swarm` (D-28), providing named message boards with
  monotonic sequence cursors, bounded ring-buffer retention with explicit gap
  reporting, `@mention` filtering, member roster and task status tracking, and a
  typed overview panel (INT-023). It MUST use extension-private persisted state
  under standard grants (INT-020, AUTH-072) and require no workspace or network
  capabilities.
- **INT-025** Bounded read-only inspection of Jupyter notebooks (`.ipynb`,
  replacing binary or base64 image payloads with concise size markers),
  RFC-4180 tabular files (`.csv`, `.tsv`), and PDF documents (extracting
  metadata and text streams while honestly reporting encrypted, scanned or
  unsupported streams without fabricating text), together with a typed workspace
  documents panel (INT-023), MUST ship as the bundled WASM extension
  `agent206.viewers` under `ReadWorkspace` (INT-020, INT-122, D-28).
- **INT-026** Interactive browsing tools MUST ship as the bundled WASM extension
  `agent206.browser` calling a gateway-brokered, isolated CDP browser driver
  under the `Browser` capability (INT-082, AUTH-070, D-28). It MUST isolate
  browser profiles per boundary, permit vault credential injection only for an
  approved exact origin without exposing secret values to the extension or model
  (AUTH-060, INV-004), and halt on CAPTCHA, anti-bot or payment gates without
  attempting to bypass them.
- **INT-027** The WASM extension ABI MAY support lifecycle hooks (`PreToolUse`,
  `PostToolUse`, `RunStop`) declared in the extension manifest (INT-020, D-30).
  Hooks MUST arrive disabled by default until explicitly enabled by the user,
  execute under the same no-WASI bounded resource limits (AUTH-072), and return
  only an attenuating verdict (`Continue`, `Annotate`, `Ask` or `Deny`); the ABI
  MUST NOT define an `Allow` or grant-widening verdict (AUTH-042).

## MCP servers ([mcp.md](../mcp.md))

- **INT-030** User-configured stdio MCP servers MUST run under OS isolation
  (AUTH-070), be offered per staffing with the server's per-tool policy
  (default Ask), and have every call authorized by the gateway at call time.
- **INT-031** Streamable HTTP servers SHOULD be supported with credentials spent
  by the vault broker.
- **INT-032** `agent206 mcp THREAD` (the harness server) MUST expose only safe,
  scoped operations on one conversation.
- **INT-033** The gateway's MCP client MUST support standing `GET` SSE event
  streams for server-initiated notifications on Streamable HTTP servers
  (INT-031), MCP resources and prompts, and policy-gated server-initiated
  sampling and elicitation requests decided under the conversation's grants,
  permitted model set, budgets and user approval rules without granting
  authority to the MCP server (INV-002).
- **INT-034** Remote MCP servers requiring OAuth MUST use Authorization Code +
  PKCE with access and refresh tokens stored exclusively in the encrypted vault
  and spent or refreshed by the vault broker for the server's exact bound origin
  (AUTH-060, INV-004); tokens MUST NOT be stored in gateway settings, extension
  state or client storage.
- **INT-035** SEP-1865 MCP Apps (`ui://` resources from MCP servers) MUST render
  only inside a unique-origin, CSP-sandboxed iframe or isolated webview that
  communicates with the host over a narrow, validated `postMessage` bridge. An
  MCP App MUST NOT inject arbitrary HTML, JavaScript or CSS into privileged
  application chrome, read vault credentials, or invoke gateway commands outside
  user-authorized gateway policy (INV-004, preserving INT-023 for WASM extension
  panels).

## Skills ([skills.md](../skills.md))

- **INT-040** A skill MUST be instruction text and supporting files only, never
  code the gateway runs, and MUST NOT add permissions.
- **INT-041** A skill MUST be approved by the user pinned to its content digest;
  a change needs approval again. Project skills MUST be approved per project.
- **INT-042** An agent's `skills` MUST be offered to it on every run (AGT-020);
  other approved skills MUST be reachable through `skill_list` and `skill_info`.

## Memory

- **INT-050** Project memory MUST be `MEMORY.md` and `memory/**/*.md` in the
  project, searched (BM25), read in bounded ranges and appended to through the
  memory extension, under separate read and write grants, with each agent's
  private notes as in AGT-060.

## Messengers ([messengers.md](../messengers.md))

- **INT-060** Messengers (Telegram, Matrix, Discord, Slack, IRC, Signal, Beeper,
  send-only webhooks) MUST start disabled, allow no chat until the user lists it,
  require listed senders in groups, and have their credentials spent by the
  broker.
- **INT-061** Each messenger MUST resume from its saved position after a restart
  and answer each inbound message at most once.
- **INT-070** Each allowed chat MUST be bound to one agent, and its messages MUST
  go to that agent's conversation for the chat, as ordinary user turns. A chat is
  a conversation, not a trigger; the agent may open tickets from it.
- **INT-071** Posting to a chat or webhook (`send_message`, watchers, trigger
  delivery) MUST go through one outbox that re-checks the messenger and the
  chat at send time.

## Web

- **INT-080** `web_search` MUST use a search service the user added (Brave,
  Exa or a keyless SearXNG instance today), any key spent by the broker for the agent the call is for
  (AUTH-082), under the Web capability. Only the bundled web extension MAY
  ask the gateway to search.
- **INT-083** Searching the web and reading pages MUST be tools of the bundled
  web extension (`agent206.web`), enabled and granted Web when the gateway
  first starts, governed like every extension tool (AUTH-002, AUTH-030), so
  the user can deny or disable them. Every mode's ceiling MUST include Web, and
  every mode a conversation without an agent may choose MUST grant it by
  default (D-24).
- **INT-084** Downloading a page or file into the workspace MUST be a tool of
  the bundled web extension that needs Web and WriteWorkspace together, so it
  asks before it runs unless the user allows it (AUTH-030). The gateway MUST
  stream the body straight to the file through the same fetch guard
  (INT-081), bounded in size, and write it whole or not at all: a failed
  status, an oversized body or an interrupted transfer leaves the path as it
  was, and so is a partial (206) answer or a file still being saved when
  the call ends. An absolute path in the project or in a folder granted for
  writing MUST be accepted as for other file tools (FILE-040); a folder never
  stands in for Web. A capability a bundled extension newly declares on
  update MUST be granted as on a fresh install (the project owner's choice,
  2026-12-16), while one the user saw and withheld stays withheld and Web
  stays carried only by Network.
- **INT-081** Fetching pages MUST check every resolved address and redirect,
  pin the connection, and refuse non-public destinations (AUTH-071).
- **INT-082** Interactive browsing by agents, when built, MUST use an isolated
  browser profile and driver under the Browser capability, with vault injection
  only for an approved exact origin.

## Git and forges ([run-engine.md](../run-engine.md#pushing-git-branches-git_push))

- **INT-090** Git reads and writes MUST run in-process through gix with
  repository-configured programs disabled, hooks, signing and filters refused,
  under GitRead and GitWrite.
- **INT-091** Push and fetch MUST spend forge credentials or SSH keys through the
  broker for the bound remote only.
- **INT-092** Pull request tools MUST use a forge-neutral model with GitHub,
  GitLab and Gitea adapters.

## Setup, import and health

- **INT-100** Setup MUST cover choosing the gateway, creating and unlocking the
  vault, TOTP enrollment, pairing, and a first provider account, in the clients
  and the CLI.
- **INT-101** Imports (RustyClaw, Claude Code, Codex and others) MUST be reviewed
  per item before applying, MUST NOT import active grants, hooks,
  auto-approval, MCP commands or plugins implicitly, and MUST migrate
  credentials only through the broker.
- **INT-102** RustyClaw import MUST offer RustyClaw agents and swarms as agents
  (AGT-080, AGT-081) and its `SOUL.md`/`IDENTITY.md` as personality (AGT-024).
- **INT-103** `agent206 doctor` and the Health checks card MUST report typed
  findings without changing anything, and offer only repairs their own checks
  found, each confirmed by the user.

## Business services

- **INT-120** Services for non-coding work (accounting, CRM, email, calendars,
  advertising, storefronts, documents) MUST be reached through MCP servers or
  extensions, staffed per agent and project, with credentials spent by the
  broker under the vault's per-agent lists (AUTH-080). The gateway MUST NOT
  special-case any one service.
- **INT-121** Email SHOULD be supported as a messenger (receiving into an
  agent's conversation, sending through the outbox with the same allowlists
  and approvals as other messengers).
- **INT-122** Document formats common in business work (spreadsheets, PDF,
  word-processor files) SHOULD be readable and writable through extensions
  under ReadWorkspace and WriteWorkspace.

## Local inference

- **INT-110** Joshua MUST be managed as an owned child process, an SSH session
  or — for a local instance configured as embedded — the `joshua` library served
  in the gateway process, with explicit ownership (a deliberate Stop persists);
  Agent 206 MUST NOT stop or update services it did not start. An embedded
  instance has no binary to install or detect, cannot carry a vault-credentialed
  API token and does not support distributed workers. Readiness MUST mean a
  successful catalog fetch, not a running process.
- **INT-111** Every `joshua serve` option MUST be settable per instance in the
  app, described by Joshua's own option catalog (help, heading, kind, choices,
  defaults, the cargo feature it needs) rather than a copy kept in Agent 206.
  The options Agent 206 sets itself (model directory, address, API key, TLS,
  and the context window, device, expert placement, tool-call parser and
  workers, which have settings of their own) are not among them. An embedded
  and an external instance with the same settings MUST be given the same
  flags, and saving MUST refuse flags that cannot work: an embedded instance's
  are checked by Joshua's own parser, ignoring the gateway's environment, and
  so are an external instance's, except a flag the embedded build does not
  know (a newer daemon may) or a prerequisite the daemon may take from its
  own environment. LoRA adapters need a startup model, which a
  served model directory never has, so they are not offered; an embedded
  instance's isolated NPU plugin needs Joshua's helper executable to be
  found. A managed launch MUST NOT inherit the gateway's own Joshua startup
  model or TLS variables.
- **INT-112** The embedded engine MUST be built by default with every joshua
  backend that needs only a Rust toolchain: pull, TLS, distributed, Vulkan and
  SYCL always, Metal on macOS, and OpenCL elsewhere. CUDA needs `nvcc` at build
  time, so it MUST NOT be required by default on hosts without CUDA; builds
  with the NVIDIA toolkit opt in through Agent 206's `cuda` (or `gpu`) feature.
  No backend may link a vendor library: each is opened at run time, so the
  app's sandboxed helpers and workers (which run its own executable) start on
  any host, and a missing library means that backend is unavailable. Installs
  of an external joshua MUST build the toolchain-only features beside the
  chosen GPU backends. The app MUST show which features a build has and what
  each needs.
- **INT-113** An embedded instance MAY be served to outside tools on an
  address the user chooses, with only the route families the user picks
  (OpenAI, Anthropic, Ollama, llama.cpp, rerank, audio; status, model
  management and LoRA adapters are off unless chosen). Every request MUST
  present a key (`Authorization: Bearer` or `x-api-key`) that the vault broker
  compares with a credential the user bound to that listener's origin; the
  gateway MUST NOT hold the key's value, MUST strip key headers before Joshua
  sees the request, and MUST turn requests away (not let them through) when
  the key cannot be checked. Key checks MUST share a small fixed number of
  places across all callers, each refused key keeping its place through a
  delay, so guesses are bounded however many connections send them. A
  non-loopback address MUST be served over HTTPS. A wildcard listen address
  MUST name the hosts or addresses clients use; the generated certificate
  covers them, and the first is the advertised URL and the origin (normalized
  as the vault normalizes origins). The listener opens and closes with the
  instance, reopens at once on restart, and one that cannot open fails the
  start.
