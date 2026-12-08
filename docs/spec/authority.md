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
