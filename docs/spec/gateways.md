# Gateways and clients

A gateway is the process that owns one profile's state, policy and runs. A
client (desktop, web, terminal UI, CLI) controls gateways through typed
commands. One client can control several gateways, and gateways the user pairs
can send each other events and tickets (decisions D-06, D-07).

## The gateway

- **GW-001** One gateway process MUST own a profile's state directory, held by
  an advisory lock; a second process for the same profile MUST attach as a
  client or refuse (INV-001).
- **GW-002** State MUST be stored in SQLite with write-ahead logging: a bounded
  snapshot, an event journal and accepted command receipts, written in one
  transaction per change.
- **GW-003** Local clients MUST connect through a mode-0600 Unix socket in a
  mode-0700 directory. Remote clients MUST connect by running
  `agent206 gateway --stdio` over ordinary OpenSSH with strict host key
  checking, keepalives and timeouts; an unknown host's key is recorded only
  after the user confirms its fingerprint.
- **GW-004** The wire protocol MUST be versioned, bounded MessagePack frames.
  A command ID MUST identify its request bytes and its reply; a reused ID with a
  different body MUST be an error; a duplicate of an accepted but unfinished
  command MUST return an indeterminate outcome, never repeat the side effect.
- **GW-005** Events MUST carry durable cursors. A client whose cursor is outside
  the replay window MUST be told to take a new snapshot (INV-008).
- **GW-006** A deliberate stop MUST persist, so polling and reconnecting clients
  do not restart the gateway; only an explicit Start or Restart overrides it.
  Stop MUST close admission, cancel accepted work and finish bounded cleanup
  before it is acknowledged.
- **GW-007** A running gateway MUST NOT be reported as security-ready until its
  vault is created, unlocked, paired and (where required) TOTP-enrolled.
- **GW-008** Clients SHOULD receive pushed event subscriptions rather than poll
  snapshots, and MUST page conversation history and closed tickets.
- **GW-009** Conversations MUST support backward-compatible metadata annotations
  (`archived`, `starred`, bounded `tags`, and `group_id`) updated through a
  typed gateway command (`UpdateThreadAnnotations`). Complementing GW-008, the
  gateway MUST provide SQLite cursor-paginated `ListThreads` returning
  lightweight thread summaries without full transcripts (bounded page size,
  deterministic ordering, validated cursors, and filtering by annotation and
  project); a user-only, policy-gated `DeleteThread` command (never offered as
  an agent tool) that refuses conversations with an active or cancelling run and
  journals removal atomically; a transitional `RunState::Cancelling` state while
  cancellation is in progress until settled as `Cancelled`; and server-push
  `Subscribe` event streaming from a durable cursor, replaying missed journaled
  events before streaming live ones or reporting resynchronization required when
  the cursor falls outside the replay window (GW-005, D-29).

## Clients

- **GW-010** Desktop, web and terminal clients MUST share one component tree
  and one command API; the CLI MUST use the same commands. No client may bypass
  gateway policy.
- **GW-011** The web client MUST reach gateways through its server-side bridge;
  the browser holds only a session bearer and never SSH keys or the vault
  password. Serving other devices MUST be opt-in, HTTPS only, with sign-in by
  the vault's authenticator.
- **GW-012** Clients MUST show unknown, stale and failed states as such, with the
  structured error and a recovery action where one exists (INV-007).
- **GW-013** When a dialog opens, a graphical client MUST put keyboard focus in
  its first field that accepts input, or, when it has none, on its default
  action, and never on the dialog's close button. A page that is there to take
  one entry (sign-in, unlocking the vault) MUST focus that field when it
  appears and nothing else has focus.
- **GW-014** Enter in a one-line field of a dialog or form MUST run its default
  action: the action marked as default, otherwise its only primary action.
  Enter MUST do nothing when that action is disabled or busy, when there is no
  single default, while text is being composed, or when the field handles
  Enter itself (an open suggestion list picks its suggestion). A group with an
  action of its own inside a dialog or form (a row with its Add button, a
  sub-form) MUST be declared as such, so Enter in its fields runs its action,
  never the surrounding form's. Enter in a
  multi-line field MUST add a line, except where that field documents
  otherwise (the chat composer sends).
- **GW-015** Escape in a dialog MUST cancel it as its Cancel or close button
  would, unless the dialog refuses to close while its action runs.
