# In-App ACP Coding Agent Sign-In and Copyable Command Dialogs

Date: 2026-12-25

## Intent and Why

Today, after setting up an ACP coding agent (such as Antigravity, Codex, GitHub Copilot CLI, Gemini CLI, Claude Code, Cline, or OpenCode) in the GPUI desktop app, clicking **Sign in…** only opens a modal telling the user to run `agent206 backend login <id>` in a terminal. Worse, the command box inside `terminal::show` is a non-selectable `div`, so users cannot even highlight and copy the command directly from the dialog.

Users expect a direct **Sign in** button—like T3 Code provides for Antigravity and other agents—that launches the vendor's sign-in flow right from the app, opens the browser sign-in page automatically when the vendor prints one, and lets them finish sign-in without dropping to a shell. And whenever a CLI command fallback is still needed (remote gateways, full-screen TUIs, or other terminal dialogs), the command text must be genuinely selectable and copyable.

## Goals, Non-Goals, and Anti-Goals

### Goals
- Add a visible **Sign in** button directly on each ACP coding-agent row in Settings → Providers → Coding agents (while keeping `Sign in…` in the `…` menu and the post-setup prompt).
- Run the vendor's own sign-in program through the gateway inside the existing OS sandbox and private agent profile (`~/.agent206-acp-agents/<agent>/home`).
- Detect `https://` sign-in URLs printed by the vendor's program (since the OS sandbox prevents the vendor program from spawning the user's browser directly), automatically open the first vendor URL once on local gateways, and show clickable **Open in browser** and **Copy link** buttons.
- Stream bounded, ANSI-cleaned, credential-redacted live output into a selectable read-only box in the sign-in dialog.
- Let the user send interactive responses (verification codes, `/login`, Enter, or masked tokens) to the running sign-in PTY and cancel cleanly at any time (including when closing the dialog).
- Keep a working CLI fallback (`agent206 backend login <id>`) inside an expandable section of the sign-in dialog (and as the primary guidance when connected to a remote gateway or unsupported OS).
- Make `terminal::show` (`crates/desktop/src/terminal.rs`) genuinely selectable and copyable everywhere it is used, with clear `"Copied"` feedback on its Copy button.

### Non-Goals
- Implementing custom vendor OAuth clients or storing/reading/forwarding vendor tokens in Agent 206's vault.
- Full VT100/ANSI terminal emulation inside GPUI (full-screen interactive TUIs remain supported via the CLI command fallback).
- Porting the new sign-in dialog to the legacy Dioxus web/TUI clients in this change (though putting session orchestration in the gateway API lets them adopt it without backend changes).

### Anti-Goals
- Never weaken the OS sandbox around the vendor's sign-in program (it must still only write its private profile, hide `$HOME` and Agent 206 state, and disallow executing arbitrary host binaries).
- Never persist user sign-in input (codes, passwords, API keys) to the gateway request journal, tracing logs, or snapshots.
- Never auto-open non-`https://` URLs (`file://`, `javascript:`, `http://`, custom URI schemes) or open the same URL repeatedly on every poll.
- Never leave orphaned sandboxed login processes running after cancellation, dialog close, or timeout.

## Constraints

- **Security & Vendor Terms (`AGENTS.md`, `docs/acp-agents.md`)**: Vendor sign-in must complete inside the vendor's own unmodified program and stay in that agent's private profile. Agent 206 never reads, copies, stores, or forwards vendor credentials.
- **Gateway Owns Orchestration (`AGENTS.md`)**: The desktop presentation layer never spawns sandboxed login processes directly; it sends versioned MessagePack commands to the gateway.
- **Structured Errors**: Errors use typed `thiserror` variants in `crates/runtime` and cross the wire as `ErrorReport`.
- **No Hardcoded Colors / Toolkit Rules**: All GPUI styling uses `future-css-gpui` components and `crate::ui::Colors` / `gpui-kit` controls (`Input::readonly(true)`, `Textarea::readonly(true)`, `Input::mask_toggle()`).
- **No `unsafe`, No `unwrap()` Outside Tests, No Lock Across `.await`**.

