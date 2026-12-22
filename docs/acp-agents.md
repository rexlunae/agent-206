# ACP agents

Agent 206 can hand a conversation to a coding agent you installed yourself,
such as Claude Code, Codex, Gemini CLI, Antigravity, GitHub Copilot CLI, Cline
or OpenCode, and drive it over the [Agent Client Protocol](https://agentclientprotocol.com)
(ACP). Agent 206 is the ACP client; the agent is the ACP server it launches.

There are two ways to run an outside agent, chosen per agent:

| | On an Agent 206 provider | Under the agent's own sign-in |
| --- | --- | --- |
| Backends | Codex, Claude Agent ([coding-backends.md](coding-backends.md)) | Any configured ACP agent (this page) |
| Who pays | The provider account you added to Agent 206, spent through the vault broker | Your own account with that vendor (subscription or API key) |
| Model | Chosen from the provider's live catalog | The agent's own choice |
| Network | Only Agent 206's inference proxy | Only the agent's vendor hosts, through a tunnel proxy |

## How a run works

1. Agent 206 starts the agent's executable from its installation directory,
   with the arguments that start its ACP mode (for example `gemini --acp`), in
   the same OS sandbox as the other backends: bubblewrap and Landlock on Linux,
   Seatbelt on macOS, refused elsewhere.
2. The agent's home is its **profile**, a private directory beside Agent 206's
   state (`~/.agent206-acp-agents/<agent>/home` with the default data
   directory). Only that agent's sandbox mounts it; Agent 206 state, your real
   home, `~/.claude`, `~/.codex` and other credential stores stay hidden. The
   agent starts without your existing settings, hooks, plugins or MCP servers.
3. The sandbox has no network except a loopback tunnel proxy. The proxy opens
   HTTPS `CONNECT` tunnels only to the agent's listed hosts on port 443, so the
   agent talks to its vendor end to end encrypted and nothing else. A listed
   name that resolves to a loopback, private or link-local address is refused
   too, so a host entry cannot open a way into your own network. Commands the
   agent runs share that limit. A host it was refused is shown as backend
   activity, so you can see what it tried to reach and add a host it needs.
4. Agent 206 sends the conversation (the mode prompt, then the transcript and
   the answered message's images when the agent accepts images) as one ACP
   prompt and streams the reply into the conversation.
5. Agent 206 advertises no client filesystem or terminal: the agent uses its own
   tools, confined by the sandbox to the conversation's grants (read or edit
   the project, run commands). When the agent asks permission, Agent 206 allows
   reads, edits and commands the conversation grants and refuses everything
   else, including fetches and mode switches. The agent's own approval logic is
   never the security boundary.

Each turn uses a fresh ACP session; the ten-minute limit and output bounds of
the other backends apply. Delegated conversations cannot use outside agents,
and neither can conversations bound to a messenger chat, since other people can
write there and the agent runs on your personal sign-in.

## Set up an agent

Install the agent in a dedicated directory outside your projects (for example
an npm prefix with its own Node, or a vendor binary), then:

```sh
agent206 backend presets                 # bundled agents, their arguments and hosts
agent206 backend configure acp --agent gemini \
  --executable "$GEMINI_INSTALL/bin/gemini" --runtime-root "$GEMINI_INSTALL"
agent206 backend login gemini            # the vendor's own sign-in, in this terminal
agent206 backend select "$THREAD_ID" acp --agent gemini --read --write
```

`backend configure acp` starts from the preset with that ID. `--label`,
`--arg`, `--login-program`, `--login-arg` and `--host` replace the preset's
values; an ID that is not a preset needs `--label`. Hosts are DNS names; an
entry with a leading dot (`.example.com`) also allows names under it.

An agent installed with npm starts from a script whose first line is
`#!/usr/bin/env node`; the sandbox cannot follow that line without letting the
agent run commands. Point `--executable` at the installation's own `node` and
`--adapter-script` at the package's entry script instead, for example
`--executable "$PREFIX/bin/node" --adapter-script "$PREFIX/lib/node_modules/@google/gemini-cli/dist/index.js"`.
A native binary needs no entry script.

`backend login` must run on the gateway's computer. It runs the agent's own
sign-in program (the preset's `login_program` from the same directory, or the
agent itself) in your terminal, with its home pointed at the agent's profile.
The program runs in a sandbox too: it can write only its profile, sees none of
Agent 206's state, your home or your other credential stores, and cannot start
other programs, but it has the network so the vendor's sign-in can complete,
including a browser page that answers on a loopback port. Run from a terminal,
it gets a terminal of its own relayed to yours, so prompts for hidden input
work.
That matters because the agent can change files in its own profile during
runs, and the sign-in program reads them. The browser page, device code or API
key prompt is the vendor's. Agent 206 does not read, copy or store what it
saves.

In the desktop app, the conversation details' backend picker lists each
configured agent by name.

## Use Agent 206 from an editor

The other direction: an ACP client such as Zed drives Agent 206 over stdio with
Agent 206 acting as an ACP v1 agent.

```sh
agent206 acp                 # full multi-session ACP v1 server (INT-018)
agent206 acp "$THREAD_ID"    # pinned to one existing conversation (INT-017)
```

Configure your editor to start either command as a custom ACP agent. Every
session operation runs through the gateway's standard command API so
conversation grants, mode ceilings, live API-catalog model validation and tool
approvals always remain enforced by the gateway:

- **Multi-session lifecycle (`agent206 acp`)**:
  - `session/list` lists conversations visible on the gateway (ID, title,
    working directory/project, ISO-8601 updated timestamp, and `_meta` fields
    for mode, agent, run state, project, model and effort) with optional `cwd`
    filtering and `cursor` / `_meta.limit` pagination.
  - `session/new` creates a new conversation through `Command::CreateThread`
    with gateway-default capabilities (never widening project or secret grants).
  - `session/load` attaches to an existing conversation, preserves its grants
    and state, and replays its message and tool-call history via
    `session/update` notifications before returning.
  - `session/resume` reattaches to an existing conversation without replaying
    previous messages.
  - `session/fork` branches an existing conversation into a new gateway thread
    while preserving the source conversation's append-only history (attaching a
    bounded frozen snapshot of the source transcript on the forked session's
    first turn without mutating the source conversation).
  - `session/close` cancels any active prompt run started by that ACP session
    handle and detaches the handle without deleting the conversation or
    bypassing gateway policy.
