# Configuration Dialogs, Top Menu Access & Unique Icons

**Date:** 2026-12-08  
**Status:** Draft (pending user approval)

## Intent & Why

Today, many configuration interfaces in Agent 206 are full router pages under `/settings`, `/connections`, `/messengers`, `/joshua`, `/settings/tools`, `/settings/security`, `/gateway`, and `/agents`. Triggering them from active work—most noticeably the two gear buttons in the chat composer (`Connection settings` → `/connections`, `Edit mode prompts` → `/agents`) and `Manage connections` in Conversation details—navigates away from the active conversation with no Back button. Users lose their scroll/composer focus context and have to manually find their way back to the conversation.

At the same time, configuration entries clutter the sidebar/icon rail instead of living in the top menus where desktop users expect preferences, and several surfaces reuse the same icon for distinct actions (for example, both composer buttons use `IconName::Settings` side by side).

Moving configuration interfaces into modal overlay dialogs preserves the active page and conversation state beneath them, makes configuration reachable from anywhere via the top menu bar and command palette, keeps the sidebar focused on day-to-day workspace views, and eliminates duplicate icons within each interface.

## Goals, Non-Goals & Anti-Goals

### Goals
- **Overlay dialogs for Option 1 configuration surfaces:** Move the Settings area (`General`, `Connections`, `Messengers`, `Joshua`, `Commands & git`, `Security`, `Gateway`) into a unified tabbed `SettingsDialog`, and add a focused `ModePromptsDialog` for editing mode prompts from the chat composer or top menu.
- **Zero navigation loss from Chat & active pages:** Clicking composer `Connection settings`, composer `Edit mode prompts`, Conversation details `Manage connections`, the sidebar Gateway status indicator, Home's `Connections` metric, or any top-menu Settings command opens the corresponding dialog directly over the current page without changing the route.
- **Top menu accessibility & lean sidebar:**
  - Expose Settings sections and Mode Prompts in the desktop top menu bar (`menu.rs`) under a dedicated `Settings` submenu (macOS app menu / Linux & Windows `File` menu) and remove Settings entries from the `Go` menu so `Go` lists only workspace pages.
  - Remove `Settings` from the desktop sidebar footer. Keep the compact Gateway status indicator in the sidebar footer, wired to open `SettingsDialog(Gateway)`.
  - On non-desktop renderers (web, TUI) where no native OS menu bar exists, keep a compact `Settings` button in the sidebar footer that opens `SettingsDialog(General)` (alongside `Ctrl+K` command palette access).
- **Backward-compatible deep links:** Preserve deep-link reloads and existing bookmarks for `/settings`, `/connections`, `/messengers`, `/joshua`, `/settings/tools`, `/settings/security`, and `/gateway` by opening the matching `SettingsDialog` tab over the workspace without breaking browser history.
- **No duplicate icons in the same interface:** Eliminate icon collisions across the chat composer toolbar, sidebar, Settings dialog tabs, and command palette actions, and guard this with automated unit tests.
- **Meet all accessibility, performance, and architecture requirements:**
  - Modal dialogs stay mounted with `open: false` while closed so `fc-dioxus` invokes native `close_dialog` and restores focus to the opener; closed dialogs mount no body/footer and read nothing from `State::data` (preserving streaming isolation).
  - WCAG AA text contrast in light and dark themes (`readable_tests.rs`), keyboard navigation, and narrow-viewport usability (`390px` and `320px`).
  - Strict `fc-dioxus` / `future-css` styling compliance (`toolkit_rules.rs`), structured `ErrorNotice` propagation inside dialogs (never dropped or hidden behind a modal), and no security/policy bypasses (`INV-001`–`INV-011`).

### Non-Goals
- **Option 2 surfaces (deferred for a future iteration):** `Agents` (profiles & teams on `/agents`), `Extensions` (extensions/skills/MCP on `/extensions`), and `Schedules` (`/schedules`) remain full workspace pages in the sidebar for now. Note that `/agents` keeps its existing `Mode prompts` tab for users already on that page, while the composer button and top menu open the focused `ModePromptsDialog` over the current page.
- Replacing `AppearanceDialog`, `GetStartedDialog`, or `ImportDialog`—they already work as focused shell dialogs and stay integrated with the new overlay controller.
- Changing gateway protocol commands, CLI subcommands, or vault/security semantics.

