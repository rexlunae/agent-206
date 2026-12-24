//! The tool-host abstraction the gateway run engine calls.
//!
//! A [`ToolHost`] lists tools with JSON Schemas (the provider-facing standard)
//! and runs one call at a time. Hosts never decide whether a call may run:
//! the gateway checks the user's per-tool permission, the host's own policy
//! and the conversation's grant first, and asks the user for `Ask` tools.
//! Hosts receive no handle to the gateway, the vault or approvals, so a tool
//! cannot widen its own authority or approve a call; the subagent tools hold
//! only a [`Delegator`](crate::gateway::Delegator), which cannot either.
//!
//! The WASM extension adapter (`crate::extension_tools`), the MCP client
//! adapter (`crate::mcp_tools`), native command execution
//! (`crate::exec_tool`), approved skills (`crate::skill_tool`) and subagents
//! (`crate::delegation_tool`) are registered by default, with `ask_user`
//! (`crate::prompt_tool`), `extension_propose` (`crate::propose_tool`) and
//! `extension_list` (`crate::extension_list_tool`); the gateway adds the
//! schedule, plan and `send_message` (`crate::message_tool`) tools.
use a206_core::{
    ApprovalMode, Capability, ErrorKind, ErrorReport, Id, Thread, ToolList, ToolOffer,
    ToolPermission, UnavailableTools, folders::FolderAccess,
};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};

/// Longest model-facing tool name; the strictest limit of the supported
/// provider protocols.
pub const MAX_NAME: usize = 64;
pub(crate) const MAX_DESCRIPTION: usize = 4096;
pub(crate) const MAX_SCHEMA: usize = 32 * 1024;
/// Most tools offered to a model in one request.
pub const MAX_TOOLS: usize = 128;
/// Longest tool result text kept in the conversation and sent to the model.
pub const MAX_OUTPUT: usize = 64 * 1024;

/// One tool a host offers.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    /// The model-facing name, unique across hosts. Hosts namespace their own
    /// tools (for example `mcp__server__tool`).
    pub name: String,
    pub description: String,
    /// A JSON Schema for the arguments object.
    pub parameters: Value,
    /// Capabilities the call uses; each must be in the conversation's grant.
    pub capabilities: BTreeSet<Capability>,
    /// The host's own policy, for example a user-configured MCP server entry.
    /// The gateway never enforces anything less restrictive than this.
    pub permission: ToolPermission,
    /// The output is only useful whole (an instruction text, a listing the
    /// model acts on): a result that does not fit is settled as a failed call
    /// rather than cut short.
    pub whole_output: bool,
    /// A call changes something beyond its own result although it declares
    /// no capability that does (it starts a subagent, sends a message).
    /// Such a tool, like one declaring a capability that changes things,
    /// asks before each call until the user sets a permission for it.
    pub side_effects: bool,
    /// A call waits for the user to answer in an app (`ask_user`). Denied
    /// by default in a conversation that a messenger chat drives, or whose
    /// ancestor one does: the chat cannot show the question, and the
    /// messenger waits for the turn, so nobody in it could answer.
    pub waits_for_user: bool,
}

/// Remaining merged folder access once a future timed grant expires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderExpiry {
    pub at: u64,
    pub remaining: Vec<a206_core::folders::FolderAccess>,
}

/// The authority a call runs under.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolScope {
    pub thread: Id,
    /// The root of the conversation's project, if it has one.
    pub workspace: Option<PathBuf>,
    /// The conversation's grant within its mode's ceiling. A host must not use
    /// anything outside it, even for tools that declared nothing.
    pub capabilities: BTreeSet<Capability>,
    /// The directories the user chose whose programs sandboxed commands may
    /// run, besides `/usr/bin` and `/bin`; canonical, from the settings.
    pub programs: Vec<PathBuf>,
    /// Active user-granted folders outside the project this conversation may
    /// access (FILE-001), with whether each permits writing.
    pub folders: Vec<a206_core::folders::FolderAccess>,
    /// Future expiry transitions for active timed folder grants, computed
    /// purely from gateway state so command sandboxes derive their deadline
    /// from the folders they actually mount.
    pub folder_expiries: Vec<FolderExpiry>,
    /// The agent whose work this is: the conversation's agent, or for a
    /// helper the nearest ancestor's (AUTH-082). Credentials the broker
    /// spends for a call are checked against its access lists.
    pub agent: Option<String>,
    /// The open ticket that agent works in this conversation, or for a
    /// helper in the ancestor that carries the agent (TKT-020). Named on
    /// each brokered use, so the broker can match credentials lent for that
    /// ticket (AUTH-085); a closed ticket is never named.
    pub ticket: Option<Id>,
}
impl ToolScope {
    /// Whose work a brokered use is for, when an agent's.
    pub fn use_for(&self) -> Option<a206_broker::UseFor> {
        self.agent.as_ref().map(|agent| a206_broker::UseFor {
            agent: agent.clone(),
            conversation: self.thread,
            ticket: self.ticket,
        })
    }
}

/// What a host lists for a scope.
#[derive(Debug, Clone, Default)]
pub struct ToolListing {
    pub tools: Vec<ToolSpec>,
    /// Sources that could not list their tools, such as a server that failed
    /// to start; the rest of the listing is still usable. The catalog collector
    /// records these reports; hosts return them without logging them again.
    pub unavailable: Vec<UnavailableTools>,
}

/// One authorized call.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolRequest {
    pub call: String,
    pub name: String,
    pub arguments: Map<String, Value>,
    /// The user approved this exact call. Hosts with their own approval
    /// requirement (MCP `ask` tools) may rely on it; it is never set for a
    /// call the user did not approve, except a command the conversation's
    /// approval mode lets run without asking (AUTH-036), which the user
    /// chose for exactly such calls.
    pub approved: bool,
}

/// A tool's result. `is_error` is the tool's own report of failure (for
/// example an MCP `isError` result), not a host failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    pub text: String,
    pub is_error: bool,
}

