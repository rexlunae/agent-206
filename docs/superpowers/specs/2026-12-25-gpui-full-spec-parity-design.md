# GPUI Native Desktop Full Specification Parity

**Date:** 2026-12-25
**Status:** Draft (phased roadmap; Phase 0 implemented alongside `GW-018`)

## Intent and Why

Agent 206's native desktop control surface is migrating from Dioxus (`crates/ui`) to GPUI (`crates/desktop`). While GPUI already covers core workspace pages (Agents, Tickets, Triggers, Decision Graphs, Extensions/MCP/Skills, Vault, Joshua, Model Browser, Downloads, ACP sign-in, and Chat streaming), a code-level audit against `docs/spec/*`, `docs/desktop-ux.md`, `docs/superpowers/specs/*`, and `crates/ui` identified concrete parity gaps where GPUI either omitted specified features or implemented lighter versions of them.

This specification locks down the remaining parity scope in five independently shippable phases so GPUI reaches 100% conformance with every user-approved specification without silent drift.

## Goals, Non-Goals, and Anti-Goals

### Goals
- Close every verified spec and Dioxus parity gap in `crates/desktop` across five focused, testable phases:
  1. **Phase 1 — Chat, Helper Cards, Search, App Requests & Per-Thread Controls** (`GW-027`, `RUN-004`, `RUN-059`, `RUN-074`, `RUN-076`, `APP-001`, `APP-030`–`033`)
  2. **Phase 2 — Keyboard & Layout Ergonomics** (`GW-013`–`GW-016`, `desktop-ux.md` §1, §5)
  3. **Phase 3 — Multi-Gateway Control, Setup Wizard & Health Diagnostics** (`GW-020`–`GW-023`, `INT-100`, `INT-103`)
  4. **Phase 4 — Sealed Environments & Focused Settings Dialogs** (`ENV-*`, `2026-12-08-settings-dialogs-design.md`)
  5. **Phase 5 — Event Push Streaming & Specialized Sub-Features** (`GW-008`, `AUTH-089`, `AUTH-091`, `FED-001`, `FED-032`, `INT-027`, `INT-034`, `INT-035`, `TKT-070`)
- Keep every phase backed by deterministic offline GPUI tests (`crates/desktop/src/tests/`) and update `docs/spec/conformance.md` and `docs/desktop-ux.md` in the same PR that closes each requirement.

### Non-Goals
- Removing or regressing the Dioxus web or TUI clients while GPUI parity is completed.
- Introducing hardcoded model names, capabilities, prices, or hardcoded colors anywhere in `crates/desktop`.
- Weakening gateway policy, vault isolation, or OS sandbox boundaries.

### Anti-Goals
- Never ship placeholder buttons or non-functional menu items for unimplemented phases.
- Never allow a new dialog or settings view to break keyboard focus/Enter/Escape invariants (`GW-013`–`GW-016`) or WCAG AA theme readability (`text_is_readable_in_every_theme`).
- Never silently drop failures or replace structured `ErrorReport`s with generic strings.

## Constraints

