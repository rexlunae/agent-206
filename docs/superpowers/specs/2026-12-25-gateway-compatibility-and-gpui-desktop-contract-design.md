# Gateway Compatibility, Outdated/Draining Notices, and GPUI Desktop Anti-Drift Contract

**Date:** 2026-12-25
**Status:** Implemented

## Intent and Why

When a user updates and runs the GPUI desktop client (`crates/desktop`) while an older gateway daemon is still running on `~/.agent206/gateway.sock`, searching for models in the Model Browser fails with an error that the gateway connection was lost ("gateway connection was lost; the command may have completed; refresh state before retrying").

Three separate regressions combined to cause this:

1. **Wire server drops the socket on unknown `Command` variants:** `serve_connection` (`crates/runtime/src/gateway.rs`) decodes `Request<Command>` in one step and aborts the connection with `?` when a newer client sends a `Command` variant (`SearchModelSource`, `ListOpenFaceMirrors`, etc.) that an older running gateway does not know.
2. **GPUI drifted from the already-approved gateway version & graceful restart spec:** [2026-12-09-gateway-version-graceful-restart-design.md](2026-12-09-gateway-version-graceful-restart-design.md) specified persistent outdated-gateway and draining/pending-restart banners with graceful restart controls across the GUI. Dioxus (`crates/ui/src/shell.rs`) implemented them, but the GPUI rewrite (`crates/desktop/src/app.rs`, `crates/desktop/src/settings/gateway_page.rs`) omitted them, leaving users with no warning that their running gateway was stale.
3. **Model Browser broke backward compatibility even for Hugging Face:** `ModelsPage` (`crates/desktop/src/pages/models.rs`) unconditionally sent the new `Command::SearchModelSource` / `Command::ListModelSourceFiles` / `Command::DownloadModelFiles` variants even for single-file Hugging Face operations that older gateways already handle via `Command::SearchModelHub` / `Command::ListHubModelFiles` / `Command::DownloadHubModel`, and fired `Command::ListOpenFaceMirrors` at outdated gateways without checking `GatewayInfo::is_outdated`.

More broadly, the GPUI desktop client has repeatedly drifted from requirements the user has already specified (window titlebar/controls/icon, manual-open sidebar, verified coding-agent defaults + pickers + in-app sign-in, copyable errors/dialogs, opt-in CUDA, chat controls/visualizations, and outdated-gateway banners) because those invariants were not consolidated into the canonical specification (`docs/spec/gateways.md`, `docs/desktop-ux.md`) with a test-backed conformance table.

## Goals, Non-Goals, and Anti-Goals