## Approaches Considered

1. **In-app sign-in dialog backed by the gateway (chosen):**
   - The gateway spawns the vendor's sandboxed sign-in program on a PTY (`a206_runtime::backends::login`), buffers cleaned/redacted output, extracts `https://` sign-in URLs, and accepts input/cancellation via gateway commands.
   - The desktop app opens a sign-in dialog, auto-opens the first detected `https://` URL in the user's browser on local gateways, displays selectable output + input controls, and keeps a selectable CLI command fallback.
   - *Trade-off:* Full-screen cursor-addressed TUIs look plain in a line-oriented output box (handled by keeping the selectable CLI fallback), in exchange for true one-click sign-in across Antigravity, Codex, Copilot, and prompt/code-based agents while preserving gateway ownership and cross-platform consistency.

2. **Spawn a local OS terminal window running `agent206 backend login <id>` (rejected):**
   - *Trade-off:* Handles full-screen TUIs natively, but leaves the app, requires brittle terminal-emulator detection across Linux desktops, does not work cleanly across remote gateways, and still fails to auto-open browser URLs blocked by the sandbox.

## Architecture and Design

### 1. Wire Protocol (`crates/core/src/lib.rs`)

Add four gateway commands and one reply payload (all versioned MessagePack, additive to `Command` and `Reply`):

```rust
// In Command:
/// Start (or attach to an already-running) sandboxed vendor sign-in for a configured ACP agent.
StartBackendLogin { agent: String },
/// Poll the current status, output tail, and detected https:// sign-in URLs of a login session.
BackendLoginStatus { session: Id },
/// Send interactive input (e.g. a verification code or Enter) to a running login session's PTY.
/// Never journaled or logged.
SendBackendLoginInput { session: Id, input: String },
/// Cancel a running login session and terminate its sandboxed process.
CancelBackendLogin { session: Id },
```

```rust
// New types in crates/core (exported from a206_core):
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendLoginPhase {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendLoginState {
    pub session: Id,
    pub agent: String,
    pub phase: BackendLoginPhase,
    /// Bounded, ANSI-stripped, leak-redacted recent output from the login PTY.
    pub output: String,
    /// Deduplicated `https://` URLs seen in the login output, in order of appearance.
    #[serde(default)]
    pub urls: Vec<String>,
    /// Exit code once the process exits, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Structured error detail if launching or running failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorReport>,
}

