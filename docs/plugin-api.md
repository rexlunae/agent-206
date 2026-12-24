# Plugin API

## Implemented: ABI v2

Extensions are WebAssembly modules (`wasm32-unknown-unknown`) with a TOML
manifest. They contribute **tools** (for agents and the CLI) and **panels**
(typed UI descriptions rendered by trusted fc-dioxus code). Every invocation
runs in a fresh instance inside a separate `agent206 extension-worker` process
with a cleared environment, and every host call is authorized by the gateway.
On Linux that process is also confined by bubblewrap and Landlock, and on macOS
by a Seatbelt policy, with no network, no project files and nothing to execute
but itself; host calls are its only reach. Without the platform's sandbox, calls
fail rather than run unconfined. Windows workers are not yet OS-confined.

Agent 206 bundles `agent206.workspace` (`plugins/workspace`), written in Rust
against the guest SDK and compiled to WASM by `crates/extensions/build.rs`. It
offers the `list_directory`, `find_files`, `read_text_file`, `search_text`
(literal or regular expression, optionally ignoring case and limited to files
matching a glob), `write_text_file`, `edit_text_file` and `apply_patch` tools
and an `overview` panel. `apply_patch` reads a unified diff (`git diff` or
`diff -u`) in the guest, with several files and hunks, created files
(`/dev/null` old side) and deleted ones; renames, mode and binary changes and
quoted paths are refused, as is a hunk with more or fewer lines than the
counts in its `@@` header. The write tools need a separate `write_workspace` grant.
A relative path names a project file. An absolute path (or one starting with
`~/`) names a file in the project or in a folder the user granted the
conversation outside any project (docs/spec/authority.md, FILE-040): the host
routes each file call by its paths, opens a granted folder with cap-std like a
project, checks the grant again on every call, and puts the folder back in
front of the paths a reply names. The `request_folder_access` native tool asks
the user for such a folder. It also bundles
`agent206.git` (`plugins/git`) with `git_status`, `git_log`, `git_branches`,
`git_tags` and `git_diff` tools under the `git_read` grant, `git_stage`,
`git_commit`, `git_branch_create` and `git_tag_create` tools under their own
`git_write` grant, and `git_switch`,
which needs `git_write` and `write_workspace` together, and `agent206.web` (`plugins/web`) with `web_search`
(the user's search services, docs/run-engine.md), `fetch_url` (the raw
response) and `read_web_page` tools under the `web` grant, and
`download_file`, which needs `web` and `write_workspace` together and so asks
before it runs unless the user allows it. Fresh installs and updates
grant both, unless the user withheld `network` (and so `web`). `web` (D-24) lets
an extension fetch any public HTTPS page through the `web_fetch` host call,
which goes through the same guard as `fetch` but needs no `hosts`; `network`
with declared `hosts` stays the way to reach only named hosts. Only the bundled
web extension may make the `web_search` host call.
`read_web_page` reads HTML in one pass in the guest, without a DOM: it drops
scripts, styles, navigation, headers, footers, asides, forms and similar
chrome; keeps only `<main>`/`<article>` content when that content has text;
and writes Markdown (headings, lists, `http(s)` links resolved against the
page, code, rules) or plain text, with the page title and description on
request. After a redirect the page's address is unknown, so relative links
keep only their text. Other text types
are returned as they are. Like memory search it meters its own work and stops
with a notice before the invocation's fuel runs out; under the default fuel
that is roughly 100 KB of ordinary HTML, and less for pages that are nearly all
tags. CSS selectors (RustyClaw's `selector`) are not supported.
`agent206.memory` (`plugins/memory`) has project memory tools that see only
`MEMORY.md` and `memory/**/*.md`: `memory_search` (BM25 over heading/20-line
sections, through the ordinary list and read host calls) and `memory_get` (a
line range of one memory file) under `read_workspace`, and `memory_save`
(create or append to a note under `memory/`; never `MEMORY.md`) under the
separate `write_workspace` grant. The guest refuses any other path before
making a host call, skips symbolic links, and appends with `edit_file` over the
whole old text, so a note changed meanwhile fails with `conflict` instead of
being overwritten. Search meters its own work against the invocation's fuel and
stops with a notice naming how many files it ranked; under the default
50,000,000 fuel that is roughly 230 KB of English or 30 KB of CJK text per
search. Bundled tools cut text past
192 KiB with a notice (the SDK's `excerpt`), so a long result never exceeds
the outcome limit.

`agent206.worklog` (`plugins/worklog`) keeps a project's Literate AI work
queue, `docs/roadmap/active-work.md`, and its changelog in the format
`litai work record`/`close` use: `work_list` under `read_workspace`, and
`work_record`, `work_add`, `work_check`, `work_close` and `changelog_add`
under `read_workspace` + `write_workspace`. Like `memory_save`, every change
is an `edit_file` over the whole old text, so a file changed meanwhile fails
with `conflict`; see [Development process](development-process.md).

`agent206.browser` (`plugins/browser`, `INT-026`, `INT-082`) provides
isolated-profile interactive browsing through the gateway's CDP driver under
the `browser` capability: `browser_navigate`, `browser_snapshot`,
`browser_click`, `browser_type`, `browser_console` and `browser_close`, plus an
`overview` panel listing tracked sessions and offering one-click cleanup. Each
session uses a dedicated ephemeral mode-0700 profile directory
(`--user-data-dir`, never the user's real browser profile) that is deleted on
close or drop. Navigation allows only credential-free `http:`/`https:` URLs
resolving to public addresses (reusing the gateway's SSRF guard), detects
CAPTCHA / anti-bot gates (reCAPTCHA, hCaptcha, Cloudflare Turnstile, Altcha)
and payment/checkout flows to halt with a structured `BrowserStopReason`
instead of bypassing them, and refuses automated clicks or typing while halted.
Exact-origin brokered vault secret injection (`BrowserRequest::FillSecret`) is
gated on `browser` + `use_secret`, checks the live page's exact origin via CDP,
fails closed when no authenticated origin-bound broker is configured, and
injects secrets via CDP `Input.insertText` without returning them to guest
memory, tool outputs, DOM echoes or logs.

Users can also install third-party packages (see
[Installed packages](#installed-packages)), including packages agents prepare
for review ([Agent-prepared packages](#agent-prepared-packages)).

The wire types live in `a206-extension-abi`; the guest SDK is
`a206-extension-sdk`; manifests, the interpreter and the worker are
`a206-extensions`; policy and host calls are `a206-runtime::extension_host`.

### Installed packages

A package is a `plugin.toml` and its compiled `wasm32-unknown-unknown` module.
The user installs it with `agent206 extension install <plugin.toml> <module.wasm>`
or by choosing both files on the Extensions page; both send
`Command::InstallExtension`. Installing is a user operation, never an agent one.

- Before anything is stored the gateway validates the manifest, refuses ids
  starting with `agent206.` (reserved for bundled extensions), and limits the
  manifest to 64 KiB and the module to 3 MiB with a WebAssembly 1.0 header. The
  module itself is compiled only inside the confined worker.
- The package is stored under `<data dir>/extensions/<digest>/`, where the
  digest is SHA-256 over the manifest text and the module. The snapshot records
  `PluginSource::Installed { digest }`, and every load checks the stored files
  against it, so a package altered on disk fails with `Conflict` and never runs.
  The worker receives the verified module bytes in its `Start` frame; it has no
  access to the gateway's files.
- A new package arrives disabled with nothing granted. Installing a different
  package with the same id is an update: it is disabled again, keeps only the
  grants its new manifest still requests, and replaces the earlier copy.
  Installing the identical package again changes nothing, except restoring a
  stored copy that was altered.
- `agent206 extension uninstall <id>` (or Uninstall on its card) removes the
  package and the extension's stored state. Bundled extensions can be disabled
  but not uninstalled.
- The Extensions page marks installed packages as "Installed by you" with their
  id and digest, so an installed package cannot pass for a bundled one by name.

### Agent-prepared packages

An agent that built an extension in a project offers it with the native
`extension_propose` tool, naming the project's `plugin.toml` and `.wasm` files.
Like every tool it is denied until the user permits it in the conversation, and
it reads the two files under `read_workspace`, confined to the project root.

- The package is validated exactly as for an install and stored under its
  digest, but recorded in `Snapshot.extension_proposals` with the conversation
  that prepared it, not among the extensions. A proposal is never offered,
  loaded or granted anything. The tool can neither install, enable nor grant.
- At most 8 proposals wait at once. A package with the id of a waiting proposal
  replaces it, and proposing the package already installed is refused.
- The user reviews it on the Extensions page ("Prepared by an agent", with its
  digest, conversation, requested permissions and tools) or with
  `agent206 extension list`. `Command::InstallProposal { digest }` (Install, or
  `extension install-proposal <digest>`) verifies the stored files and installs
  it disabled with nothing granted. An update an agent prepared also drops every
  grant of the version it replaces, so the user reviews each permission again.
  `Command::DismissProposal` (Dismiss, or `extension dismiss <digest>`) deletes it.
- Unrecorded package files are pruned when the gateway starts; recorded
  proposals are kept.

Before enabling, the user sees a **pre-install audit** of the package's text
(`a206-audit`): the extension's name and description and its tools',
parameters' and panels' text are matched against patterns that often appear in
harmful instructions (a downloaded script piped into a shell, a reverse shell,
credential file paths, instructions to ignore the system prompt or keep
something from the user, invisible or direction-changing characters, key-like
values, decoded commands). Findings name the field they are in and appear on
installed, non-bundled extensions and on waiting proposals, in the Extensions
page and in `agent206 extension list`. They are advice: they neither approve
nor block, and a clean report does not make a package safe. The audit reads
text only; it runs nothing and does not inspect the WASM module, whose
authority is already limited to what the user grants.

Not yet: registry or URL installs and signatures.

### What agents see

The native `extension_list` tool (RustyClaw's `plugin_list`) gives the agent
what the Extensions page shows: each extension's id, name, version, source,
enabled switch, requested and granted permissions, tools and panels, plus the
packages waiting for review and whether this conversation prepared them. Each
tool carries the name it is offered under (`name`, or `null` when it is not
offered), and `blocked_by` lists what stands in the way: the extension is
disabled, the user has not granted it a permission, this conversation does not
allow one or has no project, or (for the skill tools, as the skill tool host itself reports) no approved skill is unchanged. An
extension whose package cannot be loaded lists its errors. The listing does not
claim a tool is callable: the model's own tool list says that, and a tool with
nothing in `blocked_by` may still need the user's permission in the
conversation. Names and descriptions are written by each extension's author.

The full listing leaves out tool descriptions, shortens extension descriptions
to 1 KiB and stops before the 64 KiB result limit, naming the extensions it
left out (`omitted`). Passing `extension = "<id>"` lists that one extension and
its proposals with full descriptions, or shortened ones
(`descriptions_shortened`) when they do not fit.

The listing reads records and changes nothing, so it uses no capability; like
every tool it is denied until the user permits it in the conversation. It is
how an agent learns what to ask the user for; enabling and granting stay user
operations.

Extension state is not exposed to agents. RustyClaw's `plugin_state_get`,
`plugin_state_set` and `plugin_state_patch` wrote a plugin's state directly;
here state is the extension's private storage (`state_get`/`state_put`), and an
agent changes it only by calling the extension's own tools, which validate what
they store under the extension's grants. An extension that wants agents to feed
a panel declares a tool that does so. RustyClaw's `plugin_create` corresponds to
`extension_propose`.

### Manifest

```toml
id = "agent206.workspace"
name = "Workspace files"
description = "Lists and reads files in a project workspace."
version = "0.2.0"
abi = 2
capabilities = ["read_workspace"]   # requested; grants nothing by itself

[[tools]]
name = "read_text_file"
description = "Read a UTF-8 text file from the project workspace."
capabilities = ["read_workspace"]   # what this tool may use

[[tools.params]]
name = "path"
type = "string"                     # string | integer | number | boolean | array | object
description = "File path relative to the workspace root."
required = true

[[panels]]
id = "overview"
title = "Workspace overview"
capabilities = ["read_workspace"]

[[triggers]]                        # checked by scheduled jobs (docs/schedules.md)
name = "file_changed"
description = "Fires when a file in the project changes."
capabilities = ["read_workspace"]

[[triggers.params]]                 # declared exactly like tool parameters
name = "path"
type = "string"
description = "File path relative to the workspace root."
required = true

[[hooks]]                           # attenuating lifecycle hooks (INT-027, AUTH-042)
name = "guard_writes"
event = "pre_tool_use"              # pre_tool_use | post_tool_use | run_stop
description = "Asks before writing generated files."
tool_filter = "ext__agent206_workspace__*"   # optional exact name or trailing `*` prefix
capabilities = ["read_workspace"]   # subset of manifest capabilities
```

Rejected before anything runs: unknown fields, an ABI other than 2, an invalid
id, an empty name/description/version, tool/panel/trigger/hook/parameter names
that are not `[a-z][a-z0-9_]{0,63}`, duplicates, more than 64 declarations of
one kind, an invalid or oversized `tool_filter` (at most 128 bytes of ASCII
alphanumerics, `_`, `-`, `.`, with `*` allowed only at the end), and a tool,
panel, trigger or hook that uses a capability the manifest does not request.
Trigger and hook names and descriptions are audited like tools' before
installation.

A manifest that requests `network` must list where it connects, and `hosts`
without `network` is refused:

```toml
capabilities = ["network"]
hosts = ["api.example.org"]   # exact lowercase DNS names, at most 32
# hosts = ["*"]               # or `*` alone: any public HTTPS host
```

IP literals, ports, wildcards inside a name, single-label names and
duplicates are refused. The Extensions page shows the hosts beside the
permission.

`web` (D-24) needs no `hosts`: it reaches any public HTTPS host through the
`web_fetch` host call. Conversations hold it by default in every mode, and
holding `network` implies it, so an extension that only reads public pages
should request `web` rather than `network` with `hosts = ["*"]`.

### Authority

A call runs only when the effective grant holds every capability the tool,
panel or trigger declares. The effective grant is the intersection of:

1. what the user granted this extension (`GrantExtension`, the Extensions page
   or `agent206 extension grant`). User- and agent-installed extensions start
   with nothing granted by default. On a fresh profile, bundled extensions
   receive their declared manifest capabilities except `UseSecret` and
   `ManageCredentials`; any later user revocation is persisted and preserved
   across restarts and upgrades,
2. the caller's ceiling: a thread's effective grant when an agent calls a tool
   or a scheduled job checks a trigger, none for a user acting directly,
3. what the tool, panel or trigger declares.

The gateway then checks each relayed host call against that set again, and
against the stored grant at the moment of the call. Revoking stops an
invocation already running, and disabling refuses every host call, state and
logs included. A grant
is always a subset of what the current manifest requests, so an updated
installed extension never inherits a newly requested capability. A bundled
extension, which ships with the gateway, is granted a capability it newly
requests as on a fresh install, since the user never saw it to withhold it;
one the user saw and withheld stays withheld, and `web` is carried only by a
grant of `network` (D-24, INT-084). Disabling an extension
stops all of its calls. Agents cannot grant, enable or approve anything.

### Guest exports and imports

```text
export memory
export a206_buffer(len: i32) -> i32      // a guest buffer for `len` input bytes
export a206_invoke(len: i32) -> i64      // (pointer << 32) | length of the Outcome
import a206.host_call(ptr: i32, len: i32) -> i32   // run a HostRequest; reply length
import a206.host_take(ptr: i32, len: i32) -> i32   // copy exactly that reply to ptr
```

The host writes a MessagePack `Invocation { abi, call }` into the buffer and
calls `a206_invoke`. `call` is `tool { name, args }` (arguments already checked
against the declared parameters: no unknown names, required ones present,
exact kinds; an integer is a valid `number`), `panel { id, event }`, where
`event` names the button the user pressed, or `trigger { name, job, args,
cursor }`, a scheduled job's check of a declared trigger: `job` is the job's ID
and `cursor` the bytes its previous check kept. The guest returns an `Outcome`:
`tool { text }`, `panel { nodes }`, `trigger { fired, cursor }` (`fired` is the
report when it fired, else nil; `cursor`, at most 4,096 bytes, is kept for the
job's next check), `hook(verdict)` or `failed { code, message }`. A trigger's
outcome with a larger cursor, an invalid or oversized hook verdict, or any
outcome of the wrong kind, fails the call. Triggers and lifecycle hooks were
added to ABI 2 without a version change: a host only sends them to manifests
that declare them, and the SDK provides a default `Extension::hook` returning
`Ok(HookVerdict::Continue)` so existing extensions compile untouched.

Nothing else is linked: no WASI, clocks, environment, filesystem, network,
dynamic loading or vault. A module importing anything else fails to
instantiate. Using the SDK, a guest is:

```rust
struct Hello;
impl a206_extension_sdk::Extension for Hello {
    fn tool(name: &str, args: &a206_extension_sdk::Args)
        -> Result<a206_extension_sdk::ToolOutput, a206_extension_sdk::GuestError> { … }
    // Optional, like `panel`: answer a declared trigger's check.
    fn trigger(name: &str, job: &str, args: &a206_extension_sdk::Args, cursor: Option<&[u8]>)
        -> Result<a206_extension_sdk::TriggerOutput, a206_extension_sdk::GuestError> { … }
    // Optional: handle a declared lifecycle hook (defaults to `HookVerdict::Continue`).
    fn hook(
        name: &str,
        event: a206_extension_sdk::HookEvent,
        payload: &a206_extension_sdk::HookPayload,
    ) -> Result<a206_extension_sdk::HookVerdict, a206_extension_sdk::GuestError> { … }
}
a206_extension_sdk::export!(Hello);
```

The SDK is the only crate with `unsafe` attributes (`#[unsafe(no_mangle)]`
exports and an `unsafe extern` block of `safe fn` imports); it performs no
unsafe operation.

### Host calls

| Request | Needs | Reply | Bounds |
| --- | --- | --- | --- |
| `skill_list` | bundled `agent206.skills` only + enabled builtin/current approval pins (profile, and the conversation's project's when it may read the project) | complete index as UTF-8 file bytes; project skills named `project:NAME` | 64 KiB, no partial success |
| `skill_read { name, path }` | same builtin/pin checks; no workspace authority | approved instructions or supporting UTF-8 file bytes | 64 KiB result, relative paths only, no traversal or symlinks |
| `read_file { path }` | `read_workspace` + a project | file bytes | 512 KiB, regular files only (opened without blocking) |
| `list_directory { path }` | `read_workspace` + a project | entries (name, kind, size if known) | 1,024 entries |
| `search { path, query, max_matches }` | `read_workspace` + a project | matches (path, line, text) and whether it stopped early | literal, case-sensitive query of 1 KiB; 500 matches, 5,000 files, 32 MiB read; 10,000 directories, 64 levels, 100,000 directory entries (as `find`); 768 KiB of results; skips `.git`, what git ignores (as `find`), symlinks, files over 512 KiB and non-UTF-8 files; results in whole-path byte order |
| `search_pattern { path, pattern, regex, ignore_case, include, include_ignored, max_matches }` | `read_workspace` + a project | as `search` | as `search`; `include_ignored` (default false) also walks what git ignores; `pattern` is literal unless `regex` (Rust `regex` syntax, linear time, matched per line, 1 MiB compiled size else `too_large`); `ignore_case` compares without letter case; `include` is a glob read like `find`'s, below `path`; a malformed pattern or glob is `invalid` |
| `find { path, glob, include_ignored, max_results }` | `read_workspace` + a project | matching entries (workspace-relative path, kind) and whether the walk stopped early | glob of 1 KiB: without `/` it matches names at any depth, with `/` the whole path below `path`; `*`, `?` and `[...]` stay within one name, `**` crosses directories, `\` escapes; 1,000 results; 10,000 directories, 64 levels and 100,000 directory entries read, stopping before any directory it cannot read whole rather than cutting it at an arbitrary entry (a starting directory larger than that is `too_large`); 768 KiB of results; skips `.git` and, unless `include_ignored`, what git ignores: `.git/info/exclude` (when `.git` is a directory) and every `.gitignore` from the workspace root down, later and deeper rules winning and `!` re-including, read as regular files only (a symlinked `.gitignore` is not followed) of at most 512 KiB each, with at most 4,096 rules in force at once and 4 KiB per rule, else `too_large`; a walk starting in or below an ignored directory finds nothing; only rules inside the workspace apply, so when the project sits below its repository's root, the ignore files above the project and the repository's `.git/info/exclude` are not read, nor is the user's global `core.excludesFile`; reports symlinks without following them; results in whole-path byte order (`a.rs` before `a/b.rs`) |
| `write_file { path, contents, overwrite }` | `write_workspace` + a project | done | 512 KiB; written to a temporary file first, so readers never see a partial file; a new file is published with a hard link that refuses one created meanwhile, an existing regular file is replaced by rename keeping its permissions; without `overwrite` an existing file is `exists` |
| `edit_file { path, old, new }` | `write_workspace` + a project | done | UTF-8, 512 KiB; `old` must occur exactly once, else `conflict`; also `conflict` when the file changed or was removed after it was read |
| `create_directory { path }` | `write_workspace` + a project | done, also when it exists | missing parents are created |
| `stat_path { path }` | `read_workspace` + a project or granted folder | `path_info` (kind, size, modified time if known, readonly) | does not follow the final symbolic link |
| `disk_space { path }` | `read_workspace` + a project or granted folder | `disk_space` (total, available, free bytes) | refuses symbolic links before querying filesystem space |
| `move_path { from, to, overwrite }` | `write_workspace` + a project or granted folder | done | both paths must lie inside the same root; refuses moving a directory into itself; without `overwrite`, an existing destination is `exists` |
| `copy_path { from, to, overwrite }` | `read_workspace` + `write_workspace` + a project or granted folder | done | regular files only, up to 256 MiB, streamed through a temporary file within the same root; without `overwrite`, an existing destination is `exists` |
| `delete_path { path, recursive }` | `write_workspace` + a project or granted folder | done | refuses deleting the root itself; unlinks symbolic links without following them; non-empty directories require `recursive: true` and are walked strictly via `cap-std` handles (max 100,000 entries) |
| `patch_files { files, check_only }` | `write_workspace` + a project | `patched`: files written in request order, and the file that failed with its failure | 1 to 64 files, each named once, as `create` (must not exist), `modify` or `delete` (the hunks must remove every line), UTF-8 and 512 KiB per file; each hunk's context and removed lines must match exact line text (`\r\n` and a missing final newline compare equal) after the hunk before it, nearest its `old_start`, or uniquely when `old_start` is 0, else `conflict`; unchanged lines keep their bytes and added lines take the file's line ending; every file is read and patched in memory before any is written, all new contents are staged in temporary files, then they are put in place in order (as `write_file`, with `conflict` if a file changed after it was read); `check_only` writes nothing and runs against the remaining invocation time (at most 5 s) without a point-of-no-return write reserve; directories a new file needs are made while staging and remain if a later file fails; mutating patches run within the invocation's time less its write reserve (3 s for tools/panels/triggers, 1 s for hooks; at most 5 s), stopping as `budget` with nothing written if that runs out before the first file is put in place, and finishing and reporting once one is; a failed file's failure is also the invocation's structured cause |
| `git_status` | `git_read` + a project | branch, `HEAD` id, changed paths (staged, unstaged, untracked) | 1,000 entries; 5 s per git call; renames not tracked; submodules ignored |
| `git_log { max }` | `git_read` + a project | commits from `HEAD`: id, summary, author name (no email), author time | 200 commits |
| `git_diff { path, staged }` | `git_read` + a project | unified diff of one file (`HEAD`→index when `staged`, else index→working tree; a symbolic link compares its target text), or `binary` | 512 KiB per side (checked before a blob is read), 192 KiB of text, 3 context lines; at most 8,192 input lines combined and 1,000,000 line pairs, otherwise a budget failure |
| `git_branches` | `git_read` + a project | local branches sorted by name: short name, commit id, whether `HEAD` is on it | 500 branches, then `truncated`; 5 s per git call |
| `git_create_branch { name, start }` | `git_write` + a project | the new branch | see [Branches](#branches); the same deadline as `git_commit` |
| `git_tags` | `git_read` + a project | tags sorted by name: short name, the commit it names through any tag objects (absent when it names something else), whether it is annotated | 500 tags, then `truncated`; 5 s per git call |
| `git_create_tag { name, target, message }` | `git_write` + a project | the new tag | see [Tags](#tags); the same deadline as `git_commit` |
| `git_switch_branch { name }` | `git_write` and `write_workspace` + a project | the branch, now current | 1,000 changed files, 512 KiB per file and 32 MiB together; see [Branches](#branches); the same deadline as `git_commit`, and a switch that has started changing files finishes and is reported |
| `git_stage { paths, unstage }` | `git_write` + a project | done | 1 to 100 paths, 512 KiB per file and 8 MiB together; the same deadline as `git_commit`; see [Staging](#staging) |
| `git_commit { message, paths }` | `git_write` + a project | the new commit: id, summary, author name, time | 1 to 100 paths, 16 KiB message, 512 KiB per file and 8 MiB together; 5 s and 3 s before the invocation's deadline, but once the commit is written it is reported, even past that; see [Commits](#commits) |
| `git_commit_staged { message }` | `git_write` + a project | the new commit, as `git_commit` | 16 KiB message; the same deadline as `git_commit`; see [Commits](#commits) |
| `fetch { url }` | `network` + a declared host | final status (any, not only 2xx), `Content-Type`, body, whether it was cut, whether a redirect was followed | 512 KiB body; 8 s including redirects; 5 redirects |
| `web_fetch { url }` | `web` | as `fetch`, for any public host | as `fetch` |
| `web_search { query, count, service, freshness, country, mode, category }` | `web`; bundled `agent206.web` only | the answering service and its results: title, URL, snippet or page text, date, author | as the `web_search` tool (docs/run-engine.md); the invocation's time less 1 s |
| `web_download { url, path, overwrite }` | `web` + `write_workspace` | status, `Content-Type`, bytes written, their SHA-256, whether a redirect was followed | 32 MiB; streamed by the host into the file, never through the guest; only a 2xx body other than 206, written whole or not at all, and never once the call has ended; an absolute path may name the project or a folder granted for writing; an existing file is refused without `overwrite` before any request; the invocation's time less 1 s |
| `state_get { key }` | nothing | the extension's own value | — |
| `state_put { key, value }` | nothing | done (`value = None` deletes) | 64 keys, 256 KiB per extension |
| `log { level, message }` | nothing | done; recorded through tracing | 32 per call, 1 KiB each |
| `browser(open_session \| open_and_navigate \| navigate \| snapshot \| click \| type \| screenshot \| console_logs \| close_session)` | `browser` | `BrowserReply` (session info, navigation, bounded snapshot, action result, bounded PNG screenshot, bounded console logs, or closed confirmation) | max 8 concurrent sessions, ephemeral mode-0700 `--user-data-dir` deleted on close/drop, private `--remote-debugging-pipe` CDP transport (no TCP listener), public `http:`/`https:` only with pre-request CDP `Fetch` interception for redirects and subresources (SSRF guard), 64 KiB snapshot text, 64 interactive elements, 512 KiB screenshot, 200 console entries, 8 s per CDP command; re-inspects the live page before click/type/secret actions and halts on CAPTCHA/anti-bot (`captcha_required`) or payment/checkout (`payment_approval_required`) without automated bypass |
| `browser(fill_secret { session_id, origin, selector, credential_name })` | `browser` + `use_secret` | `BrowserReply::Acted` without echoing any secret value | verifies live `window.location.origin == origin` via CDP, fails closed without an authenticated origin-bound vault broker, injects directly via CDP `Input.insertText` without exposing values to guest memory, replies, DOM echoes or logs |

The skill imports are additive ABI v2 requests used by the bundled skills guest.
Other extensions receive `denied`, even when they hold workspace permissions.
The gateway rechecks approval after a read and rejects results from changed pins.
Skill filesystem operations run in a bounded blocking pool; cancelling the call
kills the WASM worker and discards the read result. A stalled OS read retains a
pool permit until it exits, so it cannot exhaust async executor workers.

Git calls use gitoxide on the repository at exactly the project root (never a
parent directory): a `.git` directory there, or a bare repository that is the
root itself. All repository metadata must be inside the project, so a `.git`
file or symlink (linked worktrees, submodule checkouts), a `commondir`,
`objects/info/alternates` or a symbolic link anywhere in the metadata is refused as `unsupported`,
and `core.worktree` is ignored. They read no system or global git configuration and no
`GIT_*` environment, and nothing the repository configures can run: no hooks,
filter, diff, textconv, fsmonitor or credential programs. The working-tree side
of a diff is the raw file, without line-ending or filter conversion.

### Commits

`git_commit` works like `git commit --only <paths>`: it commits the
working-tree content of exactly the named paths on top of `HEAD` (or as the
first commit of an unborn branch), records a named path that no longer exists
as removed, and updates those paths in the index so `git status` agrees.
Other staged changes stay staged. Files are read like workspace writes are
made, without following a symbolic link on the way; a symbolic link itself is
committed as a link. A new path ignored by the repository's or the user's
excludes is refused, as `git add` would without `--force`.

`git_commit_staged` works like a plain `git commit`: it commits the tree the
index describes on top of `HEAD`, reads no working-tree file, and leaves the
index and working tree as they are. It is refused as `invalid` when the index
matches `HEAD`, and as `unsupported` when a path is only marked to be added
(`git add -N`). In the bundled `git_commit` tool, `staged = true` in place of
`paths` makes this call.

For both, where `git commit` would run something or add a protection gitoxide cannot,
the commit is refused as `unsupported` rather than made without it: signed
commits (`commit.gpgSign`), commit hooks (`pre-commit`, `prepare-commit-msg`,
`commit-msg`, `post-commit` in `.git/hooks` or `core.hooksPath`), files whose
attributes ask for a `filter`, `ident` or `working-tree-encoding`, carriage
returns in files git would convert (`text`, `eol`, `crlf` or `core.autocrlf`),
a merge, rebase or similar in progress, conflicts, and split or sparse
indexes. To decide this, and for `user.name` and `user.email` (required),
commits read the repository's configuration and the user's system and global
git configuration as data, with repository settings taking precedence and
every include followed as git would (conditional `gitdir` and `onbranch`
includes too; one that cannot be resolved refuses the commit), plus the
excludes file git would use; nothing they name runs.
The index lock is held throughout, so a concurrent git command makes the call
fail with `conflict`, and so does `HEAD` moving underneath it; in both cases
nothing is committed. If the index cannot be written after the commit, the
failure names the commit that was made. A commit stops before its point of
no return 3 s ahead of the invocation's deadline, so a commit that is made
always reaches the guest; with less time left the call fails with `budget`.

### Branches

`git_create_branch` works like `git branch <name> [<start>]`: it writes the
new reference `refs/heads/<name>` and its reflog entry, and leaves the working
tree, the index and `HEAD` as they are. The name must be one git accepts,
nest at most 20 folders deep (a gitoxide limit; `invalid` beyond it), and not
exist yet, be the current (even unborn) branch, or nest with an existing branch
as `a` and `a/b` would (all `conflict`). `start` is a local branch name or a full commit id
and defaults to `HEAD`; revision expressions such as `HEAD~1` and abbreviated
ids are not evaluated (`not_found`), and an unborn `HEAD` with no `start` is
`invalid`. The reflog records `user.name` and `user.email`, which are required
as for commits and read the same way. A `reference-transaction` hook, which
git would run, refuses the call as `unsupported`.

`git_switch_branch` works like `git switch <name>` for an existing local
branch: the working tree and the index change to the branch's commit, then
`HEAD` names the branch and HEAD's reflog records the move as git does (so
`git switch -` works). Switching to the current branch changes nothing. It
needs both `git_write` and `write_workspace`, since it rewrites project files.
Nothing is carried over: any staged or unstaged change to a tracked file
refuses the switch as `conflict`, as does an untracked or ignored file (or a
folder holding one, or an empty folder) where the branch has a file. Untracked files elsewhere
stay. Files the branch does not change keep their index data, so git does
not read them again. These are `unsupported`: a `post-checkout` or
`reference-transaction` hook; `core.autocrlf` or `core.eol=crlf`; a changed
file that the branch's attributes give a `filter`, `ident`,
`working-tree-encoding` or `eol=crlf`; submodules; a symbolic link the
branch would create; a sparse checkout; a bare repository; and a merge,
rebase or similar in progress. `user.name` and `user.email` are required for
the reflog, and a reflog that cannot be opened refuses the switch as `io`. Every check is made before the first file changes. If writing a
file then fails, the call fails naming that file and saying that the index
and `HEAD` still name the previous branch.

### Tags

`git_create_tag` works like `git tag <name> [<target>]`, or with a `message`
like `git tag -a -m <message>`: it writes `refs/tags/<name>` (a plain tag
names the commit; an annotated one names a new tag object holding the commit,
`user.name` and `user.email` as tagger, the time and the message, ending in a
line break), and leaves the working tree, the index and `HEAD` as they are.
Names follow the branch rules: one git accepts, at most 20 folders deep
(`invalid`), not existing yet and not nesting with an existing tag (`conflict`).
`target` is a local branch name or a full commit id and defaults to `HEAD`;
revision expressions and abbreviated ids are not evaluated (`not_found`). A
message is 1 to 16 KiB of text without NUL (`invalid`). An annotated tag
needs `user.name` and `user.email` for its tagger (`unsupported` without
them); a plain one, like `git tag`, does not. A `reference-transaction` hook
refuses any tag, and so does `tag.gpgSign`, with which git signs every tag
(even one asked for without a message), as `unsupported`;
`tag.forceSignAnnotated` yields to an explicit annotation, as in git. `HEAD`
is refused as a name (`invalid`), since it would be ambiguous with `HEAD`
itself. Listing follows a symbolic tag to the object it names, and lists a
tag whose object is missing without a commit. A tag is pushed or fetched
with the native `git_push` and `git_fetch` tools' `tag` argument
([run-engine.md](run-engine.md#pushing-git-branches-git_push)).

### Staging

`git_stage` changes only the index. It puts the working-tree content of
exactly the named paths in the index, like `git add <paths>`, and stages a
named tracked path that no longer exists as removed; with `unstage` it sets
the named paths back to their `HEAD` entries, like `git reset -- <paths>`,
dropping a path `HEAD` does not have from the index. The working tree,
`HEAD` and every other index entry stay as they are. Files are read as
commits read them, under the same refusals that apply to a file: an ignored
untracked path, `filter`, `ident` and `working-tree-encoding` attributes,
carriage returns git would convert, conflicts, a merge or rebase in progress,
and split or sparse indexes. Hooks, signing and identity play no part, as
`git add` uses none, and unstaging reads no user configuration at all.
Directories and submodules are refused (name their files), and so is a
tracked file now replaced by a directory unless paths below it are named
too, so naming it alone never drops the file unnoticed. The index never
ends up holding a file and entries below it at the same path: replacing a
file with a directory, or the reverse, is staged or unstaged by naming both
the file and the paths below it. One refused path refuses the whole call, and the index lock is held throughout, so the index is
written once or not at all.

A fetch is a `GET` through the same guard as downloads
(`crates/runtime/src/network.rs`). The URL and every redirect must be
credential-free HTTPS on port 443 without a fragment, on a host the manifest
declares, and every address the host resolves to must be public. The
connection is pinned to those checked addresses, so a second DNS answer cannot
redirect it. It sends no cookies, credentials or proxy settings. A refusal
never echoes the URL, because links can carry tokens, and a reply never
names the address a redirect led to; it only says one was followed.

Workspace paths are relative and resolved with cap-std: absolute paths, `..`
escapes and symlinks that leave the root are refused. Writes also refuse any
path through `.git` (in any letter case) or through a symlink, and the
gateway serializes extension writes so an edit cannot interleave with another. A refusal is a typed
`failed { code, message }` reply (`denied`, `no_workspace`, `not_found`,
`invalid`, `too_large`, `exists`, `conflict`, `budget`, `unsupported`, `io`,
`timeout`, `network`;
a host that predates a code sends it as `other`); messages never contain
host paths. Extension state is stored in the gateway's SQLite database,
private to each extension id. Extension output is never written to the request
journal, because it can carry workspace content.

### Lifecycle hooks (`[[hooks]]`)

Extensions can declare **strictly attenuating** lifecycle hooks (`INT-027`,
`AUTH-042`) for three events:

- `pre_tool_use`: runs strictly **after** the gateway's `AUTH-030` tool
  decision and before tool execution.
- `post_tool_use`: runs strictly **after** a tool finishes and its output has
  been redacted and scanned for prompt injection.
- `run_stop`: runs when a native run ends (`complete`, `failed`, or
  `cancelled`).

Security invariants:

- **Disabled by default**: Extensions declaring `[[hooks]]` start disabled with
  hooks inactive until explicitly enabled by the user. A hook runs only when
  its extension is enabled, every capability the hook declares is granted to
  the extension by the user, and those capabilities are within the
  conversation's effective scope.
- **Strictly attenuating verdicts (`AUTH-042`)**: `HookVerdict` defines only
  narrowing or observational variants and cannot represent `Allow` or grant
  widening:
  - `continue`: leaves the gateway's decision unchanged.
  - `annotate { message }`: attaches a bounded, redacted advisory note (at most
    1,024 bytes) to the tool call's trace (`hook_notes`) without altering
    `Allow`/`Ask`/`Deny`.
  - `ask { reason }`: requires explicit user approval via `AUTH-040` (narrowing
    `Allow` to `Ask`, keeping `Ask` as `Ask` even if the tool's base permission
    is later raised to `Allow`, and leaving `Deny` as `Deny`).
  - `deny { reason }`: narrows `Allow` or `Ask` to `Deny`, settling the call
    with a structured report naming the hook.
- **Fail closed on `PreToolUse`**: If a `PreToolUse` hook traps, runs out of
  fuel, times out, returns an invalid verdict, or fails to execute, the
  gateway fails closed to `Deny` with a structured `ErrorReport` and trace
  note. An `AUTH-030` `Deny` is terminal and is never weakened by hooks.
- **Redacted, bounded payloads**: `HookPayload` carries conversation id, tool
  name, bounded redacted argument/output summaries (at most 4,096 bytes each),
  outcome label, and redaction/injection flags. It never carries raw secret
  values or approval IDs.
- **Tighter bounds and cancellation**: Hook invocations run under the same
  no-WASI confined worker with tighter budgets (10,000,000 instruction fuel,
  64 host calls, 64 KiB output, 3 s wall-clock timeout per hook with a 1 s
  point-of-no-return write reserve for mutating file/git writes; 5 s total
  budget for `run_stop`). `PreToolUse` and `PostToolUse` abort immediately on
  run cancellation, and `RunStop` on a cancelled run never blocks cancellation.
  `PostToolUse` runs for both regular tool calls and completed/handed-back
  `graph_run` calls using the conversation's live scope and a live ceiling
  check on every relayed host call.

### Panels

A panel is a list of typed nodes: `heading`, `text`, `code`, `badge` (tone
neutral/accent/success/warning/danger), `fields` (label/value rows), `list`,
`button { id, label }` and `section { title, nodes }`. At most 512 nodes and 8
levels; button ids are `[a-z0-9_-]{1,64}` and unique. The desktop/TUI
Extensions page renders them with fc-dioxus components and the CLI renders
them as text. A node can never carry HTML, scripts, styles, URLs or event
handlers; a button press re-renders the panel with that button's id as the
event. A panel button only re-renders its own panel: permissions are switches
in app chrome outside the panel, and no panel event can change them.

### Limits

| Resource | Limit |
| --- | --- |
| Module | 16 MiB |
| Linear memory | 16 MiB; one instance, memory and table (4,096 elements) |
| Instruction fuel | 50,000,000 per invocation |
| Wall time | 10 seconds per invocation, host calls included |
| Invocation input | 1 MiB |
| Outcome | 256 KiB |
| Host calls | 256 per invocation; requests and replies 1 MiB |

Exhausted fuel, a trap, a missing export, an ABI violation (out-of-bounds
pointers, `host_take` without a pending reply, an undecodable request), an
invalid outcome or a panel answered with a tool result fails the call. The
gateway never retries with fewer restrictions.

### Errors

Worker failures cross the process boundary as `ErrorReport` values (kind,
message, cause chain). A guest's own `failed` outcome reaches the client with
its message, and the cause is the last host call the gateway itself refused,
never the guest's description of it. A denial before the guest runs names the
missing permission so clients can offer to grant it.

### Gateway commands and the run engine

Clients use `OpenPanel { extension, panel, project, event }`, `CallTool {
extension, tool, args, project }`, `GrantExtension { extension, capabilities }`
and `EnableExtension { extension, enabled }`. The CLI wraps them as
`agent206 extension list|grant|enable|disable|panel|tool`.

Native runs call extension tools through the default `ExtensionToolHost`
(see `docs/run-engine.md`): enabled extensions' granted tools are offered as
`ext__<extension id>__<tool>` with their `ParamSpec`s as a JSON Schema object,
and each call runs `call_tool(extension, tool, args, Scope { workspace,
ceiling: Some(thread grant) })` after the conversation permits the tool.
Provider JSON arguments convert kind for kind to `a206_core::extension::Args`.
Tool text is extension output, never instructions.

Pushing and fetching are not host calls. They are the native `git_push` and
`git_fetch` tools ([run-engine.md](run-engine.md#pushing-git-branches-git_push)),
because they need
the vault broker, an approval of each call and more time than an extension
invocation has.

## Planned

| Domain | Operations | Authority |
| --- | --- | --- |
| workspace | Multi-hunk patch | `write_workspace` |
| git | Switching with changes carried over, creating symbolic links | `git_write` |
| forge | PRs, reviews, checks, logs | adapter-specific scoped credential handle |
| network | Requests other than `GET`, headers, brokered credentials | `network` + destination + secret handle |
| downloads | Enqueue, cancel, subscribe | destination and origin grants |
| documents | Open, read, edit, render | document handle + format permissions |
| agents | Delegate, steer, await | parent task + model/provider allowlist |
| secrets | Request brokered use | user approval + destination + expiry |

No host call will accept raw secret values; a secret handle is not authority to
export its contents. Execution host calls will run their commands in a separate
sandboxed process, never in the worker, and wait for the run engine's native exec.

Agent-created extensions will remain disabled until the user reviews their source or
artifact digest, manifest, requested capabilities and UI contributions.
