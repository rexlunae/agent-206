# GPUI Native Desktop Full Specification Parity Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan phase-by-phase (one focused PR per phase). Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Bring `crates/desktop` (GPUI) to 100% conformance with every specification in `docs/spec/`, `docs/desktop-ux.md`, and `docs/superpowers/specs/` across five independently shippable phases.

**Architecture:** Each phase targets one cohesive subsystem in `crates/desktop` (with narrow additive changes in `crates/core` / `crates/runtime` only where a shared type like `a206_core::app::Place::Models` is needed), reuses the existing gateway MessagePack `Command` and vault `Broker` APIs already proven in `crates/ui`, and locks every closed requirement with deterministic GPUI tests plus `docs/spec/conformance.md` and `docs/desktop-ux.md` updates.

**Tech Stack:** Rust, GPUI (`gpui-kit`, `future-css-gpui`), Tokio, Serde/MessagePack, `a206-core`, `a206-runtime`.

**Spec:** [2026-12-25-gpui-full-spec-parity-design.md](../specs/2026-12-25-gpui-full-spec-parity-design.md)

## Global Constraints

- One focused PR per phase; never mix unrelated phases into a single PR.
- No `unsafe`, no `unwrap()`/`expect()` outside tests, no lock held across `.await`.
- Zero hardcoded colors in `crates/desktop`; all components use `future-css-gpui` and `crate::ui::Colors` tokens.
- Zero hardcoded model names, catalogs, limits, prices, or balances (including in tests).
- Never bypass gateway policy, vault isolation, or OS sandboxing; every UI action calls typed gateway/broker APIs.
- Every PR passes `cargo +1.100.1 fmt --all -- --check`, `cargo +1.100.1 clippy --workspace --all-targets --locked -- -D warnings`, `a206-desktop` tests (including `text_is_readable_in_every_theme`), and relevant `a206-core`/`a206-runtime` tests.

## Review Focus

1. **Helper card safety & isolation (`GW-027`):** Inline steer/pause/resume/stop buttons on a `HelperCard` must target the helper's `child_id` (never the parent thread) and stay disabled/read-only when the helper is finished or removed.
2. **Dialog keyboard focus & multiline Enter (`GW-013`–`GW-016`):** Auto-focusing the first field on dialog open must never steal focus onto the Close button, and Enter inside a multiline prompt/textarea must insert a newline rather than submitting the dialog.
3. **Multi-gateway authority boundary (`GW-021`, `GW-026`):** Reading secondary gateways for Inbox/Running must use `Client::attach` (never auto-starting a deliberately stopped gateway, `GW-006`) and actions clicked on an entry must dispatch strictly to that entry's owning gateway.
4. **Sealed environment isolation (`ENV-*`):** Unlocking/locking a sealed environment must never leak its store key or mix its conversations/providers into the main workspace window.
5. **Subscription resync without dropped state (`GW-008`, `GW-009`):** When `Client::subscribe` reports `ResyncRequired` or disconnects, GPUI must fetch a fresh `Command::Snapshot` and re-subscribe from `last_event` without duplicating messages or silently freezing streamed replies.

---

### Phase 1 (PR 1): Chat, Helper Cards, Search, App Requests & Per-Thread Controls

**Files:**
- Modify: `crates/core/src/app.rs`, `crates/runtime/src/app_tool.rs`, `crates/desktop/src/places.rs`, `crates/ui/src/lib.rs` (add `Place::Models`)
- Create: `crates/desktop/src/chat/helper_card.rs`
- Modify: `crates/desktop/src/chat/message.rs` (render `HelperCard`, `app_open`, `app_request` rich tool cards)
- Modify: `crates/desktop/src/chat/list.rs` (wire `Command::SearchMessages`)
- Modify: `crates/desktop/src/chat/composer.rs` (enable directory attachments + `Command::SuggestPaths` completion)
- Modify: `crates/desktop/src/details.rs` (per-conversation `UpdateToolBudget` + `ListTools`/`SetToolPermission`/`ResetToolPermission`)
- Modify: `crates/desktop/src/settings.rs`, `crates/desktop/src/pages.rs` (show open `app_requests` targeting the open place)
- Test: `crates/desktop/src/tests/chat.rs`, `crates/desktop/src/tests.rs`
- Docs: `docs/spec/conformance.md`, `docs/desktop-ux.md`

**Interfaces:**
- Consumes: `Command::{SearchMessages, SuggestPaths, UpdateToolBudget, ListTools, SetToolPermission, ResetToolPermission, Steer, PauseRun, ResumeRun, CancelRun, Send}`, `Snapshot::app_requests`.
- Produces: `a206_core::app::Place::Models`, `chat::helper_card::render`, GPUI rich views for `app_open`/`app_request`, and per-thread budget/permission controls.

