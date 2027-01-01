# Desktop-Native UX & Design-Intent Contract

**Desktop is the primary control surface** (`AGENTS.md`). `agent206 desktop`
opens the GPUI app (section 6). The web and terminal clients, and the earlier
desktop app (`agent206 desktop --webview`), share one `fc-dioxus` + `future-css`
UI (sections 1 to 5). Shared web technology must not produce a "webpage wrapped
in a window" feel.

This document defines the concrete, testable invariants that distinguish a
native-feeling desktop workstation from a web page, and maps every invariant to
the automated gate that enforces it.

---

## 1. Fixed workstation shell, not a scrolling webpage

- **Fixed viewport chrome:** The desktop window occupies a fixed `100dvh` frame
  with zero horizontal or vertical document scrollbars (`scrollWidth <=
  innerWidth`, `scrollHeight <= innerHeight`). Navigation rail, conversation
  list, transcript, and side panes scroll independently inside their own bounds.
- **Resizable panes:** Multi-column views use accessible resizable splitters
  with keyboard support and remembered widths.
- **Secondary native windows:** On desktop, Settings, Pairing, Gateway Setup,
  and multi-step editors open as native OS windows (`.a206-native-window`,
  fixed `100dvh`, internally scrollable body, anchored footer). On web, they
  render as fit-to-content modal `<dialog>`s without horizontal clipping.

## 2. Instant paint & zero FOUC

- **Inline desktop stylesheets:** Live desktop windows (primary and secondary)
  inline `future-css` (`Stylesheets::Inline`) and `app.css` directly into the
  initial HTML document so WebKitGTK / WKWebView paints styled chrome on frame
  zero without waiting on async `<link>` fetches.
- **Immediate action feedback:** User actions (Start/Stop engine, Save config,
  Refresh models, Load/Unload) immediately refresh the snapshot upon command
  completion instead of making the user stare at stale state until the next
  2-second poll tick.
- **Non-competing typing & isolated streaming:** Keystrokes never compete with
  a render (`typing_tests.rs`, `LateHost`), and streamed tokens re-render only
  the active message transcript (`streaming_tests.rs`).

## 3. Subtle, honest theme surface hierarchy

- **Real tokens only:** Every custom property referenced in
  `crates/ui/assets/app.css` must exist in the pinned `future-css` stylesheets,
  and raw hex/rgb/hsl colors are forbidden.
- **Visible but tasteful theming:** Selecting a design and palette must visibly
  tint workspace chrome (top feature accent ribbon, sidebar, pane headers,
  composer focus halo, active navigation selection, message accents) rather than
  changing only primary buttons.
- **Universal readability:** Every route and dialog must pass WCAG AA contrast
  across all 21 `future-css` designs in light, dark, and high-contrast modes,
  and respect `forced-colors: active` and `prefers-reduced-motion`.

## 4. State honesty & flow completion

- **Zero dead-end setup flows:** Every creation wizard leaves the configured
  resource ready to use by default (e.g. Joshua **Add instance** defaults to
  **Save and start**; post-install offers a primary **Start engine** action).
- **Honest status badges:** A status badge reflects live runtime state, never
  merely saved config (e.g. a configured Joshua provider shows
  `Provider linked (stopped)` while stopped and `Provider active` only while
  running).
- **Actionable empty and error states:** When a model list or provider cannot
  be reached, the control explains *why* (e.g. `"Local Joshua is stopped · Start
  it in Settings → Joshua"`) and links directly to the screen that fixes it.

## 5. Workstation density & functional copy

- **Compact, scannable density:** Prefer compact desktop toolbars, inline
  controls, `DescriptionList` metadata rows, and concise badges over marketing
  hero banners, card-inside-card nesting, or decorative prose.
- **Keyboard-first ergonomics:** Global command palette (`Ctrl+K` / `⌘K`),
  composer slash commands with `Tab` completion, `Esc` dismissal with focus
  restoration, and full keyboard access to splitters and selects.

---

## Automated enforcement matrix