- **GW-016** GW-013 – GW-015 MUST hold in every dialog and form without each
  one opting in, so a new dialog has them by default, and MUST be checked by a
  test that drives them in a real browser engine.
- **GW-017** When a gateway receives a syntactically valid framed `Request`
  whose `Command` variant or shape it does not recognize, it MUST reply with a
  structured `ErrorKind::Protocol` `ErrorReport` carrying the request ID and
  actionable restart guidance without closing the connection. Syntactically
  invalid, truncated, trailing-byte, oversized, or non-envelope frames MUST
  still close the connection with a frame error (GW-004).
- **GW-018** Every graphical client (GPUI desktop and Dioxus web/TUI) and the
  CLI MUST compare `GatewayInfo::build` against `a206_core::BUILD_ID`, display
  a dismissible outdated-gateway notice and a draining/pending-restart notice
  with user-triggered graceful restart controls (confirming before interrupting
  active work, never auto-restarting, GW-006), show the running build in
  Settings → Gateway, keep established commands working against older gateways
  where semantics are identical, and guard newer commands with clear restart
  guidance instead of dropping the gateway connection.

## One client, many gateways

- **GW-020** A client profile MUST hold a list of named gateway connections,
  each local or SSH, each with its own verified host key, and MUST connect to
  any number of them at once.
- **GW-021** Every command MUST target exactly one gateway, named explicitly. No
  command MAY act on several gateways implicitly; a client action that covers
  several (for example "pause all") MUST send one command per gateway and report
  each result.
- **GW-022** Clients MUST show which gateway every conversation, ticket, agent,
  approval and inbox entry belongs to, and MUST offer one combined inbox and one
  combined Running page across connected gateways, each entry labeled.
- **GW-023** A gateway that is unreachable MUST be shown as unreachable with its
  last-known state marked stale; the others MUST keep working.
- **GW-024** Routes MUST include the gateway, so a deep link opens the same
  conversation or ticket on the same gateway and never on another.
- **GW-025** The CLI MUST take `--gateway NAME` on every client command, defaulting
  to the profile's default gateway.
- **GW-026** Authority MUST stay per gateway: grants, staffing, approvals and the
  vault of one gateway MUST NOT apply to another, and approving on one gateway
  MUST NOT answer a request on another.
- **GW-027** Clients MUST show each helper where its parent started it in the
  parent's conversation: its title, state and latest report (RUN-059), expandable
  to its recent messages, with controls for the user to steer, pause, resume and
  stop it and to open its own conversation.

## Compatibility adapters

An opt-in compatibility listener exposes documented external HTTP+JSON
surfaces beside the native gateway protocol without replacing MessagePack RPC
or weakening gateway, vault or sandbox boundaries (decision D-27).

- **GW-030** The gateway MAY expose an opt-in Antigravity Connect HTTP+JSON
  compatibility listener (disabled by default; never replacing GW-004 and never
  targeting closed-source undocumented Antigravity endpoints, D-27). When
  enabled, it MUST serve `GET /healthz` (reporting readiness without revealing
  vault or secret internals), the documented unary
  `product.v1.ConversationService` endpoints (`CreateConversation`,
  `ListConversations`, `GetConversation`, `UpdateConversation`,
  `DeleteConversation`), and the documented read-only
  `exa.language_server_pb.LanguageServerService` inspection endpoints
  (`GetAllPlugins`, `RefreshMcpServers`, `GetSidecars`, `GetSidecarEvents`,
  `ListSidecarLogFiles`, and server-streaming `GetSidecarLogs`). Undocumented or
  privileged mutation RPCs MUST NOT be exposed, and every request MUST translate
  into ordinary gateway commands subject to gateway policy (GW-010, INV-001).
- **GW-031** Server-streaming Connect endpoints (`GetSidecarLogs` over
  `application/connect+json`) MUST use bounded 5-byte Connect envelope framing
  (`flags: u8`, big-endian `length: u32`, payload), supporting data frames
  (`0x00`) and end-of-stream JSON trailers (`0x02`, carrying structured errors
  on failure), and MUST reject oversized frames and unsupported compression
  flags. Gateway `ErrorReport` values MUST map at the HTTP edge to structured
  Connect JSON error envelopes preserving kind, correlation ID and redacted
  cause chain without leaking secret values (INV-004, INV-007).
