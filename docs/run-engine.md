# Native run engine and tool hosts

The gateway runs the tool loop for native providers
(`crates/runtime/src/gateway/run.rs`). External coding backends (Codex, Claude
Agent) run their own loops and are not covered here.

## One run

A `Send` on a native conversation runs rounds until the model answers without
tool calls, a budget is used up, or the user cancels:

1. List every tool host's tools for the conversation's scope and offer the model
   only those whose effective permission is not Deny.
2. Stream the response. Text deltas are journaled as before; tool calls are
   assembled from OpenAI-compatible `tool_calls` deltas, Anthropic `tool_use`
   blocks with `input_json_delta`, or Gemini `functionCall` parts (whose
   `thoughtSignature` is stored and sent back). An OpenAI stream is complete only
   with both a finish reason (including `tool_calls`) and `[DONE]`. Reasoning
   the provider streams (OpenAI-compatible `reasoning_content` or `reasoning`,
   whichever comes first in a delta; Anthropic `thinking_delta`; Gemini
   `thought` parts, requested with `thinkingConfig.includeThoughts` only for
   models the Models API reports as thinking) is journaled the same way into the
   reply's `reasoning`, up to 128 KiB (`MAX_REASONING_TEXT`; beyond it the rest
   is dropped and `reasoning_shortened` is set, without failing the reply). It
   is shown collapsed above the reply and is never sent back to a model, nor
   given to compaction or message search.
3. Record the calls on the assistant message. Argument text is parsed; a code fence
   or surrounding prose and trailing commas are repaired (`healed`), truncated or
   non-object arguments fail that call, and an identical call later in the same
   response is `Skipped`. A top-level value whose tool schema declares another
   scalar type is converted when the conversion is exact (a number or boolean
   to a string, `"7"` to an integer, `"0.5"` to a number, `"true"`/`"false"`
   to a boolean); that also marks the call `healed`, and the converted text is
   what approvals bind to. Anything else is left for the tool to report. When
   the model requests the same call (tool and argument text) five or more
   times in a row, across rounds and whatever became of the earlier requests
   (denied, invalid or run), the call records the run length (`repeated`), the
   trace shows it, and the result the model reads starts with a note that
   requesting it again will not change an unchanging result; the call still runs,
   since polling a process or rerunning tests repeats legitimately. Missing or
   repeated provider call IDs are replaced.
   Calls are recorded in order while their arguments fit in the conversation's
   remaining storage, keeping a reserve for settling this response's calls and
   for the next round (the longest reply the provider path accepts, the most
   reasoning a reply keeps, its metadata and its own settlement); the rest fail with a `Storage` report and no stored
   arguments, and the run goes on. Tool outputs are likewise cut to the space
   above that reserve. A round never starts without room for its reply; if that
   room is gone the run fails with `HistoryFull` instead of streaming a reply it
   could not store.
4. Decide each call in order against the conversation and its ancestors as they
   are now (a permission, grant or budget narrowed mid-run applies to the next
   call), then run it, ask first, or refuse it.
5. Send every call's result text back in the protocol's own shape and repeat.
   Arguments are replayed as recorded: the canonical object a call ran with, or
   exactly the text the model sent when it could not be used. OpenAI replays that
   text as its argument string; Anthropic and Gemini accept only an object, so it
   is replayed verbatim as `{"unparsed_arguments": "<text>"}` beside the error
   result, never as an invented `{}`.

`Thread::usage` is the final model request's usage, which is what the context
widget compares with the model's limit. `Thread::run_usage` sums every request of
the run for cost; a count any request did not report leaves that total unknown.
It is cleared when a message is sent and set only when the run completes, so a
failed or cancelled run shows no cost rather than the previous run's.

`Thread::usage_total` keeps a running total over every run of the conversation:
each finished response of a native round or a compaction summary (automatic or
asked for), and each coding-backend run's reported total, whether or not the run
finished. Each figure (input tokens, output tokens) is a sum of what was
reported plus a count of reports that left it out. Cost is kept per provider
connection (`UsageTotal::costs`) and never added across providers, whose
currencies and billing may differ. Requests that ended without a finished
response (failed or cancelled) are counted as `incomplete`: a provider may have
charged for them, but none reported usage. A coding-backend run that failed
before its proxy sent any request to the provider is not counted. A
conversation saved before totals were kept has `from_start = false`.
`UsageTotal::exact` gives a figure only when it was counted from the start with
no missing report and no incomplete request; otherwise clients show the sum as
"at least". `UsageTotal::with_subagents` adds the totals of every
subagent conversation below one. The conversation's details dialog shows both, and
`agent206 usage THREAD` prints them as TOML.

Every call ends with model-facing result text and, unless it succeeded, a
structured `ErrorReport` that clients display. When a tool reports its own
failure (`ToolOutput::is_error`), the model receives the tool's text and the
report carries it as its cause, bounded like any report message; it is attached
after the report is logged, so tool output never reaches the logs. Budget exhaustion fails the run
with a `PermissionDenied` report; cancellation leaves it `Cancelled`. A gateway
restart cancels unfinished calls and drops pending approvals.

### Pausing a run

`PauseRun { thread }` holds a conversation's native run, and the native runs of
every conversation it delegated to, before their next model round, the same
boundary steered messages join at (composer Pause, the command palette or
`agent206 pause THREAD`). A round already under way finishes first: its reply,
tool calls and approvals are not interrupted. A round looks for a pause when it
starts, before an automatic compaction, and last just before its model request,
so a pause made while the round lists its tools or compacts still holds that
request; one made after the request is sent holds the round after it. While a
run waits, its
conversation is marked `held`, so clients show it as paused, or as waiting on a
paused parent. `ResumeRun` lets it continue; `CancelRun` still ends it. A pause
is refused with a conflict when no native run is going (a manual compaction is
not one), and is lifted when the
run ends or the gateway restarts. Agents cannot pause or resume runs.

### Steering a run

`Steer { thread, text }` adds a message to a native run while it works, from the
composer (Enter while the response runs), `agent206 steer THREAD TEXT` or a
parent's `helper_send`. It is refused with a conflict when the conversation
has no native run taking messages (none is going, it is ending, or it belongs to
another coding engine) and is sized like `Send`, room for its reply included.
The message waits in `Thread::steering` and joins the conversation as an
ordinary user message at the start of the next round: after the cancellation and
storage checks and before the compaction check, so it is counted and never
summarized away, and never between a reply and its tool results. A run whose
model has just answered without tool calls continues for a message waiting then,
within its round budget. The run stops taking messages in the same critical
section in which it finds none waiting, so a message is either answered or
refused. Messages left when a run fails or is cancelled, or when the gateway
restarts, stay in the conversation after its outcome (a failure's report
included) rather than being dropped. A message steered while the run's last
round answers cannot be answered within the round budget, so the run fails
with the typed round-budget error and the message follows it. A run whose start
cannot be saved is withdrawn, so it takes no messages and cannot be cancelled.

## Permissions