- [ ] **Step 1:** Write failing tests for `Place::Models` round-trip, `HelperCard` inline steer/pause/resume/stop targeting the child thread, `SearchMessages` jump-to-thread, `app_open`/`app_request` cards + target-place banners, `@path` suggestions, and per-thread budget/tool-permission saves.
- [ ] **Step 2:** Verify the new tests fail.
- [ ] **Step 3:** Implement `Place::Models`, `HelperCard`, `SearchMessages` UI, `app_open`/`app_request` cards & target-place lists, directory attachments + `SuggestPaths`, and `details.rs` budget/tool-permission editors.
- [ ] **Step 4:** Run `fmt`, `clippy`, `a206-core`, `a206-runtime`, and `a206-desktop` tests; update `docs/spec/conformance.md` and `docs/desktop-ux.md`.
- [ ] **Step 5:** Commit and open Phase 1 PR.

---

### Phase 2 (PR 2): Keyboard & Layout Ergonomics

> Built in `crates/desktop/src/` as `search.rs` (the palette), `act.rs` (what
> there is to do, shared by search, menus and shortcuts), `menu.rs`,
> `chat/composer/offers.rs`, `layout.rs`, `dialogs.rs` and `start.rs`, with the
> slash commands of both clients in `a206_core::slash`.

**Files:**
- Create: `crates/desktop/src/palette.rs`
- Create: `crates/desktop/src/chat/slash.rs`
- Create: `crates/desktop/src/layout.rs` (resizable splitters + width persistence)
- Modify: `crates/desktop/src/app.rs`, `crates/desktop/src/chat.rs`, `crates/desktop/src/settings.rs`
- Modify: `crates/desktop/src/forms.rs`, `crates/desktop/src/pages/projects.rs`, `crates/desktop/src/settings/general.rs` (universal first-field focus + Escape/Enter contract)
- Test: `crates/desktop/src/tests.rs`, `crates/desktop/src/tests/chat.rs`
- Docs: `docs/spec/conformance.md`, `docs/desktop-ux.md`

**Interfaces:**
- Produces: global `CommandPalette` (`Ctrl+K`/`Cmd+K`), composer slash-command menu with Tab completion, `ResizablePane` with persisted widths, and `forms::open` automatic first-field focus.

- [ ] **Step 1:** Write failing GPUI tests for `Ctrl+K`/`Cmd+K` palette navigation, `/compact`/`/model`/skill Tab completion in composer, splitter width clamping at 720px, and universal first-field focus / Enter / Escape across `NewProject`, `DefaultsForm`, `ModeForm`, and other dialogs.
- [ ] **Step 2:** Verify the new tests fail.
- [ ] **Step 3:** Implement `palette.rs`, `chat/slash.rs`, `layout.rs`, and automatic focus in `forms::open`.
- [ ] **Step 4:** Run full validation suite (`fmt`, `clippy`, `a206-desktop` tests including `text_is_readable_in_every_theme`); update `docs/spec/conformance.md` and `docs/desktop-ux.md`.
- [ ] **Step 5:** Commit and open Phase 2 PR.

---

### Phase 3 (PR 3): Multi-Gateway Control, Setup Wizard & Health Diagnostics

> Built in `crates/desktop/src/gateways/` (`profile`, `list`, `setup`, `others`,
> `health`), with what both clients share in `a206_core::others`,
> `a206_core::waiting` and `a206_runtime::others`.

**Files:**
- Create: `crates/desktop/src/elsewhere.rs` (read-only attach poller for secondary gateways)
- Create: `crates/desktop/src/settings/gateway_setup.rs` (local/SSH setup wizard + host-key confirmation + health checks)
- Modify: `crates/desktop/src/gateway.rs`, `crates/desktop/src/settings/gateway_page.rs`, `crates/desktop/src/pages/inbox.rs`, `crates/desktop/src/pages/running.rs`
- Test: `crates/desktop/src/tests.rs`, `crates/desktop/src/tests/work.rs`
- Docs: `docs/spec/conformance.md`, `docs/desktop-ux.md`

**Interfaces:**
- Consumes: `a206_runtime::connection`, `a206_runtime::doctor`, `GatewayController::attach`.
- Produces: `"Gateways in this profile"` switcher (add/switch/default/forget), combined labeled Inbox/Running cards with stale/unreachable states, and in-app Gateway Setup + Health panel.

