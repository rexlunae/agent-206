# Authority

Authority is what an agent may do. It starts with the user and only narrows.
This document states the rules every other part of the spec relies on.

## Capabilities and grants

Capabilities: ReadHarness, ReadWorkspace, WriteWorkspace, Execute, Network, Web,
GitRead, GitWrite, ReviewPullRequests, Download, Browser, UseSecret,
ManageCredentials, SpawnAgent, ChangeSettings. A grant is a set of capabilities and a set of models. Neither has
wildcards; empty means none.

- **AUTH-001** A capability MUST be declared as reading or changing things.
  WriteWorkspace, Execute, GitWrite, ReviewPullRequests, Download, Browser,
  UseSecret, ManageCredentials, SpawnAgent and ChangeSettings (the user's own
  view of the app, APP-010) change things; the rest read.
- **AUTH-002** The capabilities a call may use MUST be:

  ```
  user grant to the extension or server (for extension and MCP tools)
  ∩ function ceiling ∩ agent `capabilities` ∩ staffing on the project
  ∩ every ancestor conversation's effective set (for helpers)
  ∩ the tool's declaration
  ```

- **AUTH-003** Models a conversation may use MUST be those the user permitted:
  the agent's model and, for helpers, its `helper_models`, each confirmed
  against the current API catalog. A catalog change MUST NOT add a model to
  either set.
- **AUTH-004** Agents MUST NOT have any tool that changes a grant, a staffing
  record, a tool permission, an approval mode, an agent definition's authority fields, a
  trigger's target or source, a watcher, a pairing between gateways, or the
  vault (INV-003).

## Tool permissions

- **AUTH-030** Each tool call MUST be decided as the most restrictive of: the
  user's setting for that tool on the staffing (Allow, Ask, Deny) or, unset,
  the tool's default (Allow if it only reads; Ask if it declares a changing
  capability or side effects); every ancestor conversation's setting; the
  host's own policy (an MCP server's per-tool policy); and Deny if any
  capability the tool declares is outside AUTH-002.
- **AUTH-031** A tool MUST declare `side_effects` when it changes something
  outside the conversation even without a changing capability (sending a
  message, adding a trigger, starting a helper, proposing an extension).
- **AUTH-032** Withdrawing authority (a permission, a grant, a staffing record,
  an extension, an MCP server) MUST stop calls in flight that it no longer
  allows and expire pending approvals for them, with `PermissionDenied`.

## Approval modes

- **AUTH-035** Each conversation MUST have an approval mode, chosen by the
  user from the conversation's own window (and the CLI), that changes only
  what tools the user has not set get (AUTH-030): *Ask every time* (every
  call asks, reading ones too), *Ask before changes* (the default: AUTH-030
  as written), *Auto-approve edits* (tools declaring only reading and editing
  the conversation's files also run), *Auto-approve edits and commands* (also
  tools declaring only those, running commands and reading git history,
  unless the conversation is granted the network, which commands' sandboxes
  would then share), and *Don't ask* (every unset tool runs, except tools
  that use or manage vault credentials). A tool that waits for the user
  keeps its default under every mode (D-21).
- **AUTH-036** No mode MAY widen authority: the user's own Allow, Ask or Deny
  for a tool, a host's own policy, a helper's task scope and the grant
  (AUTH-002) still apply, so outward actions whose hosts ask (pushing,
  merging, posting, sending messages) ask under every mode, and commands
  still run under isolation (AUTH-070). Commands are the one host Ask a mode
  lifts; the user's own Allow for a command tool does not. A command the
  mode lets run counts as approved for its host; no other call counts as
  approved without the user's answer.
- **AUTH-037** Changing the mode MUST re-decide pending approvals: a request
  the new mode no longer asks for runs at once and is recorded as approved;
  one it denies is withdrawn (AUTH-032). A decision the user already sent
  MUST win over that release.
- **AUTH-038** A conversation's mode MUST NOT lower what its ancestors' modes
  ask for: each ancestor's level is decided under its own mode and the
  strictest applies, and a helper starts with its parent's mode. Only a
  trusted client sets a mode; agents MUST have no tool that changes one
  (AUTH-004).

## Workspace trust

- **AUTH-039** Opening or adding a project whose canonical root path has not
  been explicitly trusted by the user MUST place that workspace in **Restricted
  Mode** (D-31). While a workspace is untrusted, the gateway MUST suppress
  project skills (INT-041), workspace-defined lifecycle hooks, project-scoped
  MCP servers (INT-030), project instruction files (RUN-060) and command
  execution (`Execute`), permitting only read-only workspace inspection until
  the user explicitly trusts the canonical path through a trusted client or CLI
  command (AUTH-004). Trust MUST NOT transfer across symbolic links or different
  canonical paths, and revoking trust MUST immediately return the workspace to
  Restricted Mode and stop in-flight restricted calls (AUTH-032).