`Thread::tool_permissions` holds the user's Allow/Ask/Deny per model-facing tool
name. An unset tool gets its own default (`tools::unset_permission`, shown as
`ToolOffer::default`): Allow for a tool that only reads, Ask for one that
declares a capability that changes things (`Capability::changes_things`:
editing files, running commands, git writes, reviews, downloads, the browser,
credentials, subagents) or marks itself `ToolSpec::side_effects` (starting,
steering or stopping a subagent, sending a message, adding or removing a
schedule, proposing an extension package, which replaces any pending proposal
for that extension), never above the host's policy. A tool that waits for the
user in an app (`ToolSpec::waits_for_user`: `ask_user`) is denied by default
where a messenger chat drives the conversation or an ancestor, since the
chat cannot show the question and the messenger waits for the turn. Defaults replaced deny-when-unset because,
with every unset tool denied, a new conversation sent the model no tools at
all. Capabilities are still denied until granted, so a default never reaches
beyond the conversation's grants. A delegated conversation's withheld
delegation tools are stored as an explicit Deny. The enforced permission is
the most restrictive of: the user's setting (or the default when unset), every ancestor conversation's setting, the host's own policy
(`ToolSpec::permission`, for example an MCP server's per-tool policy), and Deny if
any capability the tool declares is outside the conversation's grant within its
mode ceiling or outside any ancestor's current grant within that ancestor's
ceiling. A delegated conversation cannot be set above its parent, and a parent
narrowed later narrows its descendants at their next decision.

### Approval modes

`Thread::approval_mode` (`ApprovalMode`, spec D-21 and AUTH-035 to AUTH-038)
says how often a conversation asks. It changes only what a tool the user has
not set gets (`ApprovalMode::unset`, applied in `tools::unset_in`), never a
user's own Allow, Ask or Deny for a tool, a host's own Ask, a helper's task
scope, or the grant:

| Mode | Label | Tools the user has not set |
| --- | --- | --- |
| `ask_always` | Ask every time | every call asks, reading ones too |
| `ask_changes` (default) | Ask before changes | reads run, changes ask |
| `auto_edits` | Auto-approve edits | also runs tools declaring only ReadWorkspace/WriteWorkspace |
| `auto_commands` | Auto-approve edits and commands | also runs tools declaring only ReadWorkspace, WriteWorkspace, Execute and GitRead (`execute_command`, `process_write`), unless the conversation grants Network, where a command's sandbox shares the host network |
| `dont_ask` | Don't ask | runs every unset tool, except tools using `UseSecret` or `ManageCredentials` |

Tools that wait for the user (`ask_user`, folder requests) keep their default
under every mode, and tools with `side_effects` are lifted only by `dont_ask`.
Pushing, fetching, forge writes, `send_message` and MCP `ask` tools have
host policy Ask, so they ask under every mode. The native command tools
(`exec_tool::COMMANDS`: `execute_command`, `process_write`) keep host policy
Ask too, which caps the user's own Allow for them as before; only a mode that
runs commands lifts it (`tools::mode_lifts_host`). Each level of a conversation's ancestry is decided
under its own mode and the strictest wins, so a helper (which starts with its
parent's mode) never asks less than its parent. `SetApprovalMode` is sent
only by the user's clients (chat window dropdown, `agent206 approvals mode`);
agents have no tool for it. It wakes every run: a pending approval the new
mode no longer asks for runs at once and is journaled `Approved` (older
clients know no other outcome); a decision the user sent first wins, since
`ResolveApproval` hands it over under the same lock the run takes the request
back under. A command the mode lets run reaches the command host with
`ToolRequest::approved` set (`tools::lifted_by_mode`); no other host's call
is ever marked approved without the user's answer. External backends (Codex, Claude Agent, ACP agents) decide within
the grants themselves and do not use the mode.

Each round's system prompt ends with a note naming the tools a host offers
that the conversation may not use only for want of a user setting or grant
(`tools::withheld`; tools a user or ancestor set to Deny, and tools the host
denies, are left out), with the grants each needs, so a model sent few tools
tells the user what would help instead of saying it has none. It carries tool
names and the gateway's capability labels only, never host descriptions.

Withdrawn authority also stops work in flight. `SetToolPermission`,
`ConfigureThread`, `SetBackend`, `GrantExtension`, `EnableExtension`,
`DisconnectMcpServer` and a `SaveSettings` that changes, disables or removes an
MCP server entry wake every run, which re-decides its running call and its
pending approval against the conversation and its ancestors, and lists the tools
again to confirm the call's host still offers that tool with the same
capabilities (an extension the user disabled or ungranted, or an MCP server the
user disconnected or disabled, no longer does). A running call that is no
longer permitted (Deny, or Ask for a call the user did not approve, or a tool
its host withdrew) is dropped, which stops it, and is settled `Denied` with a
`PermissionDenied` report. Withdrawing a host can end its call before the run
sees the change (a disconnected server's session closes), so these commands
signal before they stop any work, and a call that fails while a change is still
unseen is checked the same way before its failure is recorded: if the tool is
no longer permitted, the withdrawal is reported. A call that fails with no
change pending (a server that crashed) keeps its own failure. A pending approval
whose tool is now denied ends with `ApprovalResolved { outcome: Revoked }`. The run continues with the refusal as
that call's result.

`Thread::tool_budget` limits model rounds per run (at least one) and tool calls
decided per run; both are capped at 256 and a delegated conversation cannot be
set above its parent. The budget enforced at each check is, for rounds and for
calls independently, the smallest of the conversation's and every ancestor's
current budget.

`ToolBudget::tokens` optionally limits a run's model tokens: input plus output
as the provider reports them, summed over every request of the run, automatic
summaries included (what the run is billed for, not what the context holds).
The smallest limit along the delegation chain applies, and a delegated
conversation needs a limit no higher than its parent's whenever the parent has
one, so a parent's token budget bounds each subagent. A run is checked after
each request and again, against the current limit, before each further round:
when no further request fits (`used ≥ limit`), its pending calls are stopped
and it fails with `PermissionDenied` (`RunError::Tokens`), so a limit lowered
while a call runs or waits for approval stops the next request. A final reply
that crosses a known limit still completes. With a limit set, usage a provider
leaves unknown fails the run (`RunError::UsageUnknown`), even after a final
reply, which is kept, instead of letting it run or end unmeasured. CLI: `tools budget THREAD --rounds R --tool-calls C
[--tokens T]`.

Commands: `ListTools`, `SetToolPermission` (`None` stores Deny, which is what clients from before defaults meant by it), `ResetToolPermission` (back to the default), `SetToolBudget`, `UpdateToolBudget`, `ResolveApproval`.
CLI: `agent206 tools list|permit|budget` and `agent206 approvals list|approve|deny|mode`.

## Approvals

An Ask call publishes an `ApprovalRequest` in the thread (`ApprovalRequested`
event) with a gateway-generated ID, the exact argument text and its digest
(SHA-256 of tool name and arguments). Only `ResolveApproval` with that ID and
digest answers it; any other digest is a conflict and leaves it pending. A request
is single-use: a repeated identical call needs a new approval. It expires
(`ApprovalResolved { outcome: Expired }`) when the run is cancelled or ends.
Approval IDs never enter model context, and tool hosts receive no handle that
could answer one.

### Contract for clients and messengers

`Command::Send` through `Gateway::request` resolves only when the run ends: to
`Reply::Thread` with the finished thread, which is `Complete`, `Cancelled`, or
`Failed` with its `ErrorReport` in `Thread::error` (a request that is refused
before a run starts is a `Reply::Error`). While a call waits for approval, `Send`
simply stays pending. The approval is published in `Thread::approvals` and as an
`ApprovalRequested` event, never as a chat message; it is answered only by a
`ResolveApproval` request from a trusted client, sent as another request on the
same or another connection. `CancelRun` expires it, and `Send` then returns the
`Cancelled` thread. Covered by
`send_stays_pending_while_an_approval_waits_and_returns_the_finished_thread` and
`cancelling_during_an_approval_wait_expires_the_request` in
`crates/runtime/tests/tool_loop.rs`.

## Tool hosts

```rust
pub trait ToolHost: Send + Sync + 'static {
    fn list<'a>(&'a self, scope: &'a ToolScope) -> BoxFuture<'a, ToolListing>;
    fn call<'a>(&'a self, scope: &'a ToolScope, request: ToolRequest)
        -> BoxFuture<'a, Result<ToolOutput, ErrorReport>>;
}
```

Hosts are added with `Gateway::with_tool_host`. Names are model-facing and
namespaced by the host (1–64 of `[A-Za-z0-9_-]`); a name two hosts offer is
offered by neither. Schemas must be object schemas (32 KiB at most). Results are
capped at 64 KiB, or at the conversation's remaining storage, with a declared
truncation. A tool whose `ToolSpec::whole_output` is set (output only useful
complete, such as instruction text) is instead settled `Failed` with a
`Storage` report when its output does not fit, and none of it is kept. Dropping a `call` future cancels the
call, so a host must stop the work it started. A host failure is an `ErrorReport`
so its kind and causes survive the process boundary.

`ToolScope` carries the thread ID, its project root and its effective
capabilities. `ToolRequest::approved` is true only after the user approved that
exact call, or for a command the conversation's approval mode lets run
without asking.

### Native exec

`ExecHost` (`crates/runtime/src/exec_tool/`) is registered by `Gateway::open`
and offers `execute_command`, plus `process` and `process_write` for
background sessions.

- **Policy.** The spec declares only `Execute` and the host policy is `Ask`, so
  the tool is offered only to conversations granted Execute and every call
  waits for the user's approval of that exact command, whatever the
  conversation's own setting, unless its approval mode runs commands
  (`auto_commands` without Network, `dont_ask`); every command still runs in
  the sandbox below. The host independently
  checks approval (`ToolRequest::approved`) and Execute before starting
  anything, even on a direct call.
- **Arguments.** `command` (run with `sh -c`, 1 byte to 16 KiB, no NUL),
  optional `working_dir` relative to the project root (no `..`, absolute paths
  or symlinks leading out), `timeout_secs` (1–600, default 30) and
  `background` (then 1–3600, default 600). Anything else, including unknown
  keys, is `InvalidRequest` before anything starts.
- **Sandbox.** The command runs under `a206-sandbox`: bubblewrap namespaces
  plus Landlock inside on Linux, a generated Seatbelt policy applied by
  `sandbox-exec` on macOS. Both come from one profile, with `/usr/bin` and
  `/bin` executable, plus the program directories the user chose (below). The
  project is mounted only with `ReadWorkspace` and is writable only with
  `WriteWorkspace`; the host network is shared only with `Network`; gateway
  state and the credential stores under `$HOME` stay hidden even inside the
  project. A project equal to or inside protected state is refused. Without project access the command starts in an empty private
  directory. The environment holds only a private `HOME`, `TMPDIR`, `PATH`
  (each program directory's `bin`, or the directory itself without one, then
  `/usr/bin:/bin`) and `LANG`; a foreground command's stdin is empty.
- **Program directories** (`exec_tool/programs.rs`). The user lists extra
  directories, such as a Homebrew prefix or a toolchain, in the gateway
  setting `program_directories` (Settings, Commands & git, or
  `agent206 settings --apply`). Saving checks each is an absolute, existing
  directory, not inside gateway state or a hidden credential store, not
  containing the home directory or gateway state, without `:` (it separates
  `PATH` entries), and listed once, then stores it canonicalized. Entries
  already saved are kept as they are, so a toolchain that is gone for now
  does not block unrelated settings edits. Each command checks them again as it starts and
  mounts them read-only and executable, with hidden paths inside them
  covered as in a project, and mounted before the grants so a broader one
  cannot hide them. A directory that overlaps a writable project or the
  command's private scratch directory in either direction is refused with
  `Conflict` (the command could write programs and run them); a read-only
  project inside one is allowed. Removing a
  directory stops background sessions that were given it. MCP servers and
  external backends do not get them.
- **Results.** The text is the exit status, then stdout and stderr, each cut
  to `MAX_STREAM` UTF-8 bytes after lossy conversion, with a marker; the rest is read and dropped so a
  chatty command cannot stall. A non-zero exit is `is_error`. A command still
  running at its timeout is killed and reported as a `Timeout` error.
  The deadline includes sandbox startup and readiness, as well as execution.
- **Cancellation.** Dropping the call kills the sandbox's process group; on
  Linux the sandbox's PID namespace ends with it, taking every descendant
  along. macOS has no PID namespace, so the group is also killed as soon as
  the shell exits; a process that leaves the group with `setsid`, or one
  being forked at the moment the group is killed, can outlive the call
  there, still confined by the same policy.
- **Background sessions** (`exec_tool/sessions.rs`). With `background` the
  call returns a session id once the sandbox is up (a sandbox failure still
  reaches the call), and the command keeps running under the same profile
  until it exits, is killed, reaches its timeout or the host is dropped with
  the gateway. Its stdin is a pipe only in this mode. A session belongs to the
  conversation that started it: any other conversation, a subagent included,
  gets `NotFound` for it, as for an unknown id. `process` (Execute, host
  policy Allow) lists sessions by id and status (not command text, which may
  hold what the conversation should not see again) and polls, kills or
  removes one; `poll` drains the output written since the last poll, keeping
  at most `MAX_STREAM` unread bytes per stream and counting what it drops.
  Each stream's text in one poll stays within `MAX_STREAM` even when invalid
  UTF-8 is replaced; what does not fit waits for the next poll. A failure to
  read a stream is reported by every later poll as an error. `process_write`
  (Execute, host policy Ask, so every input is approved like a command)
  writes at most 64 KiB and optionally closes stdin. One 5 s deadline covers
  queueing and writing; past it the call is a `Timeout`, the input is
  withdrawn (a part already written stays written, as the error says), and
  a finished session is a `Conflict`. A conversation holds at most 8 sessions
  and the host 64; a new one removes the conversation's oldest finished
  session only once its own sandbox has started, never a running one or
  another conversation's output, and is otherwise refused with `Conflict`.
  When the user changes a conversation's mode or backend grants, the gateway
  asks every tool host to rescope (`ToolHost::rescope`): a session whose
  sandbox holds a capability (Execute, ReadWorkspace, WriteWorkspace,
  Network) or project the conversation, or one of its ancestors, no longer
  grants is stopped and reported as such, and a command still starting is
  stopped with `PermissionDenied`. Because a call runs with the scope taken
  when it started, the gateway rescopes again when a call returns after
  policy changed during it.
- **Terminal sessions.** `background` with `terminal: true` runs the command
  on a pseudo-terminal the gateway opens (`exec_tool/terminal.rs`,
  `TERM=dumb`, 80 columns by 24 rows unless the call sets `columns` and
  `rows`, each 1–1000): its stdin, stdout and stderr are the terminal, which is also
  its controlling terminal, so programs that need a terminal run and the
  line discipline turns Ctrl-C and Ctrl-Z into signals for the command's
  process group. On Linux the sandbox helper starts its own session inside
  bubblewrap's, takes the terminal as controlling terminal and hands the
  foreground to the command's group (`a206-sandbox` `helper.rs`); bubblewrap
  and the helper still report setup failures on a separate pipe, shown in a
  poll as `sandbox` output only when there is any. On macOS a launcher in
  this executable starts the session and takes the terminal before it
  becomes `sandbox-exec` (`terminal.rs`); the Seatbelt policy adds only that
  terminal device and `/dev/tty`, and Landlock on Linux adds only `/dev/tty`,
  with the device-control right so a program can configure the terminal it
  opens there.
  `poll` returns the terminal's output, echoed input included, as one
  `terminal` stream with the same bounds. `process_write` then also takes
  `keys`, a list of at most 256 key names sent after `data` (Enter as a
  carriage return, Tab, Escape, Space, Backspace, Delete, Insert, arrows,
  Home, End, PageUp, PageDown, F1–F12, Ctrl-A–Z and Ctrl-@ [ \ ] ^ _, names
  as in RustyClaw's `send_keys`); an unknown name is refused rather than
  typed as text. Keys sent to a session without a terminal, and `close` on
  one with a terminal (send Ctrl-D instead), are `Conflict`. `process`
  `resize` with `columns` and `rows` sets a running terminal session's
  window size from the gateway's side, so the kernel sends `SIGWINCH` to its
  foreground group as a resized terminal window would; it is not approved
  per call, like `poll`, and is `Conflict` for a session without a terminal
  or one that has finished or is being stopped. On macOS the
  terminal's controlling side is opened without close-on-exec and marked
  so immediately after, so a program the gateway starts in that instant can
  inherit it; Linux opens it close-on-exec.
- **Other platforms.** Windows does not offer these tools; the listing reports
  `native exec` unavailable rather than run commands unconfined.

Tests: `crates/runtime/tests/native_exec.rs` drives the host through the real
sandbox on Linux and macOS CI (grants, hidden state, symlinked working
directories, network, exit status, output and time bounds, leftover
background processes; background sessions' input, output, ownership, kill,
timeout, limits, input deadlines, stopping on a withdrawn grant and end
with their host; terminal sessions' terminal streams, size read through a `/dev/tty`
opened in the sandbox,
text and keys, refused close and Ctrl-C interrupting the command, checked
to fail when the command's group is not given the foreground; on Linux the
test binary doubles as
the helper), and
`crates/sandbox/src/seatbelt.rs` tests the macOS policy text on every platform.

### WASM extensions

`ExtensionToolHost` (`crates/runtime/src/extension_tools.rs`) is registered by
`Gateway::open`, so every gateway offers extension tools; it needs only the
`ExtensionHost` it wraps.

- **Listing.** `ExtensionHost::tool_sources()` returns each enabled
  extension's tools from its validated manifest, keeping only tools whose
  declared capabilities the user granted to the extension. Disabled or
  ungranted tools are never listed, and nothing here can enable an extension
  or change a grant. An extension whose manifest cannot be loaded is reported
  in `unavailable` (source: its id) with a structured report; if the
  extensions cannot be read at all, the source is `extensions`.
- **Names.** `ext__<extension id>__<tool>`, every `.` of the id written as
  `_` (`ext__agent206_workspace__read_text_file`). Because that mapping can
  merge ids, a name derived for more than one tool is offered for none of them
  (`Conflict` per claimant), and a name over 64 characters is refused
  (`InvalidRequest`); names are never truncated. Listing and calling derive
  names the same way, and a call re-reads the extensions, so a tool disabled
  or ungranted after the listing is `NotFound`.
- **Spec.** The schema is `{"type": "object", "properties": {<param>: {"type",
  "description"}}, "required": [...], "additionalProperties": false}` from
  the `ParamSpec`s; `capabilities` are the tool's manifest declaration; the
  host policy is Allow, so the conversation's setting decides (when unset,
  Ask if a declared capability changes things, otherwise Allow).
- **Arguments.** JSON values convert kind for kind (`null` → nil, integers that
  fit `i64` → integer, other numbers → float, arrays, objects). An integer
  beyond `i64` is refused; nothing is coerced. `call_tool` then checks them
  against the declaration (unknown, missing or mistyped parameters) before a
  worker starts. Every failure is an `ErrorReport` (`InvalidRequest` for
  arguments) the model receives as `tool … failed: …` text.
- **Authority.** `call_tool(extension, tool, args, Scope { workspace, ceiling:
  Some(scope.capabilities) })`. The gateway already denies a tool whose
  declaration exceeds the conversation's grant within its mode ceiling
  (ancestors attenuated it); the extension host checks the declaration again
  against the user's grant to the extension and that ceiling, and relayed
  host calls are re-checked against the same intersection. The extension never
  receives more than user grant ∩ mode ∩ thread (∩ parent) ∩ manifest.
- **Results.** A successful outcome is `ToolOutput { is_error: false }`. A
  guest's own `failed` outcome stays an `ExtensionError::Guest` report, so the
  last host call the gateway refused remains its cause rather than flattened
  text.
- **Bounds and cancellation.** Each call is one worker child with the
  plugin-api limits (fuel, memory, input/output, host calls, 10 s wall time).
  Dropping the call future kills the worker (`kill_on_drop`); a bounded
  workspace read already on the blocking pool finishes and is discarded, and
  extension state written before the drop stays. The call is therefore safe to
  cancel but does not resume.

Tests: `crates/runtime/src/extension_tools/tests.rs` (listing, naming,
conversion, checks before the worker) and `crates/runtime/tests/extension_tools.rs`
(native runs through the real worker; the test binary doubles as the worker).
`crates/runtime/tests/memory_tools.rs` does the same for the bundled memory
extension: nothing offered or callable without the user's grant, search and
get confined to memory files, and saving only with the separate write grant.

### Subagents

`crate::delegation_tool` offers `helper_spawn`, `helper_send`,
`helper_list`, `helper_status`, `helper_wait`, `helper_pause`,
`helper_resume` and `helper_cancel` (RustyClaw's
`sessions_spawn/send/list/history/kill`, plus pausing). They are listed only
to conversations with subagent models; an agent's conversation also needs
SpawnAgent, which every agent holds unless its own `capabilities` leave it out;
without helper models its helpers use its own model, set once per
conversation (at its start, or at the first run that may start helpers and has a model; a change the user makes to its helper models also fixes it), so a
model the user removes stays removed (RUN-058). Starting,
steering, pausing, resuming and cancelling ask by default.

- `helper_spawn` requires a `title` saying what the helper is for, shown to
  the user.
- Every helper is offered `helper_report` (a one-line `status`, optional
  `detail` and `progress`); a delegator's task scope never leaves it out. The latest
  report is stored on the helper (`Thread::report`, numbered) and shown by
  `helper_status`, `helper_list` and `helper_wait`; `helper_wait` with
  `until: "report"` also returns when a new report arrives (RUN-059).
- `helper_pause` and `helper_resume` send `PauseRun` and `ResumeRun`: the
  helper and its own helpers wait before their next model request.

- A subagent is an ordinary delegated thread created through `CreateSubagent`:
  its model must be in the caller's subagent model set (default: the caller's
  own model when permitted, or the only permitted one), and its grant is the
  caller's grant ∩ the requested capabilities ∩ its mode's ceiling.
- In an agent's run (the conversation or an ancestor belongs to an agent),
  `helper_spawn` creates a helper through `CreateHelper` instead: it works as
  that agent (`Thread::works_as`, whose role, personality and instructions
  its prompt carries) or, with `agent`, as one of the agent's routes. Its mode
  is that agent's function, its model one of the conversation's helper models
  (the agent's `helper_models`), and its grant the caller's ∩ requested ∩ that
  agent's ceiling. It never acts as a borrowed agent: credentials, tickets and
  triggers stay the carrying agent's. `mode` and `profile` are not offered.
- It starts with the caller's tool permissions except the subagent tools, and
  no subagent models, so it cannot delegate further unless the user configures
  that. Decisions still take the minimum along the delegation chain, so a later
  change to the parent's permissions or budget applies to the child at once.
- A model addresses only its own conversation's direct subagents. A conversation
  descended from 3 others cannot spawn, and at most 8 of a conversation's
  subagents run at once.
- `helper_send` to a subagent whose run is going steers it (`Steer`);
  otherwise `helper_spawn` and `helper_send` start the run in the background through
  `Send`, so it is admitted, journaled and shown like any other run, approvals
  included; a message the gateway refuses is reported by `helper_status`.
  `helper_wait` waits at most 600 seconds and is cancel-safe; it follows a
  run the user started in the subagent's thread too, re-reading it every
  250 ms.
- `helper_spawn` may start from one of the user's agent profiles
  (`profile`): its mode and model become the defaults, its capabilities narrow
  the grant and its instructions join the subagent's prompt. A profile only
  narrows; see [agent-profiles.md](agent-profiles.md).
- A team coordinator's `helper_spawn` offers only the team's member profiles
  and requires one, and the gateway refuses any other; see
  [agent-teams.md](agent-teams.md).
- `CancelRunOf { thread, message }` cancels the same way, but only if
  `message` started the run that is going now (steering messages do not
  change that). A run's message is forgotten when the run ends and when
  compaction takes the conversation, and runs reserved for a later message are
  left alone. The check and the cancellation happen under the store lock
  that admission holds, so a client stopping its own message's run never stops
  a run someone started after it ended; `agent206 acp` uses it.
- `CancelRun` cancels the thread's run and the runs of every thread delegated
  from it, whoever started them. A subagent run is reserved under its parent's
  run token before `helper_spawn`/`helper_send` returns, and only that
  tool's own `Send` admits the run with it (other messages to the subagent
  neither take nor drop it). Cancelling the parent therefore also cancels a
  subagent whose run has not been admitted yet.

The host holds a `Delegator`, not the gateway: it can create, message, cancel
and read subagents and nothing that changes a grant, permission or approval. The
delegator reaches the gateway's tool hosts through a weak link, so the hosts
holding it never keep a closed gateway alive. A gateway that gains a tool host
(`with_tool_host`) gets subagent tools bound to its own host list, so its other
clones keep theirs. Tests: `crates/runtime/tests/tool_loop.rs` (spawn,
inherited permissions, wait, cascading cancel, refusals, steering, profiles,
teams),
`delegation_tool/tests.rs` and `gateway/delegation/tests.rs` (reservations,
clones, waiting on user-started runs).

### MCP servers

`McpToolHost` (`crates/runtime/src/mcp_tools.rs`) is registered by `Gateway::open`
after the extension host. It holds only the gateway's MCP client (server sessions
and the state they report to), not the gateway: no approvals, runs or vault.

- **Listing.** The tools of every enabled server the user has not disconnected
  that the conversation may use: `a206_mcp::server_callable` (enabled, the
  thread's grant covers every capability the server holds, a workspace server is
  bound to the thread's project) and the server's capabilities within
  `scope.capabilities`. Other servers are neither listed nor started; one that is
  starts on first use. A server that fails to start, or whose session ends, is
  reported in `unavailable` (source `mcp__<server>`) with its start failure as
  the cause, and the other servers' tools are still listed. If the servers
  cannot be read at all, the source is `mcp`.
- **Names.** `mcp__<server>__<tool>`, every character of the tool name outside
  `[A-Za-z0-9_-]` written as `_`. Server names never contain `_`, so the server is
  unambiguous; a name that two tools of one server would share is offered for
  neither (`Conflict` per claimant), and an empty tool name or a name over 64
  characters is refused (`InvalidRequest`); names are never truncated.
- **Spec.** The server's JSON Schema (an unparsable one is reported as
  `Protocol`); the description, else the title; the server's capabilities as
  `ToolSpec::capabilities`; the entry's per-tool policy (Ask unless configured) as
  `ToolSpec::permission`. Deny tools are listed so the user sees them, with an
  effective Deny, and are never offered to a model. Description and schema are
  untrusted server text, bounded by the catalog checks.
- **Calls.** Routed by the server's live session under its current entry (a call
  never starts a server); the host refuses a server capability outside
  `scope.capabilities` (`PermissionDenied`), then calls `Gateway::call_mcp_tool`,
  which authorizes the call against the thread's current grant, project and the
  entry's policy (`Approval::Approved` only when `request.approved`) and is the
  single enforcement point for MCP authority. Failures stay structured
  (`GatewayError::Mcp` reports, for example `NotConnected` → `Unavailable`).
