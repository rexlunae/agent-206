# Configuration Dialogs, Top Menu Access & Unique Icons Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Move the Settings area (`General`, `Connections`, `Messengers`, `Joshua`, `Commands & git`, `Security`, `Gateway`) and `Mode prompts` into mounted-while-closed overlay dialogs reachable from top menus, command palette, and in-app chat controls without leaving the active page, remove Settings from the desktop sidebar, and eliminate duplicate icons within each interface.

**Architecture:** Introduce a shell-level overlay coordinator (`crates/ui/src/overlays.rs`) owning `SettingsSection`, `Overlays`, a `DialogBusy` lock counter, and legacy URL interception (generalizing `appearance_navigation.rs`). Render one tabbed `SettingsDialog` (`DialogSize::Lg`) plus a focused `ModePromptsDialog` in `Shell` while closed (mounting bodies/footers only while open so focus restores via native `.close()` and closed overlays never subscribe to `State::data`), wire desktop menus (`menu.rs`), sidebar (`sidebar.rs`), palette (`palette.rs`), and chat/inspector/welcome/activity triggers to open overlays directly, and enforce unique icons per surface with tests.

**Tech Stack:** Rust, Dioxus 0.7 (`dioxus::router`), `fc-dioxus` (`Dialog`, `Tabs`, `IconButton`, `PageSection`, `NavSidebar`), `muda` (desktop system menus).

