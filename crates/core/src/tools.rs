//! Tool calls, their per-conversation permissions and user approvals.
//!
//! The model may *request* a tool call. Whether it runs is decided by the
//! gateway from the user's per-tool permission, the tool host's own policy and
//! the conversation's capability grant; an `Ask` call additionally waits for a
//! [`Command::ResolveApproval`](crate::Command::ResolveApproval) from a trusted
//! client. Nothing here lets an agent approve its own request.
use crate::{Capability, ErrorReport, Id};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// How a tool may run in one conversation, ordered from most to least
/// restrictive so that combining policies is [`Ord::min`].
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ToolPermission {
    /// Never offered to the model; a call is refused.
    #[default]
    Deny,
    /// Each call waits for the user's approval of that exact call.
    Ask,
    /// Calls run without asking, within the conversation's grants.
    Allow,
}
impl ToolPermission {
    pub const ALL: [Self; 3] = [Self::Deny, Self::Ask, Self::Allow];
    pub fn label(self) -> &'static str {
        match self {
            Self::Deny => "Deny",
            Self::Ask => "Ask",
            Self::Allow => "Allow",
        }
    }
}

/// How often a conversation's native runs stop to ask the user before a
/// tool call (D-21, AUTH-035). Ordered from most to least asking, so that
/// combining a conversation's mode with its ancestors' is [`Ord::min`].
///
/// A mode only changes what a tool the user has not set does: the user's
/// own Allow, Ask or Deny for a tool still wins, a host's own Ask (pushing,
/// merging, sending a message, an MCP server's `ask` tools) still asks
/// (only the native command tools' Ask gives way to a mode that runs
/// commands), and
/// a capability outside the conversation's grant is still denied. No mode
/// widens what a conversation may do; it only lowers how often it asks.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    /// Every call asks, reading ones too.
    AskAlways,
    /// Calls that only read run; calls that change something ask.
    #[default]
    AskChanges,
    /// Edits to the conversation's files run without asking too.
    AutoEdits,
    /// Edits and sandboxed commands run without asking, unless the sandbox
    /// would share the host network.
    AutoCommands,
    /// Everything within the grant runs without asking, except tools that
    /// use or manage vault credentials.
    DontAsk,
}
impl ApprovalMode {
    pub const ALL: [Self; 5] = [
        Self::AskAlways,
        Self::AskChanges,
        Self::AutoEdits,
        Self::AutoCommands,
        Self::DontAsk,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::AskAlways => "Ask every time",
            Self::AskChanges => "Ask before changes",
            Self::AutoEdits => "Auto-approve edits",
            Self::AutoCommands => "Auto-approve edits and commands",
            Self::DontAsk => "Don't ask",
        }
    }
    /// One sentence on what the mode does, for a tooltip or a listing.
    pub fn describe(self) -> &'static str {
        match self {
            Self::AskAlways => "Every tool call waits for your approval, even one that only reads.",
            Self::AskChanges => {
                "Tools that only read run; anything that changes files, runs commands or acts elsewhere asks first."
            }
            Self::AutoEdits => {
                "File edits run without asking; commands and anything that acts elsewhere ask first."
            }
            Self::AutoCommands => {
                "File edits and sandboxed commands run without asking; commands with network access, pushes, messages and other outside actions ask first."
            }
            Self::DontAsk => {
                "Everything the conversation is granted runs without asking, except pushes, merges, messages and credential use, which always ask."
            }
        }
    }
    /// What a tool the user has not set gets under this mode, given the
    /// tool's own `default` (Allow if it only reads, Ask otherwise), the
    /// `capabilities` and `side_effects` it declares, and the conversation's
    /// `granted` capabilities. Never looser than Allow nor than the default
    /// for a tool that waits for the user or uses vault credentials.
    pub fn unset(
        self,
        default: ToolPermission,
        capabilities: &BTreeSet<Capability>,
        side_effects: bool,
        granted: &BTreeSet<Capability>,
    ) -> ToolPermission {
        use Capability::*;
        if default != ToolPermission::Ask {
            return match self {
                Self::AskAlways => default.min(ToolPermission::Ask),
                _ => default,
            };
        }
        let within = |allowed: &[Capability]| {
            !side_effects
                && !capabilities.is_empty()
                && capabilities.iter().all(|c| allowed.contains(c))
        };
        let lifted = match self {
            Self::AskAlways | Self::AskChanges => false,
            Self::AutoEdits => within(&[ReadWorkspace, WriteWorkspace]),
            // A command's sandbox shares the host network only with the
            // Network grant (a206-sandbox); such a command still asks.
            Self::AutoCommands => {
                within(&[ReadWorkspace, WriteWorkspace, Execute, GitRead])
                    && !(capabilities.contains(&Execute) && granted.contains(&Network))
            }
            Self::DontAsk => !capabilities
                .iter()
                .any(|c| matches!(c, UseSecret | ManageCredentials)),
        };
        if lifted {
            ToolPermission::Allow
        } else {
            default
        }
    }
}