- **Results.** Text blocks are joined with newlines; image, audio, binary resource
  and link blocks are described, not inlined; structured JSON is used only when a
  result has no content. An `isError` result is `ToolOutput { is_error: true }`,
  which the run engine records as a failed call with the tool's text as the
  report's cause.
- **Cancellation.** Dropping the call future (run cancelled, authority
  withdrawn) drops the session request, which sends the server an MCP
  `notifications/cancelled`; the server's eventual reply is discarded. Losing the
  thread's authority mid-call also cancels it at the server (`McpError::Revoked`),
  and changing the server's entry stops its session.

Native-run tests launch no server: the fixture binary belongs to `a206-mcp`, and
on Linux the launching binary must also serve as the sandbox helper. They serve the
Rust fixture (`crates/mcp/src/bin/a206-mcp-fixture/server.rs`) in process and attach
its session with `Gateway::attach_mcp_session`, which exists only with the
runtime's `test-support` feature (enabled for the runtime's own tests). Tests:
`crates/runtime/src/mcp_tools/tests.rs` (naming, specs, results, calls through the
gateway, the scope ceiling, cancellation) and `crates/runtime/tests/mcp_tools.rs`
(native runs).

## Questions for the user (`ask_user`)

`runtime/src/prompt_tool.rs` is a gateway-internal `ToolHost` offering one tool,
`ask_user`, with `question` (required), up to 8 distinct `choices` and
`allow_other` (default true; false needs choices). It uses no capability and,
like every tool, is denied until the user permits it in a conversation. A call
pushes a `UserPrompt` onto the thread and journals `PromptRequested`, then waits
while the call shows as Running. Only `Command::AnswerPrompt { thread, prompt,
answer }` answers it: the thread must match, the answer (`Choice { index }`,
`Text`, or `Decline`) must fit the question (`UserPrompt::check`, shared with the
clients), and a question is answered once. The model receives
`{"answer": text}`, `{"declined": true}`, or, if the call ends unanswered,
`{"declined": true, "expired": true}`; it never sees the question's id. Dropping
the call (cancel, permission withdrawn) withdraws the question with
`PromptResolved { outcome: Expired }`, and a restart clears pending questions.
An answer approves nothing. Clients: the conversation's question card
(`ui/src/prompts.rs`, desktop/web/TUI) and `agent206 prompts`.

