# Decision graphs

An agent that keeps doing the same multi-step procedure (build, then test if the
build passed, then open a pull request with the commit the push reported) spends
one model request per step deciding what it already knows. A **decision graph**
is that procedure written down once: tool steps with their arguments, and the
branches to take on each result. The gateway walks the graph itself, without a
model request between steps, and hands the conversation back to the model when
something happens the graph did not plan for (decision D-22).

The tactic comes from Harness Minus Minus (HarnessMM), which represents a harness
as an executable decision graph and reuses actions the model planned ahead of
time ("guarded decision reuse"): a stored call runs when its guard on the
previous result holds, and control returns to the model on abstention, an
error or the end of the graph.

A graph carries no authority. Every step is decided exactly as if the model had
asked for it at that moment (GRF-021), so a graph can only do what its
conversation could already do, and every approval the user would have been
asked for is still asked.

## Graphs

- **GRF-001** A graph MUST have a name (lowercase letters, digits and single
  hyphens or underscores, starting with a letter, at most 64 bytes; node,
  input and capture names follow the same rule), a description, declared inputs (name,
  description, required), a start node and named nodes. A node MUST be one of:
  - a **tool** node: a tool name, its arguments as a JSON object whose string
    values may hold placeholders (GRF-024), captures (GRF-025), ordered
    branches, each a list of conditions and a target node, and an optional
    `otherwise` target;
  - a **finish** node: a result text, which may hold placeholders, returned to
    the model as the run's result;
  - a **hand-back** node: a note to the model, ending the run as handed back
    (GRF-027).
- **GRF-002** A graph MUST be refused when saved unless: its start and every
  branch target name a node; every node is reachable from the start; every
  placeholder names a declared input or a capture some tool node declares;
  every pattern compiles; no tool node names `graph_run`; no node is named
  `input`, which placeholders reserve for inputs. A tool a graph names
  need not be available when it is saved; at run time an unavailable tool hands
  back (GRF-027).
- **GRF-003** Bounds: 32 nodes, 16 inputs, 8 branches and 4 captures per node,
  patterns of 512 bytes, 64 KiB per encoded graph, 64 graphs per owner, and 64
  steps per run. Graphs MAY loop (a retry branch back to an earlier node); the
  step limit ends a loop by handing back.
- **GRF-004** Conditions are: the step succeeded; it failed; its output contains
  a text; its output matches a pattern; a capture of the step found a value.
  Conditions are evaluated on the step's output as the model would have seen
  it, after redaction, injection marking and output rules. A branch whose
  conditions all hold is taken; the first such branch wins; then `otherwise`;
  then the run hands back.

## Ownership and storage