/// Tools that were renamed, old name to new (RUN-054): a permission the
/// user saved under an old name keeps applying under the new one.
pub const RENAMED_TOOLS: [(&str, &str); 7] = [
    ("subagent_spawn", "helper_spawn"),
    ("subagent_send", "helper_send"),
    ("subagent_list", "helper_list"),
    ("subagent_status", "helper_status"),
    ("subagent_wait", "helper_wait"),
    ("subagent_cancel", "helper_cancel"),
    // Moved into the bundled web extension (D-24).
    ("web_search", "ext__agent206_web__web_search"),
];

/// The tool's current name: the new name of a [renamed](RENAMED_TOOLS)
/// tool, else `name` itself.
pub fn current_tool_name(name: &str) -> &str {
    RENAMED_TOOLS
        .iter()
        .find(|(from, _)| *from == name)
        .map_or(name, |(_, to)| to)
}

/// Move each [renamed](RENAMED_TOOLS) tool's setting to its new name. Where
/// both names are saved, the new name's setting wins. The gateway applies
/// this to what it stores, never to what travels between it and clients,
/// so a record sent back as `expected` stays as the gateway sent it.
pub fn rename_tools(permissions: &mut std::collections::BTreeMap<String, ToolPermission>) {
    for (from, to) in RENAMED_TOOLS {
        if let Some(permission) = permissions.remove(from) {
            permissions.entry(to.to_owned()).or_insert(permission);
        }
    }
}

/// [`rename_tools`] for settings a client sends: only a client from before
/// the rename names a tool by its old name, and means it, so the old name's
/// setting wins over a new one it passed back unread.
pub fn rename_sent_tools(permissions: &mut std::collections::BTreeMap<String, ToolPermission>) {
    for (from, to) in RENAMED_TOOLS {
        if let Some(permission) = permissions.remove(from) {
            permissions.insert(to.to_owned(), permission);
        }
    }
}

/// How much tool work one run (one user message) may do before it stops.
/// These are the user's limits on this conversation, not model facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolBudget {
    /// Model requests per run, the first one included.
    pub rounds: u32,
    /// Tool calls the gateway decides on per run, across all rounds.
    pub tool_calls: u32,
    /// Model tokens per run: input plus output as the provider reports them,
    /// summed over every request of the run, summaries included. `None` sets
    /// no limit. Where one applies, a run whose provider leaves its usage
    /// unknown stops rather than running unmeasured.
    #[serde(default)]
    pub tokens: Option<u64>,
}
impl ToolBudget {
    /// The largest budget the gateway accepts for either limit.
    pub const MAX: u32 = 256;

    /// A budget as the user wrote it: whole numbers the gateway accepts, or
    /// no text for no token limit.
    pub fn read(rounds: &str, tool_calls: &str, tokens: &str) -> Option<Self> {
        let tokens = match tokens.trim() {
            "" => None,
            written => Some(written.parse().ok().filter(|limit| *limit > 0)?),
        };
        let budget = Self {
            rounds: rounds.trim().parse().ok()?,
            tool_calls: tool_calls.trim().parse().ok()?,
            tokens,
        };
        let taken = (1..=Self::MAX).contains(&budget.rounds) && budget.tool_calls <= Self::MAX;
        taken.then_some(budget)
    }

    /// Whether new conversations may start with it: unlike a conversation's
    /// own budget, theirs allows at least one tool call.
    pub fn starts_conversations(&self) -> bool {
        (1..=Self::MAX).contains(&self.rounds)
            && (1..=Self::MAX).contains(&self.tool_calls)
            && self.tokens != Some(0)
    }