| Design invariant | Automated gate | Where it runs |
| --- | --- | --- |
| Only `fc-dioxus` wrappers & `.a206-*` CSS scope; no `value:` on raw inputs | `crates/ui/tests/toolkit_rules.rs` | Every `cargo test --workspace` |
| Every `var(--fc-*)` token exists in shipped `future-css`; no hardcoded colors; fixed `100dvh` native window frame | `crates/ui/tests/desktop_design_rules.rs` | Every `cargo test --workspace` |
| Typing latency & caret preservation under desktop `LateHost` timing | `crates/ui/src/conversation/typing_tests.rs` | Every `cargo test --workspace` |
| Streamed reply isolates re-renders to the active transcript | `crates/ui/src/streaming_tests.rs` | Every `cargo test --workspace` |
| WCAG AA contrast across all 21 designs, light/dark, narrow windows | `crates/ui/src/readable_tests.rs` | macOS CI + local Chrome (`CHROME_PATH`) |
| Desktop `1280x900` fixed viewport (no document scroll), dialog fit, PNG screenshot capture (`A206_SCREENSHOT_DIR`) | `readable_tests::desktop_layout_and_dialog_fit_invariants` | macOS CI + local Chrome |
| Real-binary Joshua setup → dirty env → model discovery → chat & lifecycle persistence | `crates/app/tests/scenarios.rs` | macOS + Linux CI (`--test scenarios`) |
| Real desktop WebKitGTK/WKWebView frame-0 FOUC capture & opt-in vision rubric | Planned Phase 3 (`docs/verification-factory.md`) | Dedicated desktop QA runner |

---

## 6. GPUI Native Desktop Contract (`crates/desktop`)

GPUI draws the primary desktop control surface (`agent206 desktop`, or `agent206`
alone). Every user-specified desktop invariant below is binding and MUST NOT drift
across refactors or new pages:

- **It opens, or says why not:** Without a screen, or when the window cannot be
  drawn, the command ends with an error and the reason, on every platform,
  instead of running on unseen. An environment whose window ended before it was
  shown is not reported as opened.
  `--webview` opens the earlier app, in a window and for an environment.
- **Native window chrome, quit shortcut, and taskbar icon:** The main window
  uses a movable titlebar displaying Agent 206's title and brand mark, standard
  minimize/maximize/close controls, and platform quit keybindings (`ctrl-q` on
  Linux/Windows, `cmd-q` on macOS). On Linux, `window_options` provides a
  128×128 RGBA `_NET_WM_ICON` for X11 and `run()` installs user-local hicolor
  icons plus `agent206.desktop` (`StartupWMClass=agent206`) for Wayland without
  ever overwriting an existing `.desktop` file.
- **Manual-toggle, default-open sidebar:** The navigation sidebar starts open
  across pages and changes width only when the user folds it with the toggle
  button (or its menu entry and shortcut) or moves its edge; navigating to Chat
  or another page must never unexpectedly collapse it.
- **Columns as wide as the user wants them:** The edges of the sidebar and of
  the Chat, Agents, Memory, Files and Settings lists move by mouse, or with the
  arrow keys, Home and End once focused; a double-click or Enter puts the first
  width back. Each keeps its own width across restarts, and the page keeps its
  room down to the 720 px minimum window.
- **One search, one menu:** `Ctrl+K` / `⌘K` or the title bar's Search finds
  pages, conversations, what was said in them and every action that applies
  now. The macOS menu bar, and the title bar's Menu button elsewhere, hold every
  page of the sidebar and every such action with its shortcut. Neither lists
  what cannot be done.
- **Slash commands and files in the message box:** `/` lists the commands that
  apply and then what one can take (modes, models, efforts), `@` the project's
  files. The arrows choose, `Tab` completes, `Enter` runs, `Esc` closes the
  list. A command that cannot run says why and stays in the box; a word that is
  no command is sent as written.
