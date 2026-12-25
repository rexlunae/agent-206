//! Extension declarations as manifests state them and clients display them.
//!
//! The guest-facing wire values come from `a206-extension-abi`; this module adds
//! the capability-bearing declarations, which only the host interprets.
use crate::Capability;
pub mod words;
pub use a206_extension_abi::{
    Args, Field, HookEvent, HookPayload, HookVerdict, HookVerdictError, MAX_HOOK_FILTER,
    MAX_HOOK_SUMMARY, MAX_HOOK_TEXT, MAX_TRIGGER_CURSOR, Node, ParamKind, Tone, ToolOutput,
    TriggerOutput, UiEvent, Value, View,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// A tool an extension offers to agents and to the CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// Every capability the tool may use. A call runs only when the
    /// effective grant holds all of them.
    #[serde(default)]
    pub capabilities: BTreeSet<Capability>,
    #[serde(default)]
    pub params: Vec<ParamSpec>,
    /// The tool changes something outside the conversation even without a
    /// changing capability (AUTH-031): asks before each call until the user
    /// sets a permission for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub side_effects: bool,
    /// The tool's output is only useful whole (for example structured JSON):
    /// a result that does not fit the conversation's output budget fails
    /// rather than being cut short.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole_output: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParamSpec {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: ParamKind,
    pub description: String,
    #[serde(default)]
    pub required: bool,
}
/// A trigger an extension offers to scheduled jobs, declared like a tool:
/// each check of a job runs it with that job's arguments, and when it fires
/// the job sends what it reported to the job's conversation.
pub type TriggerSpec = ToolSpec;
/// A panel an extension contributes to the Extensions page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelSpec {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub capabilities: BTreeSet<Capability>,
}

/// A lifecycle hook an extension declares in its manifest (INT-027, AUTH-042).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookSpec {
    pub name: String,
    pub event: HookEvent,
    pub description: String,
    /// Optional exact tool name or trailing `*` prefix filter for `PreToolUse`
    /// and `PostToolUse`. Absent or `"*"` matches every tool.
    #[serde(default)]
    pub tool_filter: Option<String>,
    /// Every capability the hook may use. It runs only when the effective
    /// grant holds all of them.
    #[serde(default)]
    pub capabilities: BTreeSet<Capability>,
}
impl HookSpec {
    /// Whether this hook applies to the model-facing tool `tool`.
    pub fn matches_tool(&self, tool: &str) -> bool {
        match self.tool_filter.as_deref() {
            None | Some("*") => true,
            Some(filter) => match filter.strip_suffix('*') {
                Some(prefix) => tool.starts_with(prefix),
                None => tool == filter,
            },
        }
    }
}