/// A source of tools.
///
/// Dropping a future returned by [`ToolHost::call`] cancels the call: the host
/// must stop the work it started (close the session, kill the worker), not
/// leave it running detached.
pub trait ToolHost: Send + Sync + 'static {
    fn list<'a>(&'a self, scope: &'a ToolScope) -> BoxFuture<'a, ToolListing>;
    /// Run one call. A host failure is an [`ErrorReport`] so its kind and
    /// cause chain survive the extension or server boundary intact.
    fn call<'a>(
        &'a self,
        scope: &'a ToolScope,
        request: ToolRequest,
    ) -> BoxFuture<'a, Result<ToolOutput, ErrorReport>>;
    /// Grants changed. A host that keeps work running between calls stops
    /// whatever a conversation's current scope, from `scope`, no longer
    /// covers; `None` means the conversation is gone. Called under the
    /// gateway's state lock, so it returns promptly and never calls back
    /// into the gateway.
    fn rescope(&self, _scope: &dyn Fn(Id) -> Option<ToolScope>) {}
}

/// Why a listed tool is not offered.
#[derive(Debug, thiserror::Error)]
pub enum OfferError {
    #[error("tool names must be 1–64 ASCII letters, digits, `_` or `-`")]
    Name,
    #[error("tool `{0}` is offered by more than one host")]
    Duplicate(String),
    #[error("tool `{0}` has a description or schema that is too large")]
    TooLarge(String),
    #[error("tool `{0}` has a parameter schema that is not an object schema")]
    Schema(String),
    #[error("more than {MAX_TOOLS} tools are available; the rest are not offered")]
    TooMany,
}
impl crate::error::Classified for OfferError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(ErrorKind::Protocol)
    }
}

/// A tool the gateway can route a call to.
#[derive(Clone)]
pub(crate) struct Routed {
    pub spec: ToolSpec,
    pub host: Arc<dyn ToolHost>,
}