- **Every dialog by keyboard (`GW-013`–`GW-016`):** A dialog starts in its first
  field, or on its default action when it has none; a question starts on the
  answer that does nothing. `Enter` runs the default action except in a
  multi-line field, `Esc` cancels except while a form is being saved, and the
  focus returns to the control that opened it. A click beside a dialog closes
  only the search, so nothing typed is lost to one. Dialogs open only through
  `dialogs::open`.
- **Opt-in CUDA and portable local Joshua inference:** Default desktop/CLI
  builds MUST NOT require `nvcc`/CUDA on machines without a CUDA toolkit
  (`cuda` is opt-in). Local Joshua non-cache MoE architectures (`qwen4exp`,
  `qwen*moe`, `deepseek2`, etc.) align `expert_device` to CPU whenever
  `dense_device` resolves to CPU.
- **Verified coding-agent setup, native pickers, and in-app sign-in:** Coding
  agent presets MUST NOT pre-fill non-existent guessed paths or display
  unacceptable placeholder-only defaults; local file/folder paths use native
  dialogs and are verified both in the form and in `SaveSettings` (skipping
  unchanged existing backends so uninstalled binaries never block unrelated
  settings edits). ACP coding-agent rows offer a direct one-click in-app
  **Sign in** flow backed by the sandboxed gateway PTY session, with a
  selectable, copyable CLI fallback.
- **Selectable and copyable errors & commands:** Every error problem box
  (`ui::problem`), top workspace error banner (`Workspace::banner`), and
  terminal/command dialog (`terminal::show`) MUST render selectable text and a
  one-click Copy button.
- **Source-organized Model Browser & resilient downloads:** The Models page
  organizes sources on a left rail (Hugging Face, OpenFace BitTorrent P2P
  mirrors, and future sources), collapses multi-chunk split GGUFs into one
  logical download with expandable shard details, and provides Pause/Resume/Cancel
  controls. Against older running gateways, Hugging Face search, file listing,
  and single-file downloads use the established Hub commands while newer
  commands (OpenFace, multi-part downloads, Pause/Resume) display restart
  guidance rather than dropping the gateway socket (`GW-017`, `GW-018`).
- **Gateway build & draining notices (`GW-018`):** `Workspace::gateway_notice`
  displays dismissible outdated-gateway notices and draining/pending-restart
  notices with **Restart gateway** / **Restart when idle** / **Restart now**
  (requiring two-step confirmation when active work is running) / **Cancel
  restart** / **Resume accepting work**, and Settings → Gateway shows the
  running build ID and mismatch warning.
- **Several gateways, one window:** A window shows one gateway at a time and names
  it, when the profile has several, on the sidebar's gateway badge and in the
  window title. Settings → Gateway lists the profile's gateways to add, switch
  to, make the default or remove. Inbox and Running show the others below the
  window's own, read by attaching (never by starting one), and keep what an
  unreachable one showed last, marked as such. Switching keeps the messages not
  sent yet for when the window comes back. Setting one up is a dialog that
  saves nothing before the gateway answered, and trusts a new SSH host only by
  the key the user picks after comparing it.
- **Sealed environments in windows of their own (`ENV-*`):** Vault & security
  lists them by icon, name, color and lock state, and makes, changes, opens,
  locks and deletes them; search and the menus can too. Each opens in one
  window, in a process of its own, whose title bar is the band in its color
  with its name and **Lock**, above every page and dialog. Locked, the window
  holds only that band and **Unlock…**; a lock ends the process, and the window
  that takes its place neither asks for anything nor takes the keyboard. In it,
  only what its gateway keeps is offered, whatever is the main profile's says
  **Not secured**, a new project says that its folder is not sealed, and a
  conversation that a lock stopped offers **Continue**.
- **What changes shows as it changes (`GW-008`):** The app follows its gateway's
  pushed events instead of asking every two seconds, and asks an older gateway
  that pushes none. One read at a time, however fast events come.
- **Credentials as in a trusted terminal (`AUTH-086`, `AUTH-091`):** A value
  shows for a minute, only after the user confirmed who they are, and never
  leaves the dialog but by its Copy button. The same step-up gives a credential
  another owner and approves what an agent asks to lend. What waits for that
  approval is in the Inbox, with everything the user goes by; what is lent is
  shown, and ended, on the credential, the agent, the ticket and Vault &
  security.
