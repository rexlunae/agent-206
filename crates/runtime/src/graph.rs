//! Checking and walking decision graphs (docs/spec/graphs.md): the rules a
//! graph must meet to be saved (GRF-002, GRF-003), placeholders (GRF-024),
//! captures (GRF-025) and conditions (GRF-004). Running the steps is the run
//! engine's (`gateway::graph_run`), which decides each as a model's call.
use a206_core::{
    ErrorKind, ToolCallState,
    graphs::{
        Capture, Condition, GraphDraft, MAX_BRANCHES, MAX_CAPTURE_BYTES, MAX_CAPTURES,
        MAX_CONDITIONS, MAX_GRAPH_BYTES, MAX_INPUT_BYTES, MAX_INPUTS, MAX_NODES, MAX_PATTERN,
        MAX_TEXT, Node, RUN_TOOL, valid_name,
    },
};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// The placeholder scope that names the graph's inputs.
pub const INPUT_SCOPE: &str = "input";

/// Why a graph cannot be saved or run as given.
#[derive(Debug, thiserror::Error)]
pub enum GraphError {
    #[error(
        "`{0}` is not a valid name: use lowercase letters, digits and single `-` or `_`, at most 64 bytes, starting with a letter"
    )]
    Name(String),
    #[error("a graph holds 1 to {MAX_NODES} nodes")]
    Nodes,
    #[error("a graph declares at most {MAX_INPUTS} inputs")]
    Inputs,
    #[error("input `{0}` is declared twice")]
    DuplicateInput(String),
    #[error("`{node}` has more than {MAX_BRANCHES} branches")]
    Branches { node: String },
    #[error("a branch of `{node}` has more than {MAX_CONDITIONS} conditions")]
    Conditions { node: String },
    #[error("`{node}` has more than {MAX_CAPTURES} captures")]
    Captures { node: String },
    #[error("`{node}` declares capture `{capture}` twice")]
    DuplicateCapture { node: String, capture: String },
    #[error("`{0}` names a node the graph does not have")]
    Target(String),
    #[error("node `{0}` cannot be reached from the start")]
    Unreachable(String),
    #[error("`{node}` uses {{{{{placeholder}}}}}, which names no input or capture{hint}")]
    Placeholder {
        node: String,
        placeholder: String,
        hint: &'static str,
    },
    #[error("a pattern of `{node}` is invalid")]
    Pattern {
        node: String,
        #[source]
        cause: regex::Error,
    },
    #[error("a pattern of `{node}` is longer than {MAX_PATTERN} bytes")]
    LongPattern { node: String },
    #[error("capture `{capture}` of `{node}` needs exactly one group in its pattern")]
    Groups { node: String, capture: String },
    #[error("`{node}` names `{RUN_TOOL}`: graphs do not run other graphs")]
    Nested { node: String },
    #[error("`{node}` has no tool name")]
    NoTool { node: String },
    #[error("`{0}` is longer than {MAX_TEXT} bytes")]
    Text(String),
    #[error("the graph is larger than {MAX_GRAPH_BYTES} bytes")]
    TooLarge,
    #[error("`input` is reserved for the graph's inputs and cannot name a node")]
    Reserved,
    #[error("input `{0}` is required")]
    MissingInput(String),
    #[error("the graph has no input `{0}`")]
    UnknownInput(String),
    #[error("input `{0}` must be a string, number or boolean of at most {MAX_INPUT_BYTES} bytes")]
    InputValue(String),
}
impl crate::error::Classified for GraphError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(ErrorKind::InvalidRequest)
    }
}

/// A placeholder found in a text: `{{scope.name}}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placeholder {
    pub scope: String,
    pub name: String,
}
impl Placeholder {
    pub fn text(&self) -> String {
        format!("{}.{}", self.scope, self.name)
    }
}

fn placeholder_pattern() -> &'static Regex {
    static PATTERN: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    // A documented invariant: the pattern is a literal that compiles.
    #[allow(clippy::expect_used)]
    PATTERN.get_or_init(|| {
        Regex::new(r"\{\{([a-z][a-z0-9_-]{0,63})\.([a-z][a-z0-9_-]{0,63})\}\}")
            .expect("placeholder pattern compiles")
    })
}

