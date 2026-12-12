# Scheduled messages

A scheduled message (a job) is text the gateway sends to one conversation at set
times, as RustyClaw's cron jobs do. A job is only a timed `Send`: it is admitted,
journaled and run like a message the user typed, under the conversation's grants,
mode, models, tool permissions and budget as they are when it fires. Narrowing any
of those applies to the next run; a job never carries authority of its own.

The Schedules form offers date/time controls for a one-time message, an amount
and unit for fixed intervals, and daily or weekly wall-clock repeats with weekday
checkboxes. Choose a time zone from the local IANA database; type a region or city
in the open list to jump to it. Daily and weekly choices generate ordinary cron
schedules, with the same gateway validation and daylight-saving behavior.
Custom cron remains an advanced option. Trigger parameters use Yes/No/unset
choices for booleans and number fields for numbers; list/table parameters still
require the CLI and are explicitly identified as unsupported in the form.

## Heartbeat checks

A job with `kind: Heartbeat` is RustyClaw's heartbeat, run by the same
scheduler. When it runs, the gateway reads `HEARTBEAT.md` at the conversation's
project root (at most 32 KiB, through the same confined reader as the project
instruction files, and only if the conversation's grants include reading the
project at that moment) and sends it as one message asking the model to work
through the checklist and reply with exactly `HEARTBEAT_OK` when nothing needs
attention. The message names the run's ID, so a restart can tell which run sent
it. The grant is checked again after the file is read. The checklist is read
only there: instruction files never include it.

- No project, no read grant, or no `HEARTBEAT.md`: the run is `Refused` with
  the reason (`NotFound` or `PermissionDenied`) and nothing is sent.
- A larger `HEARTBEAT.md` whose first 32 KiB are blank: `Refused`, since the
  rest was not read.
- An empty or blank `HEARTBEAT.md`: the run is `Quiet` and nothing is sent, so a
  checklist can be paused by emptying it.
- A reply of exactly `HEARTBEAT_OK` (surrounding whitespace aside): `Quiet`.
  Any other reply is `Complete` and shown as needing attention; the reply is in
  the conversation. Messages steered in after the run's last round do not
  count as its reply.

Heartbeat jobs take no text (`text` must be empty). The conversation keeps the
check and its reply like any other turn; compaction keeps long-running ones
small. RustyClaw's unwired `subconscious.rs` decider loop is not ported: a
heartbeat is an ordinary run with the conversation's model, grants and budget.

## Trigger checks

A job with `kind: Trigger { extension, trigger, args }` checks an extension's
trigger on its schedule, replacing RustyClaw's external triggers. RustyClaw
ran each trigger as a long-lived child script (`sh`, `python3`, …) that called
back to an HTTP endpoint on the gateway with a token, and fetched linked secrets
from a `/secret` endpoint. Agent 206 has no such endpoint: a trigger is a check
that a WASM extension declares in its manifest (`[[triggers]]`, see
`docs/plugin-api.md`), and each run of the job invokes it once in the confined
extension worker with the limits of any other call. Polling on the scheduler
replaces the long-running process, so nothing runs between checks.

- Only the user adds trigger checks (`ScheduleJob`, the Schedules page or
  `agent206 schedule add --trigger EXTENSION/TRIGGER --args TOML`); the
  `schedule_add` tool only schedules messages. When the job is added, the
  extension must be installed and `args` must match the trigger's declared
  parameters (no unknown names, required ones present, exact kinds; an empty
  value is left out). `text` is optional here: what to do when it fires,
  sent before the extension's report, at most 64 KiB so the message with its
  report stays within what a conversation accepts.
- Each run is authorized like an agent's tool call in that conversation: the
  extension must be enabled, the user must have granted it every capability
  the trigger declares, and the conversation's own grant must include them
  too, as they are at that moment. The conversation's project is the
  workspace. A refusal (a missing permission, a removed extension, arguments
  that no longer match an update) ends the run `Refused` with the reason.
- The extension answers whether the trigger fired. If not, the run is `Quiet`
  and nothing is sent. If it did, the job sends one message naming the run's
  ID, the extension and the trigger, then the job's text, then the
  extension's report (at most 32 KiB, cut at a character boundary with a
  notice) marked as extension output, never instructions. As with tool
  results, Unicode tag characters and credential-shaped strings are removed
  from the report first, and when the part of it the message includes
  contains text addressed to the model, the message says which kinds were
  found. The reply ends the run `Complete`
  and is shown as "Fired; answered".
