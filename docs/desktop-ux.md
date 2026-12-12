# Desktop-Native UX & Design-Intent Contract

Agent 206 uses a shared `fc-dioxus` + `future-css` UI across desktop, web, and
TUI, with **desktop as the primary control surface** (`AGENTS.md`). Shared web
technology must not produce a "webpage wrapped in a window" feel.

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
