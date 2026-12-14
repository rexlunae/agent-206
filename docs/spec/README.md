# Agent 206 specification

This directory is the specification of Agent 206: what the system is for, the
concepts it is built from, and the behavior an implementation must have. It
describes the **target** system. Where today's code differs, the difference is
recorded in [conformance.md](conformance.md), never by weakening a requirement
here.

The feature documents beside this directory (`docs/run-engine.md`,
`docs/schedules.md`, `docs/messengers.md` and so on) describe how the current
code works in detail. They remain the reference for implementation detail. When a
feature document and this specification disagree about *what* the system should
do, this specification wins and the disagreement is a conformance gap.

## Who this is for

Agents and people implementing Agent 206. Each requirement is written so that an
implementer can build it without asking, and a reviewer can check it without
reading the implementer's mind. If a requirement cannot be built or checked as
written, fix the requirement first (in its own pull request), then build.

## Documents

| Document | Covers |
| --- | --- |
| [overview.md](overview.md) | Purpose, invariants, the concept model and how today's features fold into it |
| [agents.md](agents.md) | Agents: identity, personality, function, authority, routing, memory |
| [tickets.md](tickets.md) | The ticket system: how work is described, assigned, handed off, reviewed and closed |
| [triggers.md](triggers.md) | Triggers: clock, heartbeat, extension checks, ticket events and remote events |
| [runs.md](runs.md) | Conversations and runs: the model loop, tools, context, helpers, questions |
| [app.md](app.md) | The application as agents see it: places, what they may change and what they ask the user for |
| [authority.md](authority.md) | Capabilities, grants, tool permissions, approvals, budgets, the vault and sandboxing |
| [gateways.md](gateways.md) | Gateways, clients, one client controlling many gateways, and events between gateways |
| [integrations.md](integrations.md) | Providers, coding backends, extensions, MCP, skills, memory, messengers, git and forges |
| [graphs.md](graphs.md) | Decision graphs: procedures agents save once and the gateway runs step by step, every step still decided as a live call |
| [environments.md](environments.md) | Sealed environments: their own encrypted vault and state, keys held in the main vault, own windows, automatic locking |
| [conformance.md](conformance.md) | Where the code does and does not meet each requirement, and the order to close the gaps |
| [decisions.md](decisions.md) | Design decisions behind the spec, who made them and when |

## How requirements are written

Each requirement has a stable identifier, `AREA-NNN`, a keyword and one testable
statement:

> **TKT-010** A ticket MUST have exactly one assignee at a time.

- The keywords MUST, MUST NOT, SHOULD, SHOULD NOT and MAY are used as in
  [RFC 2119](https://www.rfc-editor.org/rfc/rfc2119). A SHOULD that an
  implementation does not follow is listed in conformance.md with its reason.
- Identifiers are never reused or renumbered. A withdrawn requirement keeps its
  number, marked *Withdrawn* with the reason.
- Areas: `INV` invariants, `CON` concepts, `AGT` agents, `TKT` tickets, `TRG`
  triggers, `RUN` runs, `AUTH` authority, `GW` gateways and clients, `FED`
  events between gateways, `INT` integrations, `ENV` environments, `APP`
  the application as agents see it, `FILE` folders outside projects.
- Text outside a requirement explains it. Explanations are not requirements;
  if something must hold, it is a numbered requirement.
- A requirement that depends on a design question still open names it, for
  example *(pending D-07)*. See [decisions.md](decisions.md).

## How to implement from this spec

1. Pick a gap from [conformance.md](conformance.md), in the order its
   "Path to conformance" gives.
2. Record it as work in the project's process (see
   [development-process.md](../development-process.md)), citing the requirement
   IDs it closes.
3. Build it, with a test that checks each cited requirement. Name the
   requirement ID in the test's doc comment so the evidence can be found.
4. In the same pull request, update the requirement's row in conformance.md and
   the feature document that describes the behavior.

A pull request that changes behavior a requirement covers either conforms to it
or changes the requirement, with the project owner's agreement recorded in decisions.md.