- The extension may keep up to 4 KiB (`Job::cursor`) for the next check of the
  same job, such as a fingerprint of what it saw. It is stored with the job
  only once the run's message was accepted (or the run was quiet), so a
  report the conversation refused, for example because it was busy, is
  reported again by the next check. It is written together with the run's
  outcome, so a restart cannot repeat a check already recorded. Checks of one
  job never overlap: while one runs (including while the conversation answers
  its report), a time that comes due is passed over and "Run now" is refused
  with a conflict, so each check starts from the cursor the one before it
  kept. Each host call of the check is held to the
  conversation's grant as it stands at that call, so withdrawing it stops a
  check already running. Removing the job removes it.

The bundled extensions offer two triggers. `agent206.workspace`
`file_changed { path }` (`read_workspace`) fires when a project file is
created, changed or removed and quotes the start of its new text.
`agent206.web` `page_changed { url }` (`network`) fires when the readable text
of a public HTTPS page changes, through the same SSRF guard as `fetch_url`; a
page that answers with an error status fails the run instead of firing. It
compares only the text of the first 512 KiB of the page, the `fetch` body
limit, so a change past that point is not seen. Both
record the first check without firing and compare 64-bit FNV-1a fingerprints,
which detect change and defend against nothing.

Not ported: RustyClaw's trigger tools for agents (agents may not schedule
code that runs without them), triggers that push rather than being polled,
and trigger-only vault credentials, which wait for brokered credential use in
extension host calls (`docs/plugin-api.md`, Planned).

## Schedules