    /// Apply another conversation's ceiling without widening either limit.
    pub fn intersect(self, other: Self) -> Self {
        Self {
            rounds: self.rounds.min(other.rounds),
            tool_calls: self.tool_calls.min(other.tool_calls),
            tokens: match (self.tokens, other.tokens) {
                (Some(left), Some(right)) => Some(left.min(right)),
                (finite, None) | (None, finite) => finite,
            },
        }
    }
}
impl Default for ToolBudget {
    fn default() -> Self {
        Self {
            rounds: 8,
            tool_calls: 32,
            tokens: None,
        }
    }
}

/// Where one tool call is in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallState {
    /// Requested by the model; no decision yet.
    Requested,
    /// Waiting for the user to approve or deny it.
    AwaitingApproval,
    Running,
    Succeeded,
    /// The tool, its host or its arguments failed.
    Failed,
    /// Policy or the user refused it; it did not run.
    Denied,
    /// The run was cancelled or stopped before the call finished.
    Cancelled,
    /// Not run because it repeated an earlier call in the same response.
    Skipped,
}
impl ToolCallState {
    /// The call will not change any more.
    pub fn is_final(self) -> bool {
        !matches!(
            self,
            Self::Requested | Self::AwaitingApproval | Self::Running
        )
    }
}

/// One tool call requested by the model, with its outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The provider's call ID, or one the gateway generated when it was
    /// missing or repeated.
    pub id: String,
    /// `id` was generated by the gateway, so it is not sent back to
    /// providers that match results by their own IDs.
    #[serde(default)]
    pub generated_id: bool,
    /// The model-facing tool name.
    pub tool: String,
    /// The arguments as the JSON object text that runs (after healing), or
    /// the bounded raw text when it could not be parsed.
    pub arguments: String,
    /// Binds approvals to this exact tool name and argument text.
    pub digest: String,
    /// The arguments were repaired before they could be parsed.
    #[serde(default)]
    pub healed: bool,
    pub state: ToolCallState,
    /// The result text the model sees, including failure text.
    #[serde(default)]
    pub output: Option<String>,
    /// Why the call failed or was refused, for clients.
    #[serde(default)]
    pub error: Option<ErrorReport>,
    /// An opaque provider token that must accompany this call when the
    /// conversation is sent back to the same provider.
    #[serde(default)]
    pub signature: Option<String>,
    /// How an output rule reduced `output` before the model saw it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reduction: Option<OutputReduction>,
    /// Credentials removed from the result before the model saw it, by
    /// kind. The removed text is not kept.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redactions: Vec<OutputCount>,
    /// Text in the result that reads as instructions to the model, by kind.
    /// Hidden characters are removed; the rest is kept, and the model is
    /// told it came from the tool.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub injection: Vec<OutputCount>,
    /// How many times in a row the run has made this exact call, once that
    /// reaches the repeat threshold; the model is told when it reads the
    /// result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeated: Option<u32>,
    /// For a `graph_run` call: the graph's steps, in order, each decided
    /// as a call of its own (GRF-026). Providers see only this call's
    /// output, never its steps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<ToolCall>,
    /// When the call started running and when it ended (RUN-081). `None`
    /// for a call that never ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<crate::Timing>,
    /// Bounded advisory notes and trace entries recorded by enabled extension
    /// lifecycle hooks (`PreToolUse` / `PostToolUse`; INT-027, AUTH-042).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hook_notes: Vec<HookNote>,
}

/// One bounded advisory note or trace entry produced by an extension lifecycle hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookNote {
    pub extension: String,
    pub hook: String,
    pub event: crate::extension::HookEvent,
    pub message: String,
}

/// How an output rule reduced a tool result. The reduced text is the call's
/// `output`; the original is not kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputReduction {
    /// The id of the rule that applied.
    pub rule: String,
    /// The rule came from the user's output rules rather than shipping with
    /// the application.
    pub user_rule: bool,
    /// The size of the result before the rule applied.
    pub original_bytes: u64,
    /// The rule's named counts over the lines the model is shown.
    #[serde(default)]
    pub counts: Vec<OutputCount>,
}

/// One named count an output rule reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputCount {
    pub name: String,
    pub count: u64,
}

/// A pending request for the user to approve one tool call. It is bound to
/// the call's ID and argument digest and expires when the run ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// Generated by the gateway; never shown to the model.
    pub id: Id,
    /// The message holding the call.
    pub message: Id,
    pub call: String,
    pub tool: String,
    pub arguments: String,
    pub digest: String,
    /// Capabilities the tool uses, all within the conversation's grant.
    pub capabilities: BTreeSet<Capability>,
    pub requested_at: u64,
}

