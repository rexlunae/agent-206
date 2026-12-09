# Hermes Agent features and Agent 206 coverage

Reviewed 2026-12-03 against the [Hermes Agent feature overview](https://hermes-agent.nousresearch.com/docs/user-guide/features/overview) and the official feature documentation linked from it. This is a product comparison, not a goal of copying Hermes' implementation or security model. Agent 206 keeps its gateway-owned policy, explicit user grants, isolated WASM extensions, separate vault broker, and API-sourced model facts.

## Core agent experience

| Hermes feature | Agent 206 coverage | GUI surface and material difference |
| --- | --- | --- |
| Toolsets: terminal, file editing, web search, memory, delegation | Native streamed tool loop with planning, clarification and status tools; sandboxed command execution; project workspace, Git, web-search and memory extensions; MCP tools; per-tool Allow/Ask/Deny | Conversation inspector, traces and approval inbox; Extensions and Connections. Tools default to denied and require both extension/user and conversation grants. There is no separate consolidated toolset editor. |
| Sessions and continuity | Persisted gateway-owned conversations and tool history shared across connected desktop, web, TUI and CLI clients; searchable conversations/messages; context compaction and visible summaries | Conversations, Activity, conversation inspector and context controls. External coding-agent runtime session resume is not implemented. |
| Skills | Profile-level AgentSkills/OpenClaw-compatible packages, reviewed content and supporting files, digest-pinned approvals | Extensions → Skills. No registry install, `/learn`, agent-created skills or project-scoped skills yet. |
| Persistent memory | Project-scoped `MEMORY.md` and `memory/**/*.md`, BM25 search, bounded reads, and append-only notes | Project memory page plus the bundled extension. It is not injected automatically or shared across projects; reading and writing require separate extension grants. |
| Context files | Bounded, symlink-confined project instructions (`AGENTS.md`, `CLAUDE.md`, `PROJECT.md`, `TOOLS.md`; `SOUL.md`/`IDENTITY.md` are offered as an agent's personality instead) with provenance | Conversation context popover. `USER.md`, `MEMORY.md`, daily memory, and `HEARTBEAT.md` are deliberately not silently loaded. |
| Context references (`@file`, folders, diffs, URLs) | Text/image attachments, document previews, project workspace tools, Git tools and web search | Composer attachments and Documents & Git. Inline reference expansion is not implemented. |
| Checkpoints and rollback | Not implemented | No automatic workspace snapshots or `/rollback`; users retain normal Git and file recovery workflows. |
| Context management | API-reported context usage, automatic/manual compaction, visible summaries, run limits and pre-compaction memory flush | Conversation composer and context/usage popovers. Unknown model limits stay unknown. |

## Automation and delegation

| Hermes feature | Agent 206 coverage | GUI surface and material difference |
| --- | --- | --- |
| Scheduled tasks | One-time, interval, cron, heartbeat and extension-trigger jobs; pause/resume, run history, run-now and optional messenger delivery | Schedules. Each execution uses the conversation's current grants and budget; it cannot grant itself access. Attaching skills to jobs is not implemented. |
| Subagent delegation and specialist bots | Delegated conversations, hierarchical grants/budgets, cancellation, steering, TOML-backed agent profiles and teams, and project goals with profile/team-assigned work items | Conversation inspector, Running work, Modes, Teams and the project Work board. Profiles and teams can be edited in the GUI and CLI. Work items start beneath their project coordinator and retain a link to the delegated conversation; statuses remain user-maintained. There are no persistent bot chats, bot-to-bot messaging, member handoff, or group-chat workflow. Delegates cannot exceed parent authority. |
| Code execution | Native `execute_command` and persistent process tools under OS sandboxing and approval | Conversation tool trace and approval inbox. No arbitrary Python `execute_code` RPC surface. |
| Event hooks | Scheduled extension triggers for supported workspace-file and public-page changes | Schedules and Extensions. No generic lifecycle hook system or arbitrary hook scripts. |
| Batch processing / trajectory generation | Not implemented | No bulk prompt runner or training-data export UI. |

## Media, web, and messaging

| Hermes feature | Agent 206 coverage | GUI surface and material difference |
| --- | --- | --- |
| Browser automation | Sandboxed development-server preview; public web search and extension fetch | Browser and Connections. The preview has no vault credentials or agent automation/injection; it is not a general browsing agent. |
| Vision and image attachments | Bounded PNG/JPEG/GIF/WebP message attachments for models whose API advertises image input | Conversation composer. Clipboard image paste, PDF and audio attachments are not implemented. |
| Image generation, voice, wake word, and text-to-speech | Not implemented | No generation, microphone, wake-word listener, or audio playback controls. |
| Messaging bots | Telegram, Matrix (unencrypted rooms only), Discord, Slack, IRC, Signal CLI, Beeper Desktop, and send-only webhook integrations | Messengers, scheduled delivery and `send_message` approvals. Each channel has explicit per-chat/sender allowlists and brokered credentials. |
| Desktop and web surfaces | Shared desktop/web/TUI component tree; web access is opt-in HTTPS with vault-authenticator sign-in | Hermes separates its native Desktop workspace, browser Webapp, and admin-oriented Web Dashboard. Agent 206 shares its application UI across clients; remote web access remains single-user and opt-in. |

## Integrations and customization

| Hermes feature | Agent 206 coverage | GUI surface and material difference |
| --- | --- | --- |
| MCP | User-configured stdio servers, per-tool policy, scoped tools and OS sandboxing | Extensions → MCP servers and conversation tool permissions. Streamable HTTP, vault-brokered server credentials, resources and prompts are not implemented. |
| Provider routing and fallback | Hosted/local/custom connection presets, API model discovery and per-thread model selection; transient pre-response retries stay on the same model | Connections. No provider routing policy, fallback chain, OAuth account flow or credential pool; failover is not silent, and model facts remain API-sourced. |
| Credential pools and external memory providers | Not implemented as dedicated systems | Credentialed access is brokered and destination-bound; users can connect an MCP server or build an extension, but there is no key rotation pool or native memory-provider selector. |
| Prompt caching | Not implemented as an application feature | Provider-side behavior is not presented as a control or guarantee. |
| OpenAI-compatible API server | Not implemented | The gateway exposes its versioned command API, not a public OpenAI-compatible inference endpoint. |
| ACP/IDE integration | Official ACP v1 agent adapter bound to a user-selected existing thread; optional isolated Codex and Claude Agent ACP clients | `agent206 acp THREAD_UUID` serves the conversation over stdio: streamed replies, thoughts and tool calls, approvals as permission requests, text, image and text-resource prompts, and cancellation (docs/acp-agents.md). The adapter cannot install MCP servers and does not bypass gateway policy. |
| Personality and customization | Editable mode prompts, per-thread modes, agent personalities (a project's `SOUL.md`/`IDENTITY.md` offered as its default agent's) and shared future-css themes | Agents and Appearance. Hermes-specific personality packs and user-importable skins are not bundled. |
| Plugins | Versioned WASM extension ABI, reviewed installation/proposals, typed panels, grants and scheduled triggers | Extensions. Third-party registry discovery and signing are not implemented. |

## Practical coverage summary

Agent 206 already provides equivalents for the core agent loop, persistent conversations, skills, scheduled work, delegation, sandboxed code execution, project memory tools, stdio MCP, messaging, multimodal image input, themes and ACP client integration. The GUI also provides project goals and assigned work items without bypassing gateway policy or making project memory ambient.

The largest remaining product gaps are workspace checkpoints/rollback, inline context references, CLI profile/team editing, skill installation/authoring, generic event hooks, batch execution, automated browser control, voice/audio/image generation, HTTP MCP, provider routing/fallback and credential pools, external memory providers, persistent bot/group workflows, an OpenAI-compatible API endpoint, and an extension registry. These are documented as gaps rather than implied by placeholders. Implementations should be evaluated individually against Agent 206's process isolation, explicit authorization and truthful capability-reporting requirements.

## Sources

- [Features overview](https://hermes-agent.nousresearch.com/docs/user-guide/features/overview)
- [Tools and toolsets](https://hermes-agent.nousresearch.com/docs/user-guide/features/tools)
- [Desktop](https://hermes-agent.nousresearch.com/docs/user-guide/desktop)
- [Sessions](https://hermes-agent.nousresearch.com/docs/user-guide/sessions)
- [Skills](https://hermes-agent.nousresearch.com/docs/user-guide/features/skills)
- [Memory](https://hermes-agent.nousresearch.com/docs/user-guide/features/memory)
- [Context files](https://hermes-agent.nousresearch.com/docs/user-guide/features/context-files)
- [Context references](https://hermes-agent.nousresearch.com/docs/user-guide/features/context-references)
- [Checkpoints and rollback](https://hermes-agent.nousresearch.com/docs/user-guide/checkpoints-and-rollback)
- [Scheduled tasks](https://hermes-agent.nousresearch.com/docs/user-guide/features/cron)
- [Delegation](https://hermes-agent.nousresearch.com/docs/user-guide/features/delegation)
- [Bot mode](https://hermes-agent.nousresearch.com/docs/user-guide/bot-mode)
- [Messaging](https://hermes-agent.nousresearch.com/docs/user-guide/messaging)
- [Web dashboard](https://hermes-agent.nousresearch.com/docs/user-guide/features/web-dashboard)
- [Browser automation](https://hermes-agent.nousresearch.com/docs/user-guide/features/browser)
- [Voice mode](https://hermes-agent.nousresearch.com/docs/user-guide/features/voice-mode)
- [Vision](https://hermes-agent.nousresearch.com/docs/user-guide/features/vision)
- [Image generation](https://hermes-agent.nousresearch.com/docs/user-guide/features/image-generation)
- [Text-to-speech](https://hermes-agent.nousresearch.com/docs/user-guide/features/tts)
- [Wake word](https://hermes-agent.nousresearch.com/docs/user-guide/features/wake-word)
- [Event hooks](https://hermes-agent.nousresearch.com/docs/user-guide/features/hooks)
- [Batch processing](https://hermes-agent.nousresearch.com/docs/user-guide/features/batch-processing)
- [MCP integration](https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp)
- [Provider routing](https://hermes-agent.nousresearch.com/docs/user-guide/features/provider-routing)
- [Fallback providers](https://hermes-agent.nousresearch.com/docs/user-guide/features/fallback-providers)
- [Credential pools](https://hermes-agent.nousresearch.com/docs/user-guide/features/credential-pools)
- [API server](https://hermes-agent.nousresearch.com/docs/user-guide/features/api-server)
- [ACP](https://hermes-agent.nousresearch.com/docs/user-guide/features/acp)
- [Personality](https://hermes-agent.nousresearch.com/docs/user-guide/features/personality)
- [Skins](https://hermes-agent.nousresearch.com/docs/user-guide/features/skins)
- [Plugins](https://hermes-agent.nousresearch.com/docs/user-guide/features/plugins)
