# Implementation ledger

Agent 206 is a working first foundation. It is not yet a complete successor to
RustyClaw. This ledger prevents the UI, docs or future contributors from mistaking
implemented structure for finished agent execution or security parity.

## Current implementation

| Area | Available now | Remaining work |
| --- | --- | --- |
| Rust architecture | Small Rust workspace, typed shared commands, forbidden application unsafe, pinned dependencies | Further extraction as capabilities grow; measured build/runtime budgets |
| Desktop | Native macOS app bundle, the gpui app (below) or with `--webview` the shared fc-dioxus interface, automatic local gateway startup, shared lifecycle controls | Windows named pipes; Linux desktop packaging and hardware validation |
| Desktop on gpui | `agent206 desktop` (crates/desktop): the future-css designs, palettes, schemes and contrast through future-css-gpui; an icon rail with Inbox and Running counts and the gateway state in color; Home, Inbox, Chat (list with pins, groups, tags, stars, an archive and a filter over all of them; transcript with Markdown, reasoning and tool calls, copy and fork from any message; approvals, questions, folder and change requests answered in place; composer with a menu of providers beside one of the chosen provider's models, which are read again as it is switched to, mode and effort, stop; slash commands and `@` files completed with Tab), a conversation details dialog, one search over pages, conversations, what was said in them and everything there is to do (Ctrl+K/⌘K), a menu bar on macOS and a menu button elsewhere with the same entries and shortcuts, a sidebar and lists as wide as the user drags or arrows them (kept in the profile's `desktop.toml`), dialogs that start in their first field, take Enter and Escape and give the focus back, what is still to set up in a dialog of its own the first time, Projects (new projects with the system folder picker, or one over the gateway's folders when it is on another computer), a Work board (tickets by status or by holder, moved, assigned and handed off by dragging, each in a dialog to approve, edit, check off and comment; goals and work items with drag and drop, start and blockers; the reporting tree), Running (pause, resume, stop, plans and helpers), Activity, Agents (the list with its helper profiles and teams, each agent's page with what it holds, its projects and its credentials, forms for agents, access to a project, profiles and teams, conversations started from any of them, and agents made from old ones), Schedules (triggers and scheduled messages in one list by when they run next; each in a dialog with its history, run now, pause and remove; forms that add either and edit a trigger, with a calendar, days and a time zone, in words as they are filled in), Graphs (by owner, each drawn as a flow chart whose steps and runs open on a click, a run's way marked on it; turned off, edited as JSON, deleted), Extensions (the ones installed, each in a dialog with its permissions, tools, panels and audit; extensions an agent prepared or a file holds, installed after a look at what they ask for; skills approved as they are read; MCP servers added, connected and given a policy per tool), Downloads (started, followed and cancelled), Memory (a project's notes, rendered or as written, found by their words, and a note added), Files & git (a project's folders as a tree, a file highlighted or rendered, and what changed by where it is, in one column or side by side), messenger notices from a ticket, an agent or a project, and Settings pages for General (what new conversations start with, each mode's instructions and permissions), Appearance, Gateway (start, restart, restart when idle, stop; the profile's gateways added, switched between, made the default and removed; health checks with their repairs), Providers (model accounts from presets with their models and balance, web search services, coding agents), Joshua (model servers here, over SSH or inside the gateway, started, stopped and set up with every `joshua serve` option; models found and downloaded from a model hub; Joshua installed or updated with the build features chosen), Messengers (accounts on each service, how they stand, who waits to be let in, allowed chats and senders, test messages), Commands & git (folders granted outside projects, trusted projects, program folders, git accounts) and Vault & security (setup, unlock, two-factor sign-in, credentials with where they may go, their rules and the agents that hold them, broker-held import, sealed environments made, changed, locked, deleted and opened in windows of their own), where every form that needs a key picks or adds one in the vault; a dialog that sets up the first gateway, here or over SSH once its host key was compared; what waits and what runs on the profile's other gateways beside this one's in the Inbox and on Running, tickets for the user and what agents ask to lend each other in the Inbox too; updates as the gateway pushes them; a credential's value shown for a minute, its owner and its leases; a manager's team and starter agents; a helper or a team started from a conversation; paired gateways; settings of RustyClaw, Claude Code or Codex imported in a dialog that shows what is added and what stays behind; headless tests open every page, check text contrast in every theme, and click, type and drag through chat, projects, tickets, goals, work items, agents, profiles, teams, triggers, scheduled messages, graphs, extensions, skills, MCP servers, downloads, notes, files, changes, messenger notices, gateways, their setup and health checks, the vault, providers, defaults, messengers, Joshua, imports, folders, trust and git accounts, checking the commands sent; tried by hand on Linux against a local gateway with a stand-in model server (chat, projects, tickets, goals, work items, organizing conversations, making an agent, files and changes of a copy of this repository, the vault and its broker), not yet on macOS or with a real provider | Signing in to MCP servers, MCP Apps and tickets to paired gateways, once the gateway has them; macOS and Windows tried by hand |
| Gateway lifecycle | Shared Gateway page and controller, status and compile-time build ID from the actual process, outdated-build prompt in GUI and CLI, start/stop/restart (graceful drain-until-idle or immediate)/cancel-restart/reconnect, durable deliberate-stop marker, cleanup before acknowledgement, bounded control receipts; web uses an authenticated user-only binary endpoint | Remote SSH acceptance, stronger cross-process lifecycle coordination, encrypted enrollment and authentication; running is not security readiness |
| Initial setup/import | Shared Get started and Security use gateway/broker state for setup. Settings import has isolated source reading, per-item GUI/CLI review/apply, source/target guards and explicit receipt partial results. Broker-held password-vault review/apply/cancel is available in Security and `vault import FILE [--apply]`, with native/encrypted requests, password/TOTP checks, source identity guards, no overwrite and private receipts. The older setup import delegates its vault category to the same broker operations. Other grants/hooks/plugins stay inactive; credentials never pass through gateway settings | Native desktop/TUI interaction; remote SSH vault controls; key files; conversations/instructions/memory; rollback; other reviewed adapters |
| Messengers | Telegram through the Bot API, Matrix through a homeserver's client API (no end-to-end encryption; never sends to an encrypted room) Discord through a Gateway WebSocket the vault broker opens and identifies, Slack through Socket Mode the broker opens (broker v8), IRC over TLS with SASL sign-in performed by the broker (broker v9; senders are services accounts), Signal through a signal-cli daemon the user runs on a local socket (it keeps the account keys; senders are ACIs), and Beeper Desktop's local API (WhatsApp, iMessage, Google Chat and other networks Beeper connects, answered as the user; chat list polled, only allowed chats read), run by the gateway; send-only webhook messengers (Slack, Discord, Google Chat, Teams or JSON text) that models post to with the native `send_message` tool, approved call by call, as they can to allowed chats of Telegram, Matrix, Discord, Slack, IRC, Signal and Beeper messengers (IRC and Signal through the running session), whose whole URL only the broker holds and sends to on its bound origin (broker v12) while it is paired with an unlocked vault; the broker spends the bot or access token, or the IRC account password, for the bound origin only; entries start disabled and allow no chat, and groups need listed senders; refused chats and senders, account and structured failures are in the status; Telegram and Matrix save their reading position in gateway state and resume it after a restart, answering each message at most once; allowed chats get one thread each and ordinary `Send` turns; `messenger` CLI, TOML settings, a shared desktop/web/TUI Messengers page, user test sends (`messenger test`, Send test message on a webhook card, Send test beside a connected messenger's allowed chat) and RustyClaw import; tested against a stand-in Bot API, a stand-in homeserver and a stand-in Discord API and Gateway a stand-in Slack Web API and Socket Mode, a stand-in IRC server with a real broker, a stand-in signal-cli daemon and a stand-in Beeper Desktop with a real broker, a stand-in webhook and a stand-in Bot API with a real broker through the gateway's native tool loop (deny, approve, a chat not allowed, disconnect), and through the gateway's settings API (docs/messengers.md) | Messengers page render-tested only (not clicked through in a running app), other services, Discord session resume, attachments, Beeper positions across restarts (it answers nothing sent while the gateway was stopped), Matrix encryption, IRC networks without `account-tag`, not tested against the real Telegram, Matrix, Discord or Slack services, a real IRC network, a real signal-cli, a real Beeper Desktop or real webhooks |
| CLI | Headless build, system status, nested gateway lifecycle/status, setup (gateway, vault, TOTP, pairing and a provider account with its key in the vault; the provider step is tested through the real binary without a key, since the key prompt needs a terminal), doctor, import (RustyClaw; scoped Claude Code settings; Codex model providers), messengers, chat (plus headless NDJSON `--input-format stream-json` / `--output-format stream-json` and `--json-schema` validation, `INT-019`, tested through the real binary), trust (`trust list\|allow\|restrict`, `AUTH-039`), projects, settings, catalog refresh, downloads, text documents, Git status, vault, multi-session ACP v1 (`agent206 acp`, `INT-017`/`INT-018`), MCP, optional `localharness [--stdio \| --ws-loopback [ADDR]]` `protojson` SDK bridge (`INT-019`), renderer entry points (`web --compat-antigravity` opt-in Connect HTTP+JSON listener, `GW-030`–`GW-035`) and ui alias | Full RustyClaw-compatible command families in docs/cli.md; CLI `fork` / `/fork` / `/rewind` commands (`RUN-005`); binary protobuf bootstrap framing for `localharness --stdio`; more import adapters and remaining parity |
| Gateway setup | Clients connect only after first-time setup (the desktop, TUI and web setup screen or `gateway setup`) saves a local or SSH target in `connection.toml`, the profile's default; `gateway setup --name` adds named gateways beside it, chosen per command with `--gateway NAME`; unknown SSH hosts require fingerprint confirmation into the profile's own known_hosts; changed keys are refused; typed `ConnectionError`s are traced and shown; the web bridge's setup endpoint is tested for bearer checks, unsafe endpoints and damaged saved setups, and web SSH setup was checked in headless Chromium against a local OpenSSH server | Gateway enrollment (vault/TOTP) is a separate gate; the web bridge's sign-in for other devices is single-user (the vault owner's authenticator), with in-memory sessions |
| Web access from other devices | Opt-in `agent206 web --listen ADDR --name HOST…`: HTTPS only (rustls), a generated self-signed certificate per name set kept in the profile with its fingerprint printed, or the user's PEM files; requests for unlisted hosts or other origins are refused; browsers sign in with a code from the vault's enrolled authenticator, checked by the broker (throttle, one-use codes, unlocked vault only); 12-hour in-memory sessions, at most 32, ended by sign-out or restart. Opt-in `agent206 web --compat-antigravity` mounts the `a206-antigravity-compat` Connect HTTP+JSON listener (`GW-030`–`GW-035`, `GET /healthz`, unary `product.v1.ConversationService`, read-only `exa.language_server_pb.LanguageServerService` with 5-byte Connect framing for `GetSidecarLogs`), enforcing exact `Host`, `Origin`, `Content-Type`, constant-time loopback CSRF/bearer or off-loopback HTTPS + TOTP session auth, sealed-environment refusal (`failed_precondition`) and live API-catalog-only model resolution. Tested: host/origin/session checks, sign-in against a real broker with an enrolled authenticator (wrong, replayed and locked cases), certificate reuse and renewal, full compat API & web bridge integration suites; checked in headless Chromium over HTTPS (sign-in, gateway setup, reload, sign-out) | Certificate rotation without restart, ACME, per-device session list, multiple users, `CheckInbound` API-key auth option and shell compat token injection (`GW-033`/`GW-034`) |
| SSH | Ordinary OpenSSH, strict host verification, configured identities, keepalives, remote stdio bridge |  remote installers/updaters, remote acceptance test |
| Wire protocol | Versioned bounded MessagePack, fragmented/coalesced reads, strict decode, durable request receipts, thread annotations (`UpdateThreadAnnotations`), SQLite cursor-paginated lightweight `ListThreads`, user-only policy-gated `DeleteThread`, `RunState::Cancelling`, `ForkThread` (`RUN-005`) and server-push `Subscribe`/`Unsubscribe` from durable cursors with replay and resync (`GW-009`, tested end-to-end across store, gateway and client transport) | Negotiated feature sets; UI clients switching from 2 s polling to `Client::subscribe` (`GW-008`); `/fork` & `/rewind` UI/CLI/slash controls and optional Git worktrees (`RUN-005`) |
| Health checks | `agent206 doctor` (text or `--toml`) and the Gateway page's Health checks card share typed findings from `a206_core::doctor`, gathered by `a206_runtime::doctor`; the web client runs the same checks on its bridge (`/api/health`, bearer-gated, for the gateway the bridge uses): profile privacy, gateway setup and process, vault broker/lock/TOTP, gateway vault pairing (reported by the gateway, checked only while unlocked), each provider's credential against the broker's destination rule and its API catalog age; nothing is started or changed; unknown stays unknown; evaluation unit-tested, the CLI tested through the real binary, the bridge route tested in the runtime crate and the web card clicked through in Chromium. `doctor --repair [--yes]` asks before each shared repair (`a206_core::doctor::Repair`): clearing group/other permission bits on the profile and local vault file/directory, refusing symbolic links, and refreshing a missing or stale model list through the gateway when the credential is usable; unit-tested and tested through the real binary (declined prompt, narrowed mode, failed refresh reported with its cause). The Health checks card offers each repair as a button: a model-list refresh is the Connections page's gateway command, and a permission repair is made by the desktop/TUI client, or on the web by the bridge (`/api/repair`, bearer-gated), which makes only a repair its own checks offer at that moment; the bridge route is tested in the runtime crate, and the profile-permission repair was clicked through in a release-web browser on a disposable profile (755 to 700, refreshed result, stale-offer refusal with an error reference, rerun/reload persistence and gateway remaining stopped). Browser vault-file and directory permission repairs also passed with unchanged encrypted bytes, including a substituted-symlink refusal that left its target unchanged. A credentialless loopback API passed browser model-list repair: HTTP 503 surfaced with an error reference, manual retry recovered two API-generated models, and reload retained them while missing limits and balance stayed not reported. Credentialed model-list repair and native/TUI repair interaction remain unverified | Remote-host broker checks (run doctor on that host) |
| Errors/diagnostics | Per-module `thiserror` enums with source chains and explicit kinds up to each handling point (gateway validation, conflicts and missing resources are classified, tested for gateway replies); structured `ErrorReport` (kind, message, causes) in replies, lifecycle reports, downloads and failed runs, compatible with message-only payloads; `tracing` events in gateway, controller and clients; desktop/TUI error notices with expandable causes; CLI prints the full chain; URL redaction in transport errors; `let _ =` discards denied by clippy | Typed errors in the app binary below its top level, localized messages, error telemetry/export, retry guidance per kind |
| Persistence | One gateway writer, SQLite WAL snapshots/journal, revision checks, restart recovery, explicit replay gaps | Paginated/archived history, migration tooling; current snapshot is bounded below 4 MiB |
| Activity | Activity page (desktop, web, TUI) and `agent206 activity` over the gateway's event journal: notable events newest first in pages of up to 100, including conversations started and renamed and how each reply ended, without conversation or download progress notices, refreshed as new events arrive, each linked to its conversation or page (gateway paging test, CLI test against a real gateway, render and merge tests) | Events say that something changed, not what (a rename keeps no earlier title); no filtering or search; logs and usage analytics views |
| Chat | API-discovered model selection, native/compatible text generation, cancellation, persisted text attachments (8 files/128 KiB), image attachments for native providers (up to 4 PNG/JPEG/GIF/WebP images of 2 MiB per message, stored by digest outside the snapshot, sent in each protocol's form newest first within the broker's request bound, refused when the models API reports no image input; the answered message's images also go to Codex as data URLs and to Claude Agent as ACP image blocks when the adapter advertises image prompts; composer staging, message previews and `chat --image`), files and folders on the gateway's computer attached by path (`AttachPaths`: composer `@` completion and `/attach`, and on a desktop beside its gateway a folder picker and drop by path; folders as a git-ignore-aware listing plus the text that fits 128 KiB, protected paths refused; runtime unit and gateway tests, composer pieces unit-tested, not clicked through in a running app; a folder attached outside the project gives the conversation read access to it, RUN-078), API-advertised reasoning effort; streamed text from external backends and from native OpenAI-compatible, Anthropic and Gemini SSE replies (direct and through the vault broker's bounded stream frames), published to the event journal while the reply is open; reasoning streamed by OpenAI-compatible servers (`reasoning_content`/`reasoning`), Anthropic (`thinking_delta`) and Gemini thinking models (thought summaries, requested only for models the API reports as thinking) journaled beside the reply, shown collapsed above it, kept to 128 KiB with the cut marked, and never sent back to a model; malformed, truncated and in-stream provider errors are typed and leave the run Failed with partial text; a request that failed before any response arrived (connection, timeout, 408/429/5xx/529) is retried to the same model with backoff, shown on the activity line and cancellable (runtime and broker tests against local mock APIs and a real broker; not tested against real vendor APIs); replies, reasoning and summaries rendered as Markdown (CommonMark plus tables, strikethrough and task lists) with fc-dioxus prose, highlighted code blocks and tables, never as HTML: raw HTML shows as text, only http(s)/mailto links follow, images are not fetched (SSR tests, readable-text check in Chrome); messages split into parts with author avatar, local send time, a streaming state on the reply being written and a copy action | PDF/audio attachments, Anthropic summarized thinking (current Anthropic models stream no thinking text by default), an idle (rather than total 180 s) stream timeout |
| Providers/models | Configurable hosted, local and custom preset library with GUI editing and TOML overrides; compatible, Anthropic and Gemini text APIs; bounded catalog pagination, provenance/expiry and refresh; unknown facts remain unknown. Desktop/web connection drafts can select an enabled vault credential bound to the exact origin or add a key through the authenticated vault panel, then save the connection separately; broker/provider integration and form rendering tested | Provider key setup not yet interaction-tested in desktop or browser; TUI/remote SSH vault controls unavailable; accounting integrations and real vendor acceptance; model facts stay API-only |
| Coding-agent backends | Optional Codex app-server and Claude Agent ACP client adapters; full multi-session ACP v1 server (`agent206 acp`, `INT-017`/`INT-018`: `session/list\|load\|resume\|fork\|close`, pinned single-thread mode, `set_mode`/`set_model`/`set_config_option`, slash commands, multimodal images within RUN-070 bounds, form-mode `elicitation/create` for `ask_user`, and gateway-enforced approvals); ACP agents the user installed (presets for Claude Code, Codex, Gemini CLI, Antigravity, Copilot CLI, Cline and OpenCode) under their vendor's own sign-in, kept in a private profile Agent 206 never reads and set up with `backend login`, reaching only their vendor hosts through a `CONNECT` tunnel proxy, with permission requests decided by the conversation's grants (docs/acp-agents.md); per-thread selection/grants, macOS (Seatbelt) and Linux (bubblewrap namespaces + Landlock, loopback-only proxy relay) OS isolation, the user's program directories when the backend opts in and the conversation grants commands, restricted model proxy, streamed text, operation summaries, bounded I/O, cancellation/process-group teardown; exercised with independent mock peer executables | Authenticated broker integration, real vendor-runtime acceptance (including each ACP agent's sign-in and hosts; macOS Keychain sign-ins inside Seatbelt untried), ACP permission requests shown to the user, Windows isolation, installation/updating, session resume, interactive approvals and external subagent policy; runtimes are not bundled |
| Native tool loop | Gateway-owned run engine (`runtime/src/gateway/run.rs`, see docs/run-engine.md): streamed tool calls parsed for OpenAI-compatible, Anthropic and Gemini (incremental argument deltas, Gemini thought signatures returned); meaning-preserving argument repair, exact conversion of scalar arguments to their declared schema types and in-response de-duplication, with a run's fifth consecutive identical call and later ones noted to the model and shown in the trace, truncated arguments refused; tool-call markup a model writes as reply text removed while streaming (outside code); per-tool Allow/Ask/Deny (unset = the tool's default: Allow if it only reads, Ask if it changes something) combined with the host's policy, every ancestor's setting and the grants of the conversation and every ancestor, re-checked for each call, with a running call or pending approval stopped when that authority is withdrawn; Ask publishes a journaled approval request answered only by `ResolveApproval` with the call's argument digest, single-use and expired on cancel or restart; per-conversation round/tool-call budgets, each bounded by every ancestor's; recorded arguments and outputs bounded by the remaining conversation storage; last-request usage for context kept apart from summed run usage for cost; cancellation during streaming, a tool call or an approval wait; tool failures and refusals reach the model as result text and clients as `ErrorReport`s; desktop/TUI tool traces, approval cards and per-tool permission selects; CLI `tools` and `approvals`; a native `ask_user` tool whose questions (suggested answers, optional free text) wait for `AnswerPrompt` from the conversation's question card or `agent206 prompts`, bound to the asking conversation, expired on cancel, revoke or restart; a native `plan_update` checklist kept on the conversation, shown as a plan card and by `agent206 plan`; a native `session_status` tool reporting the conversation's own model and API-reported limits, permissions, per-response limits, provider-reported usage alone and with subagents, subagent states and the gateway clock, reading no other conversation; observable gateway download and Hub discovery tools (`download_start`, `download_list`, `download_cancel`, `hub_search_models`, `hub_list_model_files`, `hub_download_model`, `runtime/src/download_tool.rs` via `DownloadsDesk`) with SSRF protection, atomic `.part` staging, optional SHA-256 verification and publish-time folder-grant re-checks (mutating tools ask per call); tool results shortened before the model sees them by shipped and user TOML output rules (git, cargo, npm, ls; see docs/output-rules.md), with the rule and original size recorded on the call and shown in its trace; credential-shaped text (API keys, forge and messenger tokens, private keys, bearer tokens, JWTs, URL passwords) removed from every tool result before the model or the stored conversation sees it, with the kinds recorded and shown (`leak-scan`); text in tool results addressing the model (instruction override, role reassignment, chat-template markers, prompt or credential requests, tool-call markup) marked for the model as tool data and shown in the trace, with invisible Unicode tag characters removed (`injection-scan`, advisory); Native execute_command offered on Linux and macOS with sandbox isolation and approval, with conversation-owned background sessions, optionally on a pseudo-terminal, with user-chosen read-only program directories, followed by `process` (terminal sessions resizable) and fed by approved `process_write` text and terminal keys (tested through the real sandbox on Linux and macOS CI); WASM extension tools offered by default as `ext__<extension>__<tool>` once the user enables and grants the extension, asking per call until permitted when they declare a capability that changes things; MCP server tools offered by default as `mcp__<server>__<tool>` for enabled servers the conversation's scope covers, with the server's per-tool policy (Ask by default) as host policy and every call authorized again by the gateway's MCP call path, and a running call or pending approval stopped when the user disconnects, disables or changes the server (runtime tests against local mock APIs with a test-only tool host, and with the bundled workspace extension through the real worker: permit/approve/run, argument errors, capability ceiling, disabled extension, cancellation killing the worker, which is confined on Linux; with the Rust MCP fixture served in process and attached through a test-only hook: deny by default, Ask → approve → result, server Deny capping Allow, missing capability, unavailable server, tool-reported errors, withdrawal stopping a running call or approval, cancellation reaching the server; UI render tests of traces) | Native-run tests do not launch an MCP server through its sandbox (that path is tested in `a206-mcp` alone); the bundled extension's tools read, list, search and (with a separate write grant) write and edit workspace files; approval card interaction and the permission panel are not render-tested; the question card is render-tested but not clicked through in a running app; output rules are edited as files only, with no GUI or CLI listing; credential removal matches by shape only and does not scan instruction files, attachments or outbound requests; injection marking matches phrases only and does not scan user or messenger messages; Anthropic thinking blocks are not replayed with tool results; no real vendor acceptance |
| Web search | Implemented and tested: `web_search` in the bundled `agent206.web` extension over Brave Search, Exa or keyless SearXNG services the user adds (Connections page, `agent206 search-services`, TOML settings), key held by the vault broker and attached for the bound origin only (Brave's header since broker v15), needs the conversation's Web grant (every mode's default, D-24) and runs unless the user denies it; options the chosen service lacks are refused; results bounded and passed through the usual credential redaction and injection scan; tested against stand-in Brave, Exa and SearXNG services through a real broker, the real extension worker and the native tool loop, settings validation and the Connections section render-tested (docs/run-engine.md) | Not tried against the real Brave or Exa APIs or a real SearXNG instance; other search services; Connections section not clicked through in a running app |
| Usage/context | Compact composer widgets for last-request context used/limit, reported response cost, API prices and reported account/token balances; they open the conversation's details dialog; usage clears when model selection changes; conversation totals over every run, alone and with subagents (sums of reported figures, cost per provider, exact only when nothing went unreported or unfinished), in the details dialog and `agent206 usage` | Richer history graphs and provider currency semantics; totals across conversations or providers |
| Context management (native runs) | Implemented and tested: automatic compaction when the last request's reported input tokens exceed 75% of the API-reported context limit (never with an unknown limit), automatic recovery from a provider's pre-stream context-length refusal (HTTP 400/413 with code `context_length_exceeded`, `prompt_too_long` or `exceed_context_size_error`: compact and retry the round once) when the history is compactable, a transcript sized from the model's context window in bytes so the summary request fits whatever tokenizer it uses when the limit is known, user-triggered `CompactThread` (context popover, `agent206 compact`), summaries stored as visible typed history items while the original messages stay in the thread, cutting between the rounds of a long turn (keeping its request and last two rounds) when no earlier turn is left to summarize; project instruction files (`AGENTS.md`, `CLAUDE.md`, `PROJECT.md`, `TOOLS.md`; `SOUL.md`/`IDENTITY.md` are listed as not read and offered as an agent's personality) loaded only with `ReadWorkspace`, cap-std scoped and size-bounded, with per-file provenance; for Plan/Code/Review the Literate AI development process (`docs/development-process.md`) chosen by project markers; a pre-compaction memory flush round, offered once per summary when the conversation may call `memory_save` and the round budget leaves room to answer (runtime tests against scripted OpenAI/Anthropic/Gemini streams: threshold, unknown limit, refusal recovery, manual, cancellation, summary failure, tool pairs, a cut inside one long turn, grants/ancestors, symlinks, limits, flush offered once, denied save, round budget) | No flush before a manual compaction; a single round larger than the window is not reduced by the threshold rule (only by a context-length refusal); compaction does not free conversation storage; context popover is not render-tested; no real vendor acceptance |
| Project memory UI | Shared page and project-card deep link for searching and reading `MEMORY.md` and `memory/**/*.md`, plus appending notes under `memory/` through the bundled extension's user-granted tools; separate read/write grants remain visible and enforced by the gateway; the gpui desktop app lists every note and searches as you type | Listing notes in the web client; editing or replacing existing notes; native desktop interaction acceptance |
| Modes | Chat, Plan, Code, Review, Research; editable system prompts; mode ceilings | Mode-specific run engines, tools and approval UX |
| Projects/subagents | Project coordinator conversations; a new project's folder is chosen with the system folder picker (desktop window, local gateway) or a picker over the gateway's folders (`ListFolders`/`CreateFolder`, protected folders left out) and is made when missing (runtime tests; dialog flow tested against stand-in gateway answers; the system picker not yet tried on a real desktop); parent-linked delegated threads, explicit model allowlists, narrowed grants, revocation checks; experimental `subagent_*` tools let a native run start, message, wait on and cancel its own subagents within those limits, and cancelling a run cancels its subagents; `Steer` adds the user's or a parent's message to a running native run, read between rounds and answered before it ends (native run tests with a scripted provider; composer rendering only); `PauseRun`/`ResumeRun` hold a native run and its subagents before their next round (native run tests; composer status and palette unit tests); a Running page and `agent206 running` list every running response with its subagents and what waits on the user (rendered-page and CLI listing tests); an Inbox page (`ui/src/inbox.rs`, counted in the sidebar) answers every pending tool approval and `ask_user` question from all conversations and subagents in place, oldest first, with the same cards as the conversation, and offers nothing while the gateway is offline (rendered-page tests); conversation details show where a conversation was delegated from and its subagent tree with each one's state (rendered-page tests); optional per-run token budgets bounded along the delegation chain (scripted provider tests); user-written agent profiles (TOML) that a subagent can start from, which only narrow its mode, model and capabilities and add instructions; create/edit forms on the Agents page use gateway validation, protected writes and digest-guarded updates (runtime tests cover create, update, conflict, invalid drafts, bounds and symlink refusal; UI package tests pass, editors not clicked through); user-written agent teams that start a coordinator subagent which may delegate only to the team's member profiles; create/edit forms require usable profile references and digest-guarded gateway writes (runtime tests cover create, update, conflict and missing/oversized member sets; UI package tests pass, editors not clicked through); project Work board supports nested goals and work items, manual statuses/blockers, profile/team assignment and delegated starts linked to the project coordinator (gateway validation/start tests, route-render test, CLI build; page not interaction-tested, docs/paperclip-operations.md); gateway tickets (docs/spec/tickets.md) with keys, acceptance criteria checked with evidence, statuses with waiting reasons and automatic return to Ready, append-only history, trails and per-agent queues, kept in their own tables and read in pages, through typed commands and `agent206 ticket`/`agent queue` (runtime command tests, CLI parse/print tests; the desktop and web app show each agent's queue on its page, and the Work board shows a project's tickets by status and in motion by holder, each opening in a dialog with its trail between holders, brief, acceptance criteria and recent history, where the user hands it on, changes its priority or status and comments (UI tests against stand-in gateway answers, readable-text check with the dialog open; not clicked through in a running app); nothing starts work on a ticket yet, goals and work items not migrated); ticket watchers post a ticket's, an agent's or a project's closes, waits on the user, failures and review requests to a webhook or messenger chat through the outbox, recording each delivery on the history entry (store tests, webhook and failed-run tests; CLI only, not shown in the app yet); gateway agents on the Agents page (desktop and web): a list, a page per agent with its queue, the projects it is staffed on and its definition, a step-by-step create and edit dialog, Disable/Enable and Delete, and staffing dialogs that grant only within the agent's ceiling (UI tests against stand-in gateway answers, readable-text and narrow-window checks in Chrome; not clicked through in a running app) | Cross-project/company goals, automated status changes, approval queues and autonomous task planning |
| Decision graphs | Experimental: agents save procedures as graphs (`graph_save`/`graph_list`/`graph_show`/`graph_delete`) and `graph_run` walks them in the native run engine with no model request between steps, every step decided as a live call (grants, Ask approvals bound to its arguments, budgets, redaction, output rules), refusals and unplanned results handing back to the model; graphs live in the gateway database per agent, project or gateway with their last 50 runs; `agent206 graph` lists, shows, saves, enables, disables and deletes them; steps show nested under the call in a conversation, and the Graphs page lists graphs by owner with their steps and runs and disables, enables or deletes them (tool-loop tests against scripted providers, store and UI render tests; docs/spec/graphs.md) | Triggers cannot run graphs; Codex/ACP backends do not run graphs; no real-model acceptance |
| Scheduled messages | Experimental: at/every/cron jobs (seconds, IANA zones) that send a message to a conversation under its current grants; one catch-up run after downtime, pause/resume/run now/remove through gateway commands, `agent206 schedule` and the Schedules page; native runs add jobs to their own conversation only with per-call approval; heartbeat checks send the project's `HEARTBEAT.md` under the conversation's grants and record `HEARTBEAT_OK` replies as quiet (scripted provider test); trigger checks ask an enabled extension's declared trigger whether it fired, under the user's grant to the extension and the conversation's grant, and send its report (untrusted text, credentials removed) only when it did, with bundled `file_changed` and `page_changed` triggers (tested through the real extension worker); each job keeps its latest 50 runs with their outcomes and end times (Schedules page, `agent206 schedule runs`); the user can have each completed run's reply posted to a webhook or allowed messenger chat, with each post's result recorded (webhook stand-in test through the vault broker); tested as pure due-time functions, gateway commands, a native run against a scripted provider and a rendered page (`docs/schedules.md`) | Complete native/TUI and trigger-form interaction acceptance |
| Concurrent UI | A collapsible navigation sidebar that starts as its icon rail in the Chat and Settings areas (and everywhere in a narrow window, where it opens as a drawer over the page; closing the drawer leaves the sidebar's remembered width) and shows the gateway's state in color; a Chat area with a conversation list (New chat, Search, a title filter, one line per conversation with a colored badge for its state (needs you, running, failed, stopped, finished, idle; the state is also said in words to screen readers) and its title cut to fit with the full title on hover, delegated conversations behind a toggle, and conversations pinned from their header in a Pinned group at the top; pins are kept in the gateway's settings, so every client shows them) beside the open conversation, and a details dialog for each conversation (an overview, then sections for usage and cost, context, engine and grants, tools, run limits and delegation that open one by one; a closed section builds nothing and asks the gateway for nothing; only reported usage figures are listed, the rest are named in one line); one title bar per view; up to four visible conversations in resizable columns kept in the address, independently scoped controls, conversation title editing, message-text search across every conversation (gateway `SearchMessages`, a card on the Chat area's start page whose results open at the matching message, and `agent206 search`), compact integrated composer controls, themed raised/feature surfaces; text fields keep fast typing in the middle of a draft and the caret while replies stream, since fc-dioxus writes a field's text only when its owner changes it, and a keystroke re-renders only the composer's field, slash suggestions and send button (desktop-timing typing tests with fc-dioxus `LateHost` in `ui/src/conversation/typing_tests.rs`; not yet typed into a running desktop app) | Saved layouts and comprehensive terminal interaction QA; more than two columns not yet tried in a running desktop or browser |
| Navigation | Typed Dioxus Router routes, persistent shell, fc-dioxus links, Back/Forward controls, conversation and split-view URLs, deep-link reloads, loading/missing recovery ; a command palette (Ctrl+K/⌘K or Search in the sidebar) that filters every page, conversation and the open conversation's stop/summarize actions as you type (`ui/src/palette.rs`), and composer slash commands `/new`, `/fork`, `/rename`, `/compact`, `/stop`, `/pause`, `/resume`, `/mode`, `/model`, `/effort`, `/in`, `/every`, `/attach` and one per approved skill, with Tab completion (`core/src/slash.rs`, shared with the gpui desktop app); unit and render tested, keyboard handling not yet exercised in a running TUI | Cross-profile deep-link handling, draft/form preservation across route unmounts, terminal interaction acceptance |
| Vault | SecureStore-compatible encryption, private atomic writes, typed credentials and all five RustyClaw access policies; isolated broker with verified TOTP, replay protection, authentication throttle, step-up and destination-bound provider requests; SSH keys (`vault add --kind ssh-key`, Ed25519 or ECDSA) sign only SSH authentication requests for their bound `ssh://host:port` servers through broker v16, used by `git_push` and `git_fetch` over ssh. Shared desktop/web Security controls create, unlock, lock, enroll/cancel/remove TOTP and pair a local gateway; removal requires both password and an unused current code. TUI vault controls are refused because its pinned renderer lacks safe password input. Web setup requires independently verified broker identity and uses a bounded Noise NK ciphertext relay (`/api/vault/channel`, broker v10); `/api/vault` retains public status/lock only. Enrollment offers a locally generated QR plus a manual-key alternative. Private broker v17 adds bounded metadata pages and fixed-policy API-key creation; v18–v21 add global agent access, per-entry enabled state, destinations and policy editing; v23 adds encrypted-panel authenticator removal. Tested against the real broker and gateway, encrypted HTTP relay, UI action rendering and QR decoding; browser acceptance and its native interaction limitations are recorded below and in docs/web-vault-setup.md | Remote SSH vault controls, other GUI credential entry, agent approval UI, recovery codes, key-file migration, modern vault-envelope migration, credentialed external backends and browser injection |
| Sealed environments | Environments whose records and keys the main vault holds, each with its own vault broker and sealed gateway (SQLCipher database, encrypted images, no log), unlocked by a step-up on the main vault, locked after a period without input or with the main vault; `agent206 environments` and `vault --environment`; `environments open` shows one in a desktop window process of its own with a band in its colour, a Lock button, a 30-second warning, and only an unlock form while locked; the desktop Security page lists environments (name, icon, colour, lock state) with Open, Lock and Lock all, and creates one in a step-by-step dialog; an environment uses the main profile's model providers through the main vault, marked "Not secured"; in the gpui app (`environments open NAME` without `--webview`) opening it again brings its one window to the front, a lock leaves the window quiet, and conversations the lock stopped can be continued (docs/spec/environments.md) | In the fc-dioxus app, focusing an already open environment window and continuing what a lock stopped; sealing agent files, skills and extensions, copying credentials from the main vault, isolation from other environments' directories, capture exclusion, locking on sleep, turning the main profile's providers off per environment |
| Security model | Deny-by-default grants, Workspace Trust / Restricted Mode (`AUTH-039`: `Settings::trusted_workspaces`, `Command::SetWorkspaceTrust`, `agent206 trust list\|allow\|restrict`, suppressing project skills, project MCP, instruction files and `Execute` until canonical path is trusted, refusing symlinks and cancelling in-flight restricted calls on revocation), attenuating-only WASM lifecycle hooks (`INT-027`/`AUTH-042`: `PreToolUse`, `PostToolUse`, `RunStop`, disabled by default, no `Allow` verdict, fail-closed), no secret-bearing agent tool, restricted MCP, bounded worker, SSRF-resistant public downloads, capability-scoped text reads | Workspace Trust in the web client (`AUTH-039`; the gpui desktop app marks restricted projects and conversations and trusts them there, in the new project form and in Settings), full RustyClaw defense parity, an OS-confined Windows WASM worker, leak/injection boundary scanning, adversarial review |
| MCP client | Experimental: user-configured stdio servers, disabled by default, run under macOS sandbox-exec or Linux bubblewrap + Landlock with only declared authority (project read/write, commands, network, and the user's program directories when the entry opts in) and a cleared environment; per-tool Allow/Ask/Deny; calls authorized against the thread's current grant and project; bounded lines, listings, results and time; status, tools, catalog failures and typed failures in the snapshot; Extensions page and `mcp-servers` CLI; offered to native runs through the run engine with per-call approvals, and a dropped or cancelled call is cancelled at the server (`docs/mcp.md`, `docs/run-engine.md`). Remote servers over Streamable HTTP, every exchange sent by the vault broker with the entry's credential as a bearer token for the server's exact origin, now opening standing `GET` SSE event streams with bounded frames and `Last-Event-ID` resume (`INT-033`), alongside resources/templates/prompts, list-change refreshes and policy-gated `authorize_mcp_sampling`/`validate_mcp_elicitation`. `a206_mcp::oauth` (`INT-034`) implements RFC 7636 `S256` PKCE, RFC 9728/8414 discovery, SSRF/TLS guards and vault-only token plans. `a206_mcp::apps` and `Gateway::dispatch_mcp_app_bridge` (`INT-035`) validate SEP-1865 `ui://` apps, CSP/sandbox attributes and the narrow `postMessage` bridge allowlist. Tested against a Rust fixture server as a child process, a local HTTP server through a real broker, through the real macOS and Linux sandboxes on CI (files, symlinks, network and program grants), gateway policy denials, and native runs with the fixture served in process | Interactive gateway commands/UI for answering server-initiated sampling/elicitation prompts and reading resources/prompts (`INT-033`); broker OAuth token exchange/refresh handlers, interactive browser callback flow and UI/CLI setup (`INT-034`); unique-origin CSP-sandboxed iframe/webview rendering for SEP-1865 MCP Apps in desktop/web UI (`INT-035`); Windows isolation, network sandbox acceptance |
| Skills | Experimental: `SKILL.md` folders in the profile (AgentSkills/OpenClaw frontmatter), listed with parse failures and unmet requirements, off until the user approves the exact content (SHA-256 pinned; edits to any supporting file withdraw approval), reviewable package text, bounded supporting files without traversal or symlinks; CLI and Extensions page; bundled `agent206.skills` WASM `skill_list`/`skill_info` tools for native runs, denied per conversation until permitted (`docs/skills.md`); an advisory audit of SKILL.md and supporting text, reported by file and line before package approval; opaque files explicitly flagged (package-reader and gateway tests). Gateway tests cover approval, edits, failures and path escapes; a native run test reads an approved skill through the real WASM worker; complete-result bounds include remaining conversation storage; project skills in `<project>/.agent206/skills`, read without following links, approved per project (`enabled_project_skills`) in the CLI (`--project`) and on the Extensions page, offered as `project:NAME` only to conversations in that project whose effective grant includes `ReadWorkspace` (skills-crate tests for parsing and link refusal; gateway tests for per-project pinning, offers, edits and name clashes; a native run test reads a project skill through the real WASM worker; a CLI test over the wire). The page's project lists are not tested in a running desktop or browser | ClawHub install with audit, agent-prepared skills, SkillOnly credentials |
| WASM | ABI v2: Rust guest SDK; bundled `agent206.workspace` compiled to WASM by `build.rs`; bundled `agent206.swarm` (`INT-024`: named message boards, monotonic sequence cursors, bounded ring-buffer retention with gap reporting, `@mention` filtering, member roster/task status and typed overview panel over extension-private state only), bundled `agent206.viewers` (`INT-025`/`INT-122`: read-only `.ipynb`, RFC-4180 CSV/TSV with cursor pagination, PDF metadata/text extraction honestly reporting encrypted/scanned/unsupported filters and typed documents panel under `ReadWorkspace`), and bundled `agent206.browser` (`INT-026`/`INT-082`, on `origin/feat/ext-browser` at `d86985b` / PR #391: private `--remote-debugging-pipe` CDP driver, ephemeral mode-0700 isolated profiles, SSRF `Fetch` interception, CAPTCHA/payment stops with no bypass); attenuating-only WASM lifecycle hooks (`INT-027`/`AUTH-042`: `PreToolUse`, `PostToolUse`, `RunStop`, disabled by default, `Continue`/`Annotate`/`Ask`/`Deny` only, fail-closed); separate worker child per call relaying MessagePack host calls, confined on Linux by bubblewrap + Landlock and on macOS by Seatbelt, with no network, no project files and nothing executable but itself (tested on both by an in-sandbox probe on CI; a missing layer fails the call); only the two ABI imports, no WASI; fuel/memory/input/output/host-call/time bounds; workspace read/list/find (glob)/search (literal or regex, case folding, include glob), both skipping what `.gitignore` files and `.git/info/exclude` exclude unless asked (tested with nested, negated and anchored rules), and write/edit/create-directory/multi-file patch (cap-std scoped, atomic writes, a patch checked whole before any file is written, separate write grant), git status/log/diff (gitoxide, no repository-configured programs; bundled `agent206.git`) branch and tag listing, and staging, unstaging, commits of named files or of what is staged, branch creation and plain or annotated tag creation under a separate git-write grant, refused where git would sign, run hooks or convert content (tested against gitoxide-built repositories), approved skill imports restricted to the skills builtin, HTTPS fetch to manifest-declared hosts through the SSRF guard (bundled `agent206.web`, raw or as readable Markdown/text extracted in the guest within a metered fuel budget; tested against a scripted network, never a live one); bundled `agent206.memory` with BM25 `memory_search` and `memory_get` over `MEMORY.md` and `memory/**/*.md` (read grant) and `memory_save` appending to notes under `memory/` (separate write grant), paths and symlinks refused in the guest, self-metered within the invocation fuel (guest unit tests with generated corpora; fuel bound tested against six adversarial corpora in the real interpreter; native-run tests through the worker for grants, path confinement and the write split) and per-extension state host calls checked against user grant ∩ caller ceiling ∩ declaration; tools callable from native runs within the conversation's grant (tested against real WASM and adversarial modules; end-to-end smoke test through the worker; native-run tests through the worker); bundled `agent206.worklog` keeping a project's Literate AI work queue (`docs/roadmap/active-work.md`) and changelog in `litai`'s format: `work_list` (read grant) and `work_record`/`work_add`/`work_check`/`work_close`/`changelog_add` (separate write grant), IDs validated and duplicates refused, evidence checked only with a recorded result, closing refused while a box is unchecked, compare-and-swap writes (guest unit tests; native-run tests through the worker for the grant split and a record-to-close flow); user-installed packages validated before storing, digest-pinned and verified on every load, disabled with nothing granted until the user enables them (gateway tests through the real worker, CLI smoke test over the wire); agent-prepared packages through the native `extension_propose` tool, held for review apart from installed extensions and installed only by the user, with no grants carried over (native-run tests through the real gateway, bounded at 8); native `extension_list` reporting each tool's offered name and what blocks it, and waiting packages, bounded to one result (unit tests over the store; native-run test through the worker); an advisory pre-install audit of package and proposal text, shown by field before the user enables or installs (`a206-audit` unit tests per rule, with ordinary text each rule must spare) | Exec host calls, dedicated origin-bound vault broker adapter for `agent206.browser` `FillSecret` (`INT-026`/`INT-082`, currently fails closed), memory consolidation, vector or graph memory, a host-side memory index for corpora beyond one invocation's fuel, a live-network fetch test, OS confinement for the Windows worker, registry install; the page's install and proposal controls are not tested in a running desktop or browser |
| Plugin UI/API | ABI v2 documented (`docs/plugin-api.md`); manifests declare typed tools and panels; validated panel node trees rendered with fc-dioxus on the Extensions page (desktop/TUI, and the web client through its bridge: a bundled panel opened in Chromium after granting its permission) and as text in the CLI; button events; per-capability grant and enable switches in app chrome | Viewer/command contributions, subscriptions, richer components |
| Downloads | HTTPS monitor, progress events, cancellation and partial-file cleanup, SHA-256 verification, atomic no-clobber publication, transfer library or ~/models | Range resume, persisted ETags, retries, remote model transfer, agent-scoped subscriptions |
| Joshua | Multi-instance local/SSH registry (`joshua serve --model-dir <dir>`), plus an `embedded` local mode (pinned to upstream `45940ee1`, joshua#340; the `joshua` crate runs in the gateway process: its engine loads the model directory and its own axum router is served on the instance loopback port by the gateway Tokio runtime; same API, provider and MessagePack negotiation; no binary to install or detect; local only, no vault-credentialed token, no distributed workers; built with every toolchain-only joshua backend by default: pull, TLS, distributed, Vulkan and SYCL, plus Metal on macOS and OpenCL elsewhere, with CUDA opt-in off macOS through `--features cuda` / `--features gpu` when `nvcc` is installed; vendor libraries are opened at run time), every other `joshua serve` option per instance from Joshua's own option catalog (Settings → Joshua → All Joshua options, validated on save, the same flags for embedded and external instances; spec INT-111/112) with a compile-features panel; an embedded instance can be served to outside tools on a chosen address with only the chosen API families (OpenAI, Anthropic, Ollama, llama.cpp, rerank, audio by default; status, model management and LoRA opt-in), HTTPS off loopback, each caller's key checked by the vault broker against a credential bound to that address (spec INT-113, broker v42); external installs build `distributed,tls` beside the GPU backends, optional vault-brokered Bearer API token authentication (`--credential`, matching Joshua's `--api-key`/`JOSHUA_API_KEY`), a 16384-token `--n-ctx` when none is configured (Joshua's 4096 default cannot hold a run's prompt), explicit process ownership (`Managed` vs. `External`, refusing to stop or update externally-started servers), loopback SSH `-L` forwarding, a `--expert-placement host` launch default when none is configured (keeps routed experts in host RAM so a MoE model larger than VRAM runs with the GPU dense set; `auto` and `device` selectable), MessagePack request/response/stream bodies negotiated with any OpenAI-compatible endpoint that offers them, as Joshua does, with JSON fallback (spec RUN-100..105; a token-protected local or SSH-forwarded server negotiates through the vault broker, v41), live `/v1/models` + `/status` inventory (including each model's current `n_ctx` and trained `max_context_length`), an on-demand Load dialog that passes a per-model `n_ctx` to `POST /v1/models/load` (empty uses the instance `--n-ctx` default), `POST /v1/models/unload`, safe model file deletion, per-instance auto-registered provider with catalog refresh and retirement on stop/restart, Hugging Face Hub GGUF search + quantization listing with LFS SHA-256 verification into a `namespace--name` folder (plus `--dir` for a GGUF in a subdirectory) under local or SSH `models_dir` via the `Download` pipeline, together with the `tokenizer.json` Joshua needs (the repo's own, preferring `tokenizer-compat/`, else its `base_model`'s; checked against the Hub's SHA-256 or git blob SHA-1), `cargo install` host install/update with streaming log, built with the GPU backends the instance chooses or, by default, the CUDA/Metal support a host probe finds (nvidia-smi + nvcc, macOS), master-detail `fc-dioxus` engine manager UI in Settings → Joshua (every engine setting, including execution mode: external daemon or embedded in the gateway process) and the `agent206 hub` CLI for Hub search, file listing and verified model downloads; tested offline against mock Joshua & Hub HTTP servers, gateway integration tests and the embedded server's own tests (start, API answers, stop releases the port) | Prebuilt signed release-binary installs without cargo, real model inference & remote SSH host acceptance tests |
| Documents | UTF-8 text/Markdown source preview and folder listings (`ListFiles`) scoped by cap-std to a project; the gpui desktop app highlights code and renders Markdown; bundled `agent206.viewers` WASM extension (`INT-025`/`INT-122`) for read-only `.ipynb` (base64 stripped), RFC-4180 CSV/TSV with cursor pagination, PDF metadata/text extraction (honestly reporting encrypted, scanned and unsupported filters) and a typed workspace documents panel | Editing/rendering, office formats (`.xlsx`/`.docx`/`.pptx`), ArtCraft evaluation |
| Git/PR/CI | Scoped read-only Git status with bounded output and disabled fsmonitor, and what changed in one file, staged or not and across a rename (`GitDiff`, through gitoxide, shown in the gpui desktop app); extension git status/log/diff, branch and tag listing, staging and unstaging of named files, commits of named files or of what is staged, branch creation, plain and annotated tag creation, switching branches from a clean working tree, and the native `git_push` (fast-forward of one branch, or one tag the remote lacks, to an HTTPS remote over git's smart HTTP protocol, each call approved, token sent by the vault broker as Basic auth for its bound origin only, broker v13, or to an ssh remote through OpenSSH with no configuration file, strict host key checking and a vault-held key signed for its bound server only, broker v16), and the native `git_fetch` (one branch into its remote-tracking branch, or one tag into a new local tag, through the same credential, each call approved, forced updates only where the refspec has `+`, fetched history checked complete before the branch moves, broker v14), and the read-only `pull_requests` and `pull_request` tools (pull requests, checks and reviews described forge-neutrally by crate `a206-forge`, with GitHub, GitLab and Gitea/Forgejo adapters, read through the vault broker with the same credential as a bearer token), and `pull_request_create`, `pull_request_comment`, `pull_request_line_comment` and `pull_request_merge` (open a pull request, post a comment, comment on a line of its changes, or merge one, the last two at the head commit the user approves, each call approved); tested against a stand-in smart HTTP forge whose packs gitoxide indexes, a stand-in `ssh` that verifies the vault's signature and relays to it, and a stand-in GitHub/GitLab/Gitea REST API, not against a real forge or OpenSSH server | Ssh on Windows, force push, pushing or fetching several references at once, fetching several branches or pruning, pushes and fetches over about 4 MiB, line comments over a range or on GitLab renamed files, replies to review comments, more than 30 pull requests or 100 checks per kind, setting a forge API in the web client |
| Browser | fc-dioxus sandboxed preview with opaque origin, browser chrome and navigation; bundled `agent206.browser` WASM extension over private `--remote-debugging-pipe` CDP driver (`INT-026`/`INT-082`, on `origin/feat/ext-browser` at `d86985b` / PR #391) with ephemeral mode-0700 isolated profiles, SSRF `Fetch` interception, live CAPTCHA/payment stops with no bypass and `browser` + `use_secret` exact-origin checks | Dedicated authenticated origin-bound vault broker adapter for `FillSecret` (currently fails closed), downloads integration, live browser interaction acceptance |
| Theme/branding | New vector mark and generated PNG/ICO/ICNS bundle icons, future-css ThemePicker, designs/palettes/scheme/contrast saved as TOML | User theme import/editor after toolkit model support |
| Standards/docs | AGENTS.md, architecture, executable plugin ABI, provenance/attribution, README, CI workflow, RustyClaw parity gap list (docs/parity.md), desktop UX contract (docs/desktop-ux.md), verification factory design spec (docs/verification-factory.md; Phases 1–3 planned) | Keep this ledger current as each gate lands |

## Current scope

Search and messenger inline actions share a control row inside their labelled
field, so labels and help text do not affect the input/button alignment. Messenger
reference, login and allow-list inputs have visible associated labels. Browser
checks verified alignment at full width and 600px, wrapping without horizontal
overflow at 420px, label focus, search keyboard submission and light/dark controls.
Native desktop/TUI interaction acceptance for these rows remains pending.

Workspace surfaces use palette tints in the sidebar and in each view's title
bar. Selected navigation uses the design's own foreground/background pair,
and the composer uses its theme surface with accent and focus-ring borders.
Reading surfaces retain their neutral background. A disposable browser session
verified loaded Helix, Ocean and Ember light/dark colors, Graphite, high contrast
and forced colors, keyboard focus, draft retention and a 600px chat layout before
the current PR rebase; those visual checks have not been rerun on this head. The
UI test harness renders markup but does not compute browser styles, so color
verification remains manual. What is tested is that each themed surface paints
from theme tokens with no hardcoded colors and that card headings keep their
surface foreground (`surface_theme_tests`), which fails if a surface is reverted
to a neutral or hardcoded fill. Native desktop/TUI color interaction acceptance
remains pending.

Scheduling now has structured interval, daily/weekly calendar and time-zone
controls. Disposable browser checks verified exact Sunday/time/zone and two-week
interval persistence through the gateway, empty-week and fractional-interval
denials, keyboard zone selection, and a 600-pixel layout with loaded dark/light
theme surfaces. Trigger booleans and numbers use controls matching their declared
types (render and argument-conversion tests); native/TUI and live trigger-form
interaction acceptance remain pending. Saved-credential, gateway-path and vault
destination editors still need structured picker/row workflows.

The sidebar is a fixed list of workspace areas grouped as the specification models the
product: Home, Chat and Inbox; Work (Projects, Work board, Running, Activity);
Agents (Agents, Schedules); Library (Extensions, Memory, Files & git,
Downloads); and, in its footer, the gateway's connection state in color (green
while it answers), which opens Settings directly on the Gateway tab without
navigating away. On desktop windows with a native system menu bar, Settings lives
in the top menu bar rather than the sidebar; on web and TUI (where no system menu
bar exists), the sidebar footer keeps a compact Settings dialog trigger button.
The sidebar lists no conversations, so it never grows, and it collapses to an
icon rail beside the Chat area's conversation list; each of the two widths is
remembered. In a window narrower than about 36rem it starts as the rail on every
page, and expanding it lays it over the page as a drawer with a dimmed scrim; a
chosen link, Escape, Tab out of it or a click on the scrim closes it (fc-dioxus
browser tests; tried in a web build at 390px). New chat and Search are above the
conversation list, whose rows are one line each with a state badge. The desktop
app's system menu bar (`ui/src/menu.rs`) follows each platform's conventions: on
macOS an Agent 206 menu (About, Settings…, a Settings submenu with General,
Connections, Messengers, Joshua, Commands & git, Security, Gateway, Mode Prompts…
and Appearance…, Services, Hide, Quit), then File (New Chat, Import Settings,
Close Window), Edit (the system's editing items, Search Messages), View (Command
Palette, Toggle Sidebar, Full Screen), Go (every workspace sidebar page in its
groups, Home/Chat/Inbox on ⌘1-3), Window and Help (Get Started); on Windows and
Linux File holds New Chat, Import Settings, Settings… and Quit, Go holds workspace
pages, a dedicated top-level Settings menu holds all seven Settings tabs plus Mode
Prompts… and Appearance…, and Help holds Get Started and About. Its model is
unit-tested (every workspace page and Settings section is reachable, Appearance
appears once per menu bar, shortcuts are unique and accepted by the system).
There is no application-wide top bar or status bar: each view has one header,
tinted with the theme's accent, with its icon, its name and its own actions;
there are no browser-style Back/Forward buttons. Home opens with the theme's
feature surface (a summary, New chat, Continue setup, Open a project). Settings
opens as a mounted-while-closed tabbed modal dialog (`SettingsDialog`,
`DialogSize::Lg`) over the current page without navigating away or dropping chat
composer drafts, with seven tabs (`General`, `Connections`, `Messengers`,
`Joshua`, `Commands & git`, `Security`, `Gateway`), a `DialogBusy` guard that
prevents closing or switching tabs while child dialogs or in-flight actions run,
and inline gateway `ErrorNotice` reporting. Mode prompts also open in a focused
modal dialog (`ModePromptsDialog`) from the chat composer, General settings, top
menu bar, and command palette, sharing `ModePromptsEditor` with the Agents page
(`/agents`, formerly Agent modes under Settings, which keeps tabs for profiles,
teams and mode prompts). Pages and Settings tabs list what exists; adding to a
list (a provider, a search service, a program directory, a git credential) is a
form in a dialog, and the provider library opens in one. Starting a Joshua model
is a dialog that closes only once the gateway started it. On Security, creating
the vault, adding an authenticator and pairing the gateway are steps of one
dialog, and confirming it is you before a change, an authenticator code at unlock
and removing two-factor open in dialogs of their own; unlocking stays on the
card. Inside a dialog (Get started, adding a provider) the vault's flows stay
where they are instead of opening another.
Occasional, multi-step tasks are dialogs over the page they are opened from, not
menu entries (`tasks.rs`). Get started opens by itself once per run when a
connected gateway has no model provider (unless another modal overlay is already
open), and from Home's setup banner, General and the command palette; its steps
are listed beside the one on screen (its state, what it needs and an action to
finish it, with Back and Next), it opens on the first step not yet done, and
following a link to a page or Settings tab closes it. Choosing a gateway replaces
the workspace when needed (where it runs, then for SSH the address, verifying an
unknown host's key and connecting, each check moving on to the step it settles;
the setup screen is covered by the readable-text test in every design). Import is
a dialog opened from Connections, General, Get started and the palette: the
source, then choosing what to add from the gateway's review, then the import's
outcome; the source can be changed again without losing what was ticked. Legacy
URLs (`/settings`, `/connections`, `/messengers`, `/joshua`, `/settings/tools`,
`/settings/security`, `/gateway`, `/settings/appearance`, `/welcome`, and
`/settings/import`) are intercepted without history loops and open their
respective overlay dialog over Home (or over the current page for in-app pushes).
Router/SSR, streaming-isolation, unique-icon, and headless browser WCAG AA /
narrow-viewport (`390px`/`320px`) checks cover all seven Settings tabs, Mode
prompts, Appearance, and chat draft preservation. Native desktop and TUI
interactive click-through acceptance for these dialogs remains pending.

Appearance opens in a shared modal from Settings, the top menu bar, and the
command palette without replacing the current conversation or split-view route.
In-app requests for legacy overlay URLs open the same overlay without adding or
replacing a history entry; a direct bookmark opens it over Workspace.
Closing only dismisses the overlay, and content navigation dismisses it too.
Connection editing uses the
same modal component, retaining revision checks and keeping pending saves alive.
Browser checks verified native modal opening, draft/URL preservation, close and
Escape focus return, theme persistence, narrow layout and loaded light/dark
surfaces, connection cancel/save, and disabled theme editing while settings are
unloaded or disconnected. Native desktop/TUI interaction acceptance remains
pending; terminal modal/focus limitations are still tracked upstream.

Gateway work targets the desktop and TUI clients first. Like RustyClaw, remote
gateways are reached by SSH process transport; the wire format is Agent 206's own
versioned MessagePack protocol, not RustyClaw's codec (see docs/upstream.md). The
web client talks to the authenticated loopback web bridge, which is itself the
gateway client: it reaches a local or SSH gateway server-side, and its setup
screen runs SSH checks and host key review in the bridge, so keys never reach
the browser. There is no SSH-over-WebSocket transport. With `--listen` the
bridge serves other devices over HTTPS only, for listed host names, and browsers
sign in with the vault's enrolled authenticator; it is off by default and is a
single-user sign-in, not multi-user accounts.

## Explicitly disabled

Credential-backed providers work only through the vault broker: the vault must be
unlocked, the gateway paired for that unlock, and the credential bound to the
provider's exact origin, or the request fails with an explanation. The gateway never reads a credential value, and agents
still have no credential use. External coding backends still refuse credentialed
providers. `agent206.browser` (`INT-026`/`INT-082`, PR #391) provides isolated-profile
CDP browsing, while its vault credential injection (`FillSecret`) intentionally fails
closed until a dedicated authenticated origin-bound broker adapter is wired. Third-party extensions install only from a package the user supplies
or a package an agent prepared and the user installs; registry installs are unavailable.
Bundled extensions reach the workspace and their own state only through
gateway-authorized host calls; no extension links WASI or any other
capability-bearing WASM import. New coding conversations have no
execution or filesystem grants. A coding mode label alone does not claim a working
autonomous native coding agent. External coding backends require separately configured
runtimes and providers; authenticated dispatch and external delegation remain
disabled. No subscription login is offered for Claude Agent.

## Validation evidence

Gateway lifecycle tests use the real executable and independent clients: idempotent
start, status/reconnect, stop surviving polling/new clients, stdio bridge exit,
restart/profile persistence, authenticated web controls, rejected cross-origin
requests, denied raw shutdown and duplicate-restart receipts. Regressions cover
offline stop for fresh/existing profiles, profile-lock coordination, shutdown replay
after restart, lost shutdown acknowledgements, and a real provider request held
past the cleanup deadline: repeated Start preserves its reply and failed Stop
restores work admission. Concurrent CLI stops and independent shutdown requests
queued behind held API I/O all receive success, with accepted replies drained before
daemon exit. Native startup uses safe asynchronous stdin readiness so closing the
gateway does not strand a blocking
stdio reader. Live browser checks cover start/stop/reload/restart on a private profile.
The header and workspace home expose gateway navigation. A mismatched older web
bridge reports an actionable restart/authorization message. Legacy gateways that
close on unknown status requests can still be stopped through their existing
Shutdown command; current clients persist stop intent under the released lock.
An independent lifecycle gate excludes automatic startup throughout the legacy
stop handoff. Failed shutdown releases the gate without persisting stop intent.

The workspace has behavioral tests for permission attenuation, empty startup
catalogs, fragmented/malformed frames, vault encryption/locking/wrong passwords,
worker fuel/import restrictions, credential policy denials, TOTP enrollment/replay/drift, authentication lockout, reveal expiry, durable deduplication/replay, scoped file access,
settings conflicts, model revocation and runtime API discovery/chat/persistence.
Provider tests also check advertised effort enforcement/dispatch, attached text dispatch/persistence and size rejection, and API-sourced balances/prices.
Preset tests cover TOML persistence, overrides, hiding/default opt-out, account
independence and rejected credential-bearing endpoints. Compatible metadata tests
cover API-reported context windows and nested effort choices in API order.
Native protocol tests cover paginated Anthropic/Gemini discovery and request/response
mapping. Backend tests run independent mock agent executables inside the actual
macOS sandbox, and on Linux inside bubblewrap with Landlock, verifying restricted network/file access, scoped read/write, symlink
escape and private-metadata denial, foreign-session isolation, malformed/oversized output, cancellation
of the root and descendant processes, and active configuration revocation. These
are protocol/boundary tests, not evidence of real vendor-runtime compatibility.
All model IDs and context limits used by provider tests are generated by a running
local API; there are no copied model/provider fixtures.

Router tests render the shared application with in-memory history, exercise
Back/Forward and initial page selection, and check exact thread identity, split
selection, missing-thread recovery and malformed routes. Web service tests cover
HTML deep-link reloads, HEAD, existing assets and reserved/non-HTML/method errors,
the localhost-to-127.0.0.1 redirect and one-use authorization links. A headless
Chromium check confirmed a second tab, a reload, the localhost URL and a restarted
bridge (stale bearer discarded, new link accepted) all reach a connected gateway.
Browser checks verify router-aware links, app Back/browser Forward, new-conversation
navigation, direct split-view reloads with the selected second thread, and
unavailable/malformed conversation recovery. Desktop and web release builds and
packaged Rust smoke tests pass; terminal navigation interaction remains unverified.

Shared page headings, workspace cards and primary actions use the toolkit's SVG
icons alongside visible labels. Health results pair each state label with a
distinct icon. Browser checks cover Workspace, Projects and Gateway in light/dark
rendering and a compact window; icons remain decorative and non-focusable. This
does not establish native desktop or TUI interaction acceptance.

`crates/app/tests/smoke.rs` exercises the actual executable, shared gateway process,
WASM worker, ACP initialize/new-session and scoped MCP tool discovery/calls, denied title editing by default and explicit
per-session authorization. Its Joshua test verifies local owned-process
start/discovery/stop/restart and rejection of repointed connections against an
independent Rust mock API; this is not real Joshua inference acceptance. The
tests run through Cargo with bounded subprocess/protocol I/O and isolated profiles,
and support packaged binaries through `A206_TEST_BINARY`. Windows smoke coverage
awaits gateway named-pipe support. The
macOS native bundle and release WASM web assets have been built. Browser UI checks
cover conversation creation, full-width layout, theme persistence, explicit light/dark schemes, compact split-pane composers, independent mode controls, attachment staging/removal/re-selection, keyboard entry, usage/account popovers, and onscreen bottom-edge selectors. The composer has separate Provider and Model selectors: choosing a provider fetches that provider's model list fresh and the Model selector lists only its models (showing loading and failure in the list); configured ACP agents are listed as providers too, and choose their own model; a reload button and a connection-settings button sit beside them, and both selectors stay in chat even with an empty catalog. Disposable browser checks against a local model API cover changing and persisting the selected model, Escape dismissal, refresh without changing selection, explicit setup navigation and the empty-catalog menu. Unsupported reasoning-effort choices are hidden. Native/TUI interaction acceptance for these selector changes is still pending. TUI has been
compiled and launched against the pinned Dioxus 0.7 fork. A macOS PTY attempt at
`91b8e57` (140 columns, 45 rows, `TERM=xterm-256color`) produced overlapping or
truncated text and an unsupported-image marker. Ctrl+K and Tab/Ctrl+K did not
visibly open navigation in the captured output. The owned session exited with
Ctrl+C; the disposable profile's gateway remained stopped and no vault was
created. This is failed terminal acceptance, tracked in [#153](https://github.com/rexlunae/agent-206/issues/153),
not a completed Security interaction check. Layout, graphics fallbacks and
keyboard navigation still need investigation and acceptance.

The terminal root now embeds the unchanged bundled toolkit styles and its own
app stylesheet as style text, using fc-dioxus `e4e6a5d` (inline delivery,
native-compatible hidden attributes and omission of the closed Dialog's `open`
attribute). Desktop and web keep linked stylesheets.
A repeat 140×45 PTY run before the Dialog fix showed navigation text, but still
omitted the main pane, showed an unsupported-image marker and produced no visible palette after Ctrl+K
or Tab/Ctrl+K. It exited cleanly with Ctrl+C and the disposable gateway stayed
stopped. The renderer's independent flex-row painting failure is tracked in
[dioxus-tui#5](https://github.com/JakkuSakura/dioxus-tui/issues/5); keyboard response
still needs separate diagnosis. This is partial resource integration, not passed
terminal interaction acceptance.

The toolkit's native Rust regression covers open and closed Dialogs in both
nonmodal and unsupported-modal fallback modes, checking attributes and computed
visibility. The pinned terminal renderer still omits open positioned Dialog
boxes ([dioxus-tui#8](https://github.com/JakkuSakura/dioxus-tui/issues/8)); the
toolkit update does not establish working terminal palettes or full interaction
acceptance.

An isolated public-marker probe also found that the pinned terminal renderer
paints password values as plain text ([dioxus-tui#6](https://github.com/JakkuSakura/dioxus-tui/issues/6)).
The TUI therefore does not mount vault controls, including setup, unlock,
authenticator enrollment, imports and API-key entry; it shows desktop/CLI recovery
instructions instead. No real secrets were used in the probe. Masking output
alone would not establish safe native value storage or tracing. Desktop and web
vault controls remain available; terminal credential acceptance remains blocked.

Provider UI checks cover grouped choices, Moonshot endpoint setup, custom preset
creation/hiding/deletion, and restoring a bundled override with refreshed fields.

See `README.md` for reproducible commands. The GitHub Actions workflow checks the
workspace on macOS; check its run results separately from the local evidence above.
An SSH gateway was exercised end to end against a local OpenSSH server: setup
refused the unknown host until its fingerprint was given, then gateway start,
status, snapshot and stop ran over SSH; a changed host key and an unreachable
port were reported as errors. A terminal-client run of an unconfigured profile
showed the setup screen without creating the profile or launching a gateway.
Build success is not evidence of real remote SSH across networks, real Joshua model inference,
vault migration or production security certification.

## Next gates

Native broker request Debug output now identifies only the operation, omitting
authenticator codes and all other request fields. Broker unit regressions check
compact/alternate diagnostics after wire decoding and unchanged code delivery;
both fail with the previous derived formatter. Comprehensive broker audit and
leakage acceptance remain pending; see [security-setup.md](security-setup.md).

The shared Import page now offers RustyClaw settings review and per-item apply
through gateway-owned commands also available in the CLI. A release web client
was checked with disposable source/target profiles: blank source and empty
selection actions were disabled, an edited source was refused, a fresh preview
reset selections, and only the chosen provider and disabled messenger were
added with a receipt. No vault or real credentials were created or imported.
Gateway tests additionally cover target revision changes, invalid selections,
replayed application and receipt-write partial failures; CLI tests exercise the
same commands through the real binary. Desktop/TUI interactive acceptance,
browser receipt-failure acceptance, remote SSH vault migration and other source
adapters remain pending. Existing provider labels, endpoints, protocols and vault
references can be edited on Connections or through `settings --apply`.
See [imports.md](imports.md).

The Import source selector and `import review-claude-code` also review one explicit
Claude Code settings.json directory through that isolated reader. Only an explicit
Anthropic Messages base URL is offered, with SDK request-prefix mapping and no
credential/model binding. Other scopes, shell settings, cloud/host-managed routing,
permissions, hooks, plugins and MCP activation stay behind. Unit tests and real
isolated-reader/gateway/CLI tests cover private data omission and guarded selected
apply. Release web acceptance with a disposable source verified source selection,
source-change refusal and cleared selections on re-preview, then selected apply
with a private receipt. Private/model source text was absent from the DOM, source
bytes stayed unchanged and no vault was created. Native desktop/TUI interactive
acceptance remains pending.

`import review-codex` and the Codex choice on Import review one Codex
`config.toml` through the same reader. Each `[model_providers]` table becomes an
OpenAI-compatible connection with its base URL unchanged and no credential or
model; reserved, Bedrock/AWS, sign-in, query-parameter and non-Responses tables
are refused. Codex speaks the Responses API, so an imported connection works only
if its endpoint also serves chat completions. Unit tests cover private-data
omission and each refusal; a CLI test runs the real isolated reader in CI. Not
tried against a real Codex installation; desktop/TUI acceptance pending.

1. Restore complete secret custody: encrypted broker IPC, explicit destination/use
   approvals, TOTP and lossless legacy vault migration. Enable authenticated model
   dispatch only after those boundary tests pass.
2. Add the project scheduler and the background task lifecycle.
3. Grow the extension SDK's host domains and builtins, and add registry installation
   with reviewed provenance and integrity verification.
4. Add verified local/SSH installers, remote supervision, browser/vault integration,
   document format plugins and forge-neutral PR/CI workflows.
5. Complete context/accounting controls and API integrations without introducing a
   static model catalog, fabricated prices or default account balances.

## Encrypted web enrollment update (2026-10-16)

The shared Security panel is available in the web renderer for a gateway local to
the web server. Broker-authenticated Noise NK carries password/TOTP requests and
seed replies through a ciphertext-only HTTP relay. A trusted-terminal public-key
verification precedes secret inputs. The panel supports create/unlock/lock,
step-up, begin/confirm/cancel TOTP and pairing, with actual broker state and
separate pairing failures. First-run gateway selection opens Security. Native and
web use the same typed setup subset and broker rules. See
[web-vault-setup.md](web-vault-setup.md). Remote SSH vault setup and migration,
key-file workflows and modern vault-envelope migration remain pending.
The shared settings import review/apply screen is described above; the existing
RustyClaw terminal vault import remains available.
## Supporting-file review update (2026-10-17)

Skill approval now covers the bounded package, including hidden supporting files.
The shared GUI and CLI review show each supporting file's path, byte count and
text where readable. Text-pattern findings identify file and line; binary or
NUL-containing files are flagged as uninspected. Adding, removing, renaming or
editing supporting content withdraws approval, and model reads use bytes from a
digest-checked snapshot rather than reopening the file after the check.
Standalone SKILL.md approvals remain compatible; packages with supporting files
require renewed review. Package-reader and gateway tests cover these boundaries.
The audit is advisory, not evidence that a package is safe. Registry installation
and provenance verification remain planned; GUI interaction acceptance is pending.

## Shared run-budget controls (2026-10-17)

Native conversations now offer a Run limits editor in the inspector and details
popover, including split views. It uses the existing gateway command for model
rounds, tool calls and optional API-reported token budgets, and shows saved and
ancestor-limited values separately. Unknown lineage stays unknown. Offline,
invalid and conflicting drafts cannot be saved; failures retain structured causes.
Input, lineage and render tests cover the shared UI. Interactive desktop/TUI
acceptance remains pending. These are user-defined execution limits, not model
catalog facts or a hard currency/spending cap.
The web controls were clicked through against a disposable local gateway: saves
from the inspector and details popover update both, invalid input blocks Save,
and a concurrent CLI edit preserves an unsaved draft and requires Reload. No
provider accounts, credentials or tool grants were configured for that check.

## Connection editor (2026-10-18)

Connections now offers an editor for existing account names, endpoints, protocols
and saved vault credential references in the shared GUI. It uses SaveSettings,
matching the CLI's `settings --apply`; account identity and unedited settings are
preserved. Polling does not overwrite drafts. A changed settings revision blocks
Save until explicit Reload; failed saves keep the draft and structured error.
Offline, in-flight, empty and unchanged drafts cannot be submitted. A gateway
switch remounts the editor rather than carrying a draft into another gateway.
The gateway retains endpoint validation, managed-Joshua protections, active-run
cancellation and catalog invalidation. This editor does not create credentials,
grant secret access or discover models automatically. Pure draft/gating tests
cover the shared editor. Release web acceptance with a disposable gateway
confirmed concurrent CLI edits preserve the draft and disable Save, explicit
Reload restores current values, gateway endpoint rejection retains the draft
and error, and successful edits appear immediately and reload correctly. No
vault, real credentials, model calls or grants were created. Native desktop/TUI
interaction remains unverified.

## Vault source identity (2026-10-18)

The vault library now offers bounded, read-only source identity capture and
reviewed import of exactly those bytes. A changed source is refused before
staging; TOTP retries recheck it. The existing private-copy authentication,
policy preservation and target no-replace behavior are shared with legacy
import. Tests cover equal-length source changes, size identity mismatches,
nonfiles/symlinks/oversized sources, wrong passwords, enrolled TOTP/replay,
unchanged source bytes and refusal to replace existing targets. Broker v11 now
holds reviews per connection and exposes schema-v1 preview/apply/cancel through
native and encrypted setup channels. Security/Get started use these operations,
as do `vault import FILE [--apply]` and the vault category of the older setup
import command. Old peers are refused without an unreviewed fallback.

Vault migration confirms the copy separately from receipt durability and
gateway pairing. Broker-written TOML receipts carry source identity, not secret
values; a failed receipt is an explicit partial result with structured causes.
Tests cover connection scoping, cancellation/replacement/lock invalidation,
source and target changes, factor enforcement, native/encrypted policy denials,
old peers, private receipts and receipt failure after copy. UI tests cover
version/input gating and preserving partial failures. Release web acceptance with
a disposable encrypted source verified source-change refusal, required source
TOTP, cleared password inputs, successful import/pairing, a private receipt and
unchanged source bytes. Native desktop/TUI interaction, remote SSH migration, key-file support
and rollback remain unverified or planned.

### Shared credential metadata and API-key entry

Security now has private broker metadata pages and API-key entry in the shared
fc-dioxus UI. Metadata includes kind, policy/scopes, disabled state and permitted
origins, never values. Broker v17 enforces step-up, fixed per-use approval and
atomic refusal to overwrite; global agent access is unchanged. Pages contain at
most 50 entries and 48 KiB encoded, with explicit errors for oversized metadata.
Native/encrypted integration tests cover the new operations and compatibility
refusal; native desktop interaction is still unverified and TUI vault controls
are blocked. Other CLI-supported entry kinds, value edits, legacy adoption and reveal
remain CLI operations, including SSH-key entry; the gpui desktop app also reveals
a value, changes its owner and settles leases, natively and never through the UI
channel. Form and payment entry remain unavailable.
Agent credential-use approval and remote SSH vault controls are pending.

Shared credential rows also offer deletion after a separate confirmation naming
the exact stored identifier and explaining that it cannot be undone here. The
request retains that identifier through broker-owned step-up; cancel, lock and
disconnect do not delete it. Broker v24 adds only the encrypted-panel operation,
mapped to the existing native `DeleteCredential`. Older web peers are refused
before sealing. Only a confirmed broker response reports success and reloads
metadata; an uncertain response closes the confirmation and reloads before any
new attempt. Release-web testing in a disposable synthetic vault verified both
cancel paths, lock clearing a pending confirmation, reconnect requiring exact-name
step-up, targeted deletion and persistence after reopening with the second entry
and global agent access unchanged. Native desktop interaction remains unverified.

Typed credential rows now offer explicit enable/disable actions with the existing
broker-owned step-up policy. Broker v19 exposes only the disabled flag on the
verified encrypted channel; native `UpdateCredential` already supported it.
Metadata reloads after a confirmed write. Owning tests cover authentication,
exact target isolation, flag persistence, unchanged policy/destinations/private
value, lock revocation and old web-peer refusal. Release-web acceptance in a fresh
synthetic vault verified disable, reconnect requiring step-up, cancel without a
state change, authenticated re-enable and disabled-state persistence after
lock/reopen. Approval policy and origin remained visible; global access stayed off
and the gateway stayed deliberately stopped. No real credentials, accounts or
model calls were used. Native desktop interaction remains unverified; the TUI vault
guard remains in place.

Shared desktop/web credential rows offer destination-list replacement through
broker-owned step-up. Broker v20 adds the encrypted request, mapped to the existing
native update operation without changing policy, disabled state or private value.
The panel rejects non-origin URLs; empty lists deny brokered use. Owning tests
cover validation, unchanged restrictions/value, another entry, authentication,
lock revocation and persistence. Release-web checks in a fresh synthetic vault
verified path rejection with the old list retained, multiple-origin replacement,
reconnect requiring authentication with the exact target/list shown, cancellation
without a write, an authenticated empty list and persistence across lock/reopen.
Approval policy and enabled state stayed unchanged, global access stayed off and
the gateway stayed stopped. Native desktop interaction remains unverified; the
TUI vault guard stays in place.

Shared desktop/web credential policy editing covers all five variants, including
exact skill/trigger identifier lists and locked empty scopes. The broker owns
authentication, validates bounded scopes and refuses an updated metadata entry
too large to page before saving it. Broker v21 adds only the encrypted policy
request; the existing native update operation remains in use. Policy drafts stay
through validation/authentication failures, with page navigation blocked until
save or explicit cancel. Enabled state, destinations, global access and private
values are retained. This does not implement agent credential-use approval;
native desktop interaction is unverified and the TUI vault guard stays in place.

Shared desktop/web Security controls now offer explicit global agent-access
enable/disable actions with broker-owned step-up. Broker v18 exposes the existing
mutation through the independently verified encrypted panel; older web peers are
refused before sending it. Tests cover authentication on the same connection,
both directions, lock revocation, encrypted persistence after reopening and
known/unknown UI states. Individual approval, credential restrictions and user
access remain separate. Release-web acceptance in a disposable empty vault verified
enable, a fresh connection requiring step-up, incorrect-password refusal,
authenticated disable, locked controls being hidden and the off state retained
after reopening. The deliberately stopped gateway stayed stopped. No accounts or
model calls were configured. Native desktop interaction remains unverified; the
TUI vault guard remains in place.

Release-web acceptance before the v17 integration used a disposable encrypted password vault: private
metadata loaded, locked skill scopes and disabled flags were shown, a synthetic
key saved, duplicate replacement was refused, and a fresh session required
step-up before entry. Locking removed the unsaved form and metadata. The password
input had no DOM value attribute; the synthetic key was absent from DOM attributes
and text. An independent Rust check confirmed the saved policy/origin/value,
agent-access off, encrypted bytes and mode 0600. No real accounts or model calls
were configured. Native desktop/TUI interactive acceptance remains pending.

After integration with broker v17, release-web acceptance in a fresh disposable
profile verified broker-key confirmation, vault creation, metadata loading,
SSH-origin refusal without losing the nonsecret draft, key clearing after refusal,
corrected HTTPS-origin save, lock hiding metadata and automatic reload after
unlock. The synthetic key was absent from DOM text and attributes, the vault file
was mode 0600, agent access stayed off and the deliberately stopped gateway stayed
stopped. The temporary browser tab, web server and broker were closed afterward.

## Authenticator removal

Desktop and confirmed loopback-web Security offer removal for a known unlocked enrolled vault.
The confirmation requires both password and an unused code, including after
recent authentication; cancel sends no mutation. Broker v23 adds the encrypted
request, while native/CLI use the existing removal operation. Only a successful
broker acknowledgement reports removal, followed by refreshed state. Lock or
loss of confirmed state unmounts its inputs. TUI vault controls remain unavailable.
Network web sign-in needs the authenticator, so ordinary encrypted channels
cannot remove it. Only an updated trusted loopback bridge can open the local
scope; neither browser input nor a second handshake can upgrade a channel.

Owning tests cover old-peer refusal, both-factor mapping and redaction, encrypted
rejection without storage changes, disabled inputs, and fixed-time replay,
removal and persistence. Actual release-web testing with an empty synthetic
vault verified reused-code and wrong-password refusal, cleared fields, cancel,
external-lock revocation, successful removal and password-only reopening.
Global agent access stayed off and the gateway stayed stopped. No credential
entries, real accounts or model calls were used. Native desktop interaction
remains unverified.