/// The placeholders in `text`, in order.
pub fn placeholders(text: &str) -> Vec<Placeholder> {
    placeholder_pattern()
        .captures_iter(text)
        .map(|found| Placeholder {
            scope: found[1].to_string(),
            name: found[2].to_string(),
        })
        .collect()
}

/// Replace every placeholder in `text` by `value`'s answer; the first one
/// without a value is returned instead.
pub fn substitute(
    text: &str,
    value: &dyn Fn(&Placeholder) -> Option<String>,
) -> Result<String, Placeholder> {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for found in placeholder_pattern().captures_iter(text) {
        let Some(whole) = found.get(0) else { continue };
        let placeholder = Placeholder {
            scope: found[1].to_string(),
            name: found[2].to_string(),
        };
        let Some(replacement) = value(&placeholder) else {
            return Err(placeholder);
        };
        out.push_str(&text[last..whole.start()]);
        out.push_str(&replacement);
        last = whole.end();
    }
    out.push_str(&text[last..]);
    Ok(out)
}

/// Every string in `value`, for checking and substitution.
fn strings_mut(
    value: &mut Value,
    visit: &mut dyn FnMut(&mut String) -> Result<(), Placeholder>,
) -> Result<(), Placeholder> {
    match value {
        Value::String(text) => visit(text),
        Value::Array(items) => items
            .iter_mut()
            .try_for_each(|item| strings_mut(item, visit)),
        Value::Object(map) => map
            .values_mut()
            .try_for_each(|item| strings_mut(item, visit)),
        _ => Ok(()),
    }
}

/// Every string in `value`, in order.
fn strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| strings(item, out)),
        Value::Object(map) => map.values().for_each(|item| strings(item, out)),
        _ => {}
    }
}

/// `arguments` with every placeholder replaced (GRF-024).
pub fn fill_arguments(
    arguments: &Map<String, Value>,
    value: &dyn Fn(&Placeholder) -> Option<String>,
) -> Result<Map<String, Value>, Placeholder> {
    let mut filled = Value::Object(arguments.clone());
    strings_mut(&mut filled, &mut |text| {
        *text = substitute(text, value)?;
        Ok(())
    })?;
    match filled {
        Value::Object(map) => Ok(map),
        _ => Ok(Map::new()),
    }
}

/// Whether a captured value may go into a later step's arguments
/// (GRF-024): letters, digits and `. _ - / : @ + = , %` only, not starting
/// with `-`, so it cannot end a quoted string, start another command,
/// expand into something else in a shell, or read as an option.
pub fn safe_capture(value: &str) -> bool {
    !value.starts_with('-')
        && value.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '.' | '_' | '-' | '/' | ':' | '@' | '+' | '=' | ',' | '%')
        })
}

fn compile(node: &str, pattern: &str) -> Result<Regex, GraphError> {
    if pattern.len() > MAX_PATTERN {
        return Err(GraphError::LongPattern { node: node.into() });
    }
    regex::RegexBuilder::new(pattern)
        .size_limit(1 << 20)
        .build()
        .map_err(|cause| GraphError::Pattern {
            node: node.into(),
            cause,
        })
}

fn text(field: String, value: &str) -> Result<(), GraphError> {
    if value.len() > MAX_TEXT {
        return Err(GraphError::Text(field));
    }
    Ok(())
}