### Goals
- Keep gateway connections alive and return a structured `ErrorKind::Protocol` `ErrorReport` (carrying the request's correlation ID and actionable restart guidance) whenever a valid `Request` envelope arrives with an unknown/unsupported `Command` variant.
- Bring GPUI (`crates/desktop`) into full conformance with [2026-12-09-gateway-version-graceful-restart-design.md](2026-12-09-gateway-version-graceful-restart-design.md): persistent outdated-gateway banner, persistent draining/pending-restart banner, idle vs busy restart controls (with inline confirmation before interrupting active work), and Build/outdated status on Settings → Gateway.
- Keep Hugging Face search, file listing, and single-file downloads working against older running gateways by using the established `SearchModelHub`, `ListHubModelFiles`, and `DownloadHubModel` commands.
- Guard newer model-browser commands (`ListOpenFaceMirrors`, `SearchModelSource`, `ListModelSourceFiles`, multi-part/OpenFace `DownloadModelFiles`, `PauseDownload`, `ResumeDownload`) when connected to an outdated gateway so they never drop the socket and instead show clear restart guidance.
- Record all gateway-compatibility and GPUI desktop invariants in the repository's canonical specification (`docs/spec/gateways.md`, `docs/desktop-ux.md`, `docs/spec/conformance.md`) mapped to automated tests so future work cannot silently drift from them.

### Non-Goals
- Auto-restarting the gateway without user action (explicitly forbidden by `GW-006` and [2026-12-09-gateway-version-graceful-restart-design.md](2026-12-09-gateway-version-graceful-restart-design.md)).
- Changing the MessagePack framing header (`A206`, version `1`, `MAX_FRAME = 4 MiB`).
- Retroactively patching already-compiled older gateway binaries on disk (handled on the client side via backward-compatible commands and outdated-gateway guards).

### Anti-Goals
- Never weaken malformed-frame rejection: invalid headers, oversized frames, truncated frames, trailing bytes, invalid MessagePack, or frames lacking a valid `{ id, body }` request envelope MUST still fail and close the connection.
- Never silently fall back from OpenFace to Hugging Face when OpenFace is unsupported on an older gateway.
- Never add hardcoded colors, `unsafe`, `unwrap()` outside tests, or locks held across `.await`.

## Constraints

- **Single source of truth for gateway lifecycle (`AGENTS.md`, `GW-006`, `GW-010`):** GPUI, Dioxus, and CLI all drive restarts through `GatewayController` / `GatewayAction` (`Restart`, `RestartWhenIdle`, `CancelRestart`).
- **Structured errors (`AGENTS.md`, `INV-007`):** Protocol errors travel as structured `ErrorReport` values (`ErrorKind::Protocol`, correlation ID preserved) and remain selectable/copyable in GPUI.
- **GPUI styling (`AGENTS.md`):** Use `future-css-gpui` components and `crate::ui::Colors` tokens (`warning_subtle`, `warning_text`, `danger_subtle`, `danger_text`, etc.); no hardcoded colors.
- **Deterministic, offline tests (`AGENTS.md`):** All runtime and GPUI tests run deterministically with no network or wall-clock dependence and must pass `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and workspace tests on both Linux and macOS.

## Design

### 1. Wire-Level Unknown-Command Survival (`crates/runtime/src/transport.rs`, `crates/runtime/src/gateway.rs`)

- Extract `pub async fn read_raw_frame(reader: &mut (impl AsyncRead + Unpin)) -> Result<Option<Vec<u8>>, FrameError>` in `crates/runtime/src/transport.rs` and have `read_frame` delegate to it.
- In `serve_connection` (`crates/runtime/src/gateway.rs`):
  - Read raw bounded frame payloads via `transport::read_raw_frame(&mut input)`.
  - Decode `a206_protocol::decode_payload::<Request<Command>>(&payload)`.
  - When decoding fails with `a206_protocol::Error::Decode(error)`:
    - Attempt `a206_protocol::decode_payload::<RequestEnvelope>(&payload)` where:
      ```rust
      #[derive(serde::Deserialize)]
      struct RequestEnvelope {
          id: Id,
          #[serde(rename = "body")]
          _body: serde::de::IgnoredAny,
      }
      ```
    - Because `decode_payload` verifies zero trailing bytes and `IgnoredAny` validates the entire MessagePack structure of `body`, `RequestEnvelope` succeeds **only** when the frame is a syntactically valid MessagePack `Request` with an `id` and `body` whose `Command` variant or shape this gateway build does not recognize.
    - Log a structured `tracing::warn!(request_id = %envelope.id, error = &error as &dyn std::error::Error, "client sent an unsupported gateway command")`.
    - Reply on the same live connection with:
      ```rust
      Response {
          id: envelope.id,
          body: Reply::Error(
              ErrorReport::new(
                  ErrorKind::Protocol,
                  "the running gateway is an older build and does not support this command; restart the gateway",
              )
              .with_correlation(envelope.id),
          ),
      }
      ```
      and `continue` the loop.
    - If `RequestEnvelope` fails to decode, return `Err(transport::FrameError::Protocol(a206_protocol::Error::Decode(error)).into())` so malformed frames still terminate the connection.

### 2. GPUI Outdated & Draining Gateway Banners (`crates/desktop/src/app.rs`, `crates/desktop/src/settings/gateway_page.rs`)

Implement full parity with [2026-12-09-gateway-version-graceful-restart-design.md](2026-12-09-gateway-version-graceful-restart-design.md) and `crates/ui/src/shell.rs`:

- State on `Workspace`:
  - `dismissed_outdated: Option<(String, u32, Option<String>)>` — keyed by `(report.target, info.pid, info.build)`.
  - `confirm_restart_now: bool` — inline two-step confirmation when `info.active_work() > 0` so clicking **Restart now** never interrupts active runs/downloads without explicit confirmation.
- `Workspace::gateway_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement>` rendered above `Workspace::banner(cx)` in `Workspace::render`:
  1. **Draining / pending-restart state** (takes precedence whenever `report.pending_restart || info.accepting_work == Some(false)`):
     - Shows active work count (e.g., `"Draining gateway for restart — waiting for 2 active task(s) to finish. New work is paused."`, or `"Gateway is draining and not accepting new work."` when `active == 0`).
     - Actions:
       - If `!report.pending_restart` (reopened after closing mid-drain): **Restart when idle** (`GatewayAction::RestartWhenIdle`, primary).
       - If `active == 0`: **Restart now** (`GatewayAction::Restart`, primary when `pending_restart`, secondary otherwise).
       - If `active > 0`: **Restart now** toggles `confirm_restart_now = true`, revealing **Confirm restart (interrupts work)** (`ButtonVariant::Danger` → `GatewayAction::Restart`) and **Keep waiting** (`ButtonVariant::Ghost` → `confirm_restart_now = false`).
       - **Cancel restart** (when `report.pending_restart`) or **Resume accepting work** (when `!report.pending_restart`) → `GatewayAction::CancelRestart` (ghost).
  2. **Outdated-gateway state** (when not draining, `phase == Running`, `info.is_outdated(a206_core::BUILD_ID)`, and not dismissed for `(report.target, info.pid, info.build)`):
     - Local copy: `"Gateway is running an older build (<gw_build>; this app is <BUILD_ID>). Restart the gateway to use the current build; you will need to pair the vault again."` (plus active work count when `active > 0`).
     - Remote (SSH) copy: `"Remote gateway is running a different build (<gw_build>; this app is <BUILD_ID>). Update the remote agent206 binary, then restart the gateway."`
     - Actions when `active == 0`: **Restart gateway** (`GatewayAction::RestartWhenIdle`, primary), **Dismiss** (ghost).
     - Actions when `active > 0`: **Restart when idle** (`GatewayAction::RestartWhenIdle`, primary), **Restart now** (inline confirmation with **Confirm restart (interrupts work)** + **Keep waiting**), **Dismiss** (ghost).
- **Settings → Gateway (`crates/desktop/src/settings/gateway_page.rs`)**:
  - Add `("Build", build.clone())` to `facts(info)` when `info.build` is `Some`.
  - When `info.is_outdated(a206_core::BUILD_ID)`, show a warning notice inside the card naming the running build vs `a206_core::BUILD_ID` and recommending Restart.

### 3. Backward-Compatible Model Browser & Download Controls (`crates/desktop/src/pages/models.rs`, `crates/desktop/src/pages/downloads.rs`)

- Helper `gateway_outdated(gateway: &Gateway) -> bool`: true iff `crate::vault::pair::running(gateway).is_some_and(|info| info.is_outdated(a206_core::BUILD_ID))`.
- Helper `outdated_gateway_error(feature: &str) -> ErrorReport`: returns `ErrorKind::Protocol` with:
  `"The running gateway is an older build that does not support {feature} yet. Restart the gateway from the banner above or Settings → Gateway."`
- In `ModelsPage`:
  - `ModelSource::HuggingFace`:
    - `search()` sends `Command::SearchModelHub { query, limit: MOST }`.
    - `look_into()` sends `Command::ListHubModelFiles { repo_id }`.
    - `download_entry()` sends `Command::DownloadHubModel { instance_id, repo_id, file_path }` for single non-split GGUF files (`!entry.is_split() && file_paths.len() == 1`).
  - Newer commands (`ListOpenFaceMirrors`, `SearchModelSource`, `ListModelSourceFiles`, multi-part or OpenFace `DownloadModelFiles`):
    - If `gateway_outdated` is true: do not send the unsupported command (skip `load_mirrors` silently; set `Found::Failed` / `self.refused` with `outdated_gateway_error(...)` on search, file browse, or download).
    - If an in-flight request fails with `ErrorKind::Unavailable` while `gateway_outdated` is true, present `outdated_gateway_error(...)` instead of a raw lost-connection message.
- In `downloads.rs`:
  - When `gateway_outdated` is true, **Pause** and **Resume** actions (`Command::PauseDownload`, `Command::ResumeDownload`) show `outdated_gateway_error("pausing or resuming downloads")` in the banner instead of sending unknown variants to an outdated gateway (while **Cancel** keeps working via `Command::CancelDownload`).

### 4. Canonical Spec & Anti-Drift Registry (`docs/spec/gateways.md`, `docs/spec/conformance.md`, `docs/desktop-ux.md`)

- Add to `docs/spec/gateways.md`:
  - **GW-017** When a gateway receives a syntactically valid framed `Request` whose `Command` variant or shape it does not recognize, it MUST reply with a structured `ErrorKind::Protocol` `ErrorReport` carrying the request ID and restart guidance without closing the connection. Syntactically invalid or oversized frames MUST still close the connection.
  - **GW-018** Every graphical client (GPUI desktop and Dioxus web/TUI) and the CLI MUST compare `GatewayInfo::build` against `a206_core::BUILD_ID`, surface an outdated-gateway notice (with dismiss and user-triggered graceful restart controls, confirming before interrupting active work) and a draining/pending-restart notice (with cancel/resume and restart controls), and guard commands added after older builds so established features keep working and unsupported new features guide the user to restart rather than dropping the gateway connection.
- Update `docs/desktop-ux.md`:
  - Add a **GPUI Desktop Contract (`crates/desktop`)** section locking in every user-specified invariant and mapping each to its automated test gate:
    1. Movable OS titlebar with Agent 206 title & brand icon, standard minimize/maximize/close buttons, platform quit shortcut (`ctrl-q`/`cmd-q`), and Linux X11/Wayland taskbar icon (`_NET_WM_ICON` + user-local hicolor icons + non-clobbering `agent206.desktop`).
    2. Manual-toggle navigation sidebar, defaulting open across pages.
    3. Opt-in CUDA (non-CUDA Linux/macOS builds default-clean) and local Joshua non-cache MoE CPU expert alignment.
    4. Verified coding-agent defaults (never placeholder-only or unverified guessed paths), native file/folder pickers, gateway `SaveSettings` path verification, and one-click in-app ACP agent sign-in with copyable CLI fallback.
    5. Selectable and copyable error banners, problem boxes, and terminal/command dialogs.
    6. Source-organized Model Browser (Hugging Face + OpenFace BitTorrent mirrors), split-GGUF grouping, pause/resume downloads, and backward-compatible outdated-gateway handling (`GW-017`, `GW-018`).
    7. Full GPUI chat workspace parity (model/mode/effort selectors, context usage, cost/balance, attachments, tool traces, reliable backend switching between native providers and coding agents).
- Update `docs/spec/conformance.md` with `GW-017` and `GW-018` rows and evidence test names.