- **Pinned single-conversation mode (`agent206 acp "$THREAD_ID"`)**:
  - Confines the editor strictly to that one existing conversation.
    `session/list` returns only that thread, `session/new` binds to it,
    `session/load` and `session/resume` refuse any other thread ID, and
    `session/fork` is disabled.
- **Session configuration & slash commands**:
  - `session/set_mode` switches among gateway-permitted modes (`chat`, `plan`,
    `code`, `review`, `research`), refusing agent-only modes (`operate`,
    `manage`) and fixed-mode staffed/helper threads.
  - `session/set_model` selects a model strictly from the gateway's live
    provider API catalogs (`<provider-uuid>/<model-id>` or an unambiguous model
    ID) and refuses unlisted or expired-catalog models with a structured
    JSON-RPC error.
  - `session/set_config_option` exposes typed selectors for `mode`, `model` and
    `thought_level` (strictly the API-advertised `reasoning_efforts` of the
    selected model, plus `auto`).
  - `available_commands_update` advertises slash commands (`/compact`,
    `/rename`, `/mode`, `/model`, `/effort`, `/pause`, `/resume`, `/stop`),
    which execute through gateway commands; a leading `//` escapes a literal
    `/`.
- **Multimodal prompts, streaming, approvals and elicitation**:
  - Prompts accept text, embedded text resources, linked resources and base64
    PNG, JPEG, GIF or WebP images within the `RUN-070` limits (at most 4 images
    per prompt, 2 MiB each, magic-byte sniffed and MIME-checked before reaching
    the gateway). Audio, binary resources, oversized images and mismatched or
    unsupported MIME types are refused.
  - Replies stream back as reasoning (`agent_thought_chunk`), text
    (`agent_message_chunk`), backend activity and bounded tool calls.
  - Pending tool approvals are forwarded as `session/request_permission`
    requests (`Allow` / `Deny`) and resolved strictly with the gateway's
    single-use approval ID and exact argument digest. Dismissing or cancelling
    denies the call.
  - Pending `ask_user` prompts are forwarded as form-mode `elicitation/create`
    requests when the client advertises form elicitation (falling back to
    `session/request_permission` for choice-only prompts on clients without
    elicitation), answered strictly via `Command::AnswerPrompt` with the
    prompt's single-use ID.
  - Cancelling in the editor stops only the run that prompt started.
  - The editor cannot install MCP servers (non-empty `mcpServers` is refused on
    all session lifecycle requests), and Agent 206 requests no client
    filesystem or terminal access.

## Terms of use

