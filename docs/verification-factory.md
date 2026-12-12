# Verification Factory: Holdout Scenarios, Digital Twins, and Independent Verifier Gates

Agent 206 is designed for autonomous agents working on real software projects—and
for building Agent 206 itself. Unit tests written by the same agent that wrote
the implementation are necessary but insufficient: they verify the author's
assumptions, not the user's experience. Bugs like desktop stylesheet FOUC,
missing workspace theme colors, setup wizards that leave services stopped, or
ambient environment variables (`JOSHUA_API_KEY`) breaking child processes pass
mocked unit tests and fail the moment a human uses the compiled application.

This document specifies Agent 206's **Verification Factory**: a dark-factory
verification architecture combining protected holdout scenarios, deterministic
digital twins, real-rendered visual/layout checks, executable design-intent
rules, and an independent Verifier Agent wired directly into Agent 206's ticket
review loop (`docs/spec/tickets.md`).

---

## Core principles

1. **Separation of duties.** The agent that writes code MUST NOT be the sole
   judge of whether the work is complete. Coding agents and Verifier agents hold
   distinct gateway staffing grants (`INV-002`, `AGT-030`).
2. **Verify the built artifact, not mocks.** Acceptance checks execute against
   the compiled binary, real process boundaries, real sockets, and real rendered
   stylesheets/DOM—not in-memory stubs.
3. **Holdout scenarios are protected state.** Project acceptance scenarios and
   visual rubrics live in gateway-protected storage that coding agents cannot
   edit (and cannot even read when marked `holdout = true`), preventing reward
   hacking or "teach to the test" shortcuts.
4. **Deterministic first, model-judged second.** Fast deterministic checks
   (build, lint, scenario runner, DOM/CSS layout & contrast gates) run before
   any multimodal/LLM vision judge or Verifier Agent turn, failing fast at zero
   token cost.
5. **Bounded autonomous fix loops.** Failed verification automatically returns
   a ticket from `Review` to `Active` with structured evidence, up to a
   configured cycle limit before escalating to `Waiting` on the user.
6. **No authority escalation.** Neither scenarios, rubrics, nor tickets grant
   capabilities (`TKT-003`). Every tool call and sandboxed process remains under
   the gateway's deny-by-default intersection of user grants, project staffing,
   and OS confinement.

---

## The five verification layers

| Layer | What it catches | Mechanism |
| --- | --- | --- |
| **1. Executable design-intent rules** | Nonexistent CSS tokens, hardcoded colors, `fc-` class bypasses, text input `value:` races, polling re-render leaks, misleading status badges | Deterministic Rust test suites (`toolkit_rules.rs`, `desktop_design_rules.rs`, `typing_tests.rs`, `streaming_tests.rs`) |
| **2. Holdout E2E scenarios** | Broken CLI/GUI/gateway integration, setup flows that stop halfway, deliberate-stop regressions, cross-process protocol bugs | Black-box scenario runner executing the real compiled binary (`crates/app/tests/scenarios.rs`, planned `agent206 verify`) |
| **3. Digital Twin Universe (DTU)** | Auth/header mismatches, dirty shell env inheritance (`JOSHUA_API_KEY`), HTTP 401/429/503 handling, streaming/SSE edge cases | Standalone deterministic Rust twins (`crates/app/tests/fixtures/joshua.rs`, provider/forge/hub twins) run with poisoned env matrices |
| **4. Visual & temporal verification** | Desktop FOUC, missing theme tinting, clipped dialogs, webpage-style document scrolling, WCAG contrast regressions | Headless Chrome DOM/CSS/contrast/fit harness (`readable_tests.rs` + `A206_SCREENSHOT_DIR`), plus planned `xvfb-run` WebKitGTK frame capture and vision-rubric grading |
| **5. Independent Verifier Agent** | Subtle UX flaws, incomplete acceptance criteria, unrequested regressions against stated design intent | Dedicated read-only reviewer agent triggered on `Active -> Review` transitions (`TKT-010`) |

---

## Project holdout scenario & rubric format (TOML)

Human-authored verification specs follow `AGENTS.md` (TOML, strict unknown-field
rejection, bounded file sizes, no hardcoded model catalogs).

### Protected storage layout