// In Reply:
BackendLogin(BackendLoginState),
```

**Journal and logging rules (`crates/runtime/src/gateway.rs`):**
- All four commands (`StartBackendLogin`, `BackendLoginStatus`, `SendBackendLoginInput`, `CancelBackendLogin`) are excluded from the request journal (`mutation = false`), matching `PairBroker` / `StageImage`, so interactive user input (codes, API keys, passwords) is never persisted to disk.
- Tracing spans/events for `SendBackendLoginInput` record only `session` and byte length, never the input text.

### 2. Sandboxed Interactive Login Session (`crates/runtime/src/backends/login.rs`)

Refactor `crates/runtime/src/backends/login.rs` to extract the shared path-validation, private profile setup, scratch dir setup, and sandboxed command construction into a helper used by BOTH:
- `pub async fn login(state_root: &Path, backend: &BackendConfig) -> Result<ExitStatus>` (existing CLI behavior, unchanged), and
- `pub async fn start_session(state_root: &Path, backend: &BackendConfig) -> Result<LoginSession>` (new gateway-managed PTY session).

`LoginSession` behavior:
- **Sandbox & PTY**: Uses the exact same `sandboxed(...)` profile (`NetworkAccess::Host`, `home` = private agent profile, hidden `$HOME` and `state_root`, `execute = false`) and opens a dedicated `exec_tool::terminal::Pair` (default `80x24` size) attached to stdin/stdout/stderr of the child, with Linux `sandbox::Control` handshake and `kill_on_drop(true)`.
- **Output reader task**: Reads raw bytes from the PTY controller into a rolling buffer bounded to 16 KiB (UTF-8 safe truncation from the front on line boundaries when exceeding the cap). Strips ANSI CSI/OSC escape sequences and normalizes `\r\n`/`\r` so output displays cleanly in a plain monospace box. Runs `a206_leak_scan::redact` over the rendered text so accidental token echoes are removed while preserving `https://` OAuth URLs and short device codes.
- **URL extraction**: Scans the ANSI-stripped output (before truncation drops earlier lines, keeping up to 8 unique URLs) for `https://` URLs:
  - Must parse as `https://` with a non-empty valid host (never `http://`, `file://`, `javascript:`, or local loopback-only origins as top-level URL).
  - Strips trailing sentence/wrapper punctuation (`)`, `]`, `}`, `>`, `.`, `,`, `;`, `'`, `"`, `` ` ``) with balanced-parenthesis awareness so Markdown or bracketed links stay intact.
  - Deduplicates in order of appearance.
- **Input writing**: `send_input(&self, mut input: String) -> Result<()>` writes the bytes to the PTY controller (bounded to 4 KiB per send), immediately calls `input.zeroize()`, and returns an error if the session is no longer running.
- **Lifecycle & cleanup**:
  - One active `Running` session per `agent` ID in the gateway's in-memory session map (`Arc<Mutex<HashMap<Id, Arc<LoginSession>>>>`, never held across `.await`).
  - Calling `StartBackendLogin` for an agent that already has a `Running` session returns that existing session's `BackendLoginState` rather than spawning a duplicate process.
  - Background monitor enforces a 10-minute hard timeout (cancelling and killing the process if exceeded) and reaps finished sessions from memory after a short retention window (e.g., 5 minutes after completion, bounded to at most 16 retained sessions).
  - `CancelBackendLogin` terminates the child process, sets phase to `Cancelled`, and returns the final `BackendLoginState`.
  - Gateway shutdown cancels and cleans up all active login sessions.

### 3. Selectable, Copyable Command Dialog (`crates/desktop/src/terminal.rs`)

Fix `terminal::show` so every terminal command dialog across the app (ACP fallback, vault/messenger helpers, etc.) is actually selectable and copyable:
- Store an `Entity<TextareaState>` (initialized with the command string, sized cleanly to 2–3 rows) and a `copied: bool` flag in `Run`.
- Render the command inside `Textarea::new(&self.field).readonly(true).font_family(ui::mono(cx))` (wrapped in subtle surface styling) so users can click, highlight, `Ctrl+A`, and `Ctrl+C` directly in the dialog box.
- Keep the **Copy** primary button, updating its label to **Copied** briefly (or until next interaction) after writing to the clipboard.

### 4. Desktop Coding Agent Sign-In UI (`crates/desktop/src/providers/coding.rs` & `crates/desktop/src/providers/sign_in.rs`)

#### Entry points (`crates/desktop/src/providers/coding.rs`)
- On every ACP agent row (where `agent.agent.is_some()`), render a direct **Sign in** button (`ButtonVariant::Secondary`, placed cleanly beside the `…` menu inside `ui::apart` so clicking it does not trigger row-edit) whenever the gateway is ready.
- Keep **Sign in…** in the `…` menu and the post-setup prompt (`AgentForm::submit`), both opening the same new `SignInDialog` instead of `terminal::show`.

#### `SignInDialog` (`crates/desktop/src/providers/sign_in.rs`)
- **On open**:
  - Calls `Command::StartBackendLogin { agent: agent.id }` immediately when opened (unless the user explicitly expands the CLI fallback).
  - While `phase == Running`, polls `Command::BackendLoginStatus { session }` every ~400 ms on a spawned UI task tied to the entity's weak handle.
- **Browser URL handling**:
  - Tracks `opened_urls: HashSet<String>` in the dialog state.
  - When `state.urls` receives its first `https://` URL and `gateway.local` is true, automatically calls `cx.open_url(&url)` once and records a short status note (`"Opened the sign-in page in your browser."`).
  - Renders a dedicated callout for detected `https://` URLs with:
    - **Open in browser** button (`cx.open_url(&url)`), and
    - **Copy link** button (writes to clipboard with `"Copied"` feedback).
  - On remote gateways (`!gateway.local`), does **not** auto-open (since a vendor loopback callback on the remote host may not reach the local browser), still shows the **Open in browser** / **Copy link** buttons (useful for device-code flows), and notes that loopback browser flows must be completed on the gateway host.
- **Live output**:
  - Rendered in a monospace read-only `Textarea` (`Textarea::new(&self.output_field).readonly(true)`), updated only when `state.output` changes so text selection isn't unnecessarily clobbered.
- **Interactive input bar** (shown while `phase == Running`):
  - Single-line `Input::new(&self.input_field).mask_toggle()` (placeholder: `"Paste code or reply…"`), wired with `ui::sends_on_enter()` so pressing Enter sends `format!("{text}\n")` via `Command::SendBackendLoginInput` and clears the field.
  - **Send** button and **Send Enter** button (sends `"\n"` for `"Press Enter to continue"` prompts).
- **Status & footer controls**:
  - Top status pill (`Running` / `Signed in` / `Sign-in failed` / `Cancelled`) + clear explanation text.
  - While running: **Cancel** button calls `Command::CancelBackendLogin`.
  - When `Drop`ped / dialog closed while still `Running`: dispatches `Command::CancelBackendLogin` fire-and-forget via `gateway.call` so closing the modal never orphans the sandboxed process.
  - When `Failed` or `Cancelled`: shows the structured error (if any) and a **Try again** button that starts a fresh session.
  - When `Succeeded`: shows confirmation (`"Sign-in finished. {label} is ready to use in conversations."`) and a **Done** button that closes the dialog.
- **Expandable CLI fallback**:
  - A subtle toggle button (`"Run in terminal instead"` / `"Hide terminal command"`) reveals the selectable read-only command box (`agent206 [--data-dir ...] backend login <id>`) and **Copy** button. Auto-expanded if `StartBackendLogin` fails with `Unsupported` (e.g., Windows without sandboxed login) or on remote gateways.

## Testing and Verification Plan

1. **Core protocol (`crates/core`)**: Round-trip MessagePack serialization tests for the four new `Command` variants, `Reply::BackendLogin`, and `BackendLoginState`.
2. **Runtime (`crates/runtime`)**:
   - Unit tests for ANSI stripping, bounded buffer truncation, leak redaction preserving OAuth `https://` URLs, and URL extraction (balanced parens, trailing punctuation, rejecting `http://`/`file://`/`javascript:`, deduplication).
   - Integration test using a mock login script inside the real sandbox (Linux/macOS): verifies `StartBackendLogin` → detects `https://` URL in `BackendLoginStatus` → accepts input via `SendBackendLoginInput` → exits cleanly with `BackendLoginPhase::Succeeded`, and verifies `CancelBackendLogin` terminates a hanging login script with `BackendLoginPhase::Cancelled`.
   - Verifies none of the 4 commands are written to the gateway request journal.
3. **Desktop (`crates/desktop`)**:
   - Update existing `a_coding_agent_says_how_to_sign_in_once_it_is_set_up` test and add tests covering:
     - Direct **Sign in** button on ACP agent rows.
     - `SignInDialog` calling `StartBackendLogin`, auto-opening the first `https://` URL once on local gateway (and NOT auto-opening on remote gateway), rendering **Open in browser** / **Copy link**, sending input via `SendBackendLoginInput`, cancelling via `CancelBackendLogin`, and displaying `Succeeded` / `Failed` states.
     - `terminal::show` rendering a selectable read-only command field and copying to clipboard.
4. **Validation**: `cargo +1.100.1 fmt --all -- --check`, `cargo +1.100.1 clippy --workspace --all-targets --locked -- -D warnings`, and `cargo +1.100.1 test` across `a206-core`, `a206-runtime`, and `a206-desktop`.

## Left to the Builder

- Exact polling interval tuning (around 300–500 ms) and ANSI CSI/OSC state-machine details.
- Exact layout spacing, dialog width (~560–600 px), and copy button `"Copied"` reset timing.
- Whether `a206_core::acp_agents` or `a206_core` root module holds `BackendLoginPhase` / `BackendLoginState` (re-exported from `a206_core`).