Each vendor's terms decide what a third-party client may do with their agent.
Agent 206 follows the pattern every vendor below allows: it launches your own
unmodified installation of the vendor's agent, which you signed in to through
the vendor's own flow, on your own computer, for your own work. It never offers
a vendor's login itself, never reads or stores vendor tokens, never routes one
person's sign-in for anyone else and never pools or resells usage. Do not share
an agent's sign-in with other people through Agent 206 (for example by letting
others message a conversation that runs on it).

Summaries as of 2026-12-08; read the linked terms before relying on them.

| Agent | How Agent 206 runs it | What the vendor says |
| --- | --- | --- |
| Claude Code | `claude-agent-acp` (the ACP adapter for Anthropic's Agent SDK); sign in with `claude`, then `/login` | Anthropic's [legal and compliance page](https://code.claude.com/docs/en/legal-and-compliance) lets a user sign the unmodified Claude Code in with their own subscription. It forbids third-party developers from offering claude.ai login in their apps, routing requests through Free, Pro, Max or Ultra credentials on behalf of their users, or collecting, storing or intermediating claude.ai credentials; sign-in must complete through Anthropic's own flow. Since 2026 programmatic subscription use (the Agent SDK, `claude -p`, third-party tools) draws on a monthly Agent SDK allowance billed at API rates, then optional extra usage ([report](https://venturebeat.com/technology/anthropic-reinstates-openclaw-and-third-party-agent-usage-on-claude-subscriptions-with-a-catch)). Advertised limits assume ordinary individual use. The Claude Agent backend instead uses an Anthropic API key, which is always allowed. |
| Codex | `codex-acp`; sign in with `codex login` | OpenAI documents the [Codex app-server](https://learn.chatgpt.com/docs/app-server) for integrating Codex into your own product and asks integrators to identify their client. It publishes no restriction like Anthropic's on ChatGPT sign-in through third-party clients; use stays under your OpenAI account and its terms. |
| Gemini CLI | `gemini --acp`; sign in by running `gemini` once | Google treats [using third-party software to harvest or piggyback on Gemini CLI's OAuth](https://github.com/google-gemini/gemini-cli/discussions/20632) as a violation, and has suspended accounts for it. Running the real `gemini` in its own ACP mode is Google's own client; which terms apply depends on the sign-in ([Gemini CLI terms](https://google-gemini.github.io/gemini-cli/docs/tos-privacy.html)). |
| Antigravity | `agy acp`; sign in with `agy acp --login` | Google's [Antigravity ACP guide](https://antigravity.google/docs/cli/acp) documents `agy acp` for ACP clients. Google has banned accounts that reached Antigravity quota through third-party tools or proxies; Agent 206 runs only the real `agy`, which talks to Google itself. |
| GitHub Copilot CLI | `copilot --acp --stdio`; sign in with `copilot login` | GitHub's [ACP server reference](https://docs.github.com/en/copilot/reference/copilot-cli-reference/acp-server) lists custom frontends among its uses (public preview). Your Copilot plan and GitHub's terms apply. |
| Cline | `cline --acp`; sign in with `cline auth` | Cline's [ACP guide](https://docs.cline.bot/usage/acp) supports any ACP client and reuses `cline auth` credentials. The account or API key you sign in with keeps its own terms. |
| OpenCode | `opencode acp`; sign in with `opencode auth login` | Open source. Add the hosts of each model provider you sign it in to; each provider's own terms apply. |

The registry at [agentclientprotocol.com](https://agentclientprotocol.com/get-started/agents)
lists more agents (Kiro, Kimi, Junie, Goose, Qwen Code and others). Any of them
can be configured with its own ID, label, arguments and hosts.

## Limits

- Tested with a mock ACP agent in the real Linux and macOS sandboxes, not with
  installed vendor releases or real accounts. Bundled host lists are a starting
  point; a vendor may need another host, which the refused-host activity names.
- Vendors that keep their sign-in in the macOS Keychain rather than in their
  home directory may not find it inside the Seatbelt sandbox; this has not been
  tried.
- Clients that ignore `HTTPS_PROXY` cannot reach their vendor. Agent 206 sets the
  usual proxy variables and `NODE_USE_ENV_PROXY=1` for Node.
- Permission requests are decided by the grants, not shown to you; questions an
  agent asks are not mapped to Agent 206's prompts yet. Titles the agent gives
  its requests are shown as activity with credentials redacted.
- A sign-in program that opens your browser itself may not manage to from
  inside the sandbox; copy the address it prints instead.
- Usage and cost are the vendor's to report and are not counted as Agent 206
  provider spending.
