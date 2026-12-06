# Paperclip-inspired project operations

Agent 206 now has a gateway-backed operations board for organizing project work around goals and delegated conversations. This adopts selected Paperclip workflows, not its implementation or authority model.

## What is implemented

- **Project goals:** create nested goals with an explicit outcome and manually maintained Active, Paused, or Achieved status.
- **Assigned work:** create nested work items linked to a project goal, with priority, status, blocker reason, and an assignee from the gateway's current agent profiles or teams.
- **Task launch:** start an assigned item from the board or CLI. The gateway creates the profile or team coordinator conversation beneath the project's manager, links it to the work item, and admits the task and linked goal as a user message. A repeated start does not resend an admitted brief; it returns the recorded outcome for the assigned run, even if the conversation was used for later follow-up. If admission fails, starting again retries it.
- **Team visibility:** the board shows the project coordinator and its delegated conversations, including parent, profile, team role, run state, latest agent response, and links to conversations. This is derived from the existing conversation tree rather than a second agent registry.
- **Activity and concurrency:** goal and work-item changes are journaled. Updates use gateway-issued revisions so stale edits are rejected.
- **CLI:** `agent206 work list`, `agent206 work goal`, and `agent206 work item` expose the same operations for headless use. Use `agent206 work model allow PROJECT PROVIDER MODEL` to explicitly permit an API-discovered delegation model on the project coordinator; `work model deny` revokes it.

## Authority and current limits

The gateway validates project, goal, parent, profile, team, revision, and blocker relationships. Starting work re-reads the assigned profile or team and requires the coordinator's current allowed model. Requested capabilities must fit the coordinator's current grants and are further intersected with the selected mode and profile; normal tool permissions and approvals still apply. The task board itself does not grant capabilities.

Goal and work statuses are user-maintained. Agent replies appear on the linked conversation, but agents cannot directly change board records or post blockers. The first release does not add cross-project/company goals, due dates, comments, operational approval queues, agent budgets, blocked-work inboxes, watchdogs, or task-linked recurring schedules. Existing conversation budgets, tool approvals, and schedules continue to work independently.

## Board UI specification

The design source is [the OpenUI program](openui/paperclip-operations.openui). Its project-defined, typed components map to the native Dioxus implementation as follows:

| OpenUI component | Native mapping |
| --- | --- |
| `WorkBoard` | `PageFrame` and the shared project route |
| `ProjectPicker` | `Field` and `NativeSelect`, navigating to the selected project's board |
| `ActiveMetrics` | Three `Metric` cards for active goals, open work, and project conversations |
| `GoalPanel`, `GoalList`, `GoalForm` | Goal `Card` sections, `GoalCard`, and the goal form/save command |
| `WorkBoardLanes`, `WorkItemCards` | Status-grouped work items and `WorkItemCard` controls |
| `WorkItemForm` | Project/goal/parent/assignee/priority/capability controls and the save command |
| `StartAssignedWork` | Start action that creates the assigned conversation and sends the task brief |
| `ProjectRoster` | Existing coordinator/delegate conversation tree with conversation links |
| `Notice` | Shared `ErrorNotice`; failed operations are surfaced, not silently discarded |

The project UI also compiles and has a server-rendered route test for the empty-project state. It was validated against a parser-only OpenUI catalog; that check validates the specification structure, not the native component behavior.

## Paperclip references

- [Org structure](https://docs.paperclip.ing/guides/org/org-structure)
- [Delegation](https://docs.paperclip.ing/guides/org/delegation)
- [Goals](https://docs.paperclip.ing/guides/projects-workflow/goals)
- [Issues](https://docs.paperclip.ing/guides/day-to-day/issues)
- [Projects](https://docs.paperclip.ing/guides/projects-workflow/projects)
- [Costs and budgets](https://docs.paperclip.ing/guides/day-to-day/costs)
