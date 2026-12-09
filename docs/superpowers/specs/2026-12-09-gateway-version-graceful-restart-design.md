# Gateway Build Tracking and Graceful Restart

**Date:** 2026-12-09
**Status:** Draft (awaiting approval)

## Intent and Why

`GatewayInfo` currently reports only `version` (`env!("CARGO_PKG_VERSION")`, which stays `0.1.0` across builds) and `protocol` (`1`). When a user builds or updates Agent 206 while an older gateway daemon is still running, the new client connects silently to the outdated gateway. Features and fixes in the new gateway (such as default tool offerings) appear broken with no indication that the gateway process is stale.

Restarting the gateway today (`Command::Shutdown` → `Client::launch`) immediately cancels every active run and download. Users who have long-running agent runs, downloads, or scheduled work in flight need a way to restart the gateway without interrupting active background work.

## Goals

- Track the exact build of both the client and the running gateway so any build mismatch is detected reliably, including across development builds that share `0.1.0`.
- Detect older gateways that do not report a build identifier and treat them as out of date.
- Prompt the user in the shared UI (`Shell::Notices` banner, Gateway settings) and in the CLI (`agent206 status`) when the running gateway is out of date, with explicit user-triggered restart controls.
- Support graceful drain-and-restart (**Restart when idle**): stop admitting new work, let in-flight runs and downloads finish naturally, and restart the gateway automatically once idle, while allowing the user to cancel the pending restart or force an immediate restart.
- Keep GUI (desktop, web, TUI) and CLI sharing the same `GatewayController` and `GatewayAction` API.

## Non-Goals

- Automatic unprompted restarts: the gateway must never restart on its own without an explicit user action.
- Updating remote binaries over SSH: for SSH gateways, warn the user that the remote gateway build differs and offer restart after they update the remote binary.
- Preserving in-memory vault pairing across a restart: vault pairing remains ephemeral and requires re-pairing after restart, as documented in the security model.

## Anti-Goals

- Never silently drop or cancel in-flight runs/downloads during a graceful restart.
- Never deadlock an in-flight run during drain by blocking user approvals, `ask_user` answers, steering, resume, or cancellation.
- Never weaken the explicit stop invariant (`gateway.stopped`): a deliberately stopped gateway must stay stopped until an explicit user Start/Restart.
- Never add `Command::Drain` or `Command::CancelDrain` to any agent tool surface.

## Constraints

- **Backward compatibility:** Older gateways do not serialize `GatewayInfo.build` and do not recognize `Command::Drain` or `Command::CancelDrain`. Clients must deserialize `build` with `#[serde(default)]` and handle older gateways cleanly.
- **No `unsafe`, typed errors only:** All new errors use small `thiserror` enums with `Classified` mappings; structured `ErrorReport`s propagate intact to clients.
- **UI & toolkit rules:** Use `fc-dioxus` components (`Alert`, `Button`, `Cluster`, `Text`, `Badge`) with no `fc-` class strings in Rust; keep `Notices` lightweight and readable (WCAG AA); ensure `crates/ui/src/readable_tests.rs` and `crates/ui/src/streaming_tests.rs` continue to pass.
- **No lock held across `.await`:** Admission and watcher state locks are short-lived synchronous critical sections.

## Approaches Considered

- **Self-exec restart inside the gateway (dropped):** Having the gateway daemon `exec` itself after draining fails when the running binary has been rebuilt/replaced on disk (`/proc/<pid>/exe -> (deleted)`) and does not work across SSH.
- **Approach A — Controller-driven drain & restart (chosen):** Add `Command::Drain` and `Command::CancelDrain` to the gateway. `GatewayController` sends `Command::Drain`, watches `GatewayStatus` in a background task outside the 25s control timeout, and runs the existing explicit `Shutdown` → `Client::launch` restart once `active_runs == 0 && active_downloads == 0`. Keeps all lifecycle locking and `gateway.stopped` guarantees in `GatewayController` with minimal gateway state.
- **Approach B — Gateway auto-shuts-down when idle; controller relaunches:** Adds an internal shutdown timer/watcher in the gateway so closing the client mid-drain still shuts down the gateway when idle, at the cost of coordinating `gateway.stopped` vs. `Client::launch` races between gateway and controller.

Approach A was selected for simplicity and clean ownership of lifecycle transitions. If a client is closed mid-drain, the gateway remains in draining mode after active work finishes; reopening any client detects `accepting_work == Some(false)` and offers **Restart now** or **Resume accepting work**.

## Design

### 1. Build Identifier & Outdated Detection (`crates/core`)