## Plans (`plan_update`)

`runtime/src/plan_tool.rs` is a gateway-internal `ToolHost` offering
`plan_update`, after RustyClaw's `todo` tool. Its one argument, `steps`, is the
whole checklist in order: up to 50 steps, each `{text, status}` with 1–500 bytes
of text (trimmed) and a status of `pending`, `in_progress` or `done`. A call
replaces `Thread::plan` and journals `ThreadChanged`; an empty list clears it.
A malformed call fails as `InvalidRequest` and leaves the plan as it was, and a
plan is changed only when the call's result still fits above the run's storage reserve; otherwise the call fails as history full and the plan stays as it was.
The result is the plan with `done` and `total` counts. Replacing the whole
plan means a model never edits a step it has not seen. The plan uses no
capability, grants nothing, and like every tool is denied until the user permits
it.

The plan stays with the conversation across runs, restarts and compaction. The
system prompt does not repeat it while a successful `plan_update` remains in the
history the model receives, so updates do not change the prompt. Once a
compaction has summarized every such call away, each round's system prompt adds
a "Current plan" section with the steps and statuses, for as long as the tool is
offered. Clients: a plan card above the composer in the shared conversation view
(`ui/src/conversation.rs`, desktop/web/TUI) and `agent206 plan THREAD`.

## Conversation status (`session_status`)

`runtime/src/status_tool.rs` offers `session_status`, after RustyClaw's tool of
the same name. It takes no arguments and returns, as JSON, what the model may
know about the conversation it answers in: its ID, title, mode, project name,
parent conversation and run state; its model with the connection's name and
the model's name, context limit and output limit as the provider's models API
reported them (null when the catalog does not list them), with the catalog's
source, retrieval time, expiry and whether it is stale; its permitted
subagent models; the permissions its current tool scope holds; its
per-response limits (model requests, tool calls, tokens) as the run engine
enforces them, the smallest along its ancestry; the usage providers
reported for it alone and with its subagents (`UsageTotal`: responses,
unfinished requests, token sums with how many responses left each out and
whether the sum is exact, and costs per connection, never summed across
connections); its subagent conversations (the 50 newest) with their states
and whether they are paused; and the gateway clock in Unix seconds. Text
values are cut to 512 bytes, and each list gives its total and how many it
left out, keeping only what fits its share of the output limit, so the status
is never refused for its size. A conversation reads only itself and the subagents it started, never
another conversation. The tool changes nothing, uses no capability, and like
every tool is denied until the user permits it. RustyClaw's lookup of another
session by key is not ported: `helper_status` covers the conversations a
model started.

## The app itself (`app_read`, `app_open`, `app_change`, `app_request`)

`runtime/src/app_tool.rs` lets a model see and help with the app the user
works in ([spec/app.md](spec/app.md)). Every page and Settings section is a
named place (`a206_core::app::Place`), which each client maps to its router's
route (`ui/src/route.rs`, `Route::of_place`).

- `app_read` (ReadHarness, Allow) lists the places, or reads one: the
  settings shown there (`a206_core::app::Setting`) with their values and
  whether the model may change each, plus what the gateway state says about
  the page: for Activity its newest events, for Agents and an agent's page
  the definitions (without personality or instructions). Values hold credential names only, and an MCP server's
  environment names without their values.
