//! Claude Agent: Anthropic's Agent SDK through the ACP adapter, on an Agent
//! 206 provider through the credential proxy, given its tools up front.
use super::{BackendError, Result, acp, isolation::Process};
use crate::provider::Encoded;
use a206_core::*;
use serde_json::json;
use tokio::sync::mpsc;

pub async fn run(
    process: &mut Process,
    thread: &Thread,
    prompt: &str,
    input: &str,
    images: &[Encoded],
    progress: mpsc::Sender<super::Progress>,
) -> Result<(String, Usage)> {
    let mut tools = Vec::new();
    if thread
        .grant
        .capabilities
        .contains(&Capability::ReadWorkspace)
    {
        tools.extend(["Read", "Glob", "Grep"]);
    }
    if thread
        .grant
        .capabilities
        .contains(&Capability::WriteWorkspace)
    {
        tools.extend(["Edit", "Write"]);
    }
    if thread.grant.capabilities.contains(&Capability::Execute) {
        tools.push("Bash");
    }
    let mut options = json!({"model": thread.model.as_ref().ok_or(BackendError::NoModel)?.model, "systemPrompt": prompt,
        "settingSources": [], "plugins": [], "strictMcpConfig": true, "mcpServers": {}, "persistSession": false,
        "maxTurns": 32, "tools": tools, "allowedTools": tools, "disallowedTools": ["Agent", "Task", "WebFetch", "WebSearch"],
        "extraArgs": {"bare": null} });
    if let Some(effort) = &thread.effort {
        options["effort"] = json!(effort);
    }
    let mut meta = serde_json::Map::new();
    meta.insert("claudeCode".into(), json!({"options": options}));
    acp::run(
        process,
        acp::Session {
            label: "Claude Agent".into(),
            meta: Some(meta),
            // Its granted tools are allowed above and remain confined by the
            // OS sandbox. Any request to expand them is refused.
            approve_within: None,
            grant_context: None,
        },
        input,
        images,
        progress,
    )
    .await
}