/// Every host's tools for one scope, keyed by model-facing name.
#[derive(Clone, Default)]
pub(crate) struct Catalog {
    pub tools: BTreeMap<String, Routed>,
    pub unavailable: Vec<UnavailableTools>,
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Collect and validate the tools of every host. A name offered twice is
/// offered by neither host: routing it to either would be a guess.
pub(crate) async fn catalog(hosts: &[Arc<dyn ToolHost>], scope: &ToolScope) -> Catalog {
    let mut catalog = Catalog::default();
    let mut duplicates = BTreeSet::new();
    let refuse = |catalog: &mut Catalog, error: OfferError| {
        catalog.unavailable.push(UnavailableTools {
            source: "gateway".into(),
            error: crate::error::handle("list_tools", &error),
        });
    };
    for host in hosts {
        let listing = host.list(scope).await;
        // Record before awaiting another host: cancellation may drop the collector.
        for unavailable in &listing.unavailable {
            let _source = tracing::warn_span!("tools", source = %unavailable.source).entered();
            crate::error::record("list_tools", &unavailable.error);
        }
        catalog.unavailable.extend(listing.unavailable);
        for spec in listing.tools {
            if !valid_name(&spec.name) {
                refuse(&mut catalog, OfferError::Name);
                continue;
            }
            let schema = serde_json::to_vec(&spec.parameters).map_or(usize::MAX, |s| s.len());
            if spec.description.len() > MAX_DESCRIPTION || schema > MAX_SCHEMA {
                refuse(&mut catalog, OfferError::TooLarge(spec.name));
                continue;
            }
            if spec.parameters.get("type").and_then(Value::as_str) != Some("object") {
                refuse(&mut catalog, OfferError::Schema(spec.name));
                continue;
            }
            if duplicates.contains(&spec.name) || catalog.tools.contains_key(&spec.name) {
                catalog.tools.remove(&spec.name);
                if duplicates.insert(spec.name.clone()) {
                    refuse(&mut catalog, OfferError::Duplicate(spec.name));
                }
                continue;
            }
            catalog.tools.insert(
                spec.name.clone(),
                Routed {
                    spec,
                    host: host.clone(),
                },
            );
        }
    }
    if catalog.tools.len() > MAX_TOOLS {
        let keep: BTreeMap<_, _> = std::mem::take(&mut catalog.tools)
            .into_iter()
            .take(MAX_TOOLS)
            .collect();
        catalog.tools = keep;
        refuse(&mut catalog, OfferError::TooMany);
    }
    catalog
}

/// The capabilities a conversation's tools may use: its grant within its
/// mode's ceiling, intersected with every ancestor's current grant within
/// that ancestor's ceiling. A delegated thread was attenuated when it was
/// created; intersecting again at each decision means a grant its parent
/// loses later is lost by the child too.
pub(crate) fn scope_capabilities(thread: &Thread, ancestors: &[&Thread]) -> BTreeSet<Capability> {
    let own = |t: &Thread| -> BTreeSet<Capability> {
        let ceiling = t.mode.ceiling();
        let mut held = t.grant.capabilities.clone();
        Capability::implied(&mut held);
        held.retain(|c| ceiling.contains(c));
        held
    };
    ancestors.iter().fold(own(thread), |granted, ancestor| {
        granted.intersection(&own(ancestor)).copied().collect()
    })
}

/// What a tool the user has not set gets: Allow for a tool whose calls only
/// read, Ask for one that changes something, never above the host's policy;
/// Deny for one that waits for the user where a messenger chat drives the
/// conversation (see [`ToolSpec::waits_for_user`]).
pub(crate) fn unset_permission(
    spec: &ToolSpec,
    thread: &Thread,
    ancestors: &[&Thread],
) -> ToolPermission {
    let chat = std::iter::once(thread)
        .chain(ancestors.iter().copied())
        .any(|t| t.chat.is_some());
    if spec.waits_for_user && chat {
        return ToolPermission::Deny;
    }
    let changes = spec.side_effects || spec.capabilities.iter().any(|c| c.changes_things());
    let default = if changes {
        ToolPermission::Ask
    } else {
        ToolPermission::Allow
    };
    default.min(spec.permission)
}

/// Deny for a tool that a helper's delegator did not name, when `t` is such
/// a helper (INV-011); `None` when `t` sets no task scope or named `tool`.
/// A helper's report to its parent is never left out (RUN-059). An explicit
/// setting on `t` still wins over this.
pub(crate) fn task_scope(t: &Thread, tool: &str) -> Option<ToolPermission> {
    match &t.named_tools {
        // A name saved before a tool was renamed still names it.
        Some(named)
            if !named
                .iter()
                .any(|n| a206_core::tools::current_tool_name(n) == tool)
                && tool != crate::delegation_tool::REPORT =>
        {
            Some(ToolPermission::Deny)
        }
        _ => None,
    }
}

/// What `t` gives `spec` when the user has not set it there: the task
/// scope's Deny for a tool its delegator did not name, otherwise the tool's
/// own default ([`unset_permission`]) for `thread`.
/// Under `t`'s approval mode (D-21, AUTH-035), which may lift a default Ask
/// for some tools, never a host's own Ask nor a task scope's Deny.
fn unset_in(
    spec: &ToolSpec,
    t: &Thread,
    thread: &Thread,
    ancestors: &[&Thread],
    granted: &BTreeSet<Capability>,
) -> ToolPermission {
    task_scope(t, &spec.name).unwrap_or_else(|| {
        let default = unset_permission(spec, thread, ancestors);
        under_mode(spec, t.approval_mode, default, granted)
    })
}

/// `default` for `spec` under `mode`, given the conversation's `granted`
/// capabilities. A tool that itself waits for the user (a question) keeps
/// its default: asking before asking adds nothing. The host's own policy
/// still caps the result, except a command tool's ([`mode_lifts_host`]).
fn under_mode(
    spec: &ToolSpec,
    mode: ApprovalMode,
    default: ToolPermission,
    granted: &BTreeSet<Capability>,
) -> ToolPermission {
    if spec.waits_for_user {
        return default;
    }
    let host = if mode_lifts_host(spec) {
        ToolPermission::Allow
    } else {
        spec.permission
    };
    mode.unset(default, &spec.capabilities, spec.side_effects, granted)
        .min(host)
}

/// Whether `spec` is a native command tool whose host Ask only an approval
/// mode may lift (D-21, AUTH-036): the user's own Allow for it stays capped
/// at Ask, as before modes existed, and every other host's Ask (pushing,
/// posting, an MCP server's `ask` tools) stands under every mode.
pub(crate) fn mode_lifts_host(spec: &ToolSpec) -> bool {
    spec.permission == ToolPermission::Ask
        && crate::exec_tool::COMMANDS.contains(&spec.name.as_str())
}

/// Whether a call that runs without asking under `permission` runs only
/// because the conversation's approval mode lifted a command tool's Ask.
/// The command host takes that as approval of the call (AUTH-036); no other
/// host's call is ever marked approved without the user's answer.
pub(crate) fn lifted_by_mode(permission: ToolPermission, spec: &ToolSpec) -> bool {
    permission == ToolPermission::Allow && mode_lifts_host(spec)
}

/// The permission the gateway enforces for `spec` in `thread`: the most
/// restrictive of the user's setting, every ancestor's setting, the host's
/// policy, and deny if any capability is missing from the grant of the
/// thread or of any ancestor. A tool the user has not set gets its own
/// default ([`unset_permission`]), as the conversation's approval mode
/// ([`ApprovalMode`], D-21) adjusts it: tools that only read run, the others ask,
/// except in a helper (or under one) whose delegator named its tools: there
/// an unset tool it did not name is denied. Capabilities still have to be
/// granted, so an unset tool never reaches beyond the conversation's grants.
#[cfg(test)]
pub(crate) fn decide(
    spec: &ToolSpec,
    thread: &Thread,
    ancestors: &[&Thread],
) -> (ToolPermission, BTreeSet<Capability>) {
    decide_with(spec, thread, ancestors, &[], true)
}

/// The workspace capabilities granted folders give a file tool outside the
/// project: reading when any folder is granted, writing when one allows it
/// (FILE-040). They count only for a tool that declares nothing else, and
/// they reach only the granted folders: the extension host checks each
/// path against the grants, never against the project's own capabilities.
pub(crate) fn folder_capabilities(folders: &[FolderAccess]) -> BTreeSet<Capability> {
    let mut granted = BTreeSet::new();
    if !folders.is_empty() {
        granted.insert(Capability::ReadWorkspace);
    }
    if folders.iter().any(|folder| folder.write) {
        granted.insert(Capability::WriteWorkspace);
    }
    granted
}

/// Whether granted folders may stand in for a tool's workspace
/// capabilities: it declares one, and nothing else but Web, which never
/// touches files and is still checked against the conversation (FILE-040).
pub(crate) fn folder_tool(declared: &BTreeSet<Capability>) -> bool {
    declared
        .iter()
        .any(|c| matches!(c, Capability::ReadWorkspace | Capability::WriteWorkspace))
        && declared.iter().all(|c| {
            matches!(
                c,
                Capability::ReadWorkspace | Capability::WriteWorkspace | Capability::Web
            )
        })
}

/// [`decide`] for a conversation that holds `folders` and whose workspace
/// trust status is `workspace_trusted` (AUTH-039).
pub(crate) fn decide_with(
    spec: &ToolSpec,
    thread: &Thread,
    ancestors: &[&Thread],
    folders: &[FolderAccess],
    workspace_trusted: bool,
) -> (ToolPermission, BTreeSet<Capability>) {
    let mut granted = scope_capabilities(thread, ancestors);
    if !workspace_trusted {
        a206_core::trust::restrict_capabilities(&mut granted);
    }
    if folder_tool(&spec.capabilities) {
        granted.extend(folder_capabilities(folders));
    }
    let missing: BTreeSet<_> = spec.capabilities.difference(&granted).copied().collect();
    // A command tool's host Ask caps the user's own settings, and only the
    // mode may lift it (in `under_mode`).
    let lifts = mode_lifts_host(spec);
    let host = if lifts {
        ToolPermission::Allow
    } else {
        spec.permission
    };
    let setting = |t: &Thread| match t.tool_setting(&spec.name, &spec.capabilities) {
        Some(set) if lifts => set.min(spec.permission),
        Some(set) => set,
        None => unset_in(spec, t, thread, ancestors, &granted),
    };
    let mut effective = host.min(setting(thread));
    for ancestor in ancestors {
        effective = effective.min(setting(ancestor));
    }
    if !missing.is_empty() {
        effective = ToolPermission::Deny;
    }
    (effective, missing)
}

/// The user-facing listing of a catalog for one thread.
pub(crate) fn offers(
    catalog: &Catalog,
    thread: &Thread,
    ancestors: &[&Thread],
    folders: &[FolderAccess],
    workspace_trusted: bool,
) -> ToolList {
    let mut granted = scope_capabilities(thread, ancestors);
    if !workspace_trusted {
        a206_core::trust::restrict_capabilities(&mut granted);
    }
    ToolList {
        tools: catalog
            .tools
            .values()
            .map(|routed| {
                let (effective, missing) =
                    decide_with(&routed.spec, thread, ancestors, folders, workspace_trusted);
                ToolOffer {
                    name: routed.spec.name.clone(),
                    description: routed.spec.description.clone(),
                    capabilities: routed.spec.capabilities.clone(),
                    host_permission: routed.spec.permission,
                    permission: thread.tool_setting(&routed.spec.name, &routed.spec.capabilities),
                    // What a reset leaves, task scope included.
                    default: Some(unset_in(&routed.spec, thread, thread, ancestors, &granted)),
                    effective,
                    missing,
                }
            })
            .collect(),
        unavailable: catalog.unavailable.clone(),
    }
}

/// Most tool names [`withheld`] lists in one group; the rest are counted.
const WITHHELD_NAMES: usize = 48;

/// A note for the system prompt naming the tools the catalog has that the
/// conversation may not use only because it lacks a grant they need.
/// Without it a model sent few or no tools concludes it has none, rather
/// than telling the user which one would help. Tools the user (or an
/// ancestor's user setting) set to Deny, tools a helper's delegator did not
/// name, and tools their host denies, are left out, so the model is not
/// invited to ask again. Only names and the gateway's own capability labels
/// are included, never host-written descriptions. Empty when nothing is
/// withheld.
pub(crate) fn withheld(
    catalog: &Catalog,
    thread: &Thread,
    ancestors: &[&Thread],
    folders: &[FolderAccess],
    workspace_trusted: bool,
) -> String {
    let denied_by_user = |spec: &ToolSpec| {
        std::iter::once(thread)
            .chain(ancestors.iter().copied())
            .any(|t| match t.tool_setting(&spec.name, &spec.capabilities) {
                Some(permission) => permission == ToolPermission::Deny,
                None => task_scope(t, &spec.name).is_some(),
            })
    };
    let mut ungranted: BTreeMap<BTreeSet<Capability>, Vec<&str>> = BTreeMap::new();
    for routed in catalog.tools.values() {
        let spec = &routed.spec;
        if spec.permission == ToolPermission::Deny || denied_by_user(spec) {
            continue;
        }
        let (effective, missing) = decide_with(spec, thread, ancestors, folders, workspace_trusted);
        if effective != ToolPermission::Deny {
            continue;
        }
        if !missing.is_empty() {
            ungranted.entry(missing).or_default().push(&spec.name);
        }
    }
    if ungranted.is_empty() && workspace_trusted {
        return String::new();
    }
    let list = |names: &[&str]| {
        let shown = names
            .iter()
            .take(WITHHELD_NAMES)
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", ");
        match names.len().saturating_sub(WITHHELD_NAMES) {
            0 => shown,
            more => format!("{shown} and {more} more"),
        }
    };
    let mut note = String::new();
    if !workspace_trusted {
        note.push_str(
            "\n\n# Workspace Trust: Restricted Mode\n\nThis project's workspace has not been explicitly trusted by the user. Command execution, project skills, project instruction files and project-scoped MCP servers are suppressed until the user explicitly trusts the workspace.\n",
        );
    }
    if !ungranted.is_empty() {
        note.push_str(
            "\n\n# Tools that are switched off\n\nThese tools exist in Agent 206 but are not in your tool list, because this conversation lacks a grant they need. You cannot grant it. If one would help, tell the user which tool and grant instead of saying you have no tools. The user gives grants in this conversation's details; a mode allows only some grants, and grants other than network access need the conversation to belong to a project.\n",
        );
        for (missing, names) in &ungranted {
            let grants = missing
                .iter()
                .map(|capability| format!("\"{}\"", capability.label()))
                .collect::<Vec<_>>()
                .join(" and ");
            note.push_str(&format!("\n- Need {grants}: {}", list(names)));
        }
    }
    note
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::Mode;
    fn spec(name: &str, permission: ToolPermission, caps: &[Capability]) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: String::new(),
            parameters: serde_json::json!({"type": "object"}),
            capabilities: caps.iter().copied().collect(),
            permission,
            whole_output: false,
            side_effects: false,
            waits_for_user: false,
        }
    }
    #[test]
    fn unset_permissions_take_the_tools_default_and_every_layer_can_only_restrict() {
        use ToolPermission::*;
        let name = Id::new_v4().simple().to_string();
        let mut thread = Thread::new(String::new(), Mode::Plan);
        // Unset: a tool that only reads runs, one that changes things asks,
        // and neither goes above the host's policy.
        assert_eq!(decide(&spec(&name, Allow, &[]), &thread, &[]).0, Allow);
        assert_eq!(decide(&spec(&name, Ask, &[]), &thread, &[]).0, Ask);
        let mut acting = spec(&name, Allow, &[]);
        acting.side_effects = true;
        assert_eq!(decide(&acting, &thread, &[]).0, Ask);
        thread.mode = Mode::Code;
        thread.grant.capabilities.insert(Capability::ReadWorkspace);
        thread.grant.capabilities.insert(Capability::GitWrite);
        assert_eq!(
            decide(
                &spec(&name, Allow, &[Capability::ReadWorkspace]),
                &thread,
                &[]
            )
            .0,
            Allow
        );
        assert_eq!(
            decide(&spec(&name, Allow, &[Capability::GitWrite]), &thread, &[]).0,
            Ask
        );
        thread.grant.capabilities.clear();
        thread.mode = Mode::Plan;
        // A question for the user is not asked where a messenger chat drives
        // the conversation (or an ancestor), since nobody there could answer.
        let mut asks = spec(&name, Allow, &[]);
        asks.waits_for_user = true;
        assert_eq!(decide(&asks, &thread, &[]).0, Allow);
        let mut chatting = Thread::new(String::new(), Mode::Chat);
        chatting.chat = Some(Box::new(a206_core::ChatBinding {
            messenger: Id::new_v4().to_string(),
            chat: Id::new_v4().to_string(),
        }));
        assert_eq!(decide(&asks, &chatting, &[]).0, Deny);
        assert_eq!(decide(&asks, &thread, &[&chatting]).0, Deny);
        chatting.tool_permissions.insert(name.clone(), Allow);
        assert_eq!(decide(&asks, &chatting, &[]).0, Allow);
        // The user's Deny wins over any default.
        thread.tool_permissions.insert(name.clone(), Deny);
        assert_eq!(decide(&spec(&name, Allow, &[]), &thread, &[]).0, Deny);
        thread.tool_permissions.insert(name.clone(), Allow);
        assert_eq!(decide(&spec(&name, Allow, &[]), &thread, &[]).0, Allow);
        // The host's policy caps the user's setting.
        assert_eq!(decide(&spec(&name, Ask, &[]), &thread, &[]).0, Ask);
        // So does a parent's.
        let mut parent = Thread::new(String::new(), Mode::Plan);
        parent.tool_permissions.insert(name.clone(), Ask);
        assert_eq!(decide(&spec(&name, Allow, &[]), &thread, &[&parent]).0, Ask);
        parent.tool_permissions.insert(name.clone(), Deny);
        assert_eq!(
            decide(&spec(&name, Allow, &[]), &thread, &[&parent]).0,
            Deny
        );
        // A parent that has not set the tool leaves it at the default.
        parent.tool_permissions.clear();
        let mut acting = spec(&name, Allow, &[]);
        acting.side_effects = true;
        assert_eq!(decide(&acting, &thread, &[&parent]).0, Ask);
        // A capability outside the grant, or outside the mode, denies.
        let read = spec(&name, Allow, &[Capability::ReadWorkspace]);
        let (effective, missing) = decide(&read, &thread, &[]);
        assert_eq!(
            (effective, missing),
            (Deny, [Capability::ReadWorkspace].into())
        );
        thread.grant.capabilities.insert(Capability::ReadWorkspace);
        assert_eq!(decide(&read, &thread, &[]).0, Allow);
        thread.grant.capabilities.insert(Capability::Network);
        let network = spec(&name, Allow, &[Capability::Network]);
        assert_eq!(decide(&network, &thread, &[]).0, Deny);
    }
    #[test]
    fn approval_modes_lift_only_defaults_and_never_widen_a_grant() {
        use Capability::*;
        use ToolPermission::*;
        let name = Id::new_v4().simple().to_string();
        let mut thread = Thread::new(String::new(), Mode::Code);
        thread.grant.capabilities.extend([
            ReadWorkspace,
            WriteWorkspace,
            Execute,
            GitRead,
            GitWrite,
        ]);
        let read = spec(&name, Allow, &[ReadWorkspace]);
        let edit = spec(&name, Allow, &[ReadWorkspace, WriteWorkspace]);
        let command = spec(&name, Allow, &[Execute]);
        let git = spec(&name, Allow, &[GitWrite]);
        let mut acting = spec(&name, Allow, &[]);
        acting.side_effects = true;
        let mut question = spec(&name, Allow, &[]);
        question.waits_for_user = true;
        let pushing = spec(&name, Ask, &[GitWrite]);
        let at = |thread: &Thread, spec: &ToolSpec| decide(spec, thread, &[]).0;
        let table = [
            (
                ApprovalMode::AskAlways,
                [Ask, Ask, Ask, Ask, Ask, Allow, Ask],
            ),
            (
                ApprovalMode::AskChanges,
                [Allow, Ask, Ask, Ask, Ask, Allow, Ask],
            ),
            (
                ApprovalMode::AutoEdits,
                [Allow, Allow, Ask, Ask, Ask, Allow, Ask],
            ),
            (
                ApprovalMode::AutoCommands,
                [Allow, Allow, Allow, Ask, Ask, Allow, Ask],
            ),
            (
                ApprovalMode::DontAsk,
                [Allow, Allow, Allow, Allow, Allow, Allow, Ask],
            ),
        ];
        for (mode, expected) in table {
            thread.approval_mode = mode;
            assert_eq!(
                [&read, &edit, &command, &git, &acting, &question, &pushing]
                    .map(|s| at(&thread, s)),
                expected,
                "{mode:?}"
            );
        }
        // A command whose sandbox would share the host network still asks
        // under AutoCommands, not under DontAsk.
        let mut networked = Thread::new(String::new(), Mode::Code);
        networked.grant.capabilities = [Execute].into();
        networked.approval_mode = ApprovalMode::AutoCommands;
        assert_eq!(at(&networked, &command), Allow);
        let granted: BTreeSet<_> = [Execute, Network].into();
        assert_eq!(
            ApprovalMode::AutoCommands.unset(Ask, &[Execute].into(), false, &granted),
            Ask
        );
        assert_eq!(
            ApprovalMode::DontAsk.unset(Ask, &[Execute].into(), false, &granted),
            Allow
        );
        // Credential tools keep asking even under DontAsk.
        assert_eq!(
            ApprovalMode::DontAsk.unset(Ask, &[UseSecret].into(), false, &granted),
            Ask
        );
        // The user's own setting wins over every mode, both ways.
        thread.grant.capabilities = [ReadWorkspace, Execute].into();
        thread.approval_mode = ApprovalMode::DontAsk;
        thread.tool_permissions.insert(name.clone(), Ask);
        assert_eq!(at(&thread, &command), Ask);
        thread.tool_permissions.insert(name.clone(), Deny);
        assert_eq!(at(&thread, &command), Deny);
        thread.approval_mode = ApprovalMode::AskAlways;
        thread.tool_permissions.insert(name.clone(), Allow);
        assert_eq!(at(&thread, &command), Allow);
        thread.tool_permissions.clear();
        // No mode reaches a capability outside the grant.
        thread.approval_mode = ApprovalMode::DontAsk;
        assert_eq!(at(&thread, &edit), Deny);
        // A helper asks as its parent does: a looser mode of its own does
        // not lift what the parent's mode asks for.
        let mut parent = thread.clone();
        parent.approval_mode = ApprovalMode::AskChanges;
        assert_eq!(decide(&command, &thread, &[&parent]).0, Ask);
        parent.approval_mode = ApprovalMode::DontAsk;
        assert_eq!(decide(&command, &thread, &[&parent]).0, Allow);
        // The native command tools' host Ask caps the user's own Allow, as
        // before modes; only a mode that runs commands lifts it, and only
        // then does the call reach the host approved.
        let exec = spec(crate::exec_tool::NAME, Ask, &[Execute]);
        let mut coder = Thread::new(String::new(), Mode::Code);
        coder.grant.capabilities = [ReadWorkspace, Execute].into();
        assert_eq!(at(&coder, &exec), Ask);
        coder.tool_permissions.insert(exec.name.clone(), Allow);
        assert_eq!(at(&coder, &exec), Ask);
        coder.tool_permissions.clear();
        coder.approval_mode = ApprovalMode::AutoEdits;
        assert_eq!(at(&coder, &exec), Ask);
        coder.approval_mode = ApprovalMode::AutoCommands;
        assert_eq!(at(&coder, &exec), Allow);
        assert!(lifted_by_mode(Allow, &exec));
        coder.tool_permissions.insert(exec.name.clone(), Ask);
        assert_eq!(at(&coder, &exec), Ask);
        coder.tool_permissions.clear();
        coder.approval_mode = ApprovalMode::DontAsk;
        assert_eq!(at(&coder, &exec), Allow);
        // No other host's Ask is lifted, nor its calls marked approved.
        assert!(!lifted_by_mode(Allow, &command));
        assert!(!lifted_by_mode(Ask, &exec));
        assert_eq!(at(&coder, &spec(&name, Ask, &[Execute])), Ask);
    }
    #[test]
    fn a_helper_gets_only_the_tools_its_delegator_named() {
        use ToolPermission::*;
        let (named, other) = (
            Id::new_v4().simple().to_string(),
            Id::new_v4().simple().to_string(),
        );
        let reads = |name: &str| spec(name, Allow, &[]);
        let mut acting = spec(&named, Allow, &[]);
        acting.side_effects = true;
        let mut helper = Thread::new(String::new(), Mode::Plan);
        helper.named_tools = Some([named.clone()].into());
        // A named tool keeps its own default; one not named is denied,
        // even one that only reads (INV-011, RUN-056).
        assert_eq!(decide(&reads(&named), &helper, &[]).0, Allow);
        assert_eq!(decide(&acting, &helper, &[]).0, Ask);
        assert_eq!(decide(&reads(&other), &helper, &[]).0, Deny);
        // So does a conversation under the helper.
        let below = Thread::new(String::new(), Mode::Plan);
        assert_eq!(decide(&reads(&other), &below, &[&helper]).0, Deny);
        assert_eq!(decide(&reads(&named), &below, &[&helper]).0, Allow);
        // Reporting to its parent needs no naming, here or below, even for
        // a helper whose task scope was saved before the tool existed; the
        // user's own setting still decides (RUN-059).
        let report = reads(crate::delegation_tool::REPORT);
        assert_eq!(decide(&report, &helper, &[]).0, Allow);
        assert_eq!(decide(&report, &below, &[&helper]).0, Allow);
        let mut denied = helper.clone();
        denied
            .tool_permissions
            .insert(crate::delegation_tool::REPORT.into(), Deny);
        assert_eq!(decide(&report, &denied, &[]).0, Deny);
        // A tool the helper was not given stays out of the withheld note,
        // even one that lacks a grant, so the model does not ask for it.
        let host: Arc<dyn ToolHost> = Arc::new(Fixed(vec![]));
        let mut catalog = Catalog::default();
        let networked = spec(&other, Allow, &[Capability::Network]);
        catalog.tools.insert(
            other.clone(),
            Routed {
                spec: networked.clone(),
                host,
            },
        );
        assert!(
            withheld(
                &catalog,
                &Thread::new(String::new(), Mode::Plan),
                &[],
                &[],
                true
            )
            .contains(&other)
        );
        assert_eq!(withheld(&catalog, &helper, &[], &[], true), "");
        // The user's own setting on the helper still decides there.
        helper.tool_permissions.insert(other.clone(), Allow);
        assert_eq!(decide(&reads(&other), &helper, &[]).0, Allow);
        // Clearing that setting denies it again, and the listing says so.
        let offer = &offers(&catalog, &helper, &[], &[], true).tools[0];
        assert_eq!((offer.permission, offer.default), (Some(Allow), Some(Deny)));
        assert_eq!(task_scope(&helper, &other), Some(Deny));
        assert_eq!(task_scope(&helper, &named), None);
        assert_eq!(task_scope(&below, &other), None);
        helper.tool_permissions.insert(named.clone(), Deny);
        assert_eq!(decide(&reads(&named), &helper, &[]).0, Deny);
    }
    #[test]
    fn a_child_loses_every_capability_an_ancestor_loses() {
        use ToolPermission::*;
        let name = Id::new_v4().simple().to_string();
        let read = spec(&name, Allow, &[Capability::ReadWorkspace]);
        let with_read = |mode| {
            let mut thread = Thread::new(String::new(), mode);
            thread.grant.capabilities.insert(Capability::ReadWorkspace);
            thread.tool_permissions.insert(name.clone(), Allow);
            thread
        };
        let child = with_read(Mode::Plan);
        let mut parent = with_read(Mode::Plan);
        let mut root = with_read(Mode::Code);
        assert_eq!(decide(&read, &child, &[&parent, &root]).0, Allow);
        // The grandparent loses the grant after the child was created.
        root.grant.capabilities.clear();
        let (effective, missing) = decide(&read, &child, &[&parent, &root]);
        assert_eq!(
            (effective, missing),
            (Deny, [Capability::ReadWorkspace].into())
        );
        assert!(scope_capabilities(&child, &[&parent, &root]).is_empty());
        // So does an ancestor whose mode no longer allows it.
        root.grant.capabilities.insert(Capability::ReadWorkspace);
        parent.mode = Mode::Chat;
        assert_eq!(decide(&read, &child, &[&parent, &root]).0, Deny);
        parent.mode = Mode::Plan;
        assert_eq!(
            scope_capabilities(&child, &[&parent, &root]),
            [Capability::ReadWorkspace].into()
        );
    }
    #[test]
    fn an_agents_tool_beyond_the_project_takes_the_agents_setting() {
        use ToolPermission::*;
        let net = spec("net", Allow, &[Capability::Network]);
        let read = spec("read", Allow, &[Capability::ReadWorkspace]);
        let mut thread = Thread::new(String::new(), Mode::Research);
        thread.grant.capabilities = [Capability::Network, Capability::ReadWorkspace].into();
        // The staffing's settings, then the agent's own.
        thread.tool_permissions = [("net".into(), Allow), ("read".into(), Deny)].into();
        thread.agent_tool_permissions = [("net".into(), Deny), ("read".into(), Allow)].into();
        // A conversation without an agent has only its own settings.
        assert_eq!(decide(&net, &thread, &[]).0, Allow);
        assert_eq!(decide(&read, &thread, &[]).0, Deny);
        thread.agent = Some(Box::new(a206_core::agents::ThreadAgent {
            id: "r".into(),
            name: "R".into(),
            digest: String::new(),
            role: String::new(),
            personality: None,
            instructions: String::new(),
            skills: vec![],
            deleted: false,
        }));
        // The network tool acts beyond the project: the agent's setting.
        assert_eq!(decide(&net, &thread, &[]).0, Deny);
        // An older staffing's setting of it only narrows the agent's.
        thread.agent_tool_permissions.insert("net".into(), Allow);
        assert_eq!(decide(&net, &thread, &[]).0, Allow);
        thread.tool_permissions.insert("net".into(), Ask);
        assert_eq!(decide(&net, &thread, &[]).0, Ask);
        thread.agent_tool_permissions.remove("net");
        assert_eq!(decide(&net, &thread, &[]).0, Ask);
        thread.tool_permissions.insert("net".into(), Deny);
        assert_eq!(decide(&net, &thread, &[]).0, Deny);
        thread.agent_tool_permissions.insert("net".into(), Deny);
        // Reading the project: the project's staffing.
        assert_eq!(decide(&read, &thread, &[]).0, Deny);
        thread.tool_permissions.insert("read".into(), Allow);
        thread.agent_tool_permissions.insert("read".into(), Deny);
        assert_eq!(decide(&read, &thread, &[]).0, Allow);
        // A helper copying settings without knowing the tool takes the
        // strictest of the two.
        assert_eq!(thread.strictest_tool_setting("read"), Some(Deny));
        assert_eq!(thread.strictest_tool_setting("net"), Some(Deny));
        assert_eq!(
            thread.strictest_tool_settings(),
            [("net".into(), Deny), ("read".into(), Deny)].into()
        );
    }

    #[test]
    fn withheld_names_tools_waiting_on_the_user_but_not_ones_they_denied() {
        use ToolPermission::*;
        let name = || Id::new_v4().simple().to_string();
        let (unset, both, denied, parent_denied, host_denied, allowed) =
            (name(), name(), name(), name(), name(), name());
        let network = name();
        let mut catalog = Catalog::default();
        let host: Arc<dyn ToolHost> = Arc::new(Fixed(vec![]));
        for spec in [
            spec(&unset, Ask, &[]),
            spec(&network, Allow, &[Capability::Network]),
            spec(&both, Allow, &[Capability::Network, Capability::Download]),
            spec(&denied, Allow, &[]),
            spec(&parent_denied, Allow, &[Capability::Network]),
            spec(&host_denied, Deny, &[]),
            spec(&allowed, Allow, &[]),
        ] {
            catalog.tools.insert(
                spec.name.clone(),
                Routed {
                    spec,
                    host: host.clone(),
                },
            );
        }
        let mut thread = Thread::new(String::new(), Mode::Research);
        thread.tool_permissions.insert(denied.clone(), Deny);
        thread.tool_permissions.insert(allowed.clone(), Allow);
        let mut parent = Thread::new(String::new(), Mode::Research);
        parent.tool_permissions.insert(allowed.clone(), Allow);
        parent.tool_permissions.insert(parent_denied.clone(), Deny);
        let note = withheld(&catalog, &thread, &[&parent], &[], true);
        let line = |name: &str| {
            note.lines()
                .find(|line| line.contains(&format!("`{name}`")))
                .map(str::to_owned)
        };
        assert!(
            line(&network).unwrap().contains("Use the network"),
            "{note}"
        );
        // Every missing grant is named on the tool's line.
        let both = line(&both).unwrap();
        assert!(
            both.contains("Use the network") && both.contains("Download files"),
            "{note}"
        );
        // A tool waiting only on an approval is offered, so not withheld.
        for absent in [&unset, &denied, &parent_denied, &host_denied, &allowed] {
            assert_eq!(line(absent), None, "{note}");
        }
        // Nothing withheld, nothing said.
        let mut open = Catalog::default();
        open.tools
            .insert(allowed.clone(), catalog.tools[&allowed].clone());
        assert_eq!(withheld(&open, &thread, &[&parent], &[], true), "");
    }

    #[test]
    fn restricted_mode_suppresses_execute_but_allows_read_inspection() {
        use ToolPermission::*;
        let mut thread = Thread::new(String::new(), Mode::Code);
        thread.grant.capabilities = [
            Capability::ReadWorkspace,
            Capability::GitRead,
            Capability::Execute,
        ]
        .into();
        let exec = spec("execute_command", Allow, &[Capability::Execute]);
        let read = spec("read_file", Allow, &[Capability::ReadWorkspace]);
        let git = spec("git_status", Allow, &[Capability::GitRead]);

        // Untrusted workspace (AUTH-039): Execute is denied, read-only inspection stays allowed.
        let (exec_perm, exec_missing) = decide_with(&exec, &thread, &[], &[], false);
        assert_eq!(exec_perm, Deny);
        assert_eq!(exec_missing, [Capability::Execute].into());
        assert_eq!(decide_with(&read, &thread, &[], &[], false).0, Allow);
        assert_eq!(decide_with(&git, &thread, &[], &[], false).0, Allow);

        // Trusted workspace: Execute is no longer missing (defaults to Ask under AskChanges,
        // Allow under AutoCommands).
        let (trusted_perm, trusted_missing) = decide_with(&exec, &thread, &[], &[], true);
        assert_eq!(trusted_perm, Ask);
        assert!(trusted_missing.is_empty());
        thread.approval_mode = ApprovalMode::AutoCommands;
        assert_eq!(decide_with(&exec, &thread, &[], &[], true).0, Allow);
        assert_eq!(decide_with(&exec, &thread, &[], &[], false).0, Deny);

        let mut catalog = Catalog::default();
        let host: Arc<dyn ToolHost> = Arc::new(Fixed(vec![]));
        catalog
            .tools
            .insert(exec.name.clone(), Routed { spec: exec, host });
        let note = withheld(&catalog, &thread, &[], &[], false);
        assert!(note.contains("Restricted Mode"), "{note}");
        assert!(note.contains("execute_command"), "{note}");
    }
    struct Fixed(Vec<ToolSpec>);
    impl ToolHost for Fixed {
        fn list<'a>(&'a self, _: &'a ToolScope) -> BoxFuture<'a, ToolListing> {
            Box::pin(async move {
                ToolListing {
                    tools: self.0.clone(),
                    unavailable: vec![],
                }
            })
        }
        fn call<'a>(
            &'a self,
            _: &'a ToolScope,
            _: ToolRequest,
        ) -> BoxFuture<'a, Result<ToolOutput, ErrorReport>> {
            Box::pin(async { Err(ErrorReport::new(ErrorKind::Internal, "not called")) })
        }
    }
    #[tokio::test]
    async fn cancelled_listing_keeps_prior_rejection_logs() {
        use std::sync::Mutex;
        use tracing::instrument::WithSubscriber;

        #[derive(Clone, Default)]
        struct Buffer(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Buffer {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        struct Pending;
        impl ToolHost for Pending {
            fn list<'a>(&'a self, _: &'a ToolScope) -> BoxFuture<'a, ToolListing> {
                Box::pin(std::future::pending())
            }
            fn call<'a>(
                &'a self,
                _: &'a ToolScope,
                _: ToolRequest,
            ) -> BoxFuture<'a, Result<ToolOutput, ErrorReport>> {
                Box::pin(std::future::pending())
            }
        }
        let buffer = Buffer::default();
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let hosts: Vec<Arc<dyn ToolHost>> = vec![
            Arc::new(Fixed(vec![spec("has space", ToolPermission::Allow, &[])])),
            Arc::new(Pending),
        ];
        let scope = ToolScope {
            thread: Id::new_v4(),
            workspace: None,
            capabilities: BTreeSet::new(),
            programs: vec![],
            folders: vec![],
            folder_expiries: vec![],
            agent: None,
            ticket: None,
        };
        let mut listing = Box::pin(catalog(&hosts, &scope).with_subscriber(subscriber));
        std::future::poll_fn(|cx| {
            assert!(listing.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        drop(listing);
        let logged = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
        assert_eq!(
            logged.matches(&OfferError::Name.to_string()).count(),
            1,
            "{logged}"
        );
    }
    #[tokio::test]
    async fn ambiguous_or_invalid_tools_are_not_offered() {
        let shared = Id::new_v4().simple().to_string();
        let own = Id::new_v4().simple().to_string();
        let mut bad_schema = spec(
            &Id::new_v4().simple().to_string(),
            ToolPermission::Allow,
            &[],
        );
        bad_schema.parameters = serde_json::json!({"type": "string"});
        let hosts: Vec<Arc<dyn ToolHost>> = vec![
            Arc::new(Fixed(vec![
                spec(&shared, ToolPermission::Allow, &[]),
                spec(&own, ToolPermission::Allow, &[]),
                spec("has space", ToolPermission::Allow, &[]),
                bad_schema,
            ])),
            Arc::new(Fixed(vec![spec(&shared, ToolPermission::Allow, &[])])),
        ];
        let scope = ToolScope {
            thread: Id::new_v4(),
            workspace: None,
            capabilities: BTreeSet::new(),
            programs: vec![],
            folders: vec![],
            folder_expiries: vec![],
            agent: None,
            ticket: None,
        };
        let catalog = catalog(&hosts, &scope).await;
        assert_eq!(catalog.tools.keys().collect::<Vec<_>>(), vec![&own]);
        assert_eq!(catalog.unavailable.len(), 3);
        assert!(
            catalog
                .unavailable
                .iter()
                .all(|u| u.error.kind == ErrorKind::Protocol)
        );
    }
}
