# CLI contract and RustyClaw compatibility

Desktop is primary; the CLI is a supported interface for users, SSH and automation,
not an internal debugging path. Both use the same typed commands, lifecycle
controller and security/authentication rules. New application-owned output and
configuration use TOML; owned wire APIs use bounded MessagePack. Keep diagnostics
on stderr, output on stdout, meaningful exit codes and no secrets in argv/env/logs.

Current headless build: `cargo build -p agent206 --no-default-features`.
Use `--data-dir` for an isolated profile. Before a client command connects, choose
the profile's gateway once with `gateway setup --local` or `gateway setup --ssh
ssh://user@host[:port]` (an unknown host prints its key fingerprints; rerun with
`--trust SHA256:...` after verifying one out of band). That first gateway is the
profile's default; `gateway setup --name NAME ...` saves another beside it, and
`gateway list`, `gateway default NAME` and `gateway forget NAME` show the list,
move the default and remove one that is not the default. `--gateway NAME` points
one command at a named gateway and `--remote ssh://user@host` at an unsaved
endpoint; the two cannot be combined. The desktop and terminal clients start
on the gateway `--gateway` names (or the default) and switch between the
profile's gateways on their Gateway page; the web bridge still reaches one
gateway, the default or `--remote`, and refuses `--gateway`. `vault` commands act on this
computer's vault only. Setting up the default gateway again replaces a damaged
`connection.toml`, keeping each old file as a new `connection.toml.damaged-N`.
Unconfigured client commands fail
without launching a gateway. With no subcommand, the app launches the desktop, which
gpui draws; `desktop --webview` opens the earlier app in the system's web view. `tui`
(alias `ui`) explicitly launches the shared terminal UI when built with that feature.

The TUI currently refuses vault controls because its pinned renderer does not
keep password input private. Use the desktop client or `agent206 vault --help`
for supported vault commands on the gateway host. This restriction also applies
to the TUI's initial setup, imports and API-key entry; CLI vault prompts are
separate from the affected TUI renderer.

