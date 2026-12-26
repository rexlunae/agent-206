# Gateway Compatibility, Outdated/Draining Notices, and GPUI Desktop Anti-Drift Contract Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Prevent gateway disconnects when newer clients talk to older running gateways, restore full outdated/draining gateway banner parity in GPUI desktop, keep Hugging Face model browsing working against older gateways, and codify all GPUI desktop & compatibility invariants in the canonical spec.

**Architecture:** `a206-runtime` separates bounded frame reading from `Command` deserialization in `serve_connection` so unknown `Command` variants return a structured `ErrorKind::Protocol` `ErrorReport` without dropping the socket. `a206-desktop` adds `Workspace::gateway_notice` (matching `crates/ui/src/shell.rs` and `2026-12-09-gateway-version-graceful-restart-design.md`), updates Settings → Gateway with build/outdated facts, uses established `SearchModelHub`/`ListHubModelFiles`/`DownloadHubModel` commands for Hugging Face in `ModelsPage`, and guards newer commands when `GatewayInfo::is_outdated(BUILD_ID)` is true. Canonical specs (`docs/spec/gateways.md`, `docs/spec/conformance.md`, `docs/desktop-ux.md`) pin every requirement to an automated test.

**Tech Stack:** Rust, GPUI (`gpui-kit`, `future-css-gpui`), Tokio, Serde/MessagePack (`rmp-serde`), `thiserror`.

**Spec:** [2026-12-25-gateway-compatibility-and-gpui-desktop-contract-design.md](../specs/2026-12-25-gateway-compatibility-and-gpui-desktop-contract-design.md) and [2026-12-09-gateway-version-graceful-restart-design.md](../specs/2026-12-09-gateway-version-graceful-restart-design.md)

## Global Constraints

- No `unsafe`, no `unwrap()`/`expect()` outside tests, no lock held across `.await`.
- Structured `ErrorReport` values only; never replace errors with generic strings or drop failures.
- No hardcoded colors in `crates/desktop`; use `future-css-gpui` components and `crate::ui::Colors` tokens.
- Never weaken malformed-frame rejection (bad header, > 4 MiB, truncated, trailing bytes, or non-`Request` MessagePack must still close the connection).
- Never auto-restart the gateway without an explicit user action (`GW-006`).
- All tests are deterministic with no network or wall-clock dependence and pass `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and workspace tests on Linux and macOS.

## Review Focus

1. **Corrupt MessagePack vs unknown `Command` variant:** A frame with invalid MessagePack (`0xc1`) or missing `body` must still terminate `serve_connection` with an error; only a syntactically valid `{ id, body }` frame with an unrecognized `Command` returns `Reply::Error(ErrorKind::Protocol)` on the live socket.
2. **Active work during outdated or draining restart in GPUI:** Clicking **Restart now** while `active_work() > 0` must require a second explicit click (**Confirm restart (interrupts work)**) rather than interrupting active runs/downloads on one click.
3. **Client reopened mid-drain (`pending_restart == false`, `accepting_work == Some(false)`):** GPUI must still display the draining banner offering **Restart when idle**, **Restart now**, and **Resume accepting work**.
4. **Pause/Resume downloads against an older gateway:** Clicking **Pause** or **Resume** on an active download while connected to an outdated gateway must report restart guidance rather than sending `Command::PauseDownload`/`ResumeDownload` and dropping the socket, while **Cancel** continues to work.
5. **Race where `ModelsPage` sends a request before `GatewayStatus` arrives or on an older gateway:** If an in-flight model-browser command fails with `ErrorKind::Unavailable` while `info.is_outdated(BUILD_ID)` is true, the page surfaces the actionable restart-gateway message rather than raw connection loss.

---

### Task 1: Wire-Level Unknown-Command Survival (`crates/runtime`)

**Files:**
- Modify: `crates/runtime/src/transport.rs`
- Modify: `crates/runtime/src/gateway.rs`

**Interfaces:**
- Produces:
  - `a206_runtime::transport::read_raw_frame(reader: &mut (impl AsyncRead + Unpin)) -> Result<Option<Vec<u8>>, FrameError>`
  - `a206_runtime::gateway::serve_connection`: replies with `Response { id, body: Reply::Error(ErrorReport { kind: ErrorKind::Protocol, correlation: Some(id), .. }) }` and keeps serving when a valid `{ id, body }` MessagePack frame fails `Request<Command>` deserialization.

- [ ] **Step 1: Write failing test `unknown_command_returns_protocol_error_without_dropping_connection` in `crates/runtime/src/gateway.rs`**

Assert that:
1. Sending `Request { id: unknown_id, body: FutureCommand::NotYetKnown { value: 7 } }` over `serve_connection` returns `Response { id: unknown_id, body: Reply::Error(report) }` with `report.kind == ErrorKind::Protocol`, `report.correlation == Some(unknown_id)`, and `report.message.contains("restart the gateway")`.
2. Sending `Command::GatewayStatus` next on the same stream returns `Reply::Gateway(_)`.
3. Sending a valid header with invalid MessagePack byte `0xc1` terminates `serve_connection` with `Err`.
4. Sending a valid MessagePack map missing `body` (`{ "id": uuid }`) terminates `serve_connection` with `Err`.

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo +1.100.1 test -p a206-runtime --lib unknown_command_returns_protocol_error_without_dropping_connection --locked`
Expected: FAIL because `serve_connection` closes the stream on unknown `Command` variants.