- **GW-032** On loopback addresses, every request to the compatibility listener
  MUST validate an exact allowed `Host` header (blocking DNS rebinding), reject
  cross-origin `Origin` headers, require `application/json` or
  `application/connect+json` on POST requests, and verify a cryptographically
  random per-session token (`x-antigravity-csrf-token`, `x-codeium-csrf-token`
  or `Authorization: Bearer`) in constant time.
- **GW-033** Binding the compatibility listener off loopback MUST be opt-in, MUST
  require HTTPS (refusing plain HTTP off loopback at startup) and strict `Host`
  validation, and MUST authenticate callers with the vault's TOTP session or a
  vault-broker-verified inbound credential (`CheckInbound`, as in INT-113),
  never a bare CSRF token over cleartext HTTP.
- **GW-034** A sealed environment's gateway MUST refuse to serve the
  compatibility listener and MUST reject any compatibility request with
  `failed_precondition` (ENV-007). Any compatibility address and token injected
  into a sandboxed tool or automation shell MUST bind strictly to that
  conversation's or automation's narrowed grant intersection (INV-002) and MUST
  NOT permit shutting down or restarting the gateway (GW-006), unlocking the
  vault, reading secrets, changing grants or approving requests (INV-003).
- **GW-035** Any `model_alias` or model identifier supplied through the
  compatibility listener MUST resolve exclusively against the gateway's live
  provider API catalogs (INV-005). Hardcoded model catalogs, tiers, limits or
  silent fallbacks MUST NOT exist, and an unrecognized or unpermitted model MUST
  be refused with `invalid_argument` or `not_found`.

## Events between gateways

Two gateways the user pairs can send each other events and open tickets for
each other's agents. A remote gateway is a requester like any other: it carries
no authority on the receiving side.

### Pairing

- **FED-001** Pairing MUST be a user action on both gateways: each records the
  other's identity (an Ed25519 key held by its vault broker) after the user
  confirms the fingerprint, and a name for it.
- **FED-002** A paired gateway MUST connect over SSH (GW-003) with a peer
  credential that the receiving gateway maps to a **peer role**, distinct from
  the user role. The peer role MUST accept only the commands in FED-010 and
  refuse everything else with `PermissionDenied`.
- **FED-003** Removing a pairing MUST refuse the peer at once, move tickets it
  opened that are still open to Waiting on the user, and stop sending to it.

### What a peer may do

- **FED-010** A peer MAY: send a named event with a payload of at most 64 KiB;
  open a ticket for an agent of the receiving gateway whose `accepts_from` lists
  that peer; comment on, read the status of and cancel tickets it opened; and
  receive events about those tickets. Nothing else.
- **FED-011** A ticket a peer opens MUST be shown as requested by
  `<gateway>/<agent>` and treated as content from outside: bounded, scanned and
  marked (AUTH-062, TRG-051). It MUST NOT carry capabilities, models, budgets or
  credentials (TKT-003).
- **FED-012** An agent that `accepts_from` no gateway MUST NOT receive remote
  tickets; the gateway MUST refuse them with `PermissionDenied` naming the
  agent.

### Sending work to another gateway

- **FED-020** A route MAY name a remote agent as `<gateway>/<agent>`. Handing a
  ticket to one, or creating a ticket for one, MUST open the ticket on the remote
  gateway and keep a local ticket linked to it, Waiting on that remote ticket.
- **FED-021** Status changes, comments and closure of a remote ticket MUST be
  sent back as events and recorded on the local ticket's history; its closure
  wakes the local requester (TKT-054).
- **FED-022** An agent MAY send a named event to a paired gateway its routes name
  (`gateway_event_send`). The tool MUST declare side effects (default Ask).

### Delivery

- **FED-030** Events and remote ticket operations MUST be written to a durable
  outbox before sending and retried until acknowledged, with an ID the receiver
  uses to discard duplicates (at-least-once delivery, effectively-once effect).
- **FED-031** Events from one peer MUST be applied in the order sent.
- **FED-032** Outbox and inbox state for each peer MUST be visible to the user:
  last delivered, pending, and the last failure with its report.
- **FED-033** Secret values MUST NOT be sent to a peer (INV-004).
