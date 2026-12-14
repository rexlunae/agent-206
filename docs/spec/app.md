# The application, as agents see it

Most of what the user sees and sets in the app is visible to agents, so an
agent can explain the app, find where something is set, and help the user set
it up. The exception is security: the vault and everything that governs what
agents themselves may do. Agents may read those settings, open them in the
user's app and ask the user for a change, but only the user makes it
(decision D-17, INV-003).

The app's router is the shared vocabulary. Every page and Settings section is a
named **place**; each client maps a place to its own route, so an agent that
names a place can have it opened on whatever client the user is using.

## Places

- **APP-001** Every page and Settings section a client shows MUST be a place
  with a stable name (`a206_core::app::Place`). A place that shows one thing
  (a conversation, an agent) MUST take its ID; one that can show one project
  MAY take a project ID. Each client MUST map every place to the route that
  shows it, and every route that is a page back to its place.
- **APP-002** `app_read` MUST, without arguments, list every place with what
  is there, whether only the user changes things there, and the settings it
  shows. Given a place, it MUST return each setting shown there with its value
  and whether the agent may change it. Values MUST hold credential names,
  never their values, and MUST leave out what a setting keeps only for a
  program it starts, such as an MCP server's environment values (INV-004). It
  needs ReadHarness.
- **APP-003** For a place that is not a settings section, `app_read` SHOULD
  return what the gateway knows about it: conversations and their state,
  what waits on the user, what runs, projects, staffing, extensions,
  downloads, local model engines and messenger status. Pages served by their
  own tools (tickets, schedules, memory) MAY point to those tools instead.

## What agents may change

- **APP-010** Only settings that shape the user's own view of the app MAY be
  changed by an agent: the theme (design, palette, color scheme, contrast),
  pinned conversations and the default model for new conversations. An agent
  changes them with `app_change`, which needs ChangeSettings and declares side
  effects, so each call asks the user until the user allows the tool
  (AUTH-030, AUTH-031). ChangeSettings changes things, is granted on the agent
  (not per project, D-14), is in the ceiling of Chat, Operate and Manage, and
  is in no function's or mode's default grant.
- **APP-011** An agent's change MUST be validated and saved exactly as the
  user's edit of the same settings would be, at the settings revision it was
  read from, so a change made meanwhile is refused rather than overwritten.
  It MUST leave every other setting as it was.

## What only the user changes

- **APP-020** Every other setting, and everything at a place that governs the
  vault, credentials, outside services or what agents may do (grants, tool
  permissions, staffing, agent definitions, credential access lists, function
  ceilings, budgets, mode prompts and default permissions, connections,
  messengers, MCP servers, skills, extensions, program directories, git
  credentials and gateway pairing), MUST be changed only by the user. No agent
  tool changes them (AUTH-004); `app_change` refuses them with
  `PermissionDenied`.
- **APP-021** `app_request` lets an agent ask the user for a change at a
  place: why, the settings shown there with the values it proposes, and, for
  what no setting names, a description in words. The gateway MUST check the
  place, that each named setting is shown there and named once, and that each
  proposed value of a setting an agent may change has that setting's shape. It
  MUST change nothing and MUST NOT wait for the user; the agent reads the
  place again to see what the user did. It needs ReadHarness.

## Opening the app for the user

- **APP-030** `app_open` lets an agent show the user, in the conversation, a
  button that opens a place through the client's router, with why. It changes
  nothing and needs ReadHarness.
- **APP-031** A client MUST show an agent's request with each proposed value
  beside the setting's value now, mark a place only the user changes, and
  offer only to open the place. Nothing shown with a request MAY apply a
  change: the user makes it on the page it opens, under that page's own
  confirmations (step-up for the vault).
- **APP-032** Opening a request SHOULD fill the place's form with the proposed
  values, for the user to review and confirm there.
- **APP-033** What an agent wrote in an opening or a request MUST be shown as
  the agent's text, never as markup, and MUST NOT look like an approval the
  app asks for.