## Approvals

- **AUTH-040** An Ask call MUST publish an approval request with a
  gateway-generated ID, the exact arguments and their digest, answered only by
  a trusted client's approval command naming both. It MUST be single-use and
  expire when its run ends or is cancelled. Approval IDs MUST NOT enter model
  context, and tool hosts MUST have no handle that answers one.
- **AUTH-041** Approvals MUST be answerable from every client and from the CLI,
  and MUST NOT be answerable from a messenger chat, an extension, a remote
  gateway or an agent.

## Lifecycle hooks

- **AUTH-042** Enabled extension lifecycle hooks (`PreToolUse`, `PostToolUse`,
  `RunStop`; INT-027, D-30) MUST strictly attenuate the gateway's AUTH-030
  decision and MUST NOT widen grants, turn `Deny` or `Ask` into `Allow`, or
  auto-approve a call (INV-002, INV-003). For `PreToolUse`, `Continue` leaves
  AUTH-030 unchanged, `Annotate` attaches bounded non-authoritative context
  without weakening the decision, `Ask` escalates `Allow` to `Ask` (AUTH-040),
  and `Deny` refuses the call with a structured report naming the hook. A hook
  timeout, trap or invalid verdict MUST fail closed (at least `Ask`, or `Deny`
  when configured fail-deny) and MUST NOT allow a call that AUTH-030 would not
  allow.

## Budgets

- **AUTH-050** Each staffing MUST bound rounds per run and tool calls per run
  (1–256 each) and MAY bound tokens per run and per day. Helpers MUST be bounded
  by the smallest of their own and every ancestor's budget.
- **AUTH-051** With a token budget set, a run whose usage the provider leaves
  unknown MUST fail rather than run unmeasured.
- **AUTH-052** A day's token budget, when reached, MUST stop starting runs for
  that agent on that project until the next day in the user's zone, and MUST
  move tickets it would start to Waiting on the user with the reason.

## Vault and credentials

- **AUTH-060** Credentials MUST live only in the encrypted vault, held by the
  separate broker process, and be spent by the broker for a destination bound
  to the credential. Settings and agents hold only credential names. The one
  exception is an ACP agent's vendor sign-in (INT-015), which vendor terms
  forbid the application from holding.
- **AUTH-061** Unlocking, enrolling TOTP, pairing a gateway with the vault and
  revealing a credential MUST require the user, with step-up where RustyClaw's
  policies require it. A browser MUST NOT handle the vault password.
- **AUTH-062** Credential-shaped text MUST be removed from tool results, ticket
  text from outside the gateway and remote events before a model sees them
  (RUN-030, TRG-033).

## Credential access per agent

Each credential in the vault says which agents may use it. A manager can lend
a credential to an agent for one ticket, with a business case, so each agent
holds only what its current work needs (decisions D-08, D-09).

Today a credential has a policy (Always, WithApproval, WithAuth, SkillOnly,
TriggerOnly), bound destinations and an enabled flag, behind one vault-wide
agent-access switch. These requirements add agents to that check; they do not
replace it.

- **AUTH-080** Each credential MUST carry an agent access list, stored in the
  encrypted vault, naming agents of this gateway with one level each:

  | Level | Means |
  | --- | --- |
  | `use` | May use the credential in any of its work |
  | `lease` | May use it only under a live lease (AUTH-085) |
  | `lend` | May use it, and may lend it (AUTH-085) |

  An empty list MUST mean no agent may use the credential. Agents created
  later MUST NOT be added implicitly.
- **AUTH-081** An agent's use of a credential MUST be allowed only when all of
  these hold: the vault-wide agent-access switch is on; the credential is
  enabled; the destination is bound to it; the agent is listed `use` or `lend`,
  or holds a live lease for that destination; UseSecret is in the call's
  capability set (AUTH-002); and the credential's own policy passes (approval,
  authentication, skill or trigger).
- **AUTH-082** The gateway MUST name, on every brokered request, the agent, the
  conversation and the ticket the use is for. The broker MUST check AUTH-081
  against that agent and record the use. A helper uses credentials as its
  parent agent, also when it borrows another agent's definition (RUN-053).
- **AUTH-083** Only the user MUST be able to change an access list, through the
  broker, with the vault's step-up authentication for policy changes.