- [ ] **Step 3: Implement `read_raw_frame` in `crates/runtime/src/transport.rs` and envelope fallback in `crates/runtime/src/gateway.rs`**

Extract `read_raw_frame` in `transport.rs` and have `read_frame` call it. In `serve_connection`, decode `Request<Command>` from the raw payload; on `a206_protocol::Error::Decode(error)`, attempt `decode_payload::<RequestEnvelope>(&payload)` where `RequestEnvelope` requires both `id: Id` and `#[serde(rename = "body")] _body: serde::de::IgnoredAny`. Log a structured `tracing::warn!`, send the `ErrorKind::Protocol` `ErrorReport` with `.with_correlation(envelope.id)`, and `continue`. Otherwise return the `FrameError`.

- [ ] **Step 4: Run runtime tests to verify pass**

Run: `cargo +1.100.1 test -p a206-runtime --lib unknown_command_returns_protocol_error_without_dropping_connection --locked`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/runtime/src/transport.rs crates/runtime/src/gateway.rs
git commit -m "fix(runtime): reply with Protocol error on unknown Command variants without closing socket"
```

---

### Task 2: GPUI Outdated & Draining Gateway Banners and Settings Build Status (`crates/desktop`)

**Files:**
- Modify: `crates/desktop/src/app.rs`
- Modify: `crates/desktop/src/settings/gateway_page.rs`
- Modify: `crates/desktop/src/tests.rs`

**Interfaces:**
- Consumes: `a206_core::BUILD_ID`, `GatewayInfo::is_outdated`, `GatewayInfo::active_work`, `GatewayAction::{Restart, RestartWhenIdle, CancelRestart}`, `GatewayReport::pending_restart`, `crate::vault::pair::running`.
- Produces:
  - `Workspace::gateway_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement>` handling both draining/pending-restart and outdated-gateway states with inline confirmation for interrupting active work.
  - `settings::gateway_page::facts` including `("Build", ...)` and outdated warning text in Settings → Gateway.

- [ ] **Step 1: Write failing GPUI tests in `crates/desktop/src/tests.rs`**

Add tests:
1. `outdated_gateway_banner_warns_and_can_be_dismissed`: matching `BUILD_ID` hides banner; outdated idle build shows `"Restart gateway"` + `"Dismiss"`; clicking `"Dismiss"` hides it for that `(target, pid, build)`.
2. `outdated_and_draining_banners_require_confirmation_before_interrupting_active_work`:
   - Outdated busy build (`active_runs: 2`) shows `"Restart when idle"` and `"Restart now"` (not `"Confirm restart (interrupts work)"`); clicking `"Restart now"` reveals `"Confirm restart (interrupts work)"` and `"Keep waiting"`; clicking `"Keep waiting"` hides confirmation.
   - Reopened mid-drain (`pending_restart: false`, `accepting_work: Some(false)`, `active_runs: 1`) shows `"Restart when idle"`, `"Restart now"`, and `"Resume accepting work"`.
   - Active `pending_restart: true` shows `"Cancel restart"` and `"Restart now"`.

- [ ] **Step 2: Run desktop tests to verify they fail**

Run: `RUSTFLAGS="-L native=/home/tserica/.gemini/antigravity/brain/0cd12b24-4cd8-458c-86c6-7f91851f2a79/scratch/lib" cargo +1.100.1 test -p a206-desktop outdated_ --locked`
Expected: FAIL.

- [ ] **Step 3: Implement `Workspace::gateway_notice` in `crates/desktop/src/app.rs` and Build/outdated status in `crates/desktop/src/settings/gateway_page.rs`**

Follow the exact banner states, local vs remote copy, inline confirmation (`confirm_restart_now`), and `GatewayAction` mappings from the spec. Use `crate::ui::button` and `Colors::of(cx)` tokens (`warning_subtle`, `warning_text`) with zero hardcoded colors.

- [ ] **Step 4: Run desktop tests and readability check**

Run: `RUSTFLAGS="-L native=/home/tserica/.gemini/antigravity/brain/0cd12b24-4cd8-458c-86c6-7f91851f2a79/scratch/lib" cargo +1.100.1 test -p a206-desktop --locked`
Expected: PASS (including `text_is_readable_in_every_theme`).

- [ ] **Step 5: Commit**

```bash
git add crates/desktop/src/app.rs crates/desktop/src/settings/gateway_page.rs crates/desktop/src/tests.rs
git commit -m "feat(desktop): add outdated and draining gateway banners with graceful restart parity"
```

---

### Task 3: Backward-Compatible Model Browser & Outdated-Gateway Download Guards (`crates/desktop`)

**Files:**
- Modify: `crates/desktop/src/pages/models.rs`
- Modify: `crates/desktop/src/pages/downloads.rs`
- Modify: `crates/desktop/src/tests/joshua.rs`

**Interfaces:**
- Consumes: `crate::vault::pair::running`, `a206_core::BUILD_ID`, `Command::{SearchModelHub, ListHubModelFiles, DownloadHubModel, ListOpenFaceMirrors, SearchModelSource, ListModelSourceFiles, DownloadModelFiles, PauseDownload, ResumeDownload}`.
- Produces:
  - `ModelsPage`: Hugging Face search/list/single-file download use established Hub commands; OpenFace and multi-part downloads check `gateway_outdated` first and surface `ErrorKind::Protocol` restart guidance instead of sending unknown variants; `Unavailable` errors while outdated are rewritten to restart guidance.
  - `downloads`: Pause/Resume actions guard against outdated gateways with restart guidance in `gateway.failure` while Cancel continues working.

- [ ] **Step 1: Write failing tests in `crates/desktop/src/tests/joshua.rs`**

Add tests:
1. `model_browser_keeps_hugging_face_working_and_guides_restart_for_openface_on_outdated_gateway`:
   - With an outdated `GatewayReport`, Hugging Face search emits `Command::SearchModelHub`, opening a repo emits `Command::ListHubModelFiles`, single-file download emits `Command::DownloadHubModel`.
   - Switching to OpenFace does NOT send `ListOpenFaceMirrors` or `SearchModelSource` and displays the `"model-search-failed"` error box with restart guidance.
2. `pause_and_resume_downloads_guide_restart_on_outdated_gateway`:
   - With an outdated `GatewayReport` and a running/paused download, clicking **Pause** or **Resume** does NOT send `Command::PauseDownload`/`Command::ResumeDownload` and sets `gateway.failure` with restart guidance, while **Cancel** still sends `Command::CancelDownload`.

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `RUSTFLAGS="-L native=/home/tserica/.gemini/antigravity/brain/0cd12b24-4cd8-458c-86c6-7f91851f2a79/scratch/lib" cargo +1.100.1 test -p a206-desktop model_browser_keeps_hugging_face --locked`
Expected: FAIL.

- [ ] **Step 3: Implement Hugging Face Hub-command compatibility and outdated-gateway guards in `crates/desktop/src/pages/models.rs` and `crates/desktop/src/pages/downloads.rs`**

- [ ] **Step 4: Run all desktop tests**

Run: `RUSTFLAGS="-L native=/home/tserica/.gemini/antigravity/brain/0cd12b24-4cd8-458c-86c6-7f91851f2a79/scratch/lib" cargo +1.100.1 test -p a206-desktop --locked`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/desktop/src/pages/models.rs crates/desktop/src/pages/downloads.rs crates/desktop/src/tests/joshua.rs
git commit -m "fix(desktop): keep Hugging Face browsing compatible and guard new model commands on older gateways"
```