/// The user's answer to an [`ApprovalRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approve,
    Deny,
}

/// How an approval request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalOutcome {
    /// The user approved the call, or chose an approval mode that no longer
    /// asks for it while it waited (AUTH-037).
    Approved,
    Denied,
    /// The run was cancelled or ended before the user answered.
    Expired,
    /// The tool's permission or the conversation's grant was withdrawn while
    /// the request was waiting; the call did not run.
    Revoked,
}

/// A tool a conversation could use, with how its permission was decided.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolOffer {
    pub name: String,
    pub description: String,
    pub capabilities: BTreeSet<Capability>,
    /// The tool host's own policy (for example an MCP server entry).
    pub host_permission: ToolPermission,
    /// The user's setting for this conversation; unset means `default`.
    pub permission: Option<ToolPermission>,
    /// What the tool gets while the user has not set it: Allow for a tool
    /// that only reads, Ask for one that changes something, never above the
    /// host's policy. `None` from a gateway from before defaults existed,
    /// which denied an unset tool and has no `ResetToolPermission`: clear a
    /// setting there with `SetToolPermission { permission: None }`.
    #[serde(default)]
    pub default: Option<ToolPermission>,
    /// What the gateway enforces: the most restrictive of the above, the
    /// parent conversation's and the capability grant.
    pub effective: ToolPermission,
    /// Capabilities the tool needs that this conversation does not have.
    pub missing: BTreeSet<Capability>,
}

/// The tools a conversation could use and the hosts that could not list theirs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolList {
    pub tools: Vec<ToolOffer>,
    pub unavailable: Vec<UnavailableTools>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnavailableTools {
    /// The host or server that failed, as it names itself.
    pub source: String,
    pub error: ErrorReport,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_permission_saved_under_a_renamed_tool_applies_under_its_new_name() {
        let mut saved: std::collections::BTreeMap<String, ToolPermission> = [
            ("subagent_spawn".to_owned(), ToolPermission::Allow),
            ("subagent_wait".to_owned(), ToolPermission::Allow),
            ("helper_wait".to_owned(), ToolPermission::Ask),
            ("read_file".to_owned(), ToolPermission::Allow),
        ]
        .into();
        rename_tools(&mut saved);
        assert_eq!(
            saved,
            [
                ("helper_spawn".to_owned(), ToolPermission::Allow),
                ("helper_wait".to_owned(), ToolPermission::Ask),
                ("read_file".to_owned(), ToolPermission::Allow),
            ]
            .into()
        );
        let mut sent: std::collections::BTreeMap<String, ToolPermission> = [
            ("subagent_spawn".to_owned(), ToolPermission::Deny),
            ("helper_spawn".to_owned(), ToolPermission::Allow),
        ]
        .into();
        rename_sent_tools(&mut sent);
        assert_eq!(
            sent,
            [("helper_spawn".to_owned(), ToolPermission::Deny)].into()
        );
        assert_eq!(current_tool_name("subagent_cancel"), "helper_cancel");
        assert_eq!(current_tool_name("read_file"), "read_file");
    }

    #[test]
    fn budgets_accept_zero_calls_and_blank_tokens_but_refuse_invalid_limits() {
        assert_eq!(
            ToolBudget::read(" 1 ", "0", " "),
            Some(ToolBudget {
                rounds: 1,
                tool_calls: 0,
                tokens: None
            })
        );
        assert_eq!(
            ToolBudget::read("256", "256", "27").unwrap().tokens,
            Some(27)
        );
        let none = ToolBudget::read("1", "0", "").unwrap();
        assert!(!none.starts_conversations(), "a default calls some tool");
        assert!(ToolBudget::default().starts_conversations());
        for (rounds, calls, tokens) in [
            ("0", "1", ""),
            ("257", "1", ""),
            ("1", "257", ""),
            ("1", "1", "0"),
            ("1.5", "1", ""),
            ("1", "-1", ""),
            ("1", "1", "18446744073709551616"),
        ] {
            assert!(
                ToolBudget::read(rounds, calls, tokens).is_none(),
                "{rounds}/{calls}/{tokens}"
            );
        }
    }
}