- **Toolkit discipline (`AGENTS.md`):** Use `future-css-gpui` components and `crate::ui::Colors` tokens (general components belong upstream in `future-css-gpui` first); zero hardcoded colors.
- **Gateway ownership (`AGENTS.md`, `GW-010`):** All new UI surfaces speak only typed MessagePack `Command`s / `Broker` requests; presentation never touches SQLite, vault files, or child processes directly.
- **No `unsafe`, no `unwrap()` outside tests, no lock across `.await`.**
- **Cross-platform CI:** Every phase passes `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and workspace tests on Linux and macOS.

## Phased Architecture & Design

### Phase 1: Chat, Helper Cards, Search, App Requests & Per-Thread Controls
- **Inline Helper Cards (`GW-027`, `RUN-059`):** Replace the bare clickable chip in `crates/desktop/src/chat/message.rs` with a full `HelperCard` rendering title, live status pill (paused / waiting-on-user outranking running), latest report + detail + progress, a disclosure showing the helper's last 4 messages, an inline steer/send text input, Pause/Resume/Stop buttons, and an "Open conversation" link.
- **Cross-Conversation Message Search (`RUN-004`):** Wire `Command::SearchMessages` into `crates/desktop/src/chat/list.rs` beside the local title/group/tag filter so users can jump directly to matching messages across all conversations.
- **`app_open` / `app_request` Surfaces (`APP-030`–`033`):** Add rich transcript cards in `crates/desktop/src/chat/message.rs` for `app_open` (button navigating to the named `Place` with agent-authored reason text clearly attributed) and `app_request` (proposed vs current values, read-only attribution), and render open `app_requests` targeting each Settings section or page beside that page's controls (`APP-031`/`APP-032`).
- **Per-Thread Controls (`RUN-074`, `RUN-076`):**
  - Enable directory attachments in `crates/desktop/src/chat/composer.rs` (`directories: true`) and `@path` completion backed by `Command::SuggestPaths`.
  - Add per-conversation tool budget editing (`Command::UpdateToolBudget`) and per-tool permission overrides (`Command::ListTools`, `Command::SetToolPermission`, `Command::ResetToolPermission`) in `crates/desktop/src/details.rs`.
- **Canonical Place Registration (`APP-001`):** Add `Place::Models` to `a206_core::app::Place` and wire bidirectional mapping in `crates/desktop/src/places.rs`, `crates/ui`, and `crates/runtime/src/app_tool.rs`.

### Phase 2: Keyboard & Layout Ergonomics
- **Command Palette (`desktop-ux.md` §5):** Add global `Ctrl+K` / `Cmd+K` Command Palette (`crates/desktop/src/palette.rs`) supporting fuzzy navigation to pages, settings sections, conversations, projects, agents, and common actions (New conversation, Restart gateway, Toggle sidebar).
- **Composer Slash Commands (`desktop-ux.md` §5):** Add slash-command popup with `Tab` completion, arrow-key selection, and `Esc` dismissal in `crates/desktop/src/chat/composer.rs` (`/compact`, `/fork`, `/new`, `/model`, `/mode`, `/effort`, `/clear`, plus approved project/global skills).
- **Resizable Splitters (`desktop-ux.md` §1):** Add drag-resizable pane splitters for the navigation sidebar and Chat/Settings list panes, persisting widths in local UI preferences with sane min/max bounds at 720px minimum window width.
- **Universal Dialog Keyboard Defaults (`GW-013`–`GW-016`):** Ensure `forms::open` automatically focuses the first editable `InputState` (or default action when none exists, never Close) and handles Enter/Escape uniformly across `NewProject`, `DefaultsForm`, `ModeForm`, and all other dialogs; add a GPUI-wide dialog keyboard conformance test.

### Phase 3: Multi-Gateway Control, Setup Wizard & Health Diagnostics
- **Named Gateways Switcher (`GW-020`, `GW-021`):** Extend `crates/desktop/src/settings/gateway_page.rs` and `crates/desktop/src/gateway.rs` with `"Gateways in this profile"` (add local/SSH gateway with host-key fingerprint confirmation, switch active window gateway, set default, forget).
- **Combined Multi-Gateway Inbox & Running (`GW-022`, `GW-023`):** Attach read-only (never auto-starting) to the profile's other gateways on `Place::Inbox` and `Place::Running`, label every entry with its gateway name when >1 gateway is configured, show unreachable/stale cards when a peer gateway drops while keeping others interactive, and keep approvals/actions bound strictly to their owning gateway (`GW-026`).
- **In-App Gateway Setup Wizard & Health Checks (`INT-100`, `INT-103`):** Replace the CLI-only hint when `Link::NotSetUp` with a native setup flow (local vs SSH endpoint, host-key verification) and add a Gateway Health diagnostics card on Settings → Gateway.

### Phase 4: Sealed Environments & Focused Settings Dialogs
- **Sealed Environments (`ENV-*`):** Add Environments management to `crates/desktop` (`CreateEnvironment`, `Environments`, `UnlockEnvironment`, `LockEnvironment`, `LockEnvironments`, shared provider access, and sealed-window launch/visual indicator) matching `crates/ui/src/environments.rs` and `docs/spec/environments.md`.
- **Focused Settings & Mode Prompts Dialogs (`2026-12-08-settings-dialogs-design.md`):** Open `"Edit mode prompts"` directly as a focused dialog over the active conversation instead of navigating away from Chat, and add quick-open Settings dialogs / menu entries consistent with the desktop window chrome.

### Phase 5: Event Push Streaming & Specialized Sub-Features
- **Server-Push Event Subscriptions (`GW-008`, `GW-009`):** Replace the 2s/400ms snapshot polling loop in `crates/desktop/src/gateway.rs` (and `crates/ui`) with `Client::subscribe` event streaming + incremental snapshot/list updates and explicit `ResyncRequired` recovery.
- **Vault Credential Reveal, Ownership & Leases (`AUTH-089`, `AUTH-091`):** Add step-up-authenticated Reveal (bounded display + auto-clear), ownership transfer, and live lease inspection in `crates/desktop/src/vault/credential.rs`.
- **Federation UI (`FED-001`, `FED-032`):** Add paired-gateway management (Ed25519 fingerprint confirmation, add/remove pairing) and outbox/inbox delivery status with failure reports.
- **Extensions Hooks, MCP OAuth & MCP Apps (`INT-027`, `INT-034`, `INT-035`):** Add explicit user enable/disable toggles for extension hooks, PKCE OAuth connect flow for remote MCP servers, and isolated SEP-1865 MCP Apps rendering.
- **Inbox User-Assigned Tickets & Agent Views (`TKT-070`, `TKT-094`, `AGT-071`, `AGT-090`):** Include user-assigned tickets in `Place::Inbox`, add manager-team "tickets in motion" filtering, starter-agent adoption, and inverse "managed by" links on agent pages.