- Add `crates/core/build.rs` that emits `A206_BUILD_ID`:
  - Combines `CARGO_PKG_VERSION`, short git commit hash (`git rev-parse --short=12 HEAD`, or `"unknown"` outside git), and a dirty tree fingerprint (e.g., short SHA-256 of `git status --porcelain` + `git diff HEAD` when dirty, or `"clean"` when clean) so local dev rebuilds with uncommitted changes produce a distinct build ID without invalidating builds on every timestamp.
  - Emits `cargo:rerun-if-changed` on `.git/HEAD`, the current ref file, and `.git/index` (and falls back cleanly when `.git` is absent, e.g., source tarballs).
- Expose `pub const BUILD_ID: &str = env!("A206_BUILD_ID");` in `a206_core`.
- Extend `GatewayInfo` with:
  ```rust
  /// Compile-time build identifier of the running gateway process.
  /// `None` when reported by an older gateway.
  #[serde(default)]
  pub build: Option<String>,
  ```
- Add a pure helper `GatewayInfo::is_outdated(&self, client_build: &str) -> bool`:
  - Returns `true` when `self.build.as_deref() != Some(client_build)` (covers both `None` from older gateways and any mismatched build string).
  - Gateways populate `build: Some(a206_core::BUILD_ID.into())` in `Command::GatewayStatus`.

### 2. Gateway Drain Protocol (`crates/core`, `crates/runtime`)

- Add two user-lifecycle commands to `Command` (never exposed as agent tools, not journaled as replayable state mutations):
  - `Command::Drain`: sets `admission.draining = true` if not already shutting down. Idempotent if already draining (returns `Reply::Ok`). Fails with `GatewayError::Conflict` if shutdown has already committed.
  - `Command::CancelDrain`: sets `admission.draining = false` if draining and shutdown has not committed. Idempotent if not draining (returns `Reply::Ok`).
- **Admission rules while draining (`crates/runtime/src/gateway.rs`):**
  - New work (`Send`, `StartWorkItem`, `Download`, `CreateThread`, `StartAgentConversation`, `CompactThread`, scheduled trigger runs, messenger-initiated runs, etc.) is rejected with `GatewayError::Draining`.
  - Read-only / status commands (`Snapshot`, `GatewayStatus`, `Events`, `Activity`, `ListTools`, etc.) and lifecycle commands (`Shutdown`, `Drain`, `CancelDrain`, `PairBroker`) remain allowed.
  - **In-flight run interaction commands** remain allowed while draining so active runs can complete without deadlocking:
    - `ResolveApproval`, `AnswerPrompt`, `CancelRun`, `CancelRunOf`, `Steer`, `PauseRun`, `ResumeRun`, `CancelDownload`.
  - `Command::Shutdown` works both from normal mode and from draining mode (it commits shutdown, cancels any remaining active work, waits up to 15s, and marks stopped).
  - `DrainAttempt` distinguishes a *committed shutdown* from *graceful drain* so rolling back a failed `Shutdown` does not silently clear an explicit drain, and `Command::CancelDrain` cannot reopen admission once `shutdown_committed` is true.

### 3. Controller-Driven Graceful Restart (`crates/core`, `crates/runtime/src/control.rs`)

- Extend `GatewayAction` with:
  - `GatewayAction::RestartWhenIdle`
  - `GatewayAction::CancelRestart`
- Extend `GatewayReport` with:
  ```rust
  /// A graceful restart is waiting for active background work to finish.
  #[serde(default)]
  pub pending_restart: bool,
  ```