/// Check a draft against GRF-001 – GRF-003 and GRF-028.
pub fn validate(draft: &GraphDraft) -> Result<(), GraphError> {
    if !valid_name(&draft.name) {
        return Err(GraphError::Name(draft.name.clone()));
    }
    text("description".into(), &draft.description)?;
    if draft.nodes.is_empty() || draft.nodes.len() > MAX_NODES {
        return Err(GraphError::Nodes);
    }
    if draft.inputs.len() > MAX_INPUTS {
        return Err(GraphError::Inputs);
    }
    let mut inputs = BTreeSet::new();
    for input in &draft.inputs {
        if !valid_name(&input.name) {
            return Err(GraphError::Name(input.name.clone()));
        }
        text(format!("input {}", input.name), &input.description)?;
        if !inputs.insert(input.name.as_str()) {
            return Err(GraphError::DuplicateInput(input.name.clone()));
        }
    }
    // Captures each node declares, for checking placeholders.
    let mut captures: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (name, node) in &draft.nodes {
        if !valid_name(name) {
            return Err(GraphError::Name(name.clone()));
        }
        // `{{input.x}}` always names an input, never a node's capture.
        if name == INPUT_SCOPE {
            return Err(GraphError::Reserved);
        }
        if let Node::Tool {
            captures: declared, ..
        } = node
        {
            let mut names = BTreeSet::new();
            for capture in declared {
                if !names.insert(capture.name.as_str()) {
                    return Err(GraphError::DuplicateCapture {
                        node: name.clone(),
                        capture: capture.name.clone(),
                    });
                }
            }
            captures.insert(name.as_str(), names);
        }
    }
    let target = |to: &str| {
        if draft.nodes.contains_key(to) {
            Ok(())
        } else {
            Err(GraphError::Target(to.into()))
        }
    };
    target(&draft.start)?;
    // Placeholders: inputs, captures, and in a finish result outputs.
    let check = |node: &str, found: &Placeholder, finish: bool| -> Result<(), GraphError> {
        let known = if found.scope == INPUT_SCOPE {
            inputs.contains(found.name.as_str())
        } else if found.name == "output" {
            finish
                && draft
                    .nodes
                    .get(&found.scope)
                    .is_some_and(|n| matches!(n, Node::Tool { .. }))
        } else {
            captures
                .get(found.scope.as_str())
                .is_some_and(|names| names.contains(found.name.as_str()))
        };
        if known {
            return Ok(());
        }
        Err(GraphError::Placeholder {
            node: node.into(),
            placeholder: found.text(),
            hint: if found.name == "output" && !finish {
                ": a step's output reaches later arguments only through a capture"
            } else {
                ""
            },
        })
    };
    for (name, node) in &draft.nodes {
        match node {
            Node::Tool {
                tool,
                arguments,
                captures: declared,
                branches,
                otherwise,
            } => {
                if tool.trim().is_empty() {
                    return Err(GraphError::NoTool { node: name.clone() });
                }
                if tool == RUN_TOOL {
                    return Err(GraphError::Nested { node: name.clone() });
                }
                if declared.len() > MAX_CAPTURES {
                    return Err(GraphError::Captures { node: name.clone() });
                }
                if branches.len() > MAX_BRANCHES {
                    return Err(GraphError::Branches { node: name.clone() });
                }
                for Capture {
                    name: capture,
                    pattern,
                } in declared
                {
                    if !valid_name(capture) || capture == "output" {
                        return Err(GraphError::Name(capture.clone()));
                    }
                    if compile(name, pattern)?.captures_len() != 2 {
                        return Err(GraphError::Groups {
                            node: name.clone(),
                            capture: capture.clone(),
                        });
                    }
                }
                let mut texts = vec![];
                strings(&Value::Object(arguments.clone()), &mut texts);
                for text in texts {
                    for found in placeholders(&text) {
                        check(name, &found, false)?;
                    }
                }
                for branch in branches {
                    if branch.when.len() > MAX_CONDITIONS {
                        return Err(GraphError::Conditions { node: name.clone() });
                    }
                    target(&branch.to)?;
                    for condition in &branch.when {
                        match condition {
                            Condition::OutputMatches { pattern } => {
                                compile(name, pattern)?;
                            }
                            Condition::OutputContains { text: wanted } => {
                                text(format!("condition of {name}"), wanted)?;
                            }
                            Condition::Captured { name: capture } => {
                                if !declared.iter().any(|c| &c.name == capture) {
                                    return Err(GraphError::Placeholder {
                                        node: name.clone(),
                                        placeholder: format!("{name}.{capture}"),
                                        hint: "",
                                    });
                                }
                            }
                            Condition::Succeeded | Condition::Failed => {}
                        }
                    }
                }
                if let Some(to) = otherwise {
                    target(to)?;
                }
            }
            Node::Finish { result } => {
                text(format!("result of {name}"), result)?;
                for found in placeholders(result) {
                    check(name, &found, true)?;
                }
            }
            Node::HandBack { note } => text(format!("note of {name}"), note)?,
        }
    }
    // Every node reachable from the start.
    let mut seen = BTreeSet::new();
    let mut queue = vec![draft.start.as_str()];
    while let Some(name) = queue.pop() {
        if !seen.insert(name) {
            continue;
        }
        if let Some(Node::Tool {
            branches,
            otherwise,
            ..
        }) = draft.nodes.get(name)
        {
            queue.extend(branches.iter().map(|b| b.to.as_str()));
            queue.extend(otherwise.as_deref());
        }
    }
    if let Some(lost) = draft.nodes.keys().find(|n| !seen.contains(n.as_str())) {
        return Err(GraphError::Unreachable(lost.clone()));
    }
    let size = rmp_serde::to_vec_named(draft).map_or(usize::MAX, |bytes| bytes.len());
    if size > MAX_GRAPH_BYTES {
        return Err(GraphError::TooLarge);
    }
    Ok(())
}