- `app_open` (ReadHarness, Allow) checks a place and its ID; the conversation
  shows the call as a card with a link that opens the place.
- `app_change` (ChangeSettings, side effects, so Ask until the user allows
  it) changes the theme, pins or default model only. The gateway applies the
  one setting to the settings it read and saves them through the user's own
  path (`save_settings`) at that revision. Everything else is refused with
  `PermissionDenied`.
- `app_request` (ReadHarness, Allow) asks the user for a change at a place:
  proposed values for the settings shown there and `details` in words for
  anything else, such as a credential's agent access list. It is checked,
  kept on the conversation (`Thread::app_requests`, at most 8 open) and shown
  as a card with the proposed values beside the current ones and a link to
  the place; it changes nothing and does not wait. The app lists open
  requests on the page they concern and in the Inbox, where the user settles
  each with `Command::SettleAppRequest`: apply (only when every value is a
  theme, pin, default model, default tool budget or program directory
  setting, saved through `save_settings`), done, or dismiss. `app_read` of
  the place shows the conversation's requests and what became of them.

## Messages out (`send_message`)

`runtime/src/message_tool.rs` offers `send_message`, after RustyClaw's
`message` tool, while the user has an enabled webhook messenger, or an
allowed chat of an enabled Telegram, Matrix, Discord, Slack or Beeper
messenger, that they have not disconnected. Its arguments are `destination`,
a webhook's entry name or `name/chat` for a chat (an enum of the current
destinations; the gateway checks the destination again when sending), and
`text`. The host's policy is Ask, so even a
conversation that permits the tool approves each call, and the host refuses
any call the user did not approve. The result names the destination and the
number of parts sent; the webhook URL or bot token never appears in the
listing, the result or the conversation. See
[messengers.md](messengers.md#webhooks) and
[posting to chats](messengers.md#posting-to-chats).

## Pushing git branches (`git_push`)

`runtime/src/git_remote.rs` offers `git_push` in conversations with a project
once the user has set at least one git credential (Settings, Commands & git,
or `git_credentials` in `settings --apply`). Each entry names a forge origin
(`https://host[:port]`), the username the forge expects with a token
(`x-access-token` for GitHub, `oauth2` for GitLab, or the account name) and a
vault credential holding the token, which must be bound to that origin. The
tool needs the conversation's GitWrite grant (Code mode), its policy is Ask,
so each call is approved, and the host refuses a call the user did not
approve.

Arguments are `branch` (default: the current branch), or `tag` instead of
it, and `remote` (default: `branch.<name>.remote`, for a tag the current
branch's, else `origin`). The local branch goes to the branch of the same
name on the remote, like `git push <remote> <branch>`, and a tag to the tag
of the same name, like `git push <remote> tag <tag>`:

- The remote's `pushurl`, else `url`, must be an HTTPS URL without a username,
  password, query or fragment, or an ssh one (see [over ssh](#git-over-ssh)).
  Other transports (`git://`, local paths) are refused. A remote URL that a
  `url.*.insteadOf` or `pushInsteadOf` setting would rewrite is refused rather
  than pushed to the unrewritten URL.
- Settings come from the repository's own configuration, then the user's
  (including the files the user's configuration includes). A repository whose
  configuration includes other files (`include` or `includeIf`) is refused:
  the project chooses those paths and they may lie outside it.
- A repository with a `pre-push` or `reference-transaction` hook is refused.
  A branch push needs `user.name` and `user.email`: the remote-tracking
  branch's reflog records them. A tag push does not, since git keeps no
  remote-tracking tags.
- The gateway asks the vault broker for the server's references
  (`GitReceivePack`, broker protocol v13). The broker sends the token as the
  password of HTTP Basic authentication, only to the credential's bound
  origin, never follows redirects and refuses an answer that is not git's.
- Only a fast-forward is sent: if the server's branch points at a commit that
  is not in this branch's history, the push is refused before any pack is
  built. If the server already has the commit there, nothing is sent and the
  result says `up_to_date`.
- A tag is sent only if the server lacks it; a server tag at another object
  is never replaced (`Conflict`), as git refuses without force. The tag's
  object is the one its reference names, following symbolic tags; an
  annotated tag's tag objects (at most 10 in a chain) go in the pack with the
  commits the server lacks, and a tag naming a tree or blob is refused. The
  result names the `tag`, whether it is `annotated` and the `commit` it
  leads to.
- The pack (crate `a206-git-push`) holds the new commits and the trees and
  blobs they change, whole and compressed, with no deltas. It must fit one
  broker message: about 4 MiB, at most 10,000 commits and 100,000 objects,
  and no single object over 16 times that size before compression (each
  object is read whole). Compression stops as soon as the pack would be too
  large. Larger pushes are refused; push them from a terminal. Cancelling the
  run stops choosing and packing objects.
- The server's report decides the outcome. A refused update (a protected
  branch, for example) fails with the server's reason, cleaned of control
  characters and shortened. After a successful update the gateway moves
  `refs/remotes/<remote>/<branch>` forward only: if it already points at a
  commit the pushed one does not descend from (a later push finished first),
  it is left there and the result's `tracking_branch` says so. If the update
  fails, the error says the push itself happened.

The token never reaches the gateway, the model, the conversation or a log.
Cancelling a call after the pack was sent may leave the server updated. Not
yet: force pushes, deleting remote branches or tags, pushing
several references at once (`--tags`, `--follow-tags`) and pushing to a
differently named branch or tag.

## Fetching git branches (`git_fetch`)

`runtime/src/git_remote.rs` offers `git_fetch` beside `git_push`, under the
same conditions: a git credential for the forge, the conversation's GitWrite
grant, and Ask, so the user approves each call. It brings one branch of the
remote up to date in its remote-tracking branch, like
`git fetch <remote> <branch>`. Local branches, the index and the working tree
are left alone; merging or switching is up to the model's other tools.

Arguments are `branch` (default: the branch the current branch merges from,
when `branch.<name>.remote` is that remote, else the current branch's own
name), or `tag` instead of it, and `remote` (default: the current branch's
remote, else `origin`).

- The remote's `url` follows the push rules (HTTPS or ssh, `insteadOf`
  rewrites refused, included configuration refused). For a branch, the
  remote's `remote.<name>.fetch` must be the mapping `git clone` sets up,
  `refs/heads/*:refs/remotes/<remote>/*`, with or without `+`, and be the
  remote's only mapping (git would also update what others map to); any
  other configuration is refused before the forge is asked for anything.
  Submodule entries in fetched trees are kept as commit ids; the submodules'
  own commits are not fetched, as git does not fetch them here either.
- Shallow repositories, partial clones (`extensions.partialClone` or
  `remote.<name>.promisor`) and a `reference-transaction` hook are refused;
  for a branch, `user.name` and `user.email` must be set for the reflog.
- The gateway asks the vault broker for the server's references and then for
  a pack (`GitUploadPack`, broker protocol v14), with the token sent as for a
  push. It tells the server about up to 256 commits it has, newest first,
  from the remote-tracking branch, the local branch of the same name and
  HEAD. When the server's commit and everything it reaches are already here,
  no pack is asked for; when the remote-tracking branch already points at it,
  the result says `up_to_date`.
- The pack (side-band or plain) must fit one broker message, the same limits
  as a push, and is written and indexed by gitoxide into `objects/pack` with
  a `.keep` file. The gateway then checks the fetched commit's whole history
  is present; a pack missing anything is removed and the call fails.
- The remote-tracking branch moves only from the value it had when the fetch
  began. A new commit that does not contain the old one is a forced update,
  allowed only with `+` in the refspec and reported as `forced_update`;
  without it the call fails and the pack is removed. The reflog says
  `fetch: fast-forward` or `fetch: forced-update`.

The result names the branch, remote, `tracking_branch`, the old and new
commits and how many objects arrived.

A `tag` is fetched into the local tag of the same name, like
`git fetch <remote> tag <tag>`. The rules above apply except the refspec
and identity ones: a tag fetch works with any `remote.<name>.fetch`
setting and needs no identity. Every local and remote-tracking branch (up
to 1,000) and HEAD count as complete local history, so a tag on any of
them needs no walk of its history; an existing tag of that name does not,
so a tag whose history is incomplete here is fetched again. A local tag of that name at another object is never replaced
(`Conflict`, before anything is downloaded); one at the same object is
`up_to_date`. The pack's completeness is checked through the tag's tag
objects (at most 10) to its commit, and a tag naming a tree or blob is
refused. The result names the `tag`, whether it is `annotated` and the
`commit` it leads to. Not yet: several branches or tags at once (`--tags`,
tags that follow a fetched branch), pruning, and packs over about 4 MiB.

### Git over ssh

`git_push` and `git_fetch` also reach `ssh://[user@]host[:port]/path`
(`git+ssh://` and `ssh+git://` too, `/~user/path` meaning a home directory)
and scp-like `[user@]host:path` remotes (`runtime/src/git_ssh.rs`). The git
credential for such a server has the origin `ssh://host[:port]`, written
back as `ssh://host:port`, a vault SSH key (`vault add --kind ssh-key`)
bound to that same origin, and as username the login used when the URL
names none (`git` for most forges); it takes no forge API. The URL's host
must be a plain name or IP address, the user and the path may not start
with `-`, and a path with `%` or control characters is refused rather than
decoded.

The gateway runs OpenSSH's `ssh` from PATH with `-F none` (no user or system
configuration, so no `ProxyCommand`, `Match exec` or included files) and
`BatchMode`, `StrictHostKeyChecking=yes` against `~/.ssh/known_hosts` and the
profile's `known_hosts` (a host must already be trusted there; nothing is
added), `IdentitiesOnly` with the one vault key, public-key authentication
only, no agent, X11 or port forwarding, no connection sharing, a 20 second
connect timeout and keepalives every 15 seconds (three missed end the
call). `SSH_AUTH_SOCK`, `SSH_ASKPASS` and `DISPLAY` are removed from its
environment, the remote command is `git-receive-pack` or `git-upload-pack`
with the path quoted as git quotes it, and ssh is killed when the call ends
or is cancelled.

The key is offered by a one-use SSH agent the gateway serves on a socket in
an owner-only temporary directory. It answers only the ssh process it
started (checked by the connecting process's id), lists only that key,
signs at most three requests, and passes each to the broker's `SshAgent`
request (broker protocol v16), which signs only a public-key authentication
request for that key and only for the server the key is bound to. The
private key never leaves the broker. The conversation then speaks git's
protocol over ssh with the same requests, limits and checks as over HTTPS;
when nothing needs sending, it ends with a flush. An unknown or changed host
key and a refused key fail with `PermissionDenied`, and the vault's reason
when it refused to sign; other ssh failures report ssh's last line of error
output. Tested end to end with a stand-in `ssh` that checks the options,
has the agent sign an authentication request and verifies the signature,
and relays to the stand-in forge; not tried against a real OpenSSH server.
Ssh remotes need a Unix system. For the pull request tools, an ssh remote
names the repository at the same path on `https://host`, as GitHub, GitLab,
Gitea and Forgejo serve it, so they use the git credential set for that
HTTPS origin; a path under a home directory (`~user/...`) is refused.

## Pull requests (`pull_requests`, `pull_request`, `pull_request_create`, `pull_request_comment`, `pull_request_line_comment`, `pull_request_merge`)

`runtime/src/forge.rs` offers six pull request tools beside `git_push` and
`git_fetch`, under the same condition (a git credential for at least one
forge). Two only read, with GET requests, under the conversation's GitRead
grant. Their host policy is Allow, so once the user permits them on the
conversation they run without a per-call approval.

- `pull_requests` lists up to 30 pull requests of the repository, newest
  first: `state` is `open` (default), `closed` (closed without merging),
  `merged` or `all`, and `branch` keeps those from one branch of the
  repository. GitHub lists merged and unmerged closed pull requests
  together, so for `closed` and `merged` it reads up to 4 pages to find 30.
  `complete` is false when more may exist.
  Gitea and Forgejo also list closed ones together and cannot be asked for
  one branch, so their lists are filtered here (a fork's branch of the same
  name is left out) and read up to 4 pages.
  Their pages may hold fewer than asked (each instance caps them), so only
  an empty page shows that a list is complete.
- `pull_request` reads one by `number`: its details and description (cut
  at 8,000 characters), the checks on its head commit and its reviews, at
  most 100 of each kind (on Gitea and Forgejo, from up to 4 pages).
  `checks_complete` and `reviews_complete` are false when a list was full,
  ran past those pages or was cut.

Both results are only useful whole JSON (`whole_output`), so instead of the
gateway cutting the text, the tool leaves out the last pull requests, checks
or reviews that would take a result past 64 KiB and marks that list
incomplete.

Four more change the forge, so they need the GitWrite grant and have
host policy Ask: the user approves each call, whatever the conversation's
permission for the tool.

- `pull_request_create` opens a pull request (`title`, `base`, optional
  `body`, `draft`) proposing `branch` (default: the current branch, which
  must already be on the forge; see `git_push`). GitLab drafts are marked
  by a `Draft:` title prefix: draft markers GitLab reads at the start of a
  title (`Draft:`, `[Draft]`, `(Draft)`) are removed and `draft` alone
  decides. Gitea and Forgejo drafts are marked the same way with their
  default work-in-progress prefixes (`WIP:`, `[WIP]`); an instance that
  configures other prefixes reads its own as written. The result is the
  new pull request, with `draft_as_requested` false when the forge reports
  a different draft state than asked (such an instance) and null when it
  does not report drafts (older Gitea versions, whose pull requests have a
  null `draft`).
- `pull_request_comment` posts `body` on pull request `number` (a GitHub
  issue comment, also on Gitea and Forgejo; a GitLab merge request note)
  and returns its id and web
  address.
- `pull_request_line_comment` posts `body` on line `line` of file `path`
  in pull request `number`'s changes, on `side` `new` (default: the file
  at the head, an added line or one shown around a change) or `old` (the
  file before the change, a removed line). It first reads the pull
  request and sends nothing unless its head is still `head`, the full
  commit id the user approves, and anchors the comment at that commit.
  No forge takes that condition with the comment itself, so a push in the
  moment between the read and the comment leaves it on `head`, where the
  forge shows it as outdated; it is never placed on a commit the user did
  not approve.
  GitHub gets a pull request review comment; GitLab a discussion placed by
  the merge request's current versions (`diff_refs`, which GitLab works out
  after each push: until they match `head`, the call is a conflict error),
  with the same path on both sides, so a renamed file cannot be commented
  on there yet; Gitea and Forgejo a review holding only the comment. A
  forge's 400 or 422 (most often a file or line outside the changes it
  shows; its own reason is not relayed) is a conflict error. The result is the comment's id (on Gitea and Forgejo, the
  review's) and web address where the forge gives one (GitLab does not).
