# Environments

An **environment** is a sealed, separate place to work: its own conversations,
agents, skills, memory, artifacts, settings and, if the user wants, its own
credentials, all encrypted at rest in its own vault. Nothing in one environment
can be read from another or from the main profile. An environment may still use
the main profile's model providers; those are marked as not secured wherever
they appear (decision D-23). Each environment opens in
its own window, with its own name, icon and colour, and locks itself after a
period of inactivity (decision D-15).

The everyday profile is called the **main profile** here. It is not an
environment: it keeps working exactly as it does today, and the main vault
holds the keys to every environment.

## Why a separate profile

A gateway already owns exactly one profile's state, with its own broker, vault,
socket and lock (GW-001, AUTH-060). An environment reuses that boundary instead
of adding a second kind of separation inside one gateway: each environment is a
profile of its own, run by its own gateway and its own vault broker, and the
main profile only keeps the key that opens it. Every feature then works inside
an environment without being taught about environments, and a bug in one
feature cannot leak state across the boundary because no process ever holds two
environments' state.

```mermaid
flowchart LR
    Main[Main vault broker] -->|key over a private pipe| EB[Environment vault broker]
    EB -->|store key, to its paired gateway only| EG[Environment gateway]
    EG --> DB[(Encrypted state)]
    EG --> Files[(Sealed files)]
    Win[Environment window] --> EG
    Win -.unlock with step-up.-> Main
```

## Concepts

| Term | Meaning |
| --- | --- |
| Environment | A sealed profile: its own gateway, vault broker, vault and encrypted state |
| Environment record | The environment's name, icon, colour, lock settings and keys, kept in the main vault |
| Environment key | A random key that opens the environment's own vault; it exists only in the main vault and, while unlocked, in that environment's broker |
| Store key | A random key inside the environment's vault that encrypts the environment's state and files; only its own paired gateway receives it |
| Sealed | Encrypted and authenticated at rest with a key no other environment holds |
| Shared provider | One of the main profile's provider accounts, used from an environment through the main vault broker; its key stays in the main vault |

## Identity and storage

- **ENV-001** An environment MUST be a separate profile directory, run by its
  own gateway process and its own vault broker process. No process MAY hold the
  state, vault or keys of more than one environment, or of an environment and
  the main profile, at the same time.
- **ENV-002** An environment's directory MUST be named by a random identifier
  that reveals nothing about it. Its name, icon, colour and settings MUST be
  stored only in the main vault (ENV-010) and in its own sealed state.
- **ENV-003** Everything an environment's gateway persists MUST be sealed:
  its database and journal (with write-ahead log and temporary files),
  conversations, agents, tickets, triggers, skills, memory, settings, staged
  images, artifacts, extension data and logs. File names inside the sealed
  store MUST NOT reveal conversation, agent, project or skill names.
- **ENV-004** An environment MUST NOT write unsealed content to disk outside
  the user's own project workspaces: no plaintext temporary files, editor
  hand-offs, crash dumps with content, or caches. A command that would need one
  (for example editing an agent file in `$EDITOR`) MUST be refused in an
  environment and offered in the app instead.
- **ENV-005** Project workspaces are the user's own directories and are not
  sealed. The app MUST say so wherever a project is added to an environment,
  and the environment MUST store a workspace's path only inside its sealed
  state.
- **ENV-006** Sealing MUST use authenticated encryption with a fresh random
  nonce per write, keyed by the environment's store key. A sealed file or page
  that fails authentication MUST be reported as corrupted, never read as
  empty or replaced.
- **ENV-007** Environments MUST run only on the local machine in this version.
  A remote gateway cannot host an environment, and the web client MUST NOT
  show, open or unlock one (the browser never handles vault passwords, AUTH-061).

## Keys and isolation

- **ENV-010** The main vault MUST hold one environment record per environment
  in a reserved namespace that no credential request, agent, lease, import or
  export can read, list or change. Only the user, through the requests in this
  document, reaches it.
- **ENV-011** Creating an environment MUST generate its environment key and its
  store key from the operating system's secure random source, each at least 256
  bits. Neither MAY be derived from a user password or from another
  environment's keys.
- **ENV-012** The environment key MUST leave the main broker only to that
  environment's own broker, over a private pipe the main broker opened when it
  started that broker. It MUST NOT travel over a socket, through a gateway,
  a client, the command line, the environment or a file.
- **ENV-013** The store key MUST leave the environment's broker only to that
  environment's own paired gateway, and MUST be held only in memory.
- **ENV-014** An environment's gateway, broker, extension workers, MCP servers,
  coding backends and commands MUST NOT be able to open any other environment's
  directory or the main profile's directory: the isolation profiles of AUTH-070
  MUST exclude them.
- **ENV-015** An environment MAY hold its own credentials in its own vault,
  with the same policies, access lists and leases as the main vault. A
  credential MUST NOT be shared live between environments or with the main
  profile, except a shared provider's (ENV-017), which never leaves the main
  vault. The user MAY copy a credential from the main vault into an
  environment when creating it or later; the copy is independent.