- [ ] **Step 1:** Write failing tests verifying secondary gateways attach read-only (never auto-start), Inbox/Running label entries per gateway and keep working when one gateway is unreachable, approvals target only their owning gateway (`GW-026`), and setup wizard validates SSH host keys.
- [ ] **Step 2:** Verify the new tests fail.
- [ ] **Step 3:** Implement `elsewhere.rs`, `gateway_setup.rs`, multi-gateway switching in `gateway_page.rs`, and combined cards in `inbox.rs`/`running.rs`.
- [ ] **Step 4:** Run full validation suite; update `docs/spec/conformance.md` (`GW-020`–`GW-023`, `INT-100`, `INT-103`) and `docs/desktop-ux.md`.
- [ ] **Step 5:** Commit and open Phase 3 PR.

---

### Phase 4 (PR 4): Sealed Environments & Focused Settings Dialogs

**Files:**
- Create: `crates/desktop/src/environments.rs` (Sealed Environments management + shared providers)
- Create: `crates/desktop/src/chat/mode_prompts_dialog.rs`
- Modify: `crates/desktop/src/vault.rs`, `crates/desktop/src/places.rs`, `crates/desktop/src/pages.rs`, `crates/desktop/src/chat/composer.rs`
- Test: `crates/desktop/src/tests/vault.rs`, `crates/desktop/src/tests/chat.rs`
- Docs: `docs/spec/conformance.md`, `docs/desktop-ux.md`

**Interfaces:**
- Consumes: Broker environment requests (`CreateEnvironment`, `Environments`, `UnlockEnvironment`, `LockEnvironment`, `LockEnvironments`), `Command::SaveSettings`.
- Produces: GPUI Sealed Environments UI and inline `ModePromptsDialog` launched from the chat composer without navigating away from the conversation.

- [ ] **Step 1:** Write failing tests for creating/unlocking/locking a sealed environment in GPUI and opening/saving `ModePromptsDialog` over Chat without changing `Workspace::place`.
- [ ] **Step 2:** Verify the new tests fail.
- [ ] **Step 3:** Implement `environments.rs` and `mode_prompts_dialog.rs`.
- [ ] **Step 4:** Run full validation suite; update `docs/spec/conformance.md` (`ENV-*`) and `docs/desktop-ux.md`.
- [ ] **Step 5:** Commit and open Phase 4 PR.

---

### Phase 5 (PR 5): Event Push Streaming & Specialized Sub-Features

**Files:**
- Modify: `crates/desktop/src/gateway.rs` (switch polling to `Client::subscribe` with `ResyncRequired` recovery)
- Modify: `crates/desktop/src/vault/credential.rs` (step-up Reveal, ownership transfer, lease list)
- Create: `crates/desktop/src/settings/federation.rs` (paired gateways + outbox/inbox delivery status)
- Modify: `crates/desktop/src/extensions/offers.rs`, `crates/desktop/src/extensions/servers.rs` (hook enable/disable, MCP OAuth PKCE, MCP Apps boundary)
- Modify: `crates/desktop/src/pages/inbox.rs`, `crates/desktop/src/pages/work.rs`, `crates/desktop/src/agents/agent.rs` (Inbox user-assigned tickets, manager "tickets in motion" filter, starter agents, "managed by")
- Test: `crates/desktop/src/tests.rs`, `crates/desktop/src/tests/vault.rs`, `crates/desktop/src/tests/extensions.rs`, `crates/desktop/src/tests/work.rs`
- Docs: `docs/spec/conformance.md`, `docs/desktop-ux.md`

**Interfaces:**
- Consumes: `Client::subscribe`, `PushEvent::{Event, ResyncRequired}`, vault reveal/lease requests, federation peer/outbox commands, hook/MCP OAuth commands.
- Produces: Push-driven GPUI gateway state sync and full conformance for `GW-008`, `AUTH-089`/`091`, `FED-001`/`032`, `INT-027`/`034`/`035`, `TKT-070`/`094`, `AGT-071`/`090`.

- [ ] **Step 1:** Write failing tests for push-event incremental updates + `ResyncRequired` snapshot recovery, step-up credential reveal auto-clear, federation pairing/outbox status, extension hook toggle, and Inbox user-assigned tickets.
- [ ] **Step 2:** Verify the new tests fail.
- [ ] **Step 3:** Implement push subscription driver and the sub-feature panels.
- [ ] **Step 4:** Run full validation suite; update `docs/spec/conformance.md` and `docs/desktop-ux.md`.
- [ ] **Step 5:** Commit and open Phase 5 PR.