Per project, stored inside the gateway profile's protected state directory
(outside the project's writable git checkout):

```text
<profile>/verification/<project-id>/
  factory.toml          # Gate policy, retry budget, verifier agent ID
  scenarios/
    *.toml              # Holdout end-to-end journey specs
  rubrics/
    *.toml              # Visual & design-intent grading rubrics
  artifacts/            # Content-addressed screenshots/logs (by SHA-256)
```

- Coding agents (`WriteWorkspace`) have **zero filesystem access** to
  `<profile>/verification/`.
- Scenarios with `holdout = true` are hidden from coding agents; on failure, the
  gateway returns only the **failure summary, repro command, and evidence
  artifacts** (never dumping private holdout assertions verbatim unless the user
  opts in).
- Users author and review scenarios/rubrics through shared desktop/web UI or
  `agent206 verify` CLI commands; agents may propose scenario additions only as
  pending user-reviewed drafts (mirroring `extension_propose`).

### `factory.toml` (project gate policy)

```toml
version = 1
enabled = true
verifier_agent = "qa-verifier"     # Gateway agent profile ID
max_auto_revisions = 3             # Max Review -> Active kicks before Waiting(user)
run_deterministic_first = true     # Fail fast before invoking Verifier LLM
require_visual_rubric = true       # Run screenshot + rubric checks for UI changes

[triggers]
on_ticket_review = true            # Gate Active -> Review transitions
path_filters = ["crates/ui/**", "crates/runtime/**"]
```

### `scenarios/<name>.toml` (end-to-end journey)

```toml
version = 1
id = "joshua-dirty-env-to-chat"
title = "Local Joshua setup works with ambient JOSHUA_API_KEY"
holdout = true
timeout_secs = 60

[environment]
# Inject realistic host hazards that unit tests miss.
inject = { JOSHUA_API_KEY = "sk-ambient-synthetic" }
twins = ["joshua-local"]

[[steps]]
name = "Add and start Joshua instance"
run = ["joshua", "add", "Twin Joshua", "--port", "${free_port}", "--models-dir", "${models_dir}"]
expect_exit = 0

[[steps]]
name = "Start instance under dirty env"
run = ["joshua", "start", "Twin Joshua"]
expect_exit = 0

[[steps]]
name = "Verify live model discovery and chat completion"
assert_snapshot = "joshua_running_with_catalog_and_chat_reply"
```

### `rubrics/<name>.toml` (visual & design-intent rubric)

```toml
version = 1
id = "desktop-workstation-chrome"
title = "Desktop app looks native, themed, and unclipped"
viewport = { width = 1280, height = 900 }
routes = ["/", "/conversations/sample", "/joshua", "/settings"]
themes = [
  { design = "helix", scheme = "dark" },
  { design = "pride", palette = "violet", scheme = "dark" },
  { design = "helix", scheme = "light", contrast = "high" },
]

[deterministic]
max_horizontal_overflow_px = 0.5
require_fixed_viewport_shell = true
require_wcag_aa_contrast = true
require_zero_missing_fc_tokens = true
require_theme_tint_delta = true

[vision]
enabled = false                    # Opt-in; uses user-approved multimodal model
min_score = 4                      # 1..=5 scale per criterion
criteria = [
  "Active theme palette is subtly visible across chrome without hurting readability",
  "Layout reads as a dense desktop workstation, not a scrolling marketing webpage",
  "Dialogs fit comfortably within the window with no clipped controls or dead ends",
]
```

---

## Ticket lifecycle integration

Verification plugs directly into Agent 206's existing ticket state machine
(`docs/spec/tickets.md`, `TKT-010`–`TKT-042`):

```mermaid
flowchart LR
    Active["Active (Coding Agent)"] -->|"submits for review"| Gate["Deterministic Gate (Scenarios + Visual Checks)"]
    Gate -->|"fail (cycles < max)"| Kick["Append Evidence + Review -> Active"]
    Kick --> Active
    Gate -->|"pass"| Verifier["Review (Independent Verifier Agent)"]
    Verifier -->|"changes requested (cycles < max)"| Kick
    Verifier -->|"cycles >= max"| WaitUser["Waiting (on user, with evidence)"]
    Gate -->|"fail (cycles >= max)"| WaitUser
    Verifier -->|"approved + TKT-040 evidence"| Done["Done"]
```

### Authority & staffing contract

- **Coding Agent staffing:** `ReadWorkspace`, `WriteWorkspace`, `ExecuteCommand`
  (sandboxed), optional `GitWrite`. **Cannot** write `<profile>/verification/`,
  cannot approve its own `Review`, and cannot override a failed verification
  gate.
- **Verifier Agent staffing:** `ReadWorkspace` (read-only), sandboxed
  verification execution (`ExecuteCommand` confined to build/test/scenario
  artifacts), read/capture access to verification screenshots, and ticket review
  permission (`approve` / `request_changes`). **No** `WriteWorkspace`, **no**
  `GitWrite`, **no** vault access.
- **Evidence persistence (`TKT-040`):** Every verification run appends an
  immutable `VerificationRun` record to ticket history containing:
  - `run_id`, `commit_or_tree_digest`, `started_at`, `finished_at`
  - Per-layer outcomes (`design_rules`, `scenarios`, `visual_deterministic`,
    `visual_rubric`, `verifier_review`)
  - Structured `ErrorReport`s (kind, message, causes, correlation ID) for any
    failure
  - Content-addressed artifact references (PNG screenshots, DOM metrics JSON,
    bounded log tails) stored outside the 4 MiB snapshot limit, identical to
    chat image attachments.
- **Acceptance criteria closure (`TKT-041`):** Deterministic scenario passes and
  Verifier approvals can automatically populate `TKT-040` evidence entries on
  matching ticket acceptance criteria, while leaving user-owned criteria open
  until satisfied.

---

## Shared GUI and CLI surfaces

Following `AGENTS.md`, desktop, web, TUI, and CLI share one gateway command API:

### Gateway commands (versioned MessagePack)

- `ListVerificationSuites { project }`
- `SaveVerificationSuite { project, suite }` (user-only; agents may only propose)
- `RunVerification { project, ticket: Option<Id>, suites: Vec<String> }`
- `GetVerificationRun { id }` / `GetVerificationArtifact { digest }`

### CLI parity (`agent206 verify`)

- `agent206 verify list <PROJECT>` — list configured scenario suites and rubrics
- `agent206 verify run <PROJECT> [--ticket KEY] [--suite ID] [--screenshots DIR]` —
  run deterministic checks + scenarios locally through the gateway and print
  structured pass/fail results
- `agent206 verify report <RUN_ID>` — print full structured evidence and artifact
  paths
- `agent206 verify doctor` — check local verification prerequisites (sandbox,
  Chrome/Chromium, `xvfb-run` on Linux)

### UI views (`fc-dioxus`)

- **Ticket dialog → Verification tab:** shows latest `VerificationRun` status
  badges, expandable scenario failure logs, side-by-side screenshot thumbnails
  (light/dark/themed), and one-click **Re-run verification** or **Send back to
  agent**.
- **Project Work board → Verification summary:** shows pass rate across holdout
  scenarios and flags projects with failing or stale verification runs.

---

## Phased delivery roadmap

| Phase | Scope | Status |
| --- | --- | --- |
| **Phase 0: Self-verification foundation** | Realistic Rust Joshua twin with `JOSHUA_API_KEY` enforcement; real-binary `scenarios.rs` suite in CI; `desktop_design_rules.rs` real-token & hardcoded-color checks; `desktop_layout_and_dialog_fit_invariants` + `A206_SCREENSHOT_DIR` in `readable_tests.rs`; Joshua GUI **Save and start** flow | Implemented (PR `#305`) |
| **Phase 1: `a206-verify` crate & `agent206 verify` CLI** | TOML parser/validator for `factory.toml`, `scenarios/*.toml`, `rubrics/*.toml`; deterministic scenario executor with twin lifecycle & env-poisoning matrix; `agent206 verify run/list/report` | Planned |
| **Phase 2: Protected holdout store & ticket Review gate** | Gateway-protected `<profile>/verification/<project-id>/` storage; automatic deterministic gate + Verifier Agent dispatch on `Active -> Review`; bounded retry loop and `TKT-040` evidence recording | Planned |
| **Phase 3: Real desktop `xvfb` capture, vision rubric & UI panel** | Linux `xvfb-run` + macOS WebKit/desktop window startup-frame (FOUC) & screenshot capture; opt-in multimodal vision-rubric judge using API-discovered vision models; shared `fc-dioxus` Ticket Verification evidence panel | Planned |

---

## Security & non-goals

- **No silent downgrades:** If a required verification tool (sandbox, browser,
  display server) is missing, the run reports `Unavailable` with a structured
  `ErrorReport`—never silently skipped as a pass.
- **No secret leakage:** Verification logs, DOM dumps, and screenshots are
  captured against disposable test profiles and digital twins, never the user's
  real vault or live credentials.
- **No arbitrary shell scripts in rubrics:** Scenarios execute argv-safe
  commands inside the same OS sandbox used for native tool execution; visual
  checks use trusted built-in measurement scripts, never untrusted JS injected
  into privileged app chrome.