- **ENV-017** An environment MUST be able to use the main profile's provider
  accounts as shared providers, beside any of its own, unless the user turned
  them off for that environment. Its gateway learns their non-secret
  definitions (name, protocol, endpoint, credential name) from the main
  broker, and sends each call that needs a credential through its own
  broker, which relays it to the
  main broker on a connection that only a token handed over the private pipe
  of ENV-012 opens, and that may only list shared providers and make their
  calls; the main broker attaches the main vault's credential under that
  credential's own policy and destinations. A shared provider without a
  credential has no key to keep, so the gateway calls it as it would its
  own.
  The key MUST NOT reach the environment's broker, gateway or window, not
  even echoed in a reply: the main broker removes it from relayed replies,
  also as JSON escapes it, and relays no key it could not remove safely
  (shorter than 16 bytes, or with characters JSON writes another way)
  (refused with a reason the user can act on). Once the main gateway has
  listed its providers, a missing listing means none. Shared
  providers work only while the main vault is unlocked; a call is refused, not
  queued, while it is locked, and a gateway that cannot list them drops
  them. A shared provider MUST NOT carry an environment
  agent's identity into the main vault's access lists: the main broker treats
  every relayed call as the user's own use.
- **ENV-018** A shared provider is not secured by the environment: its
  requests and replies pass through the main profile's broker and leave the
  seal. Every place that shows or offers one (provider and model selectors,
  the composer, conversation details, settings and the CLI) MUST mark it with
  an open padlock icon and the label "Not secured", with a one-line reason on
  hover or in its details, and MUST show the environment's own providers
  without that mark. A conversation whose model is a shared provider's MUST
  carry the same mark in its composer while that model is chosen.
- **ENV-016** Deleting an environment MUST first remove its record (and so its
  keys) from the main vault, then remove its directory. A directory left behind
  by an interrupted delete is unreadable and MUST be offered for removal, never
  reopened.

## Unlocking and locking

- **ENV-020** Opening an environment MUST require the main vault to be
  unlocked and a fresh step-up for that environment: the authenticator code
  when TOTP is enrolled, otherwise the main vault password. Unlocking one
  environment MUST NOT unlock any other.
- **ENV-021** An environment MUST lock after a period without user input in
  any of its windows. The period is set per environment, from 1 to 240
  minutes, default 10. Agent activity, polling and events MUST NOT count as
  input.
- **ENV-022** Locking MUST pause the environment's running work before its next
  model round and record that pause, then stop its gateway, then lock its
  vault, so that no process keeps the store key or the environment key.
  Unlocking MUST offer to resume paused work; it MUST NOT resume it unasked.
- **ENV-023** A window SHOULD warn 30 seconds before an inactivity lock when
  work is running, with a control that counts as input. The lock MUST still
  happen if the warning is ignored.
- **ENV-024** Locking the main vault MUST lock every environment first. The
  user MUST be able to lock one environment or all of them at once, from its
  window, the main window and the CLI.
- **ENV-025** Clients SHOULD lock every environment when the computer sleeps,
  the screen locks or the user session switches, where the platform reports it.
- **ENV-026** Unlock attempts MUST share the main vault's throttle and lockout
  (AUTH-061); a failed environment unlock counts like a failed vault unlock.

## Windows and indicators

- **ENV-030** Each environment MUST open in its own window (drawn by the
  Dioxus desktop renderer for now, gpui later: decision D-16), never as a page,
  tab or split of the main window or of another environment's window. One
  window process MUST NOT render two environments.
- **ENV-031** An environment window MUST show the environment's name and icon
  in its title, and a band in the environment's colour along its top edge with
  a lock icon, the name and a Lock button. The band MUST stay visible on every
  page and dialog of that window and MUST NOT be drawn by extension or model
  content.
- **ENV-032** The user MUST choose an environment's name (1 to 64 characters),
  icon (from the app's icon set) and colour (from the theme's accent set) when
  creating it, and MAY change them. Two environments MAY NOT share a name.
- **ENV-033** A locked environment's window MUST unmount every view of the
  environment's content and show only its band and an unlock dialog. Nothing
  read while unlocked (transcripts, drafts, lists, titles) MAY remain in the
  window's memory or accessibility tree.
- **ENV-034** Environment windows SHOULD ask the platform to exclude them from
  screen capture and screen sharing, and MUST NOT add entries to the
  platform's recent documents or system search.
- **ENV-035** The main window MUST list environments only by name, icon,
  colour and locked state, and MUST NOT show any of their content. Opening one
  from that list opens or focuses its own window.
- **ENV-036** Creating an environment is a wizard in a dialog: name, icon and
  colour; lock period; whether it may use the main profile's providers (on by
  default, ENV-017); credentials to copy in (optional); then unlock.

## Commands

- **ENV-040** The CLI MUST offer `agent206 environments` with `list`, `create`,
  `rename`, `unlock`, `lock`, `lock-all` and `delete`, and every gateway
  command MUST accept `--environment <name>` to address that environment's
  gateway once unlocked. Its output MUST show unknown states as unknown.
- **ENV-041** Main-broker requests that list, create, change, unlock, lock,
  delete or relay for environments MUST be new broker versions, gated on the connected
  broker's version as every new broker request is; an older broker MUST be
  reported as not supporting environments, never sent the request.

## Out of scope for this version

- Sealing project workspaces. Encrypted volumes are platform-specific
  (APFS encrypted images, fscrypt); a later version may add environment-owned
  workspaces on one.
- Environments on remote gateways and paired gateways.
- Protecting memory from swap and core dumps, which needs platform calls the
  no-`unsafe` rule keeps out of this codebase; the gateway and brokers already
  disable core dumps where the standard library allows.