### Anti-Goals
- **Broken focus or dropped errors:** Unmounting `<dialog>` on close (which drops focus to `<body>`), hiding gateway errors behind an open modal, or allowing an in-flight save to close silently without reporting rejection.
- **Dead-end access on Web/TUI:** Hiding Settings exclusively in the desktop OS menu bar so web or terminal users have no visible control to open it.
- **Triple-nested modal chaos:** Stacking a vault setup modal on top of a settings modal on top of another modal.
- **Streaming re-render regressions:** Allowing a closed `SettingsDialog` or `ModePromptsDialog` to subscribe to `State::data` and re-render on streamed chat tokens (`streaming_tests.rs`).

## Constraints

- **Toolkit & styling (`AGENTS.md`, `crates/ui/tests/toolkit_rules.rs`):** All UI uses `fc-dioxus` components and typed helpers. No `fc-` class strings in Rust; `crates/ui/assets/app.css` contains only `.a206-`-scoped rules. No raw text inputs with `value:`.
- **Dialog geometry (`fc-dioxus` `dialog.css`):** `DialogPlacement::Sheet` is fixed at `28rem`, which is too narrow for Connections, Messengers, and Security. `DialogSize::Lg` (`48rem`, content-sized body with vertical scroll up to `min(100dvh - 2rem, 48rem)`) is the target container.
- **Desktop vs. Web/TUI menus:** `crates/ui/src/menu.rs` builds native OS menus via `muda` only under `#[cfg(feature = "desktop")]` inside a desktop window (`menu::desktop::in_window()`). Web (`wasm32`) and TUI (`dioxus_tui`) do not render a native menu bar.
- **Single-modal coordination & busy-state protection:** Only one shell-level overlay (`SettingsDialog`, `ModePromptsDialog`, `AppearanceDialog`, `TaskDialog`, `CommandPalette`, and `Conversation::Details`) may be open at a time. Opening a modal from inside another shell modal (e.g., clicking `Appearance` or `Import` from Settings → General, clicking `Open Connections` from `Get started`, or clicking `Manage connections` from `Conversation::Details`) switches cleanly to the target overlay. While an async save or vault operation is in flight inside `SettingsDialog` (tracked via a shared `DialogBusy` counter context), closing `SettingsDialog`, switching tabs, and menu overlay switches are blocked until the request settles so no failure is ever dropped (`INV-007`).
- **Keyboard & menu locking while modals are open:** While any shell modal (`SettingsDialog`, `ModePromptsDialog`, `AppearanceDialog`, `TaskDialog`) is open, `Ctrl+K` (Command Palette) is blocked (consistent with `AppearanceDialog` and `ConnectionEditor`'s existing guards), and top-menu navigation/action items (`Go`, `New Chat`, `Import`, `Get Started`, `Palette`) stay disabled. While `SettingsDialog` is open and idle (not busy and no child dialog open), selecting a `Settings` section from the top menu switches directly to that tab.
- **Gateway setup & sign-in gates:** While `setup` or `sign_in` replaces the workspace, overlay dialogs stay closed and menu commands remain disabled (preserving `menu::Command::allowed` and `Shell`'s `navigable` gate).

## Approaches Considered

### Approach A: Unified Tabbed `SettingsDialog` + Focused `ModePromptsDialog` (Selected)
One shell-level `SettingsDialog` (`DialogSize::Lg`) with tabs for `General`, `Connections`, `Messengers`, `Joshua`, `Commands & git`, `Security`, and `Gateway`, plus a compact `ModePromptsDialog` for the chat composer's prompt editor.
- **Pros:** Cohesive desktop Preferences experience; users can jump between Connections, Security/Vault, and Gateway without closing and reopening separate dialogs; one clean shell overlay state; scales naturally if Option 2 adds tabs or sibling dialogs later.
- **Cons:** Seven tabs inside a `48rem` dialog require clean wrapping or horizontal scrolling on narrow screens.

### Approach B: Separate Independent Dialog per Configuration Section (Rejected)
Each of the 7 settings sections plus Mode Prompts is a separate shell modal, all listed individually in the top menu.
- **Pros:** Simpler dialog header with no inner tab strip.
- **Cons:** Forces users to close and re-navigate menus whenever a workflow crosses Connections → Security (Vault) → Gateway; turns `General` into an awkward launcher dialog that just closes itself to open other dialogs.

**Decision:** The user selected **Approach A**.

## Detailed Design

### 1. Shell Overlay Coordinator (`SettingsModal` & `ModePromptsDialog`)

Introduce a single typed overlay model in the UI shell (or extend `crates/ui/src/settings_hub.rs` and `crates/ui/src/shell.rs`) covering shell-level configuration overlays:

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SettingsSection {
    General,
    Connections,
    Messengers,
    Joshua,
    Tools,    // "Commands & git"
    Security,
    Gateway,
}
```

- **State ownership in `Shell`:**
  - Provide a shell context `SettingsOverlay(Signal<Option<SettingsSection>>)` and `ModePromptsOverlay(Signal<bool>)` (or one unified shell overlay signal for Settings / ModePrompts, coordinated with `state.appearance`, `Tasks`, `palette::Open`, and `conversation::Details`).
  - Provide a lightweight `DialogBusy(Signal<usize>)` lock context inside `SettingsDialog` (incremented while a child form dialog is open or an async save/vault request is sending). Tab switches, close/Escape, and top-menu section switches are ignored while `busy > 0` so an in-flight operation is never unmounted before settling.
  - Opening any one shell overlay closes the other shell overlays (`palette`, `appearance`, `tasks`, `settings`, `mode_prompts`, `conversation::Details`) so two top-level overlays never fight over the backdrop or focus.
  - When `signing_in` or `setup` becomes true, close `settings` and `mode_prompts` automatically (matching `palette` and `appearance`).
  - Navigation to a different page route while `settings` or `mode_prompts` is open closes the overlay (matching `TaskDialog` and `AppearanceNavigation`).
- **Mounted-while-closed lifecycle (focus restoration & zero streaming renders):**
  - Both `SettingsDialog` and `ModePromptsDialog` remain mounted inside `Shell` (when `navigable`) with `open: bool`.
  - When `open == false`, neither renders body content, footers, or snapshot-reading children—so they do not re-render on streamed chat tokens (`streaming_tests.rs`) and closing triggers `fc-dioxus`'s `DomBridge.close_dialog` to restore keyboard focus to the element that opened the dialog.

### 2. `SettingsDialog` Layout & Section Adaptation

- **Container:** `Dialog { open, onclose, title: rsx! { "Settings" }, size: DialogSize::Lg, scrollable: true, close_label: name!("Close settings"), footer: ... }`.
- **Section Navigation (`Tabs`):**
  - Inside the dialog, render an `fc-dioxus` `Tabs` (`label: name!("Settings sections")`, controlled `value: ReadSignal` bound to the active `SettingsSection`, `onchange` updating the active section).
  - Each `Tab` displays its unique icon (`Icon { name: section.icon(), size: IconSize::Sm }`) and label (`General`, `Connections`, `Messengers`, `Joshua`, `Commands & git`, `Security`, `Gateway`).
  - Use `TabPanel` without `keep_mounted` (or only mount the active tab panel) so inactive tabs do not subscribe to unrelated snapshot fields or poll Joshua/vault status in the background.
  - Ensure the tab list wraps or scrolls cleanly inside `48rem` and narrow viewports (`390px`, `320px`) with zero horizontal page overflow.
- **Adapting the 7 section bodies to live inside `SettingsDialog` (removing `PageFrame` duplication):**
  - Each section exposes a content component (`GeneralContent`, `ProvidersContent`, `MessengersContent`, `JoshuaContent`, `ToolsContent`, `SecurityContent`, `GatewayContent`) rendered inside its `TabPanel`—with **no** nested `PageFrame` / `<h1>` inside the modal (the dialog itself provides the `<h2>` title, and section headings inside use `<h3>` or `PageSection` headings without violating the single-`<h1>`-per-page invariant!).
  - **Child dialogs & inline flows:**
    - `SecurityContent`: keeps `VaultControls { flows_in_dialog: true }` (preserving the 3-step `VaultSetup` wizard, `FlowDialog` step-ups, and all existing vault tests). Because `SettingsDialog` is level 1 and `VaultSetup` / `FlowDialog` is level 2, this matches the exact 2-level native `<dialog>.showModal()` stacking used by `Add provider`, `Edit connection`, `Add messenger`, and `Start a model…` (only `NewConnection`—which is already level 2—embeds `VaultSection` inline with `flows_in_dialog: false`). Omit the redundant `GatewayControls` card on `SecurityContent` and replace it with a button that switches directly to the `Gateway` tab.
    - `GatewayContent`: `Open Security` switches the active `SettingsDialog` tab to `SettingsSection::Security`; `Change gateway` closes `SettingsDialog` and sets `state.setup.set(true)`.
    - `GeneralContent`: cards for `Appearance` (switches to `AppearanceDialog`), `Get started` (switches to `Task::GetStarted`), `Import` (switches to `Task::Import`), and `Mode prompts` (switches to `ModePromptsDialog`), plus quick jump or concise overview.
    - `ConnectionsContent` (`Providers`), `MessengersContent`, `JoshuaContent`, `ToolsContent`: keep their existing `Add …` / `Edit connection` / `Provider library` / `Start a model…` child `Dialog`s (native `<dialog>.showModal()` stacks child dialogs cleanly in the top layer above `SettingsDialog`), and ensure those child dialogs stay mounted or restore focus properly and preserve structured `ErrorNotice` reporting inside themselves.
    - `JoshuaContent`: `Discover models` switches the active `SettingsDialog` tab to `SettingsSection::Connections` (instead of navigating away); `Download a model` closes `SettingsDialog` and navigates to `Route::Downloads {}`.
  - **Error visibility inside `SettingsDialog`:** Show `state.error` inside `SettingsDialog` (just like `AppearanceDialog` and `Conversation details` do) when a dispatched command fails while the dialog is open, so errors are never hidden behind the modal backdrop.

### 3. `ModePromptsDialog`

- **Container:** `Dialog { open, onclose, title: rsx! { "Mode prompts" }, description: rsx! { "The base system prompt each agent mode starts from. Tool permissions are enforced separately at the gateway." }, size: DialogSize::Lg, scrollable: true, close_label: name!("Close mode prompts"), footer: open.then(|| rsx! { Button { variant: ButtonVariant::Primary, onclick: move |_| onclose.call(()), "Done" } }) }`.
- **Body (mounted only when `open`):** Reuses the shared `ModePromptsEditor` component (the `Stack` of `PromptEditor` disclosures for `Mode::ALL` currently in `crates/ui/src/settings/prompts.rs`), plus an inline `ErrorNotice` if `state.error` is set while open.
- **No duplicate logic:** The `Agents` page (`/agents`) keeps its `Profiles`, `Teams`, and `Mode prompts` tabs by rendering the exact same shared `ModePromptsEditor` component in its `modes` tab.

### 4. Top Menus, Sidebar, Command Palette & In-App Entry Points

- **Desktop Top Menu Bar (`crates/ui/src/menu.rs`):**
  - Keep `Settings…` (`Cmd/Ctrl+,`) opening `SettingsDialog(General)` in each platform's standard location (App menu on macOS; `File` menu on Linux/Windows).
  - Add a **top-level `Settings` menu** on Linux/Windows (`File | Edit | View | Go | Settings | Help`) and a **`Settings ▸` submenu** directly under `Settings…` in the App menu on macOS, listing: `General`, separator, `Connections`, `Messengers`, `Joshua`, separator, `Commands & git`, `Security`, `Gateway`, separator, `Mode Prompts…`, `Appearance…`.
  - Remove the old standalone `Appearance…` items from the macOS App menu and Linux/Windows `View` menu so `Appearance…` appears once in the menu bar (inside `Settings`) with no duplicate entry.
  - Remove the `Settings` submenu and `Gateway` from the `Go` menu so `Go` contains **only** real workspace pages (`Route::navigation()`).
  - Update `menu::Command::allowed`: extend `menu::Now` with `modal_open` / `settings_open` / `settings_busy` so while any modal (`TaskDialog`, `AppearanceDialog`, `ModePromptsDialog`, `SettingsDialog`) is open, `Go` / `New Chat` / `Palette` / `Import` / `Get Started` stay disabled, and while `SettingsDialog` is open and idle (`!settings_busy`), `Settings` tab-switch commands remain enabled.
  - Update `menu::Command::changes_page`: opening `SettingsDialog` or `ModePromptsDialog` returns `false` (it does not change the underlying page!).
- **Sidebar (`crates/ui/src/shell/sidebar.rs`):**
  - **Desktop (with native system menu bar):** Remove the `Settings` `NavLink` from `NavFooter`. Keep `GatewayStatus` at the bottom of the sidebar, changed from a `LinkButton` navigating to `/gateway` into a `Button` (`aria_haspopup: "dialog"`) that opens `SettingsDialog(SettingsSection::Gateway)` over the current page (and dismisses the narrow-screen drawer first).
  - **Web & TUI (no native system menu bar):** Render a compact `Settings` button (`aria_haspopup: "dialog"`, `IconName::Settings`) in `NavFooter` that opens `SettingsDialog(SettingsSection::General)` over the current page, alongside `GatewayStatus` opening `SettingsDialog(SettingsSection::Gateway)`. Detection uses `crate::menu::has_system_menu()` (`true` only on `desktop` when `desktop::in_window()` is true; `false` on web, TUI, and headless/SSR tests unless overridden).
- **In-app entry points converted from navigation links to overlay triggers:**
  - Chat composer (`crates/ui/src/conversation/composer.rs`): `"Edit mode prompts"` becomes an `IconButton` (`IconName::Edit`, `aria_haspopup: "dialog"`) opening `ModePromptsDialog` over the chat.
  - Chat model selector (`crates/ui/src/conversation/composer/model_selector.rs`): `"Connection settings"` becomes an `IconButton` (`IconName::Link`, `aria_haspopup: "dialog"`) opening `SettingsDialog(SettingsSection::Connections)` over the chat.
  - Conversation details (`crates/ui/src/conversation/inspector.rs`): `"Manage connections"` becomes a `Button` (`aria_haspopup: "dialog"`) that closes Conversation details and opens `SettingsDialog(SettingsSection::Connections)` over the chat (preserving the conversation route and draft!).
  - Home (`crates/ui/src/pages.rs`): `Connections` `Glance` card action opens `SettingsDialog(SettingsSection::Connections)` (instead of navigating away).
  - `Get started` (`crates/ui/src/welcome.rs` / `steps.rs`): steps targeting `Gateway`, `Connections`, or `Messengers` switch directly to `SettingsDialog(section)`.
  - `Activity` (`crates/ui/src/activity/describe.rs` & `activity.rs`): entries pointing at `Connections`, `Messengers`, or `Gateway` open `SettingsDialog(section)` (while page entries like `Extensions`, `Chat`, `Projects` keep navigating to their routes).
- **Command Palette (`crates/ui/src/palette.rs`):**
  - Offer each `SettingsSection` (and `Mode prompts`) as `Action::Settings(section)` / `Action::ModePrompts` under `"Settings"` (or `"Actions"`) instead of `Action::Open(Route::...)`, so picking them from `Ctrl+K` opens the overlay over the active page without navigating away!

### 5. Legacy Route Compatibility (`crates/ui/src/route.rs`)

- Keep the route variants `/settings`, `/connections`, `/messengers`, `/joshua`, `/settings/tools`, `/settings/security`, and `/gateway` in `Route` so saved bookmarks, CLI/external URLs, and deep-link reloads never hit `NotFound`!
- Remove the `#[layout(SettingsArea)]` wrapper (no more two-column Settings page area).
- Handle all 7 routes with the exact same proven pattern as `Route::Appearance {}` / `OpenOver`:
  - Direct deep-link/initial load of e.g. `/connections` replaces the route with `Route::Workspace {}` and opens `SettingsDialog(SettingsSection::Connections)` once navigable.
  - Any programmatic/in-app history push to a legacy settings URL intercepts and opens the dialog without polluting browser history (generalizing `appearance_navigation.rs` into an overlay navigation interceptor, or extending it cleanly to cover both `Appearance` and `SettingsSection` routes!).
- `Route::pages()` now returns only real workspace pages (`Route::navigation()`), and `Route::brings_a_list()` is true only for the Chat area (`Conversations` / `Chat`).

### 6. Unique Icons Per Interface

Audit and standardize icons so no icon is reused within the same visible surface:

| Surface | Item | Old Icon | New Icon |
| --- | --- | --- | --- |
| Chat composer toolbar | Connection settings | `Settings` (dup!) | `Link` |
| Chat composer toolbar | Edit mode prompts | `Settings` (dup!) | `Edit` |
| Settings dialog tabs | General | `Settings` | `Settings` |
| Settings dialog tabs | Connections | `Link` | `Link` |
| Settings dialog tabs | Messengers | `Send` | `Send` |
| Settings dialog tabs | Joshua | `Terminal` | `Terminal` |
| Settings dialog tabs | Commands & git | `GitBranch` | `GitBranch` |
| Settings dialog tabs | Security | `Lock` | `Lock` |
| Settings dialog tabs | Gateway | `Globe` | `Globe` |
| Command palette / General shortcuts | Appearance | `Settings` (dup!) | `Sun` |
| Command palette / General shortcuts | Import settings | `Download` (dup w/ Downloads!) | `Upload` |
| Command palette / General shortcuts | Get started | `Check` (dup w/ Work board!) | `Star` |
| Command palette | Mode prompts | *(new)* | `Edit` |

Add unit tests verifying:
1. All icons in `Route::navigation()` (sidebar) are pairwise distinct.
2. All icons in `SettingsSection::ALL` (Settings dialog tabs) are pairwise distinct.
3. All icons in the chat composer toolbar controls are pairwise distinct.
4. All icons among static palette actions & pages (excluding repeated per-conversation items) have no unintended collisions.

### 7. Verification & Test Plan (Summary)

- **Existing tests updated & new tests added:**
  - `crates/ui/src/settings_hub.rs`: opening/switching/closing `SettingsDialog` keeps it mounted for focus restoration while dropping body content when closed; switching from `Gateway` → `Security` and `Joshua` → `Connections` stays inside the dialog.
  - `crates/ui/src/conversation/composer.rs` & `crates/ui/src/route.rs`: clicking `Connection settings` or `Edit mode prompts` in Chat opens the overlay without changing `/conversations/:id` or losing an unsent draft in the composer!
  - `crates/ui/src/streaming_tests.rs`: verify a streamed reply does **not** re-render closed `SettingsDialog` or `ModePromptsDialog`.
  - `crates/ui/src/menu.rs`: desktop menu bar contains Settings submenu + Mode Prompts, `Go` has only workspace pages, `Settings` / `ModePrompts` have `changes_page() == false`, no duplicate shortcuts.
  - `crates/ui/src/readable_tests.rs`: measure WCAG AA contrast of open `SettingsDialog` tabs and `ModePromptsDialog` in light and dark themes, and verify narrow-viewport (`390px`, `320px`) usability with zero horizontal overflow.
  - `crates/ui/tests/toolkit_rules.rs`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and desktop + TUI + web (`wasm32`) builds.

### Left to the Builder
- Exact file/module split for the shell overlay coordinator (e.g., `crates/ui/src/overlays.rs` vs. extending `settings_hub.rs` and `appearance_navigation.rs`).
- Exact CSS class name under `.a206-` (if any is needed at all beyond `fc-dioxus` `Tabs` / `Dialog`) for clean wrapping/scrolling of the 7 Settings tabs at narrow widths.
- Whether `Gateway` tab shows a compact connection badge in the dialog header or within the tab body.