- **GRF-010** Graphs MUST be stored in the gateway's own database, never read
  from project files, skill folders or extension packages, so nothing outside
  the gateway can plant one. Each graph belongs to one owner: the agent whose
  conversation saved it (a helper's nearest agent, as for credentials), or for
  conversations without an agent their project, or else the gateway. A
  conversation sees and runs only its own owner's graphs. Names are unique per
  owner. Deleting an agent MUST delete its graphs and their runs, so an agent
  created later with the same id never inherits them; graphs MUST NOT be
  saved for an agent that does not exist.
- **GRF-011** Saving a graph under a name its owner already uses MUST replace it
  and raise its revision. Its enabled state, its run history and its counts
  stay. A save MAY name the graph and revision it was written from, or that the
  name is still free; when that is no longer so, it MUST be refused and change
  nothing.
- **GRF-012** The user MAY list, read, disable, enable and delete any graph.
  A disabled graph MUST NOT run, and an agent saving over it MUST NOT enable it.

## Running

- **GRF-020** `graph_run` runs a graph of the conversation's owner with the
  inputs the model gives. It is decided like every tool call; it changes nothing
  itself, so it is allowed unless the user says otherwise.
- **GRF-021** Each tool step MUST be decided and run exactly as a model's call to
  that tool at that moment: the conversation's current permission for the tool
  and its capabilities, an Ask approval bound to the step's exact arguments, a
  policy change during the step, the tool-call budget, credential redaction,
  injection marking, output rules and size bounds. The tools offered are
  listed again before each step, so a tool withdrawn while an earlier step
  waited is unavailable (GRF-027) rather than a step that failed. `graph_run`
  itself MUST still be permitted before each step: when the user stops
  permitting it mid-run, no later step runs and the call ends as revoked.
  When a graph spends the tool-call budget, calls the model asked for after
  it in the same response are settled unrun, and the model reads the
  hand-back before the budget ends the run.
- **GRF-022** The gateway MUST NOT send a model request between a graph's steps.
- **GRF-023** A step that was denied, rejected by the user, or revoked while it
  waited or ran MUST hand back, never take a failure branch: a graph does not
  route around a refusal. A cancelled run ends the graph run as cancelled.
- **GRF-024** Placeholders are `{{input.NAME}}` and `{{NODE.CAPTURE}}` in a tool
  node's arguments and in a finish result, and `{{NODE.output}}` in a finish
  result only. A step's output MUST NOT be substituted into a later step's
  arguments except through a capture, so text a tool returned cannot become
  part of a command the graph runs. A capture placed in arguments MUST hold
  only letters, digits and `. _ - / : @ + = , %`, and not start with `-`, so
  even a value a tool chose cannot end a quoted string, start another
  command, expand in a shell or read as an option; any other value hands back.
  Filled-in arguments larger than a model's call may send (64 KiB) hand back.
  After substitution, arguments are converted to the tool's declared types as
  a model's are.
- **GRF-025** A capture names a pattern with exactly one group, applied to a
  successful step's output; its value is the group's first match, at most 256
  bytes. A placeholder whose capture found no value hands back.
- **GRF-026** Steps MUST be recorded under the `graph_run` call, each with its
  own state, arguments, output and approval, and shown there by clients.
  Providers see only the `graph_run` result, never the steps. A step's id is
  its parent's followed by an unguessable suffix, so no call a model names
  can be taken for a step. A restart cancels unfinished steps with their
  parent. The result, with any finish result or hand-back note, is redacted
  for credentials as a tool's output is.
- **GRF-027** The run hands back when no branch is taken, a step is refused
  (GRF-023), a tool is unavailable, a placeholder has no value, the step limit
  is reached or a hand-back node is reached. The `graph_run` result MUST then
  say that it handed back, where and why, which steps ran with their states,
  and the last step's output, so the model can continue from there.
- **GRF-028** A graph step MUST NOT run `graph_run`; graphs do not nest.

## History

- **GRF-040** Each graph MUST keep its last 50 runs: when, conversation,
  revision, outcome (completed, handed back, cancelled), steps run, and where
  and why it handed back; and counts of runs by outcome since it was created.
  `graph_show` reports them so an agent can fix a graph that keeps handing
  back. Runs belong to one graph identity, kept by every save that replaces
  it: a run whose graph was deleted keeps nothing, even after a graph of the
  same name is saved again.

## Tools and clients

- **GRF-050** Agents author graphs with `graph_save` and `graph_delete`, which
  declare side effects, and read them with `graph_list` and `graph_show`.
  `graph_show` MUST fit one tool result: it shows fewer runs, then only node
  names and kinds, and shows one node on request.
- **GRF-060** The app MUST show the graphs of every owner with their nodes,
  branches, revision, enabled state and recent runs, and let the user disable,
  enable and delete them. The CLI MUST offer the same.
- **GRF-061** A conversation MUST show a `graph_run` call with its steps nested
  under it, each with its approval when one is asked.
- **GRF-070** A trigger MAY name a graph to run for its agent instead of a
  message, handing back to a run of the agent when the graph does.
</content>
</invoke>