---

### Task 4: Canonical Spec & Anti-Drift Conformance Registry (`docs/`)

**Files:**
- Modify: `docs/spec/gateways.md`
- Modify: `docs/spec/conformance.md`
- Modify: `docs/desktop-ux.md`

**Interfaces:**
- Produces:
  - Numbered requirements `GW-017` and `GW-018` in `docs/spec/gateways.md` and matching conformance rows in `docs/spec/conformance.md`.
  - **GPUI Desktop Contract (`crates/desktop`)** section and automated enforcement table in `docs/desktop-ux.md` pinning all user-specified GPUI invariants (titlebar/controls/icon, Linux taskbar icon, manual-open sidebar, opt-in CUDA, verified coding-agent paths + pickers + in-app sign-in, copyable errors/dialogs, Model Browser + OpenFace + split GGUF + pause/resume, chat visualizations/backend switching, and gateway build/drain banners).

- [ ] **Step 1: Add `GW-017` and `GW-018` to `docs/spec/gateways.md` and update `docs/spec/conformance.md` (including the summary table count)**
- [ ] **Step 2: Add the GPUI Desktop Contract and automated enforcement table to `docs/desktop-ux.md`**
- [ ] **Step 3: Run full validation across the workspace**

Run:
```bash
cargo +1.100.1 fmt --all -- --check && \
RUSTFLAGS="-L native=/home/tserica/.gemini/antigravity/brain/0cd12b24-4cd8-458c-86c6-7f91851f2a79/scratch/lib" cargo +1.100.1 clippy --workspace --all-targets --locked -- -D warnings && \
cargo +1.100.1 test -p a206-runtime --lib --locked && \
RUSTFLAGS="-L native=/home/tserica/.gemini/antigravity/brain/0cd12b24-4cd8-458c-86c6-7f91851f2a79/scratch/lib" cargo +1.100.1 test -p a206-desktop --locked
```
Expected: 0 warnings, all tests PASS.

- [ ] **Step 4: Commit**

```bash
git add docs/spec/gateways.md docs/spec/conformance.md docs/desktop-ux.md docs/superpowers/specs/2026-12-25-gateway-compatibility-and-gpui-desktop-contract-design.md docs/superpowers/plans/2026-12-25-gateway-compatibility-and-gpui-desktop-contract.md
git commit -m "docs(spec): codify gateway command compatibility (GW-017, GW-018) and GPUI desktop contract"
```