| RustyClaw command family | Agent 206 now | Required follow-up |
| --- | --- | --- |
| desktop / tui | desktop [--webview], tui / ui | Terminal interaction and graphics acceptance |
| status | status: process, build/outdated check, and live workspace counts; gateway status: process and build only | Richer API-sourced usage, profile selection UX |
| setup / onboard (gateway target) | gateway setup --local / --ssh with fingerprint review; same saved TOML as the desktop/TUI setup screen | Gateway security enrollment (vault/TOTP) after target selection |
| gateway start / stop / restart / status | Same nested commands, plus reconnect and cancel-restart; `gateway restart` drains active runs and downloads before restarting by default (`--now` interrupts immediately); stop-gateway compatibility entry point | Verified installers/updaters and real SSH acceptance |
| setup / onboard / configure | setup [--local \| --ssh URL [--trust FP]] [--skip-totp]: chooses the gateway when asked, then on a local profile creates or unlocks the vault, offers TOTP enrollment and pairs a running gateway through the same broker requests as the GUI, skipping finished steps. While the local gateway runs and has no provider account, it offers one from the provider library (list number, id, or `id:ID` for an id made of digits), takes the preset's endpoint or a typed one checked by the gateway's endpoint rule, and with an unlocked vault uses a credential already bound to that origin or stores a new API key from a hidden prompt, bound to that origin only, and pairs the gateway with the vault on the same authenticated connection if it is not paired yet; it then saves the account and fetches its model list from the API, showing a failed fetch with its cause. It prints the doctor report last. A closed stdin declines every step. Remote profiles are told to run setup on the gateway host | onboard/configure aliases only if semantics match (the GUI Get started page shows the same steps) |
| config get / set / unset | settings exports TOML; settings --apply FILE uses revision-checked shared API (including `program_directories`, the extra directories sandboxed commands may run programs from, and `git_credentials`, the `origin`, `username` and vault `credential` `git_push` and `git_fetch` use for each forge, with an optional `forge` (`kind` GitHub, GitLab or Gitea, and `api`) for the pull request tools, which read, open, comment on (also on lines of their changes) and merge pull requests) | Reviewed field-level commands and parity aliases |
| command / ask / chat | new TITLE, chat THREAD [TEXT] [--image PATH ...] [--input-format text\|stream-json] [--output-format text\|stream-json] [--json-schema PATH] (up to four PNG, JPEG, GIF or WebP images of 2 MiB; headless NDJSON streaming and JSON Schema response validation described below), steer THREAD TEXT (add a message to the running native run, answered before it ends), pause THREAD / resume THREAD (hold the native run and its subagents before their next model round), running (every conversation with a response in progress as TOML: parent, paused/held, waiting approvals and questions), cancel THREAD, compact THREAD (summarize all but the latest turn of a native conversation; `cancel` stops it; refused with a conflict when there is nothing to compact); search QUERY [--limit N] prints the messages matching it in every conversation as TOML hits; tools list/permit/budget THREAD (budget takes --rounds, --tool-calls and an optional --tokens per run) and approvals list/approve/deny/mode (mode THREAD ask-always|ask-changes|auto-edits|auto-commands|dont-ask sets how often the conversation asks before tools you have not set) and prompts list/choose/answer/decline for the native tool loop; plan THREAD prints the checklist the conversation's models keep with `plan_update` as TOML `steps` (text and status); usage THREAD prints the provider-reported tokens and cost of every run of the conversation, alone and with its subagents, as TOML (sums, counts of reports without a figure, and requests that ended before a finished response) (answer from a second terminal while chat waits) | Interactive inline approval prompts and file prompt helpers |
| model / providers | providers presets/add, refresh-models; API-only catalogs; existing accounts edited through settings --apply, matching the GUI Connections editor | Field-level account editing, model/account inspection and selection commands with no static model defaults |
| secrets | vault init/unlock/lock/status/stop, import FILE [--apply] (broker-held review, source identity and password/TOTP checks without starting a gateway), pair, list, add (with `--kind ssh-key`, a new Ed25519 key, or with `--key-file PATH` an Ed25519 or ECDSA key file decrypted with a prompted passphrase, printing the public key; its `--destination`s are `ssh://host[:port]` servers), adopt (untyped legacy entries, optionally renamed with `--as`), policy, bind, enable/disable, delete, agent-access, agents NAME (a credential's agent access list) and agent NAME AGENT use\|lease\|lend\|enable\|disable\|remove (step-up, broker v25), leases [--credential NAME] [--agent ID] [--ticket UUID] (credential leases with their business case and state) and lease approve\|refuse\|revoke ID (approve needs step-up, broker v27), owner NAME [--agent ID \| --user] (who owns a credential, or give it to an agent or back to you, step-up, broker v32; `list` shows owners), forget-agent ID (step-up; credentials the deleted agent still owns become yours, disabled), reveal (step-up), totp enroll/remove, all through the vault broker. `vault --environment NAME ACTION` acts on an unlocked environment's own vault instead (broker v39), stepping up on the main vault, which vouches for one step-up inside; opening, pairing and stopping an environment's vault go through `agent206 environments` | Form and payment entry; recovery codes; migration of vaults protected by key files; remote broker over SSH; advanced credential-editor GUI parity |
| environments | environments list / create NAME [--icon --color --lock-minutes] / change NAME [--rename --icon --color --lock-minutes] / unlock NAME / open NAME [--webview] / lock NAME / lock-all / delete NAME --yes: sealed environments whose records and keys the main vault holds (broker v38, docs/spec/environments.md). Create, unlock and delete need step-up. Unlock starts the environment's own vault broker with its key on a private pipe, then its sealed gateway (encrypted database and images, no log output), which stops when the environment locks. `open` shows an environment in a desktop window of its own (a process of its own, writing no log): a band in its colour with its name and a Lock button sits above every page, and while it is locked the window shows only the band and an unlock form that steps up on the main vault. An environment locks by itself after its lock period without input in its windows (broker v39); the band warns 30 seconds before, and a window that sees its environment lock starts afresh. `--gpui` opens the window of the gpui app, of which an environment has one: opening it again brings it to the front. `list` shows the time left. Local only | `--environment NAME` on gateway commands, sealing agent files, skills and extensions, step-up inside an environment for its own credentials |
| import | import review-rustyclaw /absolute/source, import review-claude-code /absolute/settings-directory and import review-codex /absolute/config-directory (gateway-host TOML reviews; Claude Code carries only an explicit Anthropic endpoint, Codex only `[model_providers]` endpoints as OpenAI-compatible connections); import apply-review ID --provider INDEX --messenger INDEX (repeatable zero-based indices, source/target checked); import rustyclaw [PATH] previews through isolation, listing SOUL.md/IDENTITY.md as personality; `--apply --personality-project P` offers that personality to project P's default agent and saves it only on a typed yes; --apply uses the same reviewed vault broker operations as Security and vault import, adds missing provider accounts and disabled messenger entries, and writes receipts; --skip-vault / --skip-providers / --skip-messengers | Cline, DeepSeek Harness and broader Claude Code and Codex data adapters in imports.md; remote SSH vault migration, key files and rollback |
| mcp | mcp-servers list/enable/disable/connect/disconnect; entries, stdio or remote over HTTP, added through settings --apply (docs/mcp.md) | Field-level add/edit commands |
| skills / registries | skills list/show/enable --digest/disable, each with --project ID-OR-NAME for a project's .agent206/skills (approval pinned to the reviewed content, per project for project skills, docs/skills.md); extension list, grant ID [--capability C…], enable/disable ID, panel ID PANEL [--project P] [--press BUTTON], tool ID TOOL [--project P] [--args TOML], install MANIFEST MODULE (arrives disabled, nothing granted; installing a new version updates it), uninstall ID, install-proposal DIGEST and dismiss DIGEST for packages agents prepared (list shows them), all through the gateway's extension policy | Registry install/search, skill install, export |
| agents / staffing | `agents` lists agents and unusable agent files as TOML; `agents show ID` prints the agent file and, on stderr, its digest; `agents create ID [--file FILE\|-]` and `agents edit ID [--file FILE\|- --digest D]` read the file or open `$VISUAL`/`$EDITOR` (a template, or the current file guarded by its digest, so an agent changed elsewhere is a conflict; an edit that does not parse is kept in a named file); `agents disable\|enable ID`; `agents delete ID --digest D` (refused while staffed); `agents personality --project ID-OR-NAME` shows the project's `SOUL.md`/`IDENTITY.md` beside its default agent's personality and saves them as that personality only on a typed yes; `agents start ID --project ID-OR-NAME [--title T]` starts a conversation with a staffed, enabled agent and prints its ID; `agents migrate` prints what moving agent profiles, teams and conversations without an agent over to agents would change, and its digest; `agents migrate --apply D` applies only that plan, and `agents migrate --remove-old D` removes the migrated profile and team files the plan with digest D lists (AGT-080–AGT-083); `staffing [--project ID-OR-NAME]` lists staffing records as TOML; `staffing set AGENT --project P [--allow CAP]... [--revoke CAP]... [--tool NAME=allow\|ask\|deny\|default]... [--rounds N] [--tool-calls N] [--tokens N\|none] [--daily-tokens N\|none] [--default]` changes only the options given, naming the record it read, and grants only capabilities toward the project (what acts beyond it is the agent file's `everywhere`; an older record's grant of it is dropped); `staffing remove AGENT --project P` (docs/spec/agents.md) | Desktop, web and terminal agent pages |
| folders | `folders` lists the folders agents may use outside a project as TOML (path, read or write, holder, end, the agent's reason); `folders grant PATH [--write] [--agent ID \| --conversation ID] [--minutes N]` grants one to your own conversations, one agent or one conversation, until revoked or for N minutes; `folders revoke ID` (docs/spec/authority.md, FILE-030) | Settings, Commands & git; chat card for agents' requests |
| trust | `trust` / `trust list` lists known projects and workspace trust records as TOML (showing which canonical paths are trusted vs Restricted Mode); `trust allow PROJECT-OR-PATH [--note TEXT]` explicitly trusts a project's canonical root or directory path through `Command::SetWorkspaceTrust`; `trust restrict PROJECT-OR-PATH [--note TEXT]` returns it to Restricted Mode and immediately withdraws restricted capabilities and in-flight calls (docs/spec/authority.md, AUTH-039) | Workspace Trust banner and Settings controls in the web client |
| peer | `peer` lists the gateways paired with this one (name, fingerprint, key); `peer pair NAME --key 'ssh-ed25519 …'` shows the key's fingerprint and changes nothing; `peer pair NAME --key … --fingerprint SHA256:…` pairs only when that is the key's fingerprint; `peer unpair NAME` (FED-001, FED-003) | None yet |
| swarm / projects | project NAME ROOT [--create] creates a coordinator (--create makes a missing ROOT; a root inside the gateway's state or a credential store is refused); snapshots retain linked threads; profiles lists the agent profiles subagents can start from and unusable profile files as TOML (docs/agent-profiles.md); teams lists agent teams and unusable team files, and teams start TEAM --parent ID starts one on a conversation (docs/agent-teams.md); `work list [--project UUID]`, `work goal add PROJECT TITLE OUTCOME [--parent UUID]`, `work goal status GOAL active\|paused\|achieved`, `work item add PROJECT TITLE [--description TEXT] [--goal UUID] [--parent UUID] [--priority low\|normal\|high\|urgent] [--profile NAME\|--team NAME]`, `work item status ITEM STATUS [--reason TEXT]`, `work item assign ITEM (--profile NAME\|--team NAME)` and `work item start ITEM` manage project goals and profile/team-assigned work (docs/paperclip-operations.md); `ticket list PROJECT [--status S]… [--assignee user\|AGENT] [--owner user\|AGENT] [--parent UUID] [--text T] [--before N] [--limit N]`, `ticket show\|history\|trail TICKET`, `ticket new PROJECT TITLE [--brief TEXT] [--goal] [--criterion TEXT]… [--priority P] [--owner user\|AGENT] [--parent UUID] [--depends-on UUID]… [--link KIND=TARGET]… [--backlog]`, `ticket comment TICKET TEXT`, `ticket assign TICKET user\|AGENT`, `ticket status TICKET backlog\|ready\|waiting-user\|waiting-outside --reason TEXT\|waiting-tickets --on UUID…\|reopen`, `ticket close TICKET [--cancel REASON]`, `ticket check TICKET CRITERION EVIDENCE`, `ticket criterion add\|remove`, `ticket watch list`, `ticket watch add (--ticket UUID\|--agent ID\|--project UUID) --to DEST --on closed\|waiting\|failed\|review…` and `ticket watch remove ID` (watchers that post ticket events to a messenger; `ticket history` shows each post's delivery) and `agent queue AGENT` manage tickets, the gateway's work orders (docs/spec/tickets.md), printing TOML; `trigger list [--project UUID]`, `trigger add PROJECT AGENT --name N (--title T [--brief TEXT] [--goal] [--criterion TEXT]… [--priority P] [--parent UUID] [--link KIND=TARGET]… [--no-coalesce]\|--message TEXT --conversation UUID [--deliver-to DEST]) (--at\|--in\|--every [--anchor]\|--cron [--zone]\|--on opened\|closed\|commented\|status=S… [--if-assignee P] [--if-owner P] [--if-priority P] [--if-parent UUID] [--if-link TARGET])`, `trigger edit ID --revision N` with the same arguments, `trigger enable\|disable\|fire\|firings\|remove ID` manage triggers that open a ticket for an agent, or send a message into one of its conversations, on a clock or when a ticket of the project changes (docs/spec/triggers.md); `graph list\|show\|save FILE\|enable\|disable\|delete [--agent ID\|--project UUID]` manages decision graphs, saved from TOML or JSON (docs/spec/graphs.md); `user` names the user and `agent:ID` an agent whose id is `user` | Cross-project goals, automated status changes, approval queues and autonomous task planning |
| messenger | messenger list/add/set/remove/enable/disable/allow/disallow/allow-sender/disallow-sender/connect/disconnect/test (test posts a fixed test message to an enabled webhook, or with --chat to an allowed chat of a connected messenger): entries are added disabled with no chat allowed; kinds are telegram, matrix, discord, slack, irc, signal, beeper and webhook (a webhook's credential is its whole URL, its --endpoint the URL's origin and --format text, discord or teams; it only sends, through the approved `send_message` tool; beeper's credential is the Beeper Desktop API token and its endpoint defaults to Beeper Desktop on the gateway's computer; matrix needs --endpoint, its homeserver; slack needs --app-credential, its app-level token; irc needs --endpoint ircs://host[:port] and --login, its services account, and folds channel and account names as the network does; signal needs --endpoint, its signal-cli daemon's unix:// socket or loopback tcp:// port, and --login, the account's +number or ACI, and takes no credential); the token is a vault credential name; edits go through the revision-checked settings API (docs/messengers.md); the GUI Messengers page uses the same settings and commands | More services |
| cron | schedule list/add/pause/resume/run/runs/deliver/remove: deliver ID [TO] posts each run's reply to a webhook or name/chat (none stops); runs ID prints the job's latest runs, newest first, as TOML; add THREAD --name with --text, --heartbeat (send the project's HEARTBEAT.md; HEARTBEAT_OK replies are quiet) or --trigger EXTENSION/TRIGGER [--args TOML] [--text] (send an extension trigger's report when it fires) and one of --at, --in, --every [--anchor] or --cron [--zone] (docs/schedules.md) | Agent-requested jobs |
| web search | search-services list / add NAME --api brave\|exa\|searxng [--credential CRED] [--endpoint URL] (SearXNG takes no key) / remove NAME: the services the `agent206.web` extension's `web_search` tool queries (key named by its vault credential, bound to the endpoint's origin; edits go through the revision-checked settings API), as on the Connections page | More services |
| hub | `hub search QUERY [--limit N]`, `hub files REPO_ID`, `hub download ID-OR-NAME REPO_ID FILE_PATH`: Hugging Face Hub GGUF search, quantization/file listing and verified download into a configured Joshua instance's model directory (as on the Joshua settings page). Joshua engine instances themselves are configured through the app's Settings → Joshua; there is no `agent206 joshua` subcommand | Release-archive checksum binary installs without cargo, real model inference |
| doctor | doctor [--toml]: non-mutating checks of the profile, gateway, vault broker, pairing and provider credentials/catalogs; exits non-zero when something must be fixed; never starts the gateway or broker. doctor --repair [--yes] offers each available repair and asks before making it (closed input answers no): clears group/other bits on the profile directory and on the local vault file and its directory (symbolic links refused; an entry its owner cannot read is changed through /proc on Linux and reported if /proc is missing), and refreshes a missing or stale model list through the gateway's RefreshCatalog command when the provider's credential is usable; then checks again and exits non-zero if a repair failed or problems remain. `--toml` lists the offered repairs under `repairs`; the Gateway page's Health checks card offers the same repairs as buttons | Repairs that need a user decision (vault password, credentials, gateway target) stay manual |

Other current commands include backend presets/configure/select/login (ACP agents: docs/acp-agents.md), acp THREAD (serves a conversation to an editor over ACP: docs/acp-agents.md),
`localharness [--stdio | --ws-loopback [ADDR]]` (optional Local Harness SDK `protojson` bridge, `INT-019`: `--stdio` speaks bounded 4-byte little-endian length-prefixed or newline-delimited `protojson` over stdin/stdout; `--ws-loopback [ADDR]` defaults to `127.0.0.1:0`, refuses any non-loopback address, prints a one-time startup handshake JSON line on stdout with its URL and per-session random bearer token, and requires `Authorization: Bearer <token>` or `X-LocalHarness-Token` on WebSocket upgrade checked in constant time; refuses sealed environments per `ENV-007`; routes every session, turn, approval and cancellation strictly through the gateway `Command` API with bounded 2 MiB frames and automatic turn cancellation on disconnect),
downloads, Git status, document reads, durable events, `activity [--before SEQ]
[--limit N]` (the gateway's notable events newest first as a TOML page, without
conversation or download progress notices), ACP/MCP, web and render.
Use `agent206 --help` and subcommand help for the actual supported tree.

## Antigravity compatibility listener (`web --compat-antigravity`)

`agent206 web --compat-antigravity` additionally serves the documented
Antigravity Connect HTTP+JSON surface (GW-030–GW-035) beside the web client. It
is off by default and is never started by any other command.

- Paths: `GET /healthz`; `product.v1.ConversationService`
  (`CreateConversation`, `ListConversations`, `GetConversation`,
  `UpdateConversation`, `DeleteConversation`); read-only
  `exa.language_server_pb.LanguageServerService` (`GetAllPlugins`,
  `RefreshMcpServers`, `GetSidecars`, `GetSidecarEvents`, `ListSidecarLogFiles`
  and the server-streaming `GetSidecarLogs`).
- Loopback (default): the command prints a token that is separate from the
  browser's. Send it as `x-antigravity-csrf-token`, `x-codeium-csrf-token` or
  `Authorization: Bearer`, with `Host` `127.0.0.1:PORT` or `localhost:PORT`, no
  foreign `Origin`, and `Content-Type: application/json`
  (`application/connect+json` for `GetSidecarLogs`).
- With `--listen`: served over HTTPS only, on the same names as the web client,
  and callers send the bearer that `/api/sign-in` issued after a code from the
  vault's authenticator. A static token is never accepted off loopback.
- A sealed environment's profile is refused on every request with
  `failed_precondition` (ENV-007).
- Every request is translated into ordinary gateway commands. Conversations are
  created in chat mode with no subagent models; `model_alias` resolves only
  against unexpired provider catalogs the gateway holds, and an unknown or
  ambiguous alias is refused rather than replaced. A `prompt` needs a
  `model_alias` and runs through the gateway like any other `Send`. Approving,
  granting, unlocking and restarting the gateway are not part of this API.

Known gaps: `workspace_uris` on `CreateConversation` is refused and listed
conversations report no workspace URIs (open folders as projects in the app);
`RefreshMcpServers` reports current server state and does not reconnect;
`GetAllPlugins` ignores `workspace_uris` and lists the profile's extensions
(with their granted capabilities), MCP servers and approved skills;
`GetSidecars` describes the gateway, Joshua instances and MCP servers (extensions
run inside the gateway and are not sidecars); sidecar logs are the gateway's
journal events for that process (`journal.log`) and a Joshua instance's install
output (`deploy.log`), and only `journal.log` can be followed.

Headless work starts require an explicitly allowed delegation model: use
`work model allow PROJECT PROVIDER MODEL` with a provider UUID and an API-discovered
model ID. `work model deny` revokes the allowance. `work item start` prints the
linked conversation ID and exits nonzero if the assigned run fails or is cancelled.

Status/reconnect must not launch a missing or deliberately stopped gateway.
Explicit start/restart can resume it. Stop/restart wait for bounded cleanup and
verified acknowledgement; never kill a guessed PID. Local stop also persists for
an offline profile. Failed cleanup restores work admission while leaving already
cancelled work cancelled. Repeated start preserves the running connection.
Scripts must distinguish a
running process from completed security enrollment. Missing remote capabilities,
unknown metadata or offline workspace counts must be reported honestly.

RustyClaw aliases should be added only when semantics match. Never translate its
WebSocket endpoint flags into an unverified SSH connection, import static curated
model defaults, activate foreign hooks/plugins, or claim unsupported setup/auth
commands work. Test actual CLI workflows and policy denials with the real binary.

`agent206 [--data-dir PATH] vault channel-key` prints the current broker's public
identity key for the web Security page. Verify it through a trusted terminal
before entering a vault password in the browser. It is public and changes when
the broker restarts. See [web vault setup](web-vault-setup.md).

The shared Security page now reads bounded typed credential metadata and adds
API keys with per-use approval through broker v17. The CLI keeps the broader
`vault add`, `adopt`, `policy`, `bind`, enable/disable, delete, agent-access and
step-up reveal operations. Global agent-access enable/disable is also available on
the shared desktop/web Security page through the same broker step-up policy
(encrypted panel support requires broker v18). Per-credential enable/disable also
uses shared Security controls with broker step-up (encrypted support requires v19).
Destination-list replacement is also available through shared Security controls
with broker step-up (encrypted support requires v20); the panel accepts exact
origins only, while CLI `vault bind` keeps its existing URL normalization.
Policy editing is also available in shared Security controls through broker step-up
(both desktop and web policy editors require v21's atomic metadata-size check;
the native opcode and ordinary CLI compatibility are unchanged). Skill/trigger identifiers are preserved
exactly; an empty scope list permits no uses. Value editing remains a CLI operation.
TUI vault controls remain unavailable.
No additional agent-facing secret tool is introduced.

Authenticator removal is also available in desktop and loopback-web Security. It requires
both the vault password and an unused current authenticator code, even with
recent authentication. The encrypted panel requires broker v23; the existing
native `RemoveTotp` request and CLI compatibility are unchanged. Network web
channels cannot remove the authenticator they need for future sign-ins; arrange
access through desktop, loopback web or the trusted CLI first.

Security credential rows share the CLI's broker-owned deletion and step-up checks.
The UI requires a separate exact-name confirmation and reloads metadata after a
confirmed result. The encrypted web request requires broker v24; native CLI
`vault delete` keeps its existing protocol compatibility. Other entry kinds,
legacy adoption and reveal still require the trusted CLI, or for reveal the desktop
app, which asks the broker itself and shows a value for a minute after step-up.

SSH private-key files and vault encryption key files are separate workflows.
`vault add --kind ssh-key --key-file PATH` stores an SSH credential through the
broker. Migration of a vault protected by an encryption key file remains pending.

## Headless NDJSON streaming and `--json-schema` (`INT-019`)

`agent206 chat THREAD [TEXT]` supports machine-readable streaming and structured
output validation for automation and external harnesses while executing every
turn, steer, cancel, tool call and approval through the standard gateway `Client`
API (never bypassing gateway policy or vault boundaries):

- `--input-format <text|stream-json>` (default `text`):
  - `text`: sends the positional `TEXT` argument (and optional `--image` paths) as a single turn.
  - `stream-json`: requires `--output-format stream-json`; omit positional `TEXT`; reads newline-delimited JSON objects from stdin (max 256 KiB per line; blank lines ignored; up to 16 follow-up `user_message` entries may be queued while a turn is active without blocking `steer`/`cancel` controls). Supported input objects:
    - `{"type":"user_message","text":"..."}` — sends a user turn through `Command::Send`.
    - `{"type":"steer","text":"..."}` — steers an active native run through `Command::Steer`.
    - `{"type":"cancel"}` — cancels the active run through `Command::CancelRunOf` (or `Command::CancelRun` when idle).
- `--output-format <text|stream-json>` (default `text`):
  - `text`: prints the completed `Reply::Thread` as TOML on stdout (single-turn `--input-format text` only).
  - `stream-json`: emits one single-line JSON object per line on stdout for every lifecycle milestone and streamed delta. Every event carries `schema_version: 1`, `thread_id`, and a `type` discriminator:
    - `session_init` (`title`, `mode`, `backend`, optional `json_schema`)
    - `turn_start` (`turn`, optional `message_id`)
    - `reasoning_delta` (`message_id`, `delta`)
    - `reasoning_replace` (`message_id`, `text` — emitted when a backend replaces prior streamed reasoning text)
    - `text_delta` (`message_id`, `delta`)
    - `text_replace` (`message_id`, `text` — emitted when a backend such as Codex replaces prior streamed text)
    - `tool_call` (`message_id`, `call_id`, `tool`, `arguments`, `digest`, `state`)
    - `tool_result` (`message_id`, `call_id`, `tool`, `state`, optional `output`, optional `error`)
    - `approval_required` (`approval_id`, `message_id`, `call_id`, `tool`, `arguments`, `digest`, `capabilities`)
    - `turn_complete` (`turn`, `state`, optional `message_id`, `text`, optional `usage`, optional `structured_output`)
    - `error` (`error`: structured, redacted `ErrorReport` with `kind`, `message`, `source` chain, and optional `correlation`)
- `--json-schema <PATH>`:
  - Reads a bounded JSON Schema file (max 256 KiB) and validates its schema syntax upfront (Draft-07 / 2020-12 subset: `type`, `required`, `properties`, `additionalProperties`, `items`, `enum`, `const`, `minLength`/`maxLength`, `minimum`/`maximum`, `exclusiveMinimum`/`exclusiveMaximum`, `minItems`/`maxItems`, `anyOf`/`oneOf`/`allOf`, boolean schemas, and standard non-validating annotations `$schema`, `$id`, `$comment`, `title`, `description`, `default`, `examples`, `readOnly`, `writeOnly`, `deprecated`) before sending any request to the gateway. Unsupported or unknown keywords (such as `$ref`, `pattern`, `format`, `multipleOf`, `not`, `if`/`then`/`else`) are rejected at compile time rather than silently ignored.
  - Compares numeric values using exact decimal arithmetic (no `f64` precision loss on large integers or decimal literals).
  - Appends a structured-output requirement to outgoing user turns and validates the final assistant response JSON against the compiled schema.
  - On validation failure, emits a structured `error` event (in `stream-json` mode), does not emit `turn_complete`, and exits non-zero.
