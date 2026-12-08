# Authority

Authority is what an agent may do. It starts with the user and only narrows.
This document states the rules every other part of the spec relies on.

## Capabilities and grants

Capabilities: ReadHarness, ReadWorkspace, WriteWorkspace, Execute, Network,
GitRead, GitWrite, ReviewPullRequests, Download, Browser, UseSecret,
SpawnAgent. A grant is a set of capabilities and a set of models. Neither has
wildcards; empty means none.

- **AUTH-001** A capability MUST be declared as reading or changing things.
  WriteWorkspace, Execute, GitWrite, ReviewPullRequests, Download, Browser,
  UseSecret and SpawnAgent change things; the rest read.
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
  record, a tool permission, an agent definition's authority fields, a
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

## Approvals

- **AUTH-040** An Ask call MUST publish an approval request with a
  gateway-generated ID, the exact arguments and their digest, answered only by
  a trusted client's approval command naming both. It MUST be single-use and
  expire when its run ends or is cancelled. Approval IDs MUST NOT enter model
  context, and tool hosts MUST have no handle that answers one.
- **AUTH-041** Approvals MUST be answerable from every client and from the CLI,
  and MUST NOT be answerable from a messenger chat, an extension, a remote
  gateway or an agent.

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
  to the credential. Settings and agents hold only credential names.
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
- **AUTH-090** Agents MUST reach leases through native tools that declare side
  effects: `credential_list` (what it may use or lend), `credential_lend`,
  `credential_leases` (its own, given and received) and `credential_revoke`
  (leases it gave).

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