- **AUTH-084** An agent MUST see only the credentials it may use or lend: their
  names, kinds and destinations, never their values (INV-004).

### Leases

- **AUTH-085** An agent listed `lend` MAY lend the credential to another agent
  of the same gateway with a lease naming: the credential; the recipient; one
  ticket; destinations, a subset of the credential's; an expiry of at most 7
  days, which also ends when the ticket closes; optionally a maximum number of
  uses; and a business case of 1 byte to 2 KiB saying why the ticket needs it.
- **AUTH-086** A lease to an agent listed `lease` or `use` MUST take effect
  when made. A lease to an agent not on the list MUST wait for the user's
  approval, which shows the lender, recipient, ticket, destinations, expiry
  and business case, and takes effect only once approved (D-09).
- **AUTH-087** A lease MUST NOT be lent on, and MUST NOT make a recipient able
  to lend. Leases MUST NOT cross gateways: an agent on another gateway uses
  its own vault (FED-033).
- **AUTH-088** The user and the lender MUST be able to revoke a lease at once;
  uses after revocation MUST be refused. Removing the lender's `lend` level
  MUST end its leases.
- **AUTH-089** Every lease, approval, revocation and leased use MUST be recorded
  in the vault's audit log with the business case, and the user MUST be able to
  see live leases per credential, per agent and per ticket.
- **AUTH-090** Agents MUST reach credentials through native tools that declare
  side effects. `credential_list` (what it may use, lend or owns) needs
  UseSecret. Every tool that changes credentials needs ManageCredentials:
  `credential_lend`, `credential_leases` (given and received),
  `credential_revoke` (leases it gave), `credential_generate`,
  `credential_store`, `credential_rotate`, `credential_destinations`,
  `credential_delete` and
  `credential_access` (a manager enabling or disabling its agents' entries).
  Agents without ManageCredentials, such as coders, MUST NOT be offered these
  tools or see them named (RUN-025), so their context carries none of them.

### Credentials agents own

- **AUTH-091** Every credential MUST have an owner: the user, for shared
  credentials, or one agent. The user MUST have full access to every
  credential, whoever owns it: see, edit, disable, delete, change its access
  list, transfer its ownership, and reveal its value with the vault's step-up.
- **AUTH-092** An agent holding ManageCredentials MAY create credentials owned
  by itself or by an agent it manages (decision D-11), either by having the
  broker generate them, an SSH key pair (whose public key it receives) or a
  random token or password of a requested length and alphabet (which it never
  receives), or by storing a value it obtained elsewhere, such as an API key
  issued when signing up for a service, as AUTH-099 allows. Agents without ManageCredentials get
  credentials only from the user or a manager.
- **AUTH-099** Storing an obtained value MUST take it from text the gateway
  removed from a tool result as credential-shaped (RUN-030), named by an
  opaque handle in the removal's marker, so the value goes from the tool result
  to the broker without entering model context (INV-004). The gateway MUST
  hold removed values only in memory, for the run that produced them, and
  discard them when it ends. `credential_store` MUST NOT accept a raw value
  from the model; a value the model has already seen is not stored by an
  agent, and the user enters it through the vault instead.
- **AUTH-100** A stored credential MUST start with no destinations; the storing
  agent sets them (AUTH-093) before it can be used, and the user sees each new
  stored credential, its owner, provenance and destinations in the vault.
- **AUTH-093** An agent MAY use credentials it owns as if listed `lend` for
  itself. With ManageCredentials it MAY also set and change the destinations of
  credentials it or its agents own, and rotate (regenerate) and delete them.
  It MUST NOT change their policy, add other agents to their access list,
  or reveal their values; sharing them with others is by lease (AUTH-085) or by
  the user.
- **AUTH-094** Each agent MAY own at most 32 credentials. Creating, rotating and
  deleting one MUST declare side effects and be recorded in the vault's audit
  log.
- **AUTH-095** Deleting or disabling an agent MUST disable the credentials it
  owns, and deleting it MUST transfer them to the user, never delete them, so
  keys the agent registered with outside services stay recoverable.

### Shared credentials

- **AUTH-096** A shared credential is a user-owned credential whose access list
  names several agents (AUTH-080). The vault MUST let the user add the same
  credential to many agents at once, for example every agent of a manager's
  team, and show, per credential, which agents hold it at which level.

### Managers switching access

- **AUTH-097** Each access list entry MUST have an enabled flag. A manager MAY
  disable or re-enable the entries of agents it manages (its routes), on shared
  credentials and on credentials those agents own, with a reason that is
  recorded. A disabled entry MUST refuse uses and end leases it gave.
- **AUTH-098** A manager MUST NOT add entries, raise levels, change policies or
  destinations, or re-enable an entry the user disabled. The user's enable or
  disable always wins and is shown as the user's.

## Folders outside projects

Without a project an agent had no file access at all. The user can let agents
use folders on the gateway's machine outside any project, and agents can ask
for one (D-19). A folder grant names one directory, whether files there may
also be changed, who holds it and until when.

- **FILE-001** A folder grant MUST name a canonical directory, read or read
  and write, a holder (one conversation; one agent's conversations; or the
  user's own conversations that no agent carries) and an end (a time, or until
  revoked). Grants MUST change only through the user's own grant, answer and
  revoke commands; saving settings MUST NOT change them.
- **FILE-002** A grant MUST NOT cover the gateway's own data, the user's
  credential folders (such as `~/.ssh`) or `/proc`, and MUST NOT contain the
  home folder, the gateway's data or a credential folder (so `~/.config`,
  which holds `~/.config/gcloud`, is refused). `~/` names the canonical home
  folder. The same check applies before an agent's
  request is shown.