**Spec:** [docs/superpowers/specs/2026-12-08-settings-dialogs-design.md](file:///home/tserica/agent-206/docs/superpowers/specs/2026-12-08-settings-dialogs-design.md)

## Global Constraints

- No `fc-` class strings in Rust (`crates/ui/tests/toolkit_rules.rs`); any app CSS in `crates/ui/assets/app.css` must be scoped to `.a206-`.
- No raw `input` or `textarea` with `value:` (`crates/ui/tests/toolkit_rules.rs`).
- Modal dialogs stay mounted with `open: false` while closed so `fc-dioxus` calls `DomBridge.close_dialog` and restores focus to the opener; closed dialogs mount no body/footer and read nothing from `State::data` (`crates/ui/src/streaming_tests.rs`).
- Structured `ErrorReport`s must never be dropped or hidden behind a modal (`INV-007`).
- No `unsafe` code; no warnings under `cargo clippy --workspace --all-targets -- -D warnings`; `cargo fmt --all -- --check` must pass; desktop, TUI (`--features tui`), and web (`wasm32-unknown-unknown --features web`) builds must succeed.
- Keep `VaultControls { flows_in_dialog: true }` on `Security` (2-level modal stacking); do not delete `VaultSetup` or `FlowDialog`.
- No duplicate icons within the same interface (sidebar, Settings tabs, chat composer toolbar, static palette items).

## Review Focus

1. **Closing or switching Settings tabs during an in-flight save/vault request:** If a child dialog or async form is sending inside `SettingsDialog` and the user presses Escape, clicks Close, clicks another tab, or triggers a top-menu Settings section, the overlay must stay open on the active tab until the request settles so no failure is dropped. *(Pinned in Task 1 & Task 3 tests.)*
2. **Legacy bookmark & reload deep links (`/connections`, `/security`, `/gateway`, `/settings`, etc.):** Opening the app directly at any legacy settings URL must replace the URL with `/` and open `SettingsDialog` on the matching tab once navigable, without leaving a history loop on Back/Forward. *(Pinned in Task 1 & Task 3 tests.)*
3. **Chat composer state preservation across overlay open/close:** Typing an unsent draft in `/conversations/:id`, opening `Connection settings` or `Edit mode prompts` (or `Manage connections` from Conversation details), and closing the dialog must keep `/conversations/:id` mounted and preserve the unsent draft text without re-creating the conversation view. *(Pinned in Task 4 tests.)*
4. **Closed overlay streaming isolation:** Streamed tokens arriving every poll while `SettingsDialog` and `ModePromptsDialog` are mounted-but-closed must render zero overlay components. *(Pinned in Task 5 tests.)*
5. **Narrow-viewport (`390px` / `320px`) & light/dark WCAG AA readability of open `SettingsDialog` (with 7 tabs) and `ModePromptsDialog`:** All 7 tabs and dialog content must meet WCAG AA contrast in light and dark themes and produce zero horizontal viewport overflow at `390px` and `320px`. *(Pinned in Task 5 tests.)*

---

## File Structure

- **Create:** `crates/ui/src/overlays.rs` — `SettingsSection`, `Overlays`, `DialogBusy` (with RAII/hook busy guard), and `OverlayNavigation` history interceptor (replaces `appearance_navigation.rs` for both `Appearance` and legacy settings URLs).
- **Delete:** `crates/ui/src/appearance_navigation.rs` — subsumed by `crates/ui/src/overlays.rs`.
- **Modify:** `crates/ui/src/lib.rs` — swap `appearance_navigation` for `overlays`, call `overlays::use_navigation()`.
- **Modify:** `crates/ui/src/shell.rs` — wire `Overlays`, mount `SettingsDialog` and `ModePromptsDialog`, coordinate mutual exclusion across `palette`, `tasks`, `appearance`, `settings`, `mode_prompts`, and `conversation::Details`, update `can_open_palette`.
- **Modify:** `crates/ui/src/tasks.rs` — coordinate with `Overlays` so opening a task closes other shell overlays, and switching from `GetStarted` to a settings section closes `GetStarted` and opens `SettingsDialog(section)`.
- **Modify:** `crates/ui/src/settings/providers.rs`, `crates/ui/src/messengers.rs`, `crates/ui/src/joshua.rs`, `crates/ui/src/settings/tools.rs`, `crates/ui/src/pages.rs` (`Security`, `Gateway`), `crates/ui/src/settings/prompts.rs` — extract dialog-body content components (no nested `PageFrame`/`<h1>`), hook `DialogBusy` on child dialogs/in-flight saves, wire cross-section buttons (`Open Security`, `Discover models`, `Download a model`, `Change gateway`), and add `ModePromptsDialog` sharing `ModePromptsEditor` with `/agents`.
- **Modify:** `crates/ui/src/settings_hub.rs` — replace `SettingsArea` + `Settings` page with `SettingsDialog` (tabbed modal + `GeneralContent` + `DialogBusy` guard + inline `state.error`).
- **Modify:** `crates/ui/src/route.rs` — remove `#[layout(SettingsArea)]`, wire legacy settings routes to open `SettingsDialog` over `Route::Workspace {}`, remove Settings/Gateway from `Route::pages()` and `Route::brings_a_list()`.
- **Modify:** `crates/ui/src/menu.rs` & `crates/ui/src/menu/desktop.rs` — add `Settings` top-level menu (`Platform::Other`) / `Settings ▸` submenu (`Platform::Mac`), remove duplicate standalone `Appearance…` items, remove Settings/Gateway from `Go`, update `Now` / `allowed` / `changes_page`, expose `has_system_menu()`.
- **Modify:** `crates/ui/src/shell/sidebar.rs` — remove `Settings` link when `menu::has_system_menu()` is true (keep dialog trigger button fallback on web/TUI), convert `GatewayStatus` to a dialog trigger button opening `SettingsSection::Gateway`.
- **Modify:** `crates/ui/src/palette.rs` — add `Action::Settings(SettingsSection)` and `Action::ModePrompts`, update icons (`Sun`, `Upload`, `Star`, `Edit`), run overlays via `Overlays`.
- **Modify:** `crates/ui/src/conversation/composer.rs`, `crates/ui/src/conversation/composer/model_selector.rs`, `crates/ui/src/conversation/inspector.rs`, `crates/ui/src/pages.rs` (`Overview`), `crates/ui/src/welcome.rs`, `crates/ui/src/welcome/steps.rs`, `crates/ui/src/activity.rs`, `crates/ui/src/activity/describe.rs` — switch configuration links to overlay buttons and fix duplicate composer icons (`Link`, `Edit`).
- **Modify:** `crates/ui/assets/app.css` — only if needed, `.a206-`-scoped rule for wrapping/scrollable Settings tab strip inside `DialogSize::Lg`.
- **Modify:** `crates/ui/src/streaming_tests.rs`, `crates/ui/src/readable_tests.rs` — add closed-overlay streaming assertions, open-dialog WCAG AA readability checks, and narrow-window checks.

---

### Task 1: Overlay Coordinator, `DialogBusy` Lock & Legacy URL Interception

**Files:**
- Create: `crates/ui/src/overlays.rs`
- Delete: `crates/ui/src/appearance_navigation.rs`
- Modify: `crates/ui/src/lib.rs`
- Modify: `crates/ui/src/shell.rs`
- Modify: `crates/ui/src/tasks.rs`

**Interfaces:**
- Produces in `crates/ui/src/overlays.rs`:
  - `pub(crate) enum SettingsSection { General, Connections, Messengers, Joshua, Tools, Security, Gateway }` with `pub(crate) const ALL: [Self; 7]`, `pub(crate) fn id(self) -> &'static str`, `pub(crate) fn from_id(id: &str) -> Option<Self>`, `pub(crate) fn label(self) -> &'static str`, `pub(crate) fn icon(self) -> IconName`, `pub(crate) fn from_route(route: &Route) -> Option<Self>`.
  - `#[derive(Clone, Copy)] pub(crate) struct Overlays` (provided via context in `Shell` via `use_navigation()` / `Shell` setup) with methods:
    - `pub(crate) fn listener() -> Option<Self>`
    - `pub(crate) fn settings(self) -> Option<SettingsSection>`
    - `pub(crate) fn mode_prompts(self) -> bool`
    - `pub(crate) fn appearance(self) -> bool`
    - `pub(crate) fn any_modal_open(self) -> bool`
    - `pub(crate) fn open_settings(self, section: SettingsSection)` (respects `DialogBusy`; closes `palette`, `appearance`, `mode_prompts`, `tasks`, `conversation::Details`)
    - `pub(crate) fn open_mode_prompts(self)` (respects `DialogBusy`; closes other overlays)
    - `pub(crate) fn open_appearance(self)` (respects `DialogBusy`; closes other overlays)
    - `pub(crate) fn open_task(self, task: crate::tasks::Task)` (respects `DialogBusy`; closes other overlays)
    - `pub(crate) fn close_settings(self)` (no-op while `DialogBusy::is_busy()`)
    - `pub(crate) fn close_mode_prompts(self)`
    - `pub(crate) fn close_appearance(self)`
    - `pub(crate) fn close_all(self)` (used on `setup` / `sign_in` gate or history navigation)
    - `pub(crate) fn settings_busy(self) -> bool`
  - `#[derive(Clone, Copy)] pub(crate) struct DialogBusy(Signal<usize>)` with `pub(crate) fn use_guard(active: bool)` (increments on `true`, decrements on `false` and `use_drop`), `pub(crate) fn is_busy(self) -> bool`.
  - `pub(crate) fn use_navigation()` and `pub(crate) fn use_open_pending(navigable: bool)` (intercepts `Route::Appearance {}` and all 7 `SettingsSection::from_route` paths on initial load, `push`, and `replace`, preserving browser Back/Forward without loops).

- [ ] **Step 1: Write unit tests in `crates/ui/src/overlays.rs`**

Add `#[cfg(test)] mod tests` testing:
1. `settings_sections_have_unique_ids_labels_and_icons`: every `SettingsSection::ALL` item round-trips `id()` / `from_id()`, maps cleanly from its `Route`, and has pairwise-distinct `IconName`s (`Settings`, `Link`, `Send`, `Terminal`, `GitBranch`, `Lock`, `Globe`).
2. `legacy_settings_and_appearance_urls_intercept_without_history_loops`: using a `MemoryHistory` wrapped by `OverlayNavigation`, initial load of `/connections` replaces history to `/` and queues `Pending::Settings(Connections)`; in-app `push("/security")` sets `settings` to `Some(Security)` without mutating underlying history; `go_back()` closes open overlays.
3. `busy_lock_blocks_close_and_tab_switch_until_released`: with `DialogBusy` count `> 0`, `open_settings(Security)` and `close_settings()` leave the active section unchanged; once decremented to `0`, both succeed.
4. `opening_one_overlay_closes_others`: opening `ModePrompts` closes `Settings`, opening `Appearance` closes `ModePrompts`, opening `Task::Import` closes `Appearance`.

- [ ] **Step 2: Implement `crates/ui/src/overlays.rs` and update `lib.rs`, `shell.rs`, `tasks.rs`**

- Create `crates/ui/src/overlays.rs` implementing `SettingsSection`, `DialogBusy`, `Overlays`, and `OverlayNavigation` (porting the `ReactiveContext` host-navigation listener from `appearance_navigation.rs`).
- Delete `crates/ui/src/appearance_navigation.rs` and update `crates/ui/src/lib.rs` to use `mod overlays;` and `overlays::use_navigation()`.
- Update `crates/ui/src/shell.rs` so `Shell` provides `Overlays`, wires `palette::Open`, `tasks::Tasks`, `conversation::Details`, and `state.appearance` into `Overlays`, closes all overlays when `gated` (`setup || sign_in`) or when `route` changes, and updates `can_open_palette` to block `Ctrl+K` whenever any shell modal (`appearance`, `settings`, `mode_prompts`, `tasks`) is open.
- Keep existing `settings::appearance::appearance_tests` passing by adapting its imports from `appearance_navigation` to `overlays`.

- [ ] **Step 3: Run tests to verify Task 1 passes**

Run: `cargo test -p a206-ui --lib -- overlays appearance_tests palette_shortcut_tests`
Expected: PASS (0 failures).

- [ ] **Step 4: Commit**

```bash
git add crates/ui/src/overlays.rs crates/ui/src/lib.rs crates/ui/src/shell.rs crates/ui/src/tasks.rs crates/ui/src/settings/appearance.rs
git rm crates/ui/src/appearance_navigation.rs
git commit -m "Add shell Overlays coordinator, DialogBusy lock, and legacy URL interception"
```

---

### Task 2: Modal-Ready Content Components for Settings Sections & Mode Prompts

**Files:**
- Modify: `crates/ui/src/settings/providers.rs`
- Modify: `crates/ui/src/messengers.rs`
- Modify: `crates/ui/src/joshua.rs`
- Modify: `crates/ui/src/settings/tools.rs`
- Modify: `crates/ui/src/pages.rs`
- Modify: `crates/ui/src/settings/prompts.rs`

**Interfaces:**
- Consumes: `crate::overlays::{DialogBusy, Overlays, SettingsSection}` from Task 1.
- Produces:
  - `crates/ui/src/settings/providers.rs`: `pub(crate) fn ProvidersContent() -> Element`
  - `crates/ui/src/messengers.rs`: `pub(crate) fn MessengersContent() -> Element`
  - `crates/ui/src/joshua.rs`: `pub(crate) fn JoshuaContent() -> Element`
  - `crates/ui/src/settings/tools.rs`: `pub(crate) fn ToolsContent() -> Element`
  - `crates/ui/src/pages.rs`: `pub(crate) fn SecurityContent() -> Element`, `pub(crate) fn GatewayContent() -> Element`
  - `crates/ui/src/settings/prompts.rs`: `pub(crate) fn ModePromptsEditor() -> Element`, `pub(crate) fn ModePromptsDialog() -> Element`

- [ ] **Step 1: Write failing tests for modal content components & `ModePromptsDialog`**

- In `crates/ui/src/settings/prompts.rs`: add `mode_prompts_dialog_stays_mounted_when_closed_and_edits_when_open` testing that `ModePromptsDialog` mounted with `open: false` contains `Mode prompts</h2>` and zero `Save prompt` buttons, and once opened via `Overlays::open_mode_prompts()` renders all 5 `Mode::ALL` disclosures and closes cleanly.
- In `crates/ui/src/settings/tools.rs` and `crates/ui/src/messengers.rs`: verify `ToolsContent` and `MessengersContent` render **zero** `<h1>` tags while preserving their lists and `Add …` dialog buttons.
- In `crates/ui/src/joshua.rs`: verify `JoshuaContent` has no `<h1>`, and clicking `Discover models` switches `Overlays` to `SettingsSection::Connections` (instead of pushing `/connections`).

- [ ] **Step 2: Implement modal-ready content components & `ModePromptsDialog`**

- **`ProvidersContent`** (`crates/ui/src/settings/providers.rs`): move body out of `PageFrame` into `Stack` containing the `Model providers`, `Web search`, and `Coding-agent backends` `PageSection`s plus child dialogs (`NewConnection`, `Library`, `AddSearchService`). Call `DialogBusy::use_guard(opened().is_some() || editing().is_some())` so closing or switching tabs is blocked while a child editor/dialog is active. Also fix `ProviderCard`'s `CardHeader` to wrap `CardTitle` + `CardSubtitle` in `CardHeading`.
- **`MessengersContent`** (`crates/ui/src/messengers.rs`): wrap inside `PageSection` (title `"Messengers"`, note, action `"Add messenger"`), render empty state + `MessengerCard` list + `AddMessenger`, call `DialogBusy::use_guard(adding())`. Fix `MessengerCard`'s `CardHeader` to use `CardHeading`.
- **`JoshuaContent`** (`crates/ui/src/joshua.rs`): render `Stack` with the `Managed process` card, action buttons (`Download a model` closes overlays + navigates to `Route::Downloads {}`; `Discover models` calls `Overlays::open_settings(SettingsSection::Connections)`), disclosure, and `StartDialog`. Call `DialogBusy::use_guard(starting())`.
- **`ToolsContent`** (`crates/ui/src/settings/tools.rs`): render `Stack` with `ProgramDirectories`, `GitCredentials`, and add dialogs; call `DialogBusy::use_guard(adding().is_some())`.
- **`SecurityContent` & `GatewayContent`** (`crates/ui/src/pages.rs`):
  - `SecurityContent`: render `Stack` with the 3 security summary cards, `VaultControls { flows_in_dialog: true }`, a compact card/button to jump to the `Gateway` tab (`Overlays::open_settings(SettingsSection::Gateway)` — omitting duplicate `GatewayControls`), and the `Other credential operations` `Alert`.
  - `GatewayContent`: render `Stack` with `GatewayControls`, `Connection details` card (`Change gateway` closes overlays and sets `state.setup.set(true)`), `HealthChecks`, `Security setup` card (`Open Security` calls `Overlays::open_settings(SettingsSection::Security)`), and `Shared service` `Alert`.
  - Hook `DialogBusy` inside `VaultSection` when any vault step-up/setup flow dialog is open or an async broker request is busy (in `crates/ui/src/vault/view.rs` if needed — check `busy()` / `flow()` signals).
- **`ModePromptsEditor` & `ModePromptsDialog`** (`crates/ui/src/settings/prompts.rs`):
  - Extract `ModePromptsEditor()` rendering the `Stack` of `PromptEditor` disclosures for `Mode::ALL`; reuse it in `Prompts`'s `modes` `TabPanel`.
  - Implement `ModePromptsDialog()`: reads `Overlays::mode_prompts()`, keeps `Dialog { open, size: DialogSize::Lg, scrollable: true, title: rsx! { "Mode prompts" }, close_label: name!("Close mode prompts"), footer: open.then(...), ... }` mounted while closed, renders `state.error` `ErrorNotice` + `ModePromptsEditor {}` only when `open`.

- [ ] **Step 3: Run tests to verify Task 2 passes**

Run: `cargo test -p a206-ui --lib -- prompts tools messengers joshua`
Expected: PASS (0 failures).

- [ ] **Step 4: Commit**

```bash
git add crates/ui/src/settings/providers.rs crates/ui/src/messengers.rs crates/ui/src/joshua.rs crates/ui/src/settings/tools.rs crates/ui/src/pages.rs crates/ui/src/settings/prompts.rs crates/ui/src/vault/view.rs
git commit -m "Extract modal-ready settings section contents and add ModePromptsDialog"
```

---

### Task 3: Tabbed `SettingsDialog`, Shell Mounting & Legacy Route Updates

**Files:**
- Modify: `crates/ui/src/settings_hub.rs`
- Modify: `crates/ui/src/shell.rs`
- Modify: `crates/ui/src/route.rs`
- Modify: `crates/ui/assets/app.css` (only if needed for `.a206-settings-tabs` wrapping/scrolling)

**Interfaces:**
- Consumes: `Overlays`, `DialogBusy`, `SettingsSection` (Task 1), and all 6 section content components + `ModePromptsDialog` (Task 2).
- Produces:
  - `crates/ui/src/settings_hub.rs`: `pub(crate) fn SettingsDialog() -> Element`
  - `crates/ui/src/route.rs`: removes `SettingsArea` layout, routes `/settings`, `/connections`, `/messengers`, `/joshua`, `/settings/tools`, `/settings/security`, and `/gateway` via `OpenSettings { section }` (same fallback pattern as `Appearance` / `OpenOver`), updates `Route::pages()` to return only `Route::navigation()`, updates `Route::brings_a_list()` to Chat area only.

- [ ] **Step 1: Write failing tests in `crates/ui/src/settings_hub.rs` and `crates/ui/src/route.rs`**

- In `crates/ui/src/settings_hub.rs`:
  1. `settings_dialog_stays_mounted_when_closed_and_switches_tabs_when_open`: verifies closed `SettingsDialog` renders `Settings</h2>` with no tab panels or section content; opening `SettingsSection::Connections` renders `Model providers` with zero `<h1>`; switching to `Security` renders `Vault` controls; clicking `Open Security` from `Gateway` switches to `Security`; closing drops body content while keeping `<dialog>` mounted.
  2. `settings_dialog_surfaces_gateway_errors_inside_modal`: setting `state.error` while `SettingsDialog` is open displays `ErrorNotice` inside `<dialog>...</dialog>`.
  3. `settings_dialog_blocks_close_and_tab_switch_while_busy`: when `DialogBusy` is active, clicking another tab or Close keeps the current tab open until released.
- In `crates/ui/src/route.rs`:
  1. Update `settings_pages_exclude_the_appearance_dialog_and_cover_every_section` -> `pages_list_only_workspace_pages_not_modal_settings` asserting `Route::pages()` contains all `Route::navigation()` items and excludes `Settings`, `Providers`, `Messengers`, `Joshua`, `Tools`, `Security`, `Gateway`, `Appearance`, `Welcome`, `Imports`.
  2. Add `legacy_settings_urls_open_settings_dialog_over_workspace`: visiting `/connections`, `/security`, or `/gateway` replaces history to `/` and opens `SettingsDialog` on the matching tab.

- [ ] **Step 2: Implement `SettingsDialog`, mount in `Shell`, and update `Route`**

- Rewrite `crates/ui/src/settings_hub.rs`:
  - `SettingsDialog()`: reads `Overlays::settings()`, `let open = active.is_some();`, renders `Dialog { open, onclose: move |_| overlays.close_settings(), title: rsx! { "Settings" }, size: DialogSize::Lg, scrollable: true, close_label: name!("Close settings"), footer: open.then(|| rsx! { Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(!overlays.settings_busy()), onclick: move |_| overlays.close_settings(), "Done" } }), ... }`.
  - When `let Some(section) = active`: render `ErrorNotice` if `state.error` is set, then controlled `Tabs` (`label: name!("Settings sections")`, `value` = `Some(section.id().to_owned())`, `onchange` calls `overlays.open_settings(SettingsSection::from_id(&id))`), with each `Tab` showing `Cluster { tag: HtmlTag::Span, inline: true, gap: ClusterGap::S1, Icon { name: s.icon(), size: IconSize::Sm } "{s.label()}" }` and `TabPanel` (not `keep_mounted`) dispatching to `GeneralContent`, `ProvidersContent`, `MessengersContent`, `JoshuaContent`, `ToolsContent`, `SecurityContent`, `GatewayContent`.
  - `GeneralContent`: `GridAuto` of `Shortcut` cards for:
    - `Appearance` (`IconName::Sun`) → `overlays.open_appearance()`
    - `Mode prompts` (`IconName::Edit`) → `overlays.open_mode_prompts()`
    - `Get started` (`IconName::Star`) → `overlays.open_task(Task::GetStarted)`
    - `Import` (`IconName::Upload`) → `overlays.open_task(Task::Import)`
- Update `crates/ui/src/shell.rs`: mount `settings_hub::SettingsDialog {}` and `settings::ModePromptsDialog {}` beside `AppearanceDialog` when `navigable`.
- Update `crates/ui/src/route.rs`: remove `#[layout(SettingsArea)]` and `Route::is_settings()`; map `/settings`, `/connections`, `/messengers`, `/joshua`, `/settings/tools`, `/settings/security`, `/gateway` to lightweight fallback components that open `Overlays::open_settings(section)` and `navigator.replace(Route::Workspace {})`. Update existing `route::tests` that previously tested `/settings` and `/connections` as pages (e.g., `the_main_menu_is_its_rail_beside_a_list_and_each_width_is_remembered`, `pages_have_a_header_without_back_or_forward_buttons`, `the_settings_area_lists_its_pages_beside_the_one_open`).

- [ ] **Step 3: Run tests to verify Task 3 passes**

Run: `cargo test -p a206-ui --lib -- settings_hub route`
Expected: PASS (0 failures).

- [ ] **Step 4: Commit**

```bash
git add crates/ui/src/settings_hub.rs crates/ui/src/shell.rs crates/ui/src/route.rs crates/ui/assets/app.css
git commit -m "Replace Settings area pages with tabbed SettingsDialog and legacy URL redirects"
```

---

### Task 4: Top Menu Bar, Sidebar, Command Palette, Chat/In-App Triggers & Unique Icons

**Files:**
- Modify: `crates/ui/src/menu.rs`
- Modify: `crates/ui/src/menu/desktop.rs`
- Modify: `crates/ui/src/shell/sidebar.rs`
- Modify: `crates/ui/src/palette.rs`
- Modify: `crates/ui/src/conversation/composer.rs`
- Modify: `crates/ui/src/conversation/composer/model_selector.rs`
- Modify: `crates/ui/src/conversation/inspector.rs`
- Modify: `crates/ui/src/pages.rs`
- Modify: `crates/ui/src/welcome.rs` & `crates/ui/src/welcome/steps.rs`
- Modify: `crates/ui/src/activity.rs` & `crates/ui/src/activity/describe.rs`

**Interfaces:**
- Consumes: `Overlays`, `SettingsSection` (Task 1), `SettingsDialog` (Task 3), `ModePromptsDialog` (Task 2).
- Produces:
  - `crates/ui/src/palette.rs`: `Action::Settings(SettingsSection)`, `Action::ModePrompts`.
  - `crates/ui/src/menu.rs`: `pub(crate) fn has_system_menu() -> bool`; updated `bar(Platform)` with top-level `Settings` menu (`Platform::Other`) and `Settings ▸` submenu in App menu (`Platform::Mac`), no duplicate `Appearance…`, `Go` containing only `Route::navigation()`, updated `Now { setup, modal_open, settings_open, settings_busy, ready }`.

- [ ] **Step 1: Write failing tests for menu bar, sidebar, palette, and chat composer state preservation**

- In `crates/ui/src/menu.rs`:
  - Update `the_first_menu_follows_the_platform`: assert `Platform::Other` top-level titles are `["File", "Edit", "View", "Go", "Settings", "Help"]`; assert `Platform::Mac` App menu contains `Settings…` and `Settings` submenu, and `Appearance…` appears **exactly once** across the entire menu bar on both platforms.
  - Update `every_place_the_sidebar_leads_is_in_the_menus`: assert `Go` holds every `Route::navigation()` page and no `Settings` submenu; assert every `SettingsSection::ALL` item and `Action::ModePrompts` are in the menu bar and have `changes_page(&home) == false`.
  - Update `items_wait_while_setup_or_a_task_holds_the_window`: assert that when `settings_open: true, settings_busy: false`, `Action::Settings(_)` is allowed while `Go` / `NewConversation` / `Palette` are blocked; when `settings_busy: true`, `Action::Settings(_)` is also blocked.
- In `crates/ui/src/palette.rs`:
  - Update `every_page_and_conversation_is_offered_except_where_you_are`: assert `SettingsSection::ALL` and `ModePrompts` are offered as `Action::Settings(_)` / `Action::ModePrompts` (not `Action::Open(Route::...)`) and verify `Appearance` uses `IconName::Sun`, `Import settings` uses `IconName::Upload`, `Get started` uses `IconName::Star`, `Mode prompts` uses `IconName::Edit`.
- In `crates/ui/src/route.rs` (or `crates/ui/src/conversation/composer.rs`):
  - Add `chat_composer_settings_buttons_open_dialogs_without_leaving_chat_or_losing_draft`: mount `/conversations/:id` via `Live::app`, type a draft into the composer, click `Connection settings` (`aria-label="Connection settings"`), assert `Model providers` opens inside `<dialog>` and URL stays `/conversations/:id`; close it, assert draft text is untouched; click `Edit mode prompts` (`aria-label="Edit mode prompts"`), assert `Mode prompts` dialog opens and closing it preserves the draft.
  - Add `sidebar_gateway_button_opens_settings_gateway_dialog_without_navigating`: clicking the sidebar Gateway status button opens `SettingsDialog(Gateway)` over the current route.

- [ ] **Step 2: Update `menu.rs`, `menu/desktop.rs`, `sidebar.rs`, `palette.rs`, and all in-app triggers**

- **`menu.rs` & `menu/desktop.rs`**:
  - Add `pub(crate) fn has_system_menu() -> bool` (`#[cfg(feature = "desktop")] { desktop::in_window() }`, `#[cfg(not(feature = "desktop"))] { false }`).
  - Build `settings_items()` with `General`, `Separator`, `Connections`, `Messengers`, `Joshua`, `Separator`, `Commands & git`, `Security`, `Gateway`, `Separator`, `Mode Prompts…`, `Appearance…`.
  - On `Platform::Mac`: App menu has `About`, `Separator`, `Settings… (Cmd+,)`, `Submenu("Settings", settings_items())`, `Separator`, `Services`, `Separator`, `Hide`, `HideOthers`, `ShowAll`, `Separator`, `Quit`. Remove old standalone `Appearance…`.
  - On `Platform::Other`: `File` keeps `Settings… (Ctrl+,)`, `View` drops standalone `Appearance…`, add top-level `Settings` menu with `settings_items()` between `Go` and `Help`.
  - `go()` lists only `Route::navigation()` sections (no `Settings` submenu).
  - Update `Now`, `Command::allowed`, `Command::id`, `Command::changes_page`, and `desktop::run` to read `Overlays` state (`modal_open`, `settings_open`, `settings_busy`).
- **`sidebar.rs`**:
  - Show `Settings` dialog button (`Button` with `aria_haspopup: "dialog"`, `IconName::Settings`, calling `overlays.open_settings(SettingsSection::General)` and `dismiss(())`) in `NavFooter` **only** when `!crate::menu::has_system_menu()`.
  - Change `GatewayStatus` from `LinkButton` to `Button` (`aria_haspopup: "dialog"`, `onclick` calls `dismiss(())` and `overlays.open_settings(SettingsSection::Gateway)`), highlighting as `ButtonVariant::Secondary` when `overlays.settings() == Some(SettingsSection::Gateway)`.
- **`palette.rs`**:
  - Add `Action::Settings(SettingsSection)` and `Action::ModePrompts`.
  - Emit entries for each `SettingsSection::ALL` under `"Settings"`, plus `Mode prompts` (`IconName::Edit`), `Appearance` (`IconName::Sun`), `Get started` (`IconName::Star`), and `Import settings` (`IconName::Upload`).
  - Route `Action::Settings`, `Action::ModePrompts`, `Action::Appearance`, and `Action::Task` through `Overlays`.
- **In-app triggers & composer icon fixes**:
  - `crates/ui/src/conversation/composer.rs`: replace `LinkButton { href: Route::Prompts ... IconName::Settings }` with `IconButton { icon: IconName::Edit, label: name!("Edit mode prompts"), title: "Edit mode prompts", aria_haspopup: "dialog", size: ButtonSize::Sm, variant: ButtonVariant::Ghost, onclick: move |_| overlays.open_mode_prompts() }`.
  - `crates/ui/src/conversation/composer/model_selector.rs`: change `Connection settings` `IconButton` icon from `IconName::Settings` to `IconName::Link`, add `aria_haspopup: "dialog"`, and `onclick` calling `overlays.open_settings(SettingsSection::Connections)`.
  - `crates/ui/src/conversation/inspector.rs`: change `Manage connections` from `LinkButton` to `Button` (`aria_haspopup: "dialog"`) calling `overlays.open_settings(SettingsSection::Connections)` (which automatically closes `conversation::Details` via `Overlays`).
  - `crates/ui/src/pages.rs` (`Overview`): make `Glance` accept a target (`Route` or `SettingsSection`) so `Connections` opens `SettingsDialog(SettingsSection::Connections)` via a `Button` (`aria_haspopup: "dialog"`).
  - `crates/ui/src/welcome.rs` & `crates/ui/src/welcome/steps.rs`: support step target `Target::Page(Route)` or `Target::Settings(SettingsSection)` so `Gateway`, `Connections`, and `Messengers` steps open `SettingsDialog(section)` directly (closing `GetStartedDialog`), while `Agents`, `Projects`, and `Extensions` navigate to their routes.
  - `crates/ui/src/activity.rs` & `crates/ui/src/activity/describe.rs`: support entry target `Link::Page(Route)` or `Link::Settings(SettingsSection)` so `Connections`, `Messengers`, and `Gateway` activity rows open `SettingsDialog(section)` via `ListAction::Button` instead of pushing legacy routes.

- [ ] **Step 3: Run tests to verify Task 4 passes**

Run: `cargo test -p a206-ui --lib -- menu palette route composer welcome activity`
Expected: PASS (0 failures).

- [ ] **Step 4: Commit**

```bash
git add crates/ui/src/menu.rs crates/ui/src/menu/desktop.rs crates/ui/src/shell/sidebar.rs crates/ui/src/palette.rs crates/ui/src/conversation/composer.rs crates/ui/src/conversation/composer/model_selector.rs crates/ui/src/conversation/inspector.rs crates/ui/src/pages.rs crates/ui/src/welcome.rs crates/ui/src/welcome/steps.rs crates/ui/src/activity.rs crates/ui/src/activity/describe.rs
git commit -m "Wire top menus, sidebar, palette, and chat triggers to settings dialogs with unique icons"
```

---

### Task 5: Unique-Icon Invariants, Streaming Isolation, Readability & Narrow-Viewport Verification

**Files:**
- Modify: `crates/ui/src/streaming_tests.rs`
- Modify: `crates/ui/src/readable_tests.rs`
- Modify: `crates/ui/src/palette.rs` (unique icon test)
- Modify: `crates/ui/src/route.rs` (unique sidebar & composer icon tests)

**Interfaces:**
- Consumes: `Overlays`, `SettingsSection` (Task 1), `SettingsDialog`, `ModePromptsDialog` (Tasks 2–3), updated `palette::entries` & `Route::navigation` (Task 4).

- [ ] **Step 1: Add unique-icon invariant tests**

- In `crates/ui/src/route.rs`: add `sidebar_navigation_uses_unique_icons` asserting all `Route::navigation()` items have distinct `IconName` values.
- In `crates/ui/src/conversation/composer.rs`: add `composer_toolbar_controls_use_unique_icons` asserting rendered composer controls (attach, refresh, connection settings, edit mode prompts, resume/pause/steer/send) have distinct icons (`Link` and `Edit`, never duplicate `Settings`).
- In `crates/ui/src/palette.rs`: add `static_palette_entries_have_no_duplicate_icons_within_actions_and_settings` asserting all `Settings` entries and static `Actions` entries have distinct icons (`Sun`, `Upload`, `Star`, `Edit`, etc.).

- [ ] **Step 2: Add streaming isolation assertions in `crates/ui/src/streaming_tests.rs`**

- Extend `a_reply_streaming_into_the_open_conversation_renders_its_message_alone`'s `around` list with `"SettingsDialog"`, `"ModePromptsDialog"`, `"AppearanceDialog"`, `"TaskDialog"`, `"GeneralContent"`, `"ProvidersContent"`, `"ModePromptsEditor"` so any regression where closed overlays read `State::data` fails immediately.

- [ ] **Step 3: Update `crates/ui/src/readable_tests.rs` for open Settings & Mode Prompts dialogs**

- Update `page_paths()` to remove legacy redirect-only settings routes (or keep testing them via explicit open-dialog captures so `every_page_is_readable_in_light_and_dark` checks actual rendered `SettingsDialog` tabs—`General`, `Connections`, `Messengers`, `Joshua`, `Tools`, `Security`, `Gateway`—and `ModePromptsDialog` in both light and dark themes!).
- Add `SettingsDialog` (open on `Connections` and `Security`) and `ModePromptsDialog` to `pages_stay_usable_in_a_narrow_window` (390×844 and 320×700) to guarantee zero horizontal overflow and readable controls.

- [ ] **Step 4: Run full workspace verification & visual screenshot check**

Run:
1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test -p a206-ui -- --skip readable_tests`
4. `cargo test -p agent206`
5. `cargo check -p agent206 --features tui --locked`
6. `cargo check -p agent206 --no-default-features --features web --target wasm32-unknown-unknown --locked`
7. Capture `SettingsDialog` (light & dark, desktop & 390px narrow) and `ModePromptsDialog` via `capture_every_page` + headless Chromium (`fcReadableText` WCAG AA = 0 failures, narrow `scrollWidth <= innerWidth`), and visually inspect rendered screenshots.

Expected: All checks PASS with 0 warnings and 0 contrast/overflow failures.

- [ ] **Step 5: Commit**

```bash
git add crates/ui/src/streaming_tests.rs crates/ui/src/readable_tests.rs crates/ui/src/palette.rs crates/ui/src/route.rs crates/ui/src/conversation/composer.rs
git commit -m "Add unique-icon, streaming-isolation, and readability tests for settings dialogs"
```