- Behavior in `GatewayController`:
  - **`GatewayAction::RestartWhenIdle`:**
    1. Probe `GatewayStatus`. If the gateway is not running (Stopped/Offline), return its current status (or start? No — only restart a running gateway; if already stopped, return Stopped without surprising the user).
    2. If `active_runs == 0 && active_downloads == 0`: immediately execute the existing `Restart` flow (no need to wait).
    3. Otherwise, send `Command::Drain`:
       - If `Command::Drain` succeeds: record `pending_restart = true` in the controller actor, spawn a cancellable background watcher task that polls `GatewayStatus` every 1 second (outside the 25s `CONTROL_TIMEOUT`) until `active_runs == 0 && active_downloads == 0` (or the gateway disconnects), and when idle submits an internal `GatewayAction::Restart` to the controller actor. Return immediately with `GatewayReport { phase: Running, pending_restart: true, .. }`.
       - If `Command::Drain` fails because the older gateway does not recognize it (protocol/deserialization error or connection close on unknown variant): return a structured `ErrorReport` explaining that the running gateway is too old to drain gracefully and that N active runs/downloads are in progress, so the user can wait until idle or choose **Restart now (interrupts work)**.
  - **`GatewayAction::CancelRestart`:**
    - Cancels any active drain watcher task, clears `pending_restart`, and sends `Command::CancelDrain` to the gateway so it resumes accepting work. Returns updated `GatewayReport`.
  - **`GatewayAction::Restart` / `GatewayAction::Stop`:**
    - Cancels any active drain watcher task and clears `pending_restart`, then performs the existing immediate stop/restart.
  - **`GatewayAction::Status`:**
    - Reports `pending_restart` accurately (true if the controller's watcher is active).
  - If the user closed the client mid-drain and reopens it later, `pending_restart` is `false` in the new controller, while `info.accepting_work == Some(false)` tells the UI/CLI that the gateway is draining and offers **Restart now** (or **Restart when idle**, which re-attaches a watcher) and **Resume accepting work** (`CancelRestart`).

### 4. UI & CLI Surfaces (`crates/ui`, `crates/app`)

- **Persistent shell banner (`crates/ui/src/shell.rs` `Notices`):**
  - **Outdated gateway banner** (shown when `phase == Running` and `info.is_outdated(BUILD_ID)` and not dismissed for this `info.pid` + `info.build`):
    - Copy (functional, direct):
      - Local: *"Gateway is running an older build (`<gw>` vs `<client>`). Restart it to use the current build; you will need to pair the vault again."* (or *"older build (build ID not reported)"* when `build` is `None`).
      - Remote (SSH): *"Remote gateway is running a different build (`<gw>` vs `<client>`). Update the remote `agent206` binary, then restart the gateway."*
    - Actions:
      - When idle (`active_runs + active_downloads == 0`): **Restart gateway** (runs `Restart`), **Dismiss**.
      - When busy (`active_runs + active_downloads > 0`): shows count (e.g. *"2 runs in progress"*), **Restart when idle** (runs `RestartWhenIdle`), **Restart now** (with inline confirmation since it interrupts work), **Dismiss**.
  - **Draining / pending-restart banner** (shown whenever `report.pending_restart` or `info.accepting_work == Some(false)`):
    - Shows current active work count (e.g. *"Draining gateway for restart — waiting for 1 run to finish. New work is paused."*).
    - Actions: **Cancel restart** / **Resume accepting work** (`CancelRestart`), **Restart now** (with confirmation if active work > 0).
    - If `pending_restart` is false but `accepting_work == Some(false)` (reopened after closing mid-drain): also offers **Restart when idle** so the user can re-arm automatic restart.
- **Settings → Gateway panel (`crates/ui/src/pages.rs`):**
  - Display `Build` alongside `Version` and `Protocol` in the status facts list (highlighting mismatch with a warning badge when outdated).
  - Offer **Restart when idle** alongside **Restart now** when active work is running, and **Cancel restart** / **Resume accepting work** while draining.
- **CLI (`crates/app/src/main.rs`):**
  - `agent206 status`: include `build` and `outdated = true/false` (and a clear stderr/stdout notice when outdated, or when draining).
  - `agent206 gateway restart`:
    - Default behavior: if idle, restarts immediately; if active work is running, drains and waits for idle (printing active work counts to stderr, handling Ctrl+C by cancelling drain or leaving a clear message) and then restarts.
    - `--now` flag: immediate restart (cancels active runs/downloads, matching previous behavior).
    - `agent206 gateway cancel-restart` (or `agent206 gateway resume`): cancels a pending drain and resumes accepting work.
  - Update `docs/cli.md` and `docs/status.md` to document the new flags and behavior.

### 5. Testing Plan

- **Unit tests (`crates/core`):** `BUILD_ID` non-empty; `GatewayInfo::is_outdated` for matching, mismatched, and `None` (older gateway) serde round-trips.
- **Runtime gateway tests (`crates/runtime`):**
  - `Command::Drain` blocks new `Send`/`CreateThread` with `GatewayError::Draining` while permitting `GatewayStatus`, `Snapshot`, `ResolveApproval`, `AnswerPrompt`, `CancelRun`, `Steer`, `PauseRun`, `ResumeRun`.
  - `Command::CancelDrain` reopens admission; `CancelDrain` after committed `Shutdown` is refused.
  - `GatewayController` `RestartWhenIdle`: restarts immediately when idle; when a run is active, drains, waits for the run to complete without cancelling it, and then restarts; `CancelRestart` aborts the watcher and reopens admission; fallback error when an older gateway rejects `Command::Drain` while busy.
- **UI tests (`crates/ui`):**
  - Banner renders on outdated gateway (both `build: None` and mismatched `build`), hides when matching, shows drain state and actions when busy/draining, and passes `readable_tests.rs` and `streaming_tests.rs`.
- **CLI tests (`crates/app`):**
  - `agent206 gateway restart` flag parsing (`--now`, `cancel-restart`) and status output.

## What's Left to the Builder

- Exact dirty-tree hashing details in `crates/core/build.rs` (ensuring fast incremental builds and graceful fallback when `git` is unavailable).
- Exact `fc-dioxus` Alert/Banner layout and responsive wrapping inside `Shell::Notices` and `GatewaySection`.
- Wiring `GatewayAction::RestartWhenIdle` / `CancelRestart` through the web bridge (`/api/gateway`) if any explicit allowlist exists in `crates/runtime/src/web.rs`.