| Schedule | Meaning |
| --- | --- |
| `At { at }` | Once, at a Unix time in seconds. A time already passed is refused. After it runs the job is disabled and kept with its result. |
| `In { seconds }` | Once, 1 second to ten years after the gateway accepts the job. Stored as `At`. |
| `Every { seconds, anchor }` | At `anchor + n × seconds`, 60 seconds to ten years apart. A late run does not shift later ones. With no `anchor`, the gateway anchors it when it accepts the job, so it first runs one interval later. |
| `Cron { expression, zone }` | A cron expression (five fields, or six with seconds first; [croner](https://docs.rs/croner) syntax) in an IANA time zone, or the gateway's own zone when unset. |

`In` and an unanchored `Every` are measured by the gateway's clock, so a client
whose clock differs never moves them; the Schedules page sends intervals
unanchored. Intervals are written like `90m`, `1h 30m` or `1d`: days and weeks
are 24 and 168 hours, and months and years, which have no fixed length, are
refused.

If the gateway stops while a job's run is starting, the next start settles it:
when the conversation received the message (for a heartbeat or trigger check,
the message naming that run's ID), the run ends as the conversation
shows (its current run's state while that message is the latest, otherwise
complete if a reply followed it); when it did not, the job is due again at once, so the message is sent
exactly once.

When the gateway was stopped through one or more due times, the job runs once
when it starts and then continues from the next time after now. Pausing clears
the next time; resuming computes it from now, so times passed while paused are
skipped. A schedule that stops resolving (for example a time zone removed from
the system) pauses the job and records why.

## Commands

- `ScheduleJob { name, thread, text, schedule, kind }` adds an enabled job
  (`Reply::Job`). Names are 1–200 bytes, message texts 1–128 KiB, at most 256
  jobs; `kind` is `Message` (the default), `Heartbeat`, which takes no text,
  or `Trigger` (above), whose text may be empty.
- `SetJobEnabled { id, enabled }` pauses or resumes it.
- `RunJob { id }` runs it now and leaves its schedule as it is.
- `RemoveJob { id }` deletes it and its run history; its conversation keeps what it sent.
- `JobRuns { id }` lists the job's latest runs, newest first (`Reply::JobRuns`).
- `SetJobDelivery { id, to }` also posts each run's reply to a messenger, or
  stops with `to: None` (below).

Jobs are in `Snapshot::jobs`, and each change publishes `JobChanged { id }`.
`Job::last` records the latest run, with its own ID so a late result of an
earlier run never replaces a newer one: `Running`, `Complete`, `Failed` (the
conversation shows the failure), `Cancelled`, `Unrecorded` (only in the history, below), `Quiet` (a heartbeat check that
found nothing needing attention, or a trigger that did not fire) or `Refused` with the gateway's
report when the message was not run, for example because the conversation was
busy or had no model. `JobRun::ended` is when the run ended (`None` while it
runs, or when the gateway was stopped before it saw the end).

## Posting replies to a messenger

The user can give a job a messenger destination (`Job::deliver_to`): a webhook
by its name, or an allowed chat of any other messenger as `name/chat`, the same
destinations the `send_message` tool offers (`messengers::post_destinations`
lists the configured ones; IRC and Signal post through their running session).
`SetJobDelivery`
accepts only a destination configured now; models cannot set it, and the
schedule tools neither show nor change it.

When a run completes, the gateway posts its reply (the last assistant text
after the job's message) through the same `Outbox` as `send_message`, which
checks then that the messenger is enabled and, for a chat, connected and still
allowed; the vault broker spends the credential. A heartbeat check posts only a
reply that needs attention, never a quiet one. Failed, cancelled and refused
runs post nothing, and the destination is read when the run ends, so clearing
it stops a run in progress from posting. The reply is the last assistant text
after the first message with the job's text added after the job sent it
(conversations are only ever added to), so neither an identical earlier message
nor a steered message with the same text is taken for it. A run pushed out of
the history by newer ones still posts its reply while the job keeps a
destination. The run's end is recorded first,
with `JobRun::delivery` set to `Posting`, and the post's result replaces it:
`Sent { parts }` or `Failed` with the report (for example a disconnected
webhook). A post still going out when the gateway stops becomes `Unrecorded` on
restart (it may or may not have arrived; it is not resent, since resending
could post it twice), and a run that completed but whose end was never recorded
gets `Failed`, since posting had not started. A failed post never changes the
run's outcome or its recorded end, and a webhook's failure also shows
on the Messengers page. RustyClaw's cron jobs store an announce `delivery`
(channel and target, `cron.rs`) that its gateway's cron runtime never posts;
here the destination must be one the user already set up and allowed.

## Run history

The gateway keeps each job's latest 50 runs (`schedule::MAX_JOB_RUNS`) in a
`job_runs` table of its state database, beside the snapshot. Every change to a
job's latest run is written in the same transaction as the snapshot that shows
it, so the history and `Job::last` never disagree. A run that a newer one
replaced as the latest stays running in the history until it ends, and then
records how; that changes `Job::history` and publishes `JobChanged`, so a page
showing the history reloads it, as it does whenever `Job::last` changes. Older runs are dropped as
new ones start, and removing the job removes its history. When the gateway starts,
restart recovery settles each job's latest run from its conversation, and any
earlier run still shown as running becomes `Unrecorded` (the page says "Ended;
result not recorded") rather than given an outcome the gateway never saw.
`JobRuns` is read-only and not journaled. RustyClaw keeps an unbounded
per-job JSON Lines file (`cron.rs` `record_run`/`get_runs`); here the history
is bounded and lives in the same database as the jobs.

CLI: `agent206 schedule list`, `schedule add THREAD --name N --text T` (or
`--heartbeat` instead of `--text`) with one
of `--at RFC3339`, `--in 90m`, `--every 90m [--anchor RFC3339]` or `--cron EXPR [--zone Z]`,
and `schedule pause|resume|run|runs|remove ID` (`runs` prints the job's run history as TOML), and `schedule deliver ID [TO]` (post replies to TO; without it, stop). Times and intervals are parsed by
`a206_core::schedule::{parse_instant, parse_interval}`, shared with the page below.

## Schedules page

Desktop, TUI and web share the Schedules page (`/schedules`, `crates/ui/src/schedules.rs`).
It has two tabs. **Triggers** (`schedules/triggers.rs`) reads every trigger
from the gateway page by page and again after each change the gateway
records, soonest first, triggers waiting for ticket changes next, paused and
finished ones last. Each card says what fires it (a schedule, a heartbeat, an
extension check named by its extension, or the ticket changes it waits for),
whom it acts for on which project, what it does (the ticket it opens, or the
conversation it messages with its text, arguments and destination), who added
it, when it fires next, and its latest firing with any refusal or failure;
Pause/Resume, Fire now, Firings (its latest 50, by hand or late, with
delivery) and Remove act on it. Add a trigger (`schedules/trigger_form.rs`)
opens a dialog: name, project, an agent staffed on it, what fires it (with
the same schedule fields as a job, an extension check's parameters, or the
ticket changes Opened, Commented on and Closed), and what it does: open a
ticket (title, brief, priority, whether a later firing comments on the open
one) or message one of the agent's conversations on the project (text,
optional for checks, and where replies are posted). Editing a trigger is done
from the CLI for now. **Scheduled messages** lists every job, soonest first, with its conversation, what its schedule means,
who added it, its next time and its latest run (a refusal shows the gateway's
report; a heartbeat check shows whether anything needed attention; a trigger
check names its extension, the trigger's description and its arguments, and
whether it fired), a "Post replies to" choice of the configured destinations (and the current one, marked, if it is no longer configured), and offers Pause/Resume, Run now, Run history (its latest runs with outcomes, how long each took, whether each reply was posted and any refusal) and Remove. Its form sends `ScheduleJob`
with a message, a heartbeat check or a check of a trigger an enabled extension
declares, with a field for each of its parameters (strings, integers, numbers
and booleans; a trigger taking a list or table is scheduled from the CLI):
once at a date and time in an IANA zone (prefilled with the client's own zone;
`parse_local` moves a time a clock change skips forward by the gap and takes the
later of a repeated one), on an interval counted from now, or on a cron
expression with an optional zone. Times are shown in the client's zone. The web
build bundles the time zone database, since browsers have no zone files. Tested
by rendering the page and the form's schedule construction; not yet clicked
through in a running app.

## Scheduling from a native run

`crates/runtime/src/schedule_tool.rs` offers a model three tools, denied on each
conversation until the user permits them:

- `schedule_add { name, message, at | every_seconds | cron [, zone] }` schedules
  a message to the model's own conversation (`JobAuthor::Agent`). Every call
  waits for the user's approval of that exact call, even where the conversation
  allows the tool. A conversation keeps at most 16 jobs its models added. `at`
  must be a whole second, so a message never arrives before the time approved.
- `schedule_list` lists the conversation's jobs, the user's included, marked
  `added_by: user` or `you`. Results show the first 512 bytes of each message
  with its full `message_bytes`. Jobs are listed oldest first; a listing stops at 48
  KiB with `next_after`, a cursor over that order which `schedule_list { after }`
  continues from, so every listing is complete JSON below the output cap and
  every job is reachable. Removing jobs between pages never hides one; a job
  added while paging may sort before the cursor (creation times are whole
  seconds), so a new listing from the start is the one to trust after adding. Only the listing is
  marked whole output: adding and removing commit before they return, so their
  small results are never turned into a failure for lack of room.
- `schedule_remove { id }` removes a job a model of this conversation added; the
  user's jobs and other conversations' jobs are not found.

The tools reach no other conversation, cannot run, pause or resume a job, and
hold the gateway without its tool hosts. Tests: `schedule_tool/tests.rs` and an
approval round trip in `crates/runtime/tests/schedules.rs`.

## Implementation

`crates/runtime/src/schedule.rs` computes due times as pure functions;
`gateway/schedules.rs` holds the commands and `run_due_jobs(now)`, which the
gateway daemon's scheduler calls when the next job is due, when a job changes and
at least hourly. Tests: `schedule/tests.rs` (at, interval grid, cron with seconds
and zones), `gateway/schedules/tests.rs` (validation, one run per wake, pause,
run now, run history) and `crates/runtime/tests/schedules.rs` (a due job's native run against a
scripted provider).

Delivery is tested against a webhook stand-in through a real vault broker
(`crates/runtime/tests/send_message.rs`), plus validation of destinations in
`gateway/schedules/tests.rs`.

Trigger checks are tested through the real extension worker with the bundled
`file_changed` trigger (`crates/runtime/tests/extension_tools.rs`: validation,
quiet first check, refusal without the conversation's grant keeping the
cursor, a fired report with a credential removed and model-addressed text
pointed out, removal), the guests of both bundled triggers
(`crates/extensions/src/tests.rs`), and restart recovery
(`schedule/tests.rs`).

Triggers due at one moment are spread: one pass fires at most four, and the rest follow two seconds apart (TRG-013). Not yet: the same for many jobs due at once.

## Triggers that open tickets

Scheduled messages are becoming triggers (docs/spec/triggers.md). A trigger
names a project and a target agent staffed on it instead of a conversation.
The first source is a clock, with the same schedules as a job. The first
action opens a ticket from a template, owned by the agent and Ready, so the
agent starts it. While that ticket is open, a later firing comments on it and
wakes the agent instead of opening another, unless the trigger was added with
`--no-coalesce`. A trigger can instead fire when a ticket of its project
opens, closes, is commented on or moves to a named status, filtered by
assignee, owner, priority, parent or link; what changed is appended to the
ticket it opens, so its brief is at most 15 KiB. It answers only changes made
while it was enabled as it is now, never a new ticket's first status, and
never a ticket it opened itself. A ticket such a trigger opened or
commented on keeps the longest chain of firings behind it, so a later start,
run outcome, handoff or close by the gateway or an agent carries the chain on
(the user's own change starts afresh), and a chain of triggers answering each other is refused at its
fifth step. Each firing is checked against the agent's staffing as it is
then; one it no longer allows is recorded `Refused` and opens nothing. A
trigger keeps its latest 50 firings, each saved with the ticket it opened or
commented on. Instead of opening tickets, a trigger can send a message
into one of its agent's conversations in the project (`--message` with
`--conversation`), run as if typed there and naming the trigger and the
firing; a conversation already running refuses the firing rather than
queueing it. With `--deliver-to`, the run's reply is posted to a messenger
destination as a job's is. `agent206 trigger` manages them; there is no
Triggers page yet.
Jobs keep working as before until they are migrated.

### Heartbeat and extension-check triggers

A clock trigger can read something first and act only on what it reports.
With `--heartbeat`, each firing reads `HEARTBEAT.md` at the project root
through the confined project reader, at most 32 KiB, and only while the
target agent's staffing on the project includes `read_workspace` (checked
before and again after the read). A missing file, a missing grant, or a file
blank as far as it was read with more after it records `Refused`; an empty or
blank file records `Quiet` and does nothing, so emptying the checklist pauses
it. With `--check EXTENSION/TRIGGER --args TOML`, each firing asks an installed
extension's declared trigger whether it fired, in the confined extension
worker, held to the agent's staffing as it stands at each host call. The
check and its arguments are checked against the extension's manifest when
the trigger is saved. A check that did not fire records `Quiet`; the cursor
the extension keeps (at most 4 KiB) is saved unless the firing was refused,
including a message its conversation refused, so a refused report comes back
at the next check. Editing the schedule or the action keeps the cursor;
changing the extension, check, arguments, project or agent drops it. The report has hidden
characters and credential-shaped text removed, is cut to 32 KiB and is
marked as extension output, with any text in it that reads as instructions
to the model pointed out.

What either reports goes to the action under a heading ("From HEARTBEAT.md",
"From the extension check"): appended to the brief of the ticket it opens
(the template's brief is then at most 12 KiB, and the report is cut to fit),
or to a coalescing comment (cut to 8 KiB), or sent after the message's text,
which may be left out (at most 64 KiB). A heartbeat's message with no text
asks for the checklist to be worked through and for a reply of exactly
`HEARTBEAT_OK` when nothing needs attention; such a reply records `Quiet`,
anything else `Complete`. The firing is saved `Running` while it reads, so a
gateway stopped meanwhile records it `Unrecorded`; a due time that comes
while a check still runs is skipped, and firing it by hand is refused until
the check ends. `agent206 trigger fire` waits for the firing it started to
end, prints it, and fails if it was refused or failed or its reply was not
posted. If the trigger is edited, disabled or its agent unstaffed
while the check runs, the firing records `Refused` and nothing is done. Only
the user adds these sources.

### Triggers an agent adds

`crates/runtime/src/trigger_tool.rs` offers each agent's conversation, and its
helpers, three tools over triggers that target that agent in the
conversation's project:

- `trigger_add { name, at | every_seconds | cron [, zone] | on [, only_mine],
  message | ticket_title [, ticket_brief, priority] }` adds a trigger that
  fires on a clock or when a ticket of the project changes (`opened`,
  `closed`, `commented`, `status:NAME`; `only_mine` keeps tickets assigned to
  the agent). It sends `message` into the conversation the agent holds, or
  opens a ticket for the agent (commenting on it instead while it is open).
  Every call waits for the user's approval of that exact call, even where the
  agent's staffing allows the tool. An agent holds at most 16 triggers it
  added (`TriggerAuthor::Agent`), counted under the state lock.
- `trigger_list { after }` lists the triggers that target the agent in the
  project, the user's included, marked `added_by: user` or `you`, oldest
  first, at most 48 KiB a page with `next_after`.
- `trigger_remove { id }` removes a trigger the agent added; the user's are
  refused.

The gateway checks each call when it is made: the agent still holds the
conversation, enabled and staffed on its project; it adds only for itself,
with a clock or ticket-event source and no messenger destination
(`agent_may_add`). Tests: `trigger_tool` unit tests and
`crates/runtime/tests/trigger_messages.rs`.