/// The inputs `graph_run` gave, checked against the declaration, as text.
pub fn inputs(
    draft: &GraphDraft,
    given: &Map<String, Value>,
) -> Result<BTreeMap<String, String>, GraphError> {
    let mut values = BTreeMap::new();
    for (name, value) in given {
        if !draft.inputs.iter().any(|input| &input.name == name) {
            return Err(GraphError::UnknownInput(name.clone()));
        }
        let text = match value {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            Value::Bool(flag) => flag.to_string(),
            _ => return Err(GraphError::InputValue(name.clone())),
        };
        if text.len() > MAX_INPUT_BYTES {
            return Err(GraphError::InputValue(name.clone()));
        }
        values.insert(name.clone(), text);
    }
    if let Some(missing) = draft
        .inputs
        .iter()
        .find(|input| input.required && !values.contains_key(&input.name))
    {
        return Err(GraphError::MissingInput(missing.name.clone()));
    }
    Ok(values)
}

/// What a step left for its branches: its final state and the output the
/// model would have seen.
pub struct StepResult<'a> {
    pub state: ToolCallState,
    pub output: &'a str,
    pub captured: &'a BTreeMap<String, String>,
}

/// Values the captures of a step found in its output (GRF-025): only a
/// successful step's, each the first match's group, at most
/// [`MAX_CAPTURE_BYTES`].
pub fn capture(
    captures: &[Capture],
    state: ToolCallState,
    output: &str,
) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    if state != ToolCallState::Succeeded {
        return found;
    }
    for capture in captures {
        // Saved graphs were checked; a pattern that fails now finds nothing.
        let Ok(pattern) = compile("", &capture.pattern) else {
            continue;
        };
        let value = pattern
            .captures(output)
            .and_then(|groups| groups.get(1))
            .map(|group| group.as_str());
        if let Some(value) = value
            && !value.is_empty()
            && value.len() <= MAX_CAPTURE_BYTES
        {
            found.insert(capture.name.clone(), value.to_string());
        }
    }
    found
}

/// Whether every condition holds for `result` (GRF-004).
pub fn holds(conditions: &[Condition], result: &StepResult<'_>) -> bool {
    conditions.iter().all(|condition| match condition {
        Condition::Succeeded => result.state == ToolCallState::Succeeded,
        Condition::Failed => result.state == ToolCallState::Failed,
        Condition::OutputContains { text } => result.output.contains(text.as_str()),
        Condition::OutputMatches { pattern } => {
            compile("", pattern).is_ok_and(|pattern| pattern.is_match(result.output))
        }
        Condition::Captured { name } => result.captured.contains_key(name),
    })
}

#[cfg(test)]
mod tests;