- **Tickets for the user in the Inbox (`TKT-070`), teams by name (`AGT-090`,
  `TKT-094`):** A ticket that waits for the user says what for. A manager's
  page lists its team, an agent's page its managers, and the board shows one
  holder's tickets or a team's.
- **Agents to start with (`AGT-071`):** An empty Agents page, and its New menu,
  offer a planner, coder, reviewer, researcher and manager. Each is read and
  edited before it is added, and being added grants it nothing.
- **Helpers from any conversation (`RUN-050`, `RUN-057`):** **Start a helper…**
  asks for a title and a task, and starts from what the conversation itself may
  use: nothing it lacks is offered. The details list each helper with its
  state, what it may use and what it was not given.
- **Settings of the moment in dialogs:** What a conversation needs changed opens
  over it and leaves it, and what is being written, in place: the mode's
  instructions beside the mode menu, permissions and budgets in its details.
- **Full chat workspace parity:** The GPUI chat page preserves model, mode, and
  effort selectors, context usage, API cost/balance reporting, attachment
  staging, tool call traces, and reliable switching between native providers and
  coding backends.

### GPUI automated enforcement matrix

| GPUI invariant | Automated gate (`crates/desktop` / `crates/runtime`) |
| --- | --- |
| Draggable titlebar, brand icon, title, and window controls | `tests::window_options_enable_title_bar_drag_and_keep_title`, `tests::main_window_draws_title_bar_with_window_controls` |
| X11 128×128 RGBA icon, Wayland hicolor + non-clobbering `.desktop` escaping, symlink refusal | `platform_icon::tests::window_icon_decodes_to_128x128_rgba`, `linux_desktop_integration_writes_icons_and_respects_custom_desktop_entry`, `desktop_entry_exec_round_trips_backslashes_through_both_spec_layers`, `write_file_if_changed_refuses_symlinks` |
| GPUI by default, the web view on request, launchers of earlier builds still understood | `drawn::tests::gpui_draws_the_app_unless_the_web_view_is_asked_for` (`crates/app`) |
| An environment's window that did not open is reported | `environments::tests::a_window_that_ends_before_it_is_shown_did_not_open` (`crates/runtime`) |
| Manual-toggle, default-open navigation sidebar | `tests::sidebar_starts_open_across_pages_and_toggles_manually` |
| Columns moved by mouse and keyboard, kept, and leaving the page its room at 720 px | `tests::layout::*`, `layout::tests::*` |
| Search, shortcuts, menus with every page and action, and the first-run dialog | `tests::search::*`, `menu::tests::both_layouts_hold_every_page_and_everything_to_do` |
| Slash commands and `@` files with Tab, arrows, Enter and Esc | `tests::composer::*`, `a206_core::slash::tests::*` |
| First field, default action, Enter, Esc and the focus given back in every dialog a page's controls open (`GW-013`–`GW-016`) | `tests::dialogs::*`, `clippy::disallowed_methods` (`crates/desktop/clippy.toml`) |
| Verified coding-agent defaults, native file/folder pickers, and gateway `SaveSettings` path validation | `tests::providers::a_coding_agent_preset_does_not_prefill_missing_paths_and_verifies_local_files`, `codex_preset_accepts_detected_paths_with_file_and_folder_pickers`, `a206_runtime::backends::tests::validate_installed_paths_rejects_missing_non_executable_and_misplaced_paths` |
| One-click in-app ACP agent sign-in & copyable terminal dialogs | `tests::providers::acp_agent_row_sign_in_button_drives_in_app_login_dialog` |
| Selectable & copyable problem boxes and top error banner | `tests::errors_in_problem_boxes_and_top_banner_are_copyable` |
| Source-organized Model Browser (OpenFace + split GGUF grouping) & Pause/Resume | `tests::joshua::model_browser_switches_to_openface_and_downloads_split_gguf_as_one_group`, `pages::downloads::tests::grouped_entries_collapse_multi_chunk_shards_and_sum_progress` |
| Outdated/draining gateway banners, busy restart confirmation, 720px wrapping, and capability-gated older-gateway model/download guards (`GW-017`, `GW-018`) | `tests::outdated_gateway_banner_warns_and_can_be_dismissed`, `tests::outdated_and_draining_banners_require_confirmation_before_interrupting_active_work`, `tests::draining_confirmation_banner_wraps_within_minimum_720px_window`, `tests::joshua::model_browser_keeps_hugging_face_working_and_guides_restart_for_openface_on_outdated_gateway`, `tests::joshua::different_build_with_model_sources_capability_keeps_openface_and_pause_working`, `tests::joshua::try_again_on_cancelled_split_group_shows_refusal_on_incompatible_gateway`, `tests::joshua::pause_and_resume_downloads_guide_restart_on_outdated_gateway`, `tests::joshua::joshua_hub_modal_guards_split_gguf_download_and_preserves_error_cause_on_outdated_gateway`, `a206_runtime::gateway::tests::unknown_command_returns_protocol_error_without_dropping_connection` |
| Inline helper cards, cross-conversation message search, `app_open`/`app_request` cards + target-place banners, `@path` suggestions, per-thread budgets & tool permissions, and `Place::Models` (`GW-027`, `RUN-004`, `RUN-059`, `RUN-074`, `RUN-076`, `APP-001`, `APP-030`–`032`) | `places::tests::every_app_place_maps_to_a_gpui_page_including_models`, `chat::helper_card::tests::*`, `chat::composer::offers::tests::at_mention_parses_plain_and_quoted_paths`, `tests::chat::helper_card_steers_pauses_resumes_stops_child_and_handles_removal`, `tests::chat::message_search_queries_gateway_and_jumps_to_matching_conversation`, `tests::chat::app_open_and_app_request_cards_navigate_and_target_page_settles_request`, `tests::chat::composer_at_path_suggestions_browse_directory_and_attach_file`, `tests::chat::details_edits_thread_tool_budget_and_per_tool_permissions` |
| Gateway setup, host-key comparison, switching, other gateways in Inbox and Running, health checks (`GW-020`–`GW-023`, `GW-026`, `INT-100`, `INT-103`) | `tests::gateways::*`, `a206_runtime::others::tests::*` |
| Environments made, changed, opened, locked and deleted; one window each, empty while locked, quiet after a lock, kept unlocked only by the user (`ENV-005`, `ENV-018`, `ENV-021`–`ENV-024`, `ENV-030`–`ENV-036`) | `tests::environments::*`, `models::tests::a_model_that_an_environment_does_not_secure_says_so`, `a206_runtime::environments::tests::*` |
| Following the gateway's events, and polling only one that pushes none (`GW-008`) | `a206_runtime::follow::tests::*` |
| Values shown for a minute, owners, and leases approved, refused and ended (`AUTH-086`, `AUTH-089`, `AUTH-091`) | `tests::vault::*`, `crates/runtime/tests/vault.rs::a_users_own_program_reveals_gives_and_settles_leases` |
| Tickets for the user, a manager's team, and starter agents (`TKT-070`, `TKT-094`, `AGT-071`, `AGT-090`) | `tests::work::a_ticket_for_the_user_waits_in_the_inbox`, `tests::work::the_board_shows_one_holders_tickets_or_a_managers_teams`, `tests::agents::*` |
| Starting helpers and teams, and what each may use (`RUN-050`, `RUN-051`, `RUN-053`, `RUN-057`) | `tests::helpers::*`, `a206_core::helpers::tests::*` |
| Paired gateways, by a fingerprint the user compared (`FED-001`) | `tests::gateways::a_gateway_is_paired_once_its_fingerprint_was_compared` |
| A mode's instructions changed without leaving the conversation | `tests::chat::a_modes_instructions_open_over_the_conversation` |
| Chat backend switching, visualizations, and theme readability across all designs | `tests::chat::*`, `tests::text_is_readable_in_every_theme` |
