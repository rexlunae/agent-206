# Gateway Build Tracking and Graceful Restart Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Track the exact build of the running gateway, prompt users in GUI and CLI when it is out of date, and support graceful drain-and-restart without interrupting active background runs or downloads.

**Architecture:** `a206-core` computes a compile-time `BUILD_ID` via `build.rs` and adds `GatewayInfo.build`, `Command::Drain`/`CancelDrain`, `GatewayAction::RestartWhenIdle`/`CancelRestart`, and `GatewayReport.pending_restart`. `a206-runtime` implements drain admission rules (still permitting in-flight run interactions) and a background drain watcher in `GatewayController`. `a206-ui` and `agent206` CLI surface the outdated/draining banners, status fields, and graceful restart controls through the shared `GatewayController` API.

**Tech Stack:** Rust, Dioxus (`fc-dioxus`), Tokio, Serde/MessagePack, `thiserror`, `clap`.

**Spec:** [2026-12-09-gateway-version-graceful-restart-design.md](../specs/2026-12-09-gateway-version-graceful-restart-design.md)

## Global Constraints

- No `unsafe`; structured `thiserror` errors with `Classified` implementations.
- Backward compatibility with older gateways (`#[serde(default)]` on `GatewayInfo.build` and `GatewayReport.pending_restart`; graceful fallback when older gateway rejects `Command::Drain`).
- No lock held across `.await`; every spawned task is awaited or deliberately cancelled/detached with a comment.
- Never weaken `gateway.stopped` persistence or expose `Drain`/`CancelDrain` to agents.
- Use `fc-dioxus` components (`Alert`, `Button`, `Cluster`, `Text`, `Badge`) with no `fc-` class strings in Rust; keep `readable_tests.rs` and `streaming_tests.rs` passing.
- Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and workspace tests before completion.

## Review Focus

1. **Older gateway without `build` or `Command::Drain`:** `GatewayInfo` deserializes `build: None`, marks it outdated, restarts immediately if idle, or returns a clear structured error when busy so the user can choose immediate restart.
2. **In-flight run waiting on user approval / `ask_user` while draining:** `ResolveApproval`, `AnswerPrompt`, `Steer`, `PauseRun`, `ResumeRun`, `CancelRun`, `CancelRunOf`, and `CancelDownload` must still be admitted while draining so active work can complete.
3. **CancelDrain after committed Shutdown:** Once `shutdown_committed` is true, `Command::CancelDrain` must be refused with `Conflict`, never reopening admission.
4. **Client closed mid-drain and reopened:** New client sees `pending_restart == false` and `accepting_work == Some(false)` and displays a draining banner with **Restart when idle**, **Restart now**, and **Resume accepting work**.
5. **Streaming render budget & readability:** Adding the outdated/draining banner to `Shell::Notices` must not subscribe to `state.data` (only `state.gateway` / `state.gateway_busy`) so streamed tokens don't re-render the shell, and all banner text must pass WCAG AA in light and dark themes.

---

### Task 1: Build ID and core types (`crates/core`)

**Files:**
- Create: `crates/core/build.rs`
- Modify: `crates/core/Cargo.toml` (if needed — standard library + `git` CLI only, zero extra build-deps!)
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Produces:
  - `a206_core::BUILD_ID: &str`
  - `GatewayInfo.build: Option<String>` + `GatewayInfo::is_outdated(&self, client_build: &str) -> bool` + `GatewayInfo::active_work(&self) -> usize`
  - `Command::Drain`, `Command::CancelDrain`
  - `GatewayAction::RestartWhenIdle`, `GatewayAction::CancelRestart`
  - `GatewayReport.pending_restart: bool` + `GatewayReport::with_pending_restart(mut self, pending: bool) -> Self`

- [ ] **Step 1:** Write unit tests in `crates/core/src/lib.rs` for `BUILD_ID` non-empty, `GatewayInfo::is_outdated` (matching, mismatched, `None`), `GatewayInfo` serde backward compatibility without `build`, and `GatewayReport` serde backward compatibility without `pending_restart`.
- [ ] **Step 2:** Create `crates/core/build.rs` emitting `A206_BUILD_ID` (`<version>+<commit>` or `<version>+<commit>-dirty-<hash>` / `<version>+unknown`) with `cargo:rerun-if-changed` for `.git/HEAD`, resolved ref, and `.git/index`.
- [ ] **Step 3:** Add `BUILD_ID`, `GatewayInfo.build`, `is_outdated`, `active_work`, `Command::Drain`/`CancelDrain`, `GatewayAction::RestartWhenIdle`/`CancelRestart`, and `GatewayReport.pending_restart`. Update any struct literals across the workspace that construct `GatewayInfo` or match exhaustively on `Command`/`GatewayAction`.
- [ ] **Step 4:** Run `cargo test -p a206-core` and verify tests pass.

---

### Task 2: Gateway drain protocol and controller graceful restart (`crates/runtime`)

**Files:**
- Modify: `crates/runtime/src/gateway.rs`
- Modify: `crates/runtime/src/control.rs`
- Modify: `crates/runtime/src/doctor.rs` (add `build` to test `GatewayInfo` literals)

