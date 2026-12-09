# Skills

A skill is a folder of instructions for one kind of task, in the AgentSkills /
OpenClaw layout RustyClaw uses: `<name>/SKILL.md` with YAML frontmatter, then
Markdown, plus optional supporting files. Skills are not extensions: they carry
no code Agent 206 runs and they never add permissions. A model following a skill
still works within its thread's grants.

Status: **experimental**. Listing, review and approval work in the CLI and the
desktop/TUI Extensions page, for the profile's skills and for
[project skills](#project-skills). Native runs reach approved skills through the
`skill_list` and `skill_info` tools.

## Installing

Copy a skill folder into the gateway profile's `skills` directory
(`~/.agent206/skills/<name>/SKILL.md` by default; on a remote gateway, its
profile). The folder name must equal the skill's `name`.

```markdown
---
name: release-notes
description: Draft release notes from merged changes.
metadata: {"openclaw": {"emoji": "📝", "requires": {"bins": ["git"]}}}
---

# Release notes
...
```

Recognized frontmatter: `name` (lowercase letters, digits, single hyphens, up
to 64), `description`, and OpenClaw `metadata` (JSON string or mapping) with
`emoji`, `homepage`, `os`, `requires.bins`, `requires.anyBins` and
`requires.env`. Unmet OS and program requirements are shown; they are not
enforced, since tools enforce their own grants. Required environment variables
are shown as expectations: Agent 206 tools never inherit the gateway's
environment, so credentials must come through the vault.

## Approval

Installed skills start **off**. Approval names the package the user reviewed:
`agent206 skills show NAME` prints `SKILL.md`, supporting text files and the package digest, and
`agent206 skills enable NAME --digest HEX` approves it; on the Extensions page,
**Review** opens the package and **Approve this package and enable** approves what is
shown. If any file changed after that review, approval is refused. The digest is
recorded in `settings.toml` (`enabled_skills`); saving settings never changes
it, so approval stays a separate user operation. Any later edit makes the skill
"changed": it is withheld from models until the user reviews and enables it
again. A skill that fails to parse is listed with its error, never silently
dropped.

Each listed skill carries a **pre-install audit** of its whole `SKILL.md`
(`a206-audit`, the same rules as for extension packages): matches such as a
downloaded script piped into a shell, a reverse shell, credential file paths,
instructions to ignore the system prompt or keep something from the user,
invisible characters, key-like values or decoded commands are reported by line
on the skill's card, in `skills list` and after `skills show`. Findings advise
the review; approval works the same either way, and a clean report proves
nothing. Supporting text files are audited too, with relative paths and line
numbers; binary or NUL-containing files are explicitly flagged as uninspected.
The review includes each file's path, size and text where readable, without
executing any content. Installing or editing a skill changes files only, so the page's
**Refresh** re-reads the folders, including those of projects that list no skills
yet, so a project's first skill appears without reopening the page.

Bounds: 256 skill folders, 256 KiB per `SKILL.md`, 1 MiB per supporting file,
128 entries per package, 16 directory levels and 2 MiB total. Symlinks, special
files and unrepresentable paths refuse the entire package rather than producing
a partial audit. Hidden supporting files are included. Approval pins sorted,
length-framed paths and file bytes; adding, removing, renaming or editing a file
withdraws approval. Existing standalone `SKILL.md` approvals remain valid;
packages with supporting files need review again after this upgrade. Model file
reads serve the digest-checked snapshot, without reopening a file after checking
its approval. Pattern matching remains advisory and is not a malware scanner.
Supporting files are read only by relative path inside the skill; absolute paths,
`..` and symlinks are refused, and files are opened without following symlinks
at any step, so a link swapped in during a read cannot reach outside the skill.
A program requirement is met only by an executable file on `PATH`.

CLI: `agent206 skills list | show NAME | enable NAME --digest HEX | disable NAME`,
each with `--project ID-OR-NAME` for a project's skills.

## Project skills

A project can carry its own skills in
`<project root>/.agent206/skills/<name>/SKILL.md`, with the same package
layout, bounds, parsing, audit and digest as profile skills. They are read
through cap-std without following symlinks: a symlinked `.agent206` or `skills`
directory is refused with a typed `Linked` error (a permission denial), never
followed, and every skill folder and file below is opened as profile skills
are.

Approval is a user operation per project. `agent206 skills show NAME --project P`
prints the package and its digest, and `agent206 skills enable NAME --digest HEX
--project P` approves it; `--project` takes the project's id or its exact name
(a name shared by several projects is refused; pass the id). On the Extensions
page each project with skills has its own list below the profile's, with the
same **Review** and **Approve this package and enable** flow. The approval is
recorded under the project's id in `settings.toml` (`enabled_project_skills`),
separate from `enabled_skills`, and saving settings never changes it. It names
the project, the skill and the package digest: approving a package in one
project does not approve the same package in another.

Anyone who can write to the project, including an agent with the workspace
write grant, can add or edit these files. An added skill is listed as off, and
an edit to an approved one makes it "changed" and withdraws it, as for profile
skills, so nothing in the folder reaches a model until the user reviews it.

A conversation is offered a project's approved, unchanged skills only when it
belongs to that project and its effective grant (its grant within its mode's
ceiling and every ancestor's) includes `ReadWorkspace`, the same condition as
for the project's instruction files. That condition is checked again at every
read, so revoking the grant while a call runs withdraws the project's skills at
its next read. The project folder is read for a
conversation only once the user has approved at least one of its skills; from
then on, a folder that cannot be read (for example because it was replaced by
a link) makes the skill tools report that failure rather than leave the
project's skills out silently.

Names never shadow each other. A model sees a project skill as `project:NAME`
in `skill_list` and passes that name to `skill_info`; `NAME` alone is always the
profile skill. A profile skill and a project skill with the same name are both
offered when both are approved, each under its own name.

## Model access

Native runs get two tools, named as in RustyClaw, from the bundled
`agent206.skills` WASM extension. `crates/runtime/src/skill_tool.rs` adapts the
manifest and retains those names; it does not execute the tools natively:

- `skill_list` returns the `<available_skills>` block: names and descriptions of
  approved, unchanged skills, escaped as author text.
- `skill_info` takes `name` and an optional `path`, and returns the skill's
  Markdown body or one UTF-8 supporting file.

Both are offered only while at least one approved skill exists. They declare no
capability, since a skill adds instructions and never authority, and like every
tool they stay denied in a conversation until the user permits them there. Each
call re-reads the file and checks it against its approval, so an edit withdraws
it at once. A result longer than the tool output limit (64 KiB) is refused
rather than cut, because a cut skill would be followed as if it were whole.
The complete index has the same bound. At settlement the run engine also checks
the conversation’s actual remaining output space; a complete result that cannot
fit becomes a typed storage failure, with none of the partial instructions.

Skill host imports are restricted to this builtin and current approval pins
(the profile's, and the conversation's project's as described above).
They confer no general filesystem access. Disabling the builtin withdraws its
tools too. Every invocation uses the standard WASM worker process, fuel/memory
bounds, timeout and cancellation. File reads run off the async executor in a
shared pool capped at two outstanding operations. A stalled OS filesystem call
cannot be forcibly interrupted; a cancelled caller discards its result and
kills its WASM worker, while the read retains its pool permit until it exits.
Read/queue waits expire after ten seconds. Directory failures are surfaced even
when there are no approval pins.

### Skills an agent lists

An agent's definition may list skills by their model-facing name
(`project:NAME` for a project skill). Each run of the agent's conversation adds
an "Offered skills" section after the project instructions with the
`<available_skills>` entries of those skills, in the listed order, that the user
approved, that are unchanged, and that the conversation may read. The section is
built again for every model round, so withdrawing an approval drops the skill
from the next round; a request already built, including its retries after a
failure, is sent as it was. A listed skill that is missing, unapproved or changed is
left out. The folders are read like a skill tool call, under the same time limit
and bound on outstanding reads, and a cancelled run stops waiting for them; a
folder that cannot be read in time leaves the section out and is logged rather
than failing the run. The folders are read only when the Skills extension is on
and at least one listed skill is approved; if approvals or project access change
while they are read, the section is left out of that request. Entries are kept
whole, in order, while the section fits the 64 KiB a `skill_list` result may
take; an entry whose description does not fit is kept by name alone, so
`skill_info` can still load it, and any that do not fit even so are counted as
left out. The list is the one the definition had when the
conversation started (AGT-006); conversations started before agents recorded it
offer none. The section carries each skill's name and description, with
credentials removed as from skill tool results, so approving a skill an agent
lists lets its description reach the agent's model provider without a
`skill_list` call; the instructions and files are only read through
`skill_info`, under the same checks.

The gateway methods `skill_index`, `skill_offers`, `skill_instructions` and
`skill_file` share the same checks. Failures are typed: `Disabled` and `Changed`
are permission denials; malformed skills and arguments are invalid requests.

## Not yet implemented

- ClawHub registry search/install, with pre-install audit.
- Agent-prepared skills (`skill_create`): a model drafts, the user approves.
- Skill-linked vault credentials (`SkillOnly` policy).