- **FILE-003** A helper MUST hold only grants made to it by name; it inherits
  no grant from the conversation or agent that started it (D-12). A messenger
  chat likewise holds only grants made to its own conversation: an agent's or
  the user's standing grants never reach a conversation other people drive.
- **FILE-004** A grant past its end, or held by a conversation that no longer
  exists, MUST NOT apply. Deleting an agent MUST remove the grants it holds,
  so an agent later created with the same ID starts without them.
- **FILE-010** Agents MUST be able to ask with `request_folder_access`: a path
  (absolute or starting with `~/`; a file's path asks for its folder), whether
  it must write, and a reason. The tool uses no capability, only waits for the
  user (so it is denied where a messenger chat drives the conversation) and
  answers at once when the conversation already holds what it asks.
- **FILE-011** A request MUST be published in its conversation with a
  gateway-generated ID, the folder, read or write and the reason, and answered
  only by a trusted client's `AnswerFolderRequest`, never by an agent, an
  extension, a messenger chat or a remote gateway. It MUST expire with its
  call, its run or a gateway restart.
- **FILE-020** The user MUST be able to deny, or allow for a time (1 minute to
  30 days) or for the conversation, both held by the conversation, or always,
  held by the agent that carries the conversation or, without one, by the
  user's own conversations. An answer MAY narrow write to read and MUST NOT
  widen read to write; a helper MUST NOT be answered with always.
- **FILE-030** Every client and the CLI MUST list the grants with holder, access
  and end, grant a folder directly and revoke one.
- **FILE-031** A revoked or ended grant MUST stop the next file access of calls
  already running, which read the grants again for every access.
- **FILE-040** File tools MUST reach a granted folder by an absolute path below
  it, and the project by a relative path or an absolute one below its root.
  The project's capabilities MUST NOT open a granted folder, and a grant MUST
  NOT open the project; all paths of one call MUST be in one of them. A path
  below the project's root MUST reach only the project, even when a granted
  folder contains it. A call goes to the nearest folder holding all its paths
  with the access it needs, whatever their order. The user's grant to the
  extension and the invoked tool's own declaration still apply. A grant counts
  as the workspace capability it allows only for tools that declare nothing
  else.
- **FILE-041** A granted folder MUST be confined like a project: `..` and
  symbolic links that leave it are refused. The folder itself MUST be opened
  without following symbolic links, so a folder replaced by a link after the
  grant is refused.
- **FILE-042** Each model request MUST name the folders the conversation holds
  and their access, so the model knows its file tools reach them.

## Isolation

- **AUTH-070** Commands agents run, extension workers, MCP servers and coding
  backends MUST run under OS isolation: bubblewrap namespaces with Landlock on
  Linux, a Seatbelt profile on macOS. A platform without it MUST refuse to run
  them.
- **AUTH-071** Network from isolated processes MUST be denied unless the call's
  capabilities include Network, and then only to public addresses checked at
  every hop (no loopback or private ranges unless the user's settings name
  them).
- **AUTH-072** Extensions MUST run with no ambient WASI, bounded fuel, memory,
  output and time, and reach the host only through calls the gateway authorizes
  per invocation.
- **AUTH-073** Web (D-24) MUST allow only searching through the user's search
  services and reading public pages through the gateway's guarded fetcher
  (INT-081); it MUST NOT give commands, MCP servers or coding backends any
  network. Network MUST imply Web: a grant holding Network holds Web, and
  withdrawing Web withdraws Network.