**Interfaces:**
- Consumes: `a206_core::BUILD_ID`, `Command::Drain`, `Command::CancelDrain`, `GatewayAction::RestartWhenIdle`, `GatewayAction::CancelRestart`, `GatewayReport.pending_restart`.
- Produces:
  - `Gateway::handle`: `GatewayStatus` sets `build: Some(BUILD_ID.into())`; `Command::Drain` / `Command::CancelDrain` toggle `admission.draining` with `shutdown_committed` guard.
  - `Gateway::execute`: while draining, rejects new work with `GatewayError::Draining` while admitting `Snapshot`, `GatewayStatus`, `Shutdown`, `Drain`, `CancelDrain`, `Events`, `PairBroker`, `ResolveApproval`, `AnswerPrompt`, `CancelRun`, `CancelRunOf`, `Steer`, `PauseRun`, `ResumeRun`, `CancelDownload`.
  - `GatewayController`: handles `RestartWhenIdle` (immediate restart if idle; otherwise `Command::Drain` + background watcher task polling `GatewayStatus` every 1s until idle then submitting internal `Restart`; clean error when older gateway rejects `Command::Drain` while busy) and `CancelRestart` (cancels watcher + sends `Command::CancelDrain`).

- [ ] **Step 1:** Write failing tests in `crates/runtime/src/gateway.rs` for:
  - `GatewayStatus` reporting `build: Some(BUILD_ID.into())`.
  - `Command::Drain` rejecting `CreateThread`/`Send` with `Draining`, allowing `GatewayStatus`/`ResolveApproval`/`CancelRun`/`Steer`, and `Command::CancelDrain` reopening admission.
  - `Command::CancelDrain` refused after committed `Shutdown`.
  - `Command::Shutdown` succeeding while already draining.
- [ ] **Step 2:** Write failing tests in `crates/runtime/src/control.rs` (or `crates/runtime/tests/`) for:
  - `RestartWhenIdle` restarting immediately when idle.
  - `RestartWhenIdle` draining while a run is active, waiting until the run finishes without cancelling it, and then restarting.
  - `CancelRestart` cancelling a pending drain watcher and reopening admission.
- [ ] **Step 3:** Implement gateway drain protocol in `crates/runtime/src/gateway.rs` and controller watcher in `crates/runtime/src/control.rs`.
- [ ] **Step 4:** Run `cargo test -p a206-runtime` and verify all tests pass.

---

### Task 3: CLI status & graceful restart (`crates/app`)

**Files:**
- Modify: `crates/app/src/main.rs`

**Interfaces:**
- Consumes: `a206_core::BUILD_ID`, `GatewayInfo::is_outdated`, `GatewayAction::RestartWhenIdle`, `GatewayAction::CancelRestart`, `GatewayReport.pending_restart`.
- Produces:
  - `agent206 status`: outputs `client_build` and `outdated` in `[gateway]` (or top-level status) when running, plus a stderr warning when outdated or draining.
  - `agent206 gateway restart [--now]`: graceful by default (`RestartWhenIdle`, waiting for active work with progress on stderr until restarted); `--now` triggers immediate `Restart`.
  - `agent206 gateway cancel-restart`: triggers `CancelRestart`.

- [ ] **Step 1:** Add unit tests in `crates/app/src/main.rs` for CLI argument parsing of `gateway restart`, `gateway restart --now`, and `gateway cancel-restart`.
- [ ] **Step 2:** Implement status build/outdated output and `gateway restart [--now]` / `cancel-restart` in `crates/app/src/main.rs`.
- [ ] **Step 3:** Run `cargo test -p agent206` and verify tests pass.

---

### Task 4: UI outdated & draining banners and Gateway panel (`crates/ui`)

**Files:**
- Modify: `crates/ui/src/shell.rs`
- Modify: `crates/ui/src/pages.rs`
- Modify: `crates/ui/src/client.rs` (ensure `control_gateway` status messages cover `RestartWhenIdle` and `CancelRestart`)
- Modify: `crates/ui/src/welcome.rs` / `crates/ui/src/readable_tests.rs` (update `GatewayInfo` test fixtures)

**Interfaces:**
- Consumes: `a206_core::BUILD_ID`, `GatewayInfo::is_outdated`, `GatewayInfo::active_work`, `GatewayAction::RestartWhenIdle`, `GatewayAction::CancelRestart`, `GatewayReport.pending_restart`.
- Produces:
  - `Shell::Notices`: dismissible outdated-gateway `Alert` banner (local vs SSH copy, idle vs busy actions) and draining/pending-restart `Alert` banner (with Cancel restart / Resume accepting work / Restart now / Restart when idle).
  - `GatewaySection` (`crates/ui/src/pages.rs`): shows `Build` with outdated badge, adds `Restart when idle` when work is active, and `Cancel restart` / `Resume accepting work` while draining.

- [ ] **Step 1:** Write UI tests in `crates/ui/src/shell.rs` (or `pages.rs`) covering:
  - Outdated banner renders when `build: None` or mismatched, hidden when matching `BUILD_ID`, SSH variant shows remote update guidance.
  - Draining banner renders active work count and actions when `pending_restart` or `accepting_work == Some(false)`.
- [ ] **Step 2:** Implement `GatewayNotice` in `crates/ui/src/shell.rs`, update `GatewaySection` in `crates/ui/src/pages.rs`, and update `control_gateway` status strings in `crates/ui/src/client.rs`.
- [ ] **Step 3:** Run `cargo test -p a206-ui` (including `toolkit_rules`, `streaming_tests`, `typing_tests`, and `readable_tests` with headless Brave if available).

---

### Task 5: Docs and full workspace verification

**Files:**
- Modify: `docs/cli.md`
- Modify: `docs/status.md`

- [ ] **Step 1:** Document `agent206 gateway restart [--now]`, `agent206 gateway cancel-restart`, and `agent206 status` build tracking in `docs/cli.md` and `docs/status.md`.
- [ ] **Step 2:** Run full verification:
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `CHROME_PATH=/opt/brave.com/brave/brave cargo test -p a206-ui readable_tests`
- [ ] **Step 3:** Commit cleanly and report verification results.