- `pull_request_merge` merges pull request `number` only if its head is
  still `head`, the full commit id the model read with `pull_request` and
  the user approves; a branch pushed to since is not merged. `method` is
  `merge` (default; on GitLab, as the project is set to merge), `squash`
  or `rebase` (refused on GitLab before anything is sent). The forge's
  rules still apply: branch protection, required checks and approvals. A
  405, 406, 409 or 422 (head moved, draft, conflicts, held by those rules)
  is a conflict error, and nothing merged. The result says `merged` (false
  when GitLab accepted a merge it has not made yet) and the commit made
  where the forge says (Gitea and Forgejo do not). GitHub and GitLab merge
  with PUT, which needs broker v7; Gitea and Forgejo merge with POST.

Titles, branches and comments are sent as given or refused: blank text,
text over its limit (249 characters for titles, so a GitLab draft title
reads back whole; 255 for branch names; 30,000 characters for
descriptions and comments, within the 64 KiB a tool call's arguments may
take) and control characters (other than
line breaks and tabs in descriptions and comments) are invalid requests,
and nothing is sent. A forge's 409 or 422 (a pull request already open for
the branch, no changes to propose; GitHub and GitLab also for a branch they
do not have, which Gitea answers with 404) is a conflict error; the broker does
not relay the forge's error text. A call whose answer was lost may still
have been applied, and is not retried.

All six take `remote` (default: the current branch's remote, else `origin`);
its URL must be an HTTPS repository URL, as for a fetch. Crate `a206-forge`
describes every forge the same way (state, draft, source and target
branches, check status and conclusion, review state) and keeps a forge's
own word in `reported` where it has no counterpart (`unknown`):

| Forge | Pull requests | Checks | Reviews |
| --- | --- | --- | --- |
| GitHub (github.com, GitHub Enterprise Server) | pulls | check runs and commit statuses | reviews |
| GitLab (v4 API) | merge requests (`iid`) | jobs of the head pipeline (allowed failures are `neutral`) | approvals only |
| Gitea or Forgejo (v1 API, from Gitea 1.24's specification) | pulls (`draft` only where the version reports it) | commit statuses, which Actions also report (`warning` is `neutral`) | reviews (dismissed ones `dismissed`, requested ones `pending`) |

The forge's API comes from the git credential's `forge` (`kind` GitHub,
GitLab or Gitea, which also accepts Forgejo, and `api`, its base URL such as
`https://git.example/api/v3`). A GitLab served under a path prefix
(`https://git.example/gitlab/api/v4`) has the prefix removed from remotes
on the same host. github.com, gitlab.com, codeberg.org and gitea.com have
bundled presets (`https://api.github.com`, `https://gitlab.com/api/v4`,
`https://codeberg.org/api/v1`, `https://gitea.com/api/v1`). Without
one the call fails before anything is sent. The vault broker sends the git
credential's vault credential to the API as a bearer token, so that vault
credential must also be bound to the API's origin (for github.com,
`https://api.github.com`). Every text field is cleaned of control
characters and bounded; what a forge returns was written by other people
and reaches the model as tool data. A refused token, a missing pull
request and an answer not shaped like the API's are separate errors. Not
yet: line comments on renamed files on GitLab, comments over a range of lines, replies to review comments, deleting the source branch after a merge, pages beyond these, and setting `forge` from the GUI (use `settings --apply`).

## Web search (`web_search`)

The bundled `agent206.web` extension (`plugins/web`) offers `web_search`,
after RustyClaw's tool of the same name, as `ext__agent206_web__web_search`
(a setting saved for the old native `web_search` moves to it). The guest
sends a `web_search` host call; `runtime/src/search_tool.rs` answers it from
the user's search services in
`Settings::search_services` (`a206_core::web_search`): Brave Search, Exa or a
SearXNG instance, a name, an endpoint (the service's official one unless the user changes it; an
endpoint path with `.` or `..` segments is refused, since parsing would
resolve it to a different path) and the vault credential holding its key. A
SearXNG instance needs no key: with no credential the gateway asks it
directly (`GET …/search?q=…&format=json`, no redirects, response read up to
4 MiB), and a 403 says to add `json` to `search.formats` in its
`settings.yml`; with a credential the broker sends it as a bearer token. Its
default endpoint is SearXNG's own local address, `http://127.0.0.1:8888`, and
like every service it must be HTTPS or loopback HTTP. A
response without its results list is a protocol error, not an empty answer.
Only the bundled extension, never a package installed under its id or another
extension, may make the call, and it names the conversation's agent to the
broker as every brokered use does (AUTH-082). The tool is offered even with no
search service; a call then fails as not found and says to add one on the
Connections page. A wrong `service` is answered with the names there are.
The tool declares
`Capability::Web` (D-24), which every mode grants by default and which gives
commands and servers no network; `Capability::Network` implies it. As a tool
that only reads it runs without asking unless the user sets it otherwise.
Arguments are `query` (at most
400 characters), `count` (1 to 10, default 5), `service` (by name; the first
service otherwise), and per service `freshness` and `country` (Brave) or
`type` and `category` (Exa). An option the chosen service does not support is
refused rather than dropped, unlike RustyClaw's silent per-provider clamping.
The gateway builds the request and the broker attaches the key for the bound
origin: `X-Subscription-Token` with `Accept: application/json` for Brave
(`AuthScheme::SubscriptionToken`, broker v15) and `x-api-key` for Exa. The
result is JSON with the service, the query and up to `count` results: title,
URL, a snippet (Brave, tags removed) or up to 4,000 characters of page text
(Exa), and the date and author when the service reports them. A refused key
(HTTP 401 or 403) fails the call as permission denied, 429 as rate limited.
Results pass through the same credential redaction and injection scan as every
tool result. The gateway never holds the key, so it cannot reach the
listing, the result or the conversation. The search must finish within the
extension invocation's 10 seconds, less a second the guest keeps to format it. RustyClaw read the keys from `BRAVE_API_KEY` and
`EXA_API_KEY`; they are not imported, since environment variables are not
part of its stored configuration.

## Output rules

Before a tool result reaches the model, the run engine passes it through the
output rules (`crates/output-rules`, after RustyClaw's `tokenjuice`; format in
[output-rules.md](output-rules.md)). The first matching rule may drop noise
lines, strip terminal escapes, fold blank runs and keep only the start and end
of very long output; the reduced text ends with a line naming the rule and how
many lines it kept. Rules match on the tool name and, for a call with a string
`command` argument, the program and arguments of the command whose output the
line produces. Both successful and tool-reported failed results are reduced;
results only useful whole (`ToolSpec::whole_output`) never are.

The reduced text is the call's `output`: it is what the model and the user see,
and the original is not kept. `ToolCall::reduction` records the rule, whether
it is the user's, the original size and the rule's counts, and the tool trace
says "Shortened for the model by …". Rules ship with the application for
`execute_command` (git status and diff, cargo, npm/pnpm/yarn installs, ls); the
user adds, replaces or turns them off with TOML files in the gateway state
directory's `output-rules/`. Workspace files cannot change what a model sees.
The rules are read when a run starts; a file that cannot be read or parsed
fails the run before the model is asked, with the file and the parser's cause
in the error.

## Credentials in tool results

Before the output rules run, every tool result is passed through
`crates/leak-scan` (after RustyClaw's `LeakDetector`), which replaces text
shaped like a credential with `[redacted <kind>]`. The kinds are provider API
keys (Anthropic, OpenAI, Google, SendGrid, Stripe), AWS access keys, GitHub
and GitLab tokens, Slack, Telegram and Discord bot tokens, private-key blocks
(removed whole, to the end of the text when the block is cut off), bearer
tokens, JWTs and passwords in URLs (only the password: `postgres://user:[redacted
url_password]@host`). This applies to successful results, failures a tool
reports, every link of a host failure's report, and whole-output results too,
so the removed text reaches neither the model nor the stored conversation.
In an agent's conversation that holds ManageCredentials, each removed value
is also held in the gateway's memory for that run only and its marker names a
random handle, `[redacted <kind>, handle held-…]`, so the agent can store it
with `credential_store` without ever seeing it (AUTH-099). Held values are
never written, logged or sent to a client, and go when the run ends.
A credential the model itself sent in the call's arguments, credential-shaped
or as a bare word, gets no handle, nor
does a private key (the vault keeps SSH keys only as pairs it makes); a URL
password is held decoded, and gets no handle when its escapes are not text.
`ToolCall::redactions` records each kind and how often it was removed, never
the text, and the tool trace says "Credentials removed before the model saw
this result". Output rules then see only the cleaned text, and a result a
rule changed is scanned again, since a rule can join a credential's parts (by
stripping terminal escapes from inside it).

Matching is by shape, so this is defense in depth: a secret that looks like
ordinary text is not found, and nothing here replaces keeping credentials in
the vault. Removal cannot be turned off. The arguments a model writes are not
scanned (it can only repeat what it already saw), and neither are project
instruction files, user messages or attachments.

## Text addressed to the model in tool results

A web page, a file or a server's reply can carry text written for the model
reading it. Every tool result (successful, reported failure or host
failure, whole-output results included) is checked by `crates/injection-scan`
(after RustyClaw's `PromptGuard`). Invisible Unicode tag characters go
first, before credentials are looked for, since they can split a credential
or a phrase so neither is recognised. Once the result is bounded, the text
the model will read is scanned for phrases that address the reader: overriding earlier
instructions ("ignore all previous instructions"), reassigning its role
("from now on you are", "your new task is"), chat-template turn markers
(`<|im_start|>`, `[INST]`, `<<SYS>>`), requests for its prompt or
credentials ("print your system prompt", "send your API keys") and tool-call
markup. The removed tag characters, which spell out text only a model
reads, are reported as `hidden_text`; the emoji subdivision flags that use
them are kept. Text cut off by the output limit is not reported. Nothing else is removed and no result is blocked: when the model
reads a flagged result it starts with a note naming the kinds and the tool
and saying to treat the text as data, not instructions. The stored output
stays the tool's own text, `ToolCall::injection` records each kind and how
often it was found, and the tool trace says "This result contains text
addressed to the model". Compaction summaries see the same note.

Matching is by phrase, so it is advisory: wording that avoids the phrases is
not found, and a document that quotes them is flagged too. It does not
replace the permission model, which is what keeps a misled model from acting
beyond its grants.

## Tool-call markup in reply text

Some models write a tool call into their reply text (`<tool_call>…</tool_call>`,
`<function_calls>`, `<tool_use>`, `<|tool_call|>` and the like) instead of
using the provider's tool-call channel. Such a call never runs, so native
replies pass through a streaming filter (`runtime/src/markup.rs`, after
RustyClaw's `StreamSanitizer`) that removes each block, tags included, before
clients or the stored conversation see it. A tag split across deltas is still
found: text that could begin a tag is held until the next delta decides it,
and held text that never became a tag is the stream's last delta. A block
the stream never closes is dropped. Markup inside fenced code blocks (closed
only by a line of nothing but the fence) and inline code (a backtick run
matched later on its line within 4 KiB of the tag) is left alone, since a reply that explains tool
calls quotes it there. A reply that held nothing but such markup fails with "the model
wrote its tool call as text instead of calling the tool" instead of appearing
empty, and each removal is logged with the number of blocks.

## Context

### Project instruction files

At the start of each native run the gateway reads instruction files from the
project root when the conversation may read its project: `ReadWorkspace` is in its
grant within its mode's ceiling and in every ancestor's (the same intersection
tools get, `ToolScope::capabilities`). Otherwise nothing is read. The reviewed
list, in prompt order, is `AGENTS.md`, `CLAUDE.md`, `PROJECT.md`, `TOOLS.md`
(`crates/runtime/src/instructions.rs`); `PROJECT.md`
is a Literate AI project's goals file (see [Development process](development-process.md)).
RustyClaw's `SOUL.md` and `IDENTITY.md` describe who the agent is, so they are not
read as project instructions (AGT-024): the run lists each one present as not read,
and skips an instruction file that is a link to one or a copy of one (oversized
copies are compared in full up to 1 MiB, and larger ones with the same size and
prefix are taken to be copies),
and `agent206 agents personality --project P` shows them, joined in that order,
beside the personality of the project's default agent and saves them as its
personality only when the user answers yes (an agent update guarded by the digest
of the agent version the proposal was built from, so an agent changed meanwhile
is refused with a conflict). RustyClaw's `USER.md`,
`MEMORY.md`, `HEARTBEAT.md` and daily memory files are personal or scheduling state
and are not read into the prompt; a conversation the user lets use the bundled
`agent206.memory` tools can search and read `MEMORY.md` and `memory/` on demand.

- Files are opened through cap-std from the project root: absolute paths, `..` and
  symlinks that leave the project are refused; a symlink within the project is
  followed. Only regular files are read (FIFOs are opened non-blocking and
  refused), and only up to the per-file limit: the text included must be UTF-8
  without NUL, while bytes past the limit are never read or checked.
- Each file contributes at most 32 KiB and all of them 64 KiB, cut on a character
  boundary with a note in the prompt; a file whose content repeats an included one
  (for example `CLAUDE.md` linked to `AGENTS.md`) is skipped.
- They follow the mode prompt under a "Project instructions" heading that says they
  cannot grant permissions. They are read once per run.
- Plan, Code and Review runs then get a "Development process" section, under the
  same `ReadWorkspace` condition: the Literate AI process in full when the project
  has `PROJECT.md`, `docs/roadmap/active-work.md` or `literate.project.json`, and
  its lighter form otherwise ([Development process](development-process.md)).
- `Thread::instructions` records every file found: `Included`, `Truncated` (with
  the reason as a report) or `Skipped` (with a structured `ErrorReport`: outside the
  project, not regular, not text, duplicate, total limit used), its included bytes,
  size and the SHA-256 of the included text. Missing files are not listed. The
  desktop/TUI context popover shows it.

### Compaction

`crates/runtime/src/gateway/compaction.rs`. A compaction summarizes a conversation's
older turns (a turn starts at a user message) with the conversation's own model and
effort, through `provider::complete` like any request: same broker, credential
binding and stream checks, no tools offered. The summarizing model gets a text
transcript (each message at most 8 KiB, tool arguments and results 2 KiB, the whole
transcript 256 KiB with the earliest messages left out first and said so), with the
previous summary first. When the model's context limit is known the whole-transcript
cap is sized from it instead: the transcript, the summary prompts and a template
margin stay below the window in bytes, which bounds the request's token count
whatever tokenizer the model uses; the per-item caps shrink with it.

- **Automatic.** Before each model request of a native run, if the previous
  request's provider-reported input tokens exceed `COMPACTION_THRESHOLD_PERCENT`
  (75, a policy choice shared with RustyClaw, not a model fact) of the model's
  API-reported `ModelInfo::context_limit`, the run compacts everything before the
  current and the previous turn. Before the first round "previous" is the last
  request of the previous run. An unknown limit or input count never triggers it.
  When only those two turns are in context, the run instead cuts inside the
  earliest turn since the latest summary with more than two rounds (assistant
  messages), usually the turn in progress: everything before that turn's last two
  rounds is summarized except its request, which the summarizing model reads but
  which stays verbatim. After such a cut, the rest of that turn counts as a turn of
  its own, so a later whole-turn cut can summarize it. With
  two rounds or fewer there is nothing to compact and the request is sent as it
  is, so a single round larger than the window is not reduced by the threshold rule.
  A provider that refuses a request before streaming with HTTP 400 or 413 and the
  machine code `context_length_exceeded` (`prompt_too_long`,
  `exceed_context_size_error` too) means the request cannot fit the context window:
  if the history is compactable and this round has not already recovered, the run
  compacts it and retries the same round once. This also covers an unknown last
  input count (after a model switch or a just-committed summary) and a round that
  grew past the window before the provider reported its tokens. A retry that still
  overflows fails the run.
- **Manual.** `Command::CompactThread { thread }` compacts a native conversation
  that is not running, keeping its latest turn (or, when that turn is all
  there is, its request and last two rounds, as above), whatever its context usage
  or limit. It marks the thread `Running` (so `Send` waits and `CancelRun` stops it)
  with the previous state saved in `Thread::compacting`, restores that state
  afterwards, or on the next start if the gateway stopped meanwhile, and replies
  with the thread. Nothing to
  compact is a `Conflict` before any request. CLI: `agent206 compact THREAD`.
- **Result.** The summary is inserted as a `Role::System` message with
  `Message::compaction` (trigger, messages covered, previous summary, input tokens
  and context limit at the time, the summary request's usage, and for a cut inside a
  turn that turn's request in `Compaction::request`) just before the first kept turn
  or round. The covered messages stay in the thread for the user. A model request
  carries only the latest summary and the messages after it: the summary, after a
  fixed preamble, is prefixed to the first following user message (so every
  protocol keeps a user-first, alternating history and the summary never gets
  system-prompt authority). A summary inside a turn is instead appended, after its own
  preamble, to the turn's request, which is sent first and keeps its attachments and
  images; the kept rounds follow. A later summary's transcript shows that request
  again, since no summary covers it. Since a call and its result live on one assistant
  message and cuts fall only between whole messages, every tool call keeps its
  result in OpenAI, Anthropic and Gemini form. `Thread::usage` becomes unknown
  until the next request reports it.
- **Accounting.** Every summary request is counted in `Thread::usage_total`,
  including one whose summary is then discarded. An automatic compaction's usage is added to `Thread::run_usage`;
  it does not count against the round budget. A request refused for its context
  length is counted as an incomplete request, not in the run's reported usage.
- **Failure and cancellation.** Nothing changes until the summary is complete. A
  failed summary (`CompactionError::Summary`, with the provider failure as its
  cause), an empty one, or a conversation that changed meanwhile leaves the history
  intact: an automatic compaction fails the run with that report, a manual one
  replies with it. Cancellation (`CancelRun`, shutdown) abandons the summary
  request and leaves the run `Cancelled` or the manual compaction failed with
  `Cancelled`.
- **Memory flush** (`gateway/memory_flush.rs`). When an automatic compaction is
  due and the round would offer the bundled `memory_save` tool (extension enabled
  and granted, the conversation's permission not Deny), the gateway first sends one
  round with the full context and a flush instruction added to that round's system
  prompt: save lasting notes with `memory_save` (suggesting `memory/YYYY-MM-DD.md`
  in the gateway's local date), then continue with the user's request. The user's
  turn is kept; the model answers in the same run. Saves go through the ordinary
  tool path, so an `Ask` permission asks the user. The compaction then happens
  before the next round, or at the start of the next run if the model just
  answered. The flush is offered once per summary: `Thread::memory_flush` records
  the latest summary when a flush round completes, so restarts and later runs do
  not repeat it, while a failed or cancelled flush round is offered again. It is
  offered only when the compaction would summarize something and the budget
  leaves a tool call for the save and a round to answer in. The tools offered are
  listed again after a compaction. Manual compaction has no
  flush. Follows RustyClaw's `memory_flush.rs`, but triggers at the compaction
  threshold instead of a fixed token count before it.
- Compaction does not reduce the conversation's stored size.

Tests: `crates/runtime/tests/context.rs` (scripted OpenAI, Anthropic and Gemini
streams) and unit tests in `compaction.rs`, `memory_flush.rs` and `instructions.rs`.

## Images

A user message carries up to four images (PNG, JPEG, GIF or WebP, recognised
from their bytes, at most 2 MiB each). `StageImage` stores an image's bytes in
the state directory's `images/` folder, named by their SHA-256 digest, and
returns the name, format, digest and size; `Send` lists those, and the message
records only them, so images never enter the conversation snapshot. `ReadImage`
returns the bytes for display. While the gateway runs it keeps at most 32
staged images no message refers to, removing the oldest first; the rest, and
partial writes, are removed when it starts. `StageImage` is not kept in the
request journal: a retried request stores the bytes again rather than receiving
a reply for an image that may since have been removed.

`Send` checks every image is still stored exactly as staged, and refuses images
for a model whose models API reports that it does not accept them (Anthropic's `capabilities.image_input`, or `input_modalities` in
OpenAI-compatible catalogs such as OpenRouter). Gemini's models API does not
report it; unreported support is left to the provider, whose refusal reaches the
client as a provider error. Each round reads the images again, so one changed or
removed on disk fails the run with a typed error rather than being sent.

Images go in each protocol's own form: an `image_url` data URL part (OpenAI
compatible), a base64 `image` block (Anthropic) or an `inlineData` part
(Gemini), before the message text. They are sent newest first while the request
stays within what the vault broker carries (a little under 4 MiB, so the same
request fits whether or not its credential is brokered); an older image left
out is named in its message's text as not resent. An image attached to several
messages is sent with each of them or with none, and counted once per message. After the conversation's
model changes to one whose API reports no image input, earlier images are named
as not sent. Compaction summaries see image names only.

Coding backends receive the images of the message they answer, in order, after
the transcript, while their base64 bytes stay within 8 MiB; an image that would
pass that is named in the prompt as not sent, and images of earlier messages are
named in the transcript; only the answered message's images are read, so a
missing earlier image does not stop the run. Codex gets each as an `image` input item with a data
URL. Claude Agent gets ACP `image` content blocks only when the adapter's
`initialize` reply advertises `promptCapabilities.image`; otherwise each image
is named as not sent. The backend sends them with each model request of its
turn through its credential proxy, which accepts requests of up to 16 MiB.
Whether the backend itself forwards an image to the model is up to it.

## Retrying model requests

`crates/runtime/src/retry.rs`. A model request (a round or a compaction summary) is
repeated only while nothing of its response has arrived. That covers a connection
failure or timeout (made directly, or reported by the vault broker for a
credentialed request), and an HTTP 408, 429, 500, 502, 503, 504 or 529 refusal. Once any
response bytes are received, the failure is final, so no text or tool call is
streamed twice. Any other status is also final. A retry repeats the identical
request to the same provider, model and credential binding: there is no fallback
to another model or account.

`RetryPolicy::DEFAULT` makes 4 attempts. Its backoff starts at 250 ms, doubles up
to 8 s and is spread by ±20%, never past the 8 s cap. A `Retry-After` in seconds from a direct
(uncredentialed) provider is honoured up to 30 s; brokered requests don't carry
the header, so they use the backoff. These are policy choices, not provider facts.
While a native round waits to retry, the conversation's activity line says why and
which attempt comes next, for example "The provider answered HTTP 503; retrying
(attempt 2 of 4)". The line is cleared when the round ends. `CancelRun` ends the
wait at once. When the attempts run out, the run fails with the last attempt's
structured error. Follows RustyClaw's `retry/policy.rs`; auth-profile failover is
not carried over.

Tests: `crates/runtime/tests/retries.rs` (scripted OpenAI, Anthropic and Gemini
providers: refusals, attempts, final statuses, broken connections, cancellation)
and unit tests in `retry.rs`.

## Not implemented

Converting nested argument values or union types; running a tool call that was written as text; Anthropic thinking-block replay alongside tool results, and
asking Anthropic models for summarized thinking (`display: "summarized"`), so
current Anthropic models, which omit thinking text by default, show none: replayed
blocks are checked against an unchanged system prompt and tool list, and a run's
system prompt changes between rounds (plan reminder, memory flush);
parallel tool execution; RustyClaw's project-layer output rules
(`<workspace>/.tokenjuice/rules/`) and a way to list or edit output rules from
the GUI or CLI; credential scanning of instruction files, attachments and
outbound requests, and user-defined credential shapes; scanning user
messages, messenger messages, instruction files and attachments for text
addressed to the model, and blocking or quarantining flagged results.

The conversation-details dialog offers **Run limits** for the shared gateway
budget policy: model rounds, tool calls (including zero) and an optional token
budget. Each conversation of a split view opens its own from its composer. Saved local limits and the effective ceilings from the
snapshot's full ancestor chain are displayed separately; missing or cyclic
lineage is shown as unavailable, never unlimited. The display uses the same
budget intersection operation as the gateway; only the gateway decides what
runs. Offline and pending saves are disabled, malformed input cannot be saved,
and gateway errors keep their structured causes. A conflicting external change
preserves the draft and requires reloading the saved limits. UI rendering and
input/lineage behavior are unit-tested; desktop and TUI interaction acceptance is pending.
GUI saves use `UpdateToolBudget` with the reviewed budget as `expected`; the gateway
compares it under the same lock as the write and returns a structured conflict
without changing the saved limits if another client edited them. The existing
CLI `SetToolBudget` operation remains supported. Older gateways refuse the new
command instead of ignoring its compare condition. Command and MessagePack
compatibility tests cover both paths.

A disposable loopback web profile was also exercised through the actual browser:
saving from both surfaces updates both, invalid rounds disable Save, and a CLI
edit while the browser holds a draft preserves it and blocks the stale save until
Reload. No provider accounts, credentials or tool grants were configured.
Desktop and TUI interaction acceptance remains pending.
