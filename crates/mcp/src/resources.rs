//! Typed MCP client primitives beyond tools (`INT-033`):
//! - **Resources**: `resources/list`, `resources/read`, `resources/templates/list`
//! - **Prompts**: `prompts/list`, `prompts/get`
//! - **Sampling**: `sampling/createMessage` gated strictly by conversation
//!   grants, permitted model allowlists, token budgets, and explicit user
//!   approval (never granting authority to the MCP server, `INV-002`).
//! - **Elicitation**: `elicitation/create` bridged strictly to the user
//!   approval/prompt surface (never auto-answered by an agent).
use crate::{Approval, Content, Limits, McpError, server_callable};
use a206_core::{
    McpPromptArgumentInfo, McpPromptInfo, McpResourceInfo, McpServerConfig, ModelKey, Thread,
};
use futures_util::future::BoxFuture;
use rmcp::{
    RoleClient,
    model::{
        ContentBlock, GetPromptRequestParams, PaginatedRequestParams, ReadResourceRequestParams,
        ResourceContents, Role,
    },
    service::Peer,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, time::Duration};
use url::Url;

/// Maximum paginated listing pages followed before refusing an abusive server.
pub(crate) const MAX_LISTING_PAGES: usize = 64;

/// Maximum byte size of an elicitation prompt message or JSON schema.
pub const MAX_ELICITATION_BYTES: usize = 64 << 10;

/// A server-advertised RFC 6570 resource URI template (`resources/templates/list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceTemplateInfo {
    pub uri_template: String,
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub mime_type: Option<String>,
}

/// One content item returned by `resources/read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResourceContent {
    Text {
        uri: String,
        mime_type: Option<String>,
        text: String,
        /// Optional protocol-level `_meta` object (e.g., SEP-1865 `_meta.ui`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta: Option<serde_json::Map<String, serde_json::Value>>,
    },
    Blob {
        uri: String,
        mime_type: Option<String>,
        /// Base64-encoded binary content, bounded by `Limits::max_output_bytes`.
        blob_base64: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta: Option<serde_json::Map<String, serde_json::Value>>,
    },
}

/// Output of `resources/read`. Every field is untrusted server data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceReadOutput {
    pub contents: Vec<ResourceContent>,
}

/// Role of a message returned by `prompts/get` or requested in `sampling/createMessage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    User,
    Assistant,
}

impl From<Role> for MessageRole {
    fn from(role: Role) -> Self {
        match role {
            Role::User => Self::User,
            Role::Assistant => Self::Assistant,
        }
    }
}

/// One message returned by `prompts/get`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptMessage {
    pub role: MessageRole,
    pub content: Content,
}

/// Output of `prompts/get`. Every field is untrusted server data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptOutput {
    pub description: Option<String>,
    pub messages: Vec<PromptMessage>,
}

/// Server-supplied model hint in a `sampling/createMessage` request.
///
/// Hints are advisory only; the gateway NEVER uses a hint to escape the
/// thread's permitted model set (`INT-033`, `RUN-013`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelHint {
    pub name: Option<String>,
}

/// Server-supplied preferences in a `sampling/createMessage` request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelPreferences {
    pub hints: Vec<ModelHint>,
    pub cost_priority: Option<f32>,
    pub speed_priority: Option<f32>,
    pub intelligence_priority: Option<f32>,
}

/// One message in a server-initiated `sampling/createMessage` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SamplingMessage {
    pub role: MessageRole,
    pub content: Content,
}

/// Typed representation of a server-initiated `sampling/createMessage` request
/// (`INT-033`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SamplingRequest {
    pub messages: Vec<SamplingMessage>,
    pub model_preferences: Option<ModelPreferences>,
    pub system_prompt: Option<String>,
    pub max_tokens: u32,
    pub temperature: Option<f32>,
    pub stop_sequences: Vec<String>,
}

/// Gateway policy governing whether a server may invoke `sampling/createMessage`
/// for a conversation (`INT-033`, `INV-002`).
///
/// Deny by default: `allow_server_sampling` defaults to `false`,
/// `requires_user_approval` defaults to `true`, and `allowed_models` starts
/// empty (no hardcoded models or implicit fallback).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamplingPolicy {
    pub allow_server_sampling: bool,
    pub requires_user_approval: bool,
    /// Conversation's explicit API-sourced permitted models; empty denies all.
    pub allowed_models: BTreeSet<ModelKey>,
    /// Hard upper bound on generated tokens per sampling request.
    pub max_tokens_ceiling: u32,
}

impl Default for SamplingPolicy {
    fn default() -> Self {
        Self {
            allow_server_sampling: false,
            requires_user_approval: true,
            allowed_models: BTreeSet::new(),
            max_tokens_ceiling: 2048,
        }
    }
}

/// Proof that a `sampling/createMessage` request passed conversation policy,
/// model allowlist, budget, and user approval checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamplingGrant {
    pub model: ModelKey,
    pub max_tokens: u32,
}

/// Response returned to the MCP server for an authorized `sampling/createMessage`
/// call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SamplingResponse {
    pub model: String,
    pub role: MessageRole,
    pub content: Content,
    pub stop_reason: Option<String>,
}

/// Authorize one server-initiated `sampling/createMessage` request against the
/// server entry, the calling thread's grants, the conversation's explicit
/// model allowlist, token budget, and user approval (`INT-033`).
///
/// Never grants authority to the MCP server and never falls back to a model
/// outside the thread's permitted set.
pub fn authorize_sampling(
    server: &McpServerConfig,
    thread: &Thread,
    request: &SamplingRequest,
    policy: &SamplingPolicy,
    chosen_model: Option<&ModelKey>,
    approval: Approval,
) -> Result<SamplingGrant, McpError> {
    server_callable(server, thread)?;
    if !policy.allow_server_sampling {
        return Err(McpError::SamplingDenied);
    }
    if policy.requires_user_approval && approval != Approval::Approved {
        return Err(McpError::ApprovalRequired);
    }
    if request.messages.is_empty() {
        return Err(McpError::InvalidSamplingRequest);
    }
    if request.max_tokens == 0 || request.max_tokens > policy.max_tokens_ceiling {
        return Err(McpError::SamplingBudgetExceeded {
            requested: request.max_tokens,
            limit: policy.max_tokens_ceiling,
        });
    }
    let Some(model) = chosen_model else {
        return Err(McpError::SamplingModelNotAllowed);
    };
    let in_policy = policy.allowed_models.contains(model);
    let in_thread = thread.model.as_ref() == Some(model)
        || thread.subagent_models.contains(model)
        || thread.grant.models.contains(model);
    if !in_policy || !in_thread {
        return Err(McpError::SamplingModelNotAllowed);
    }
    Ok(SamplingGrant {
        model: model.clone(),
        max_tokens: request.max_tokens,
    })
}

/// Who attempted to answer a server-initiated `elicitation/create` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElicitationActor {
    /// The human user via the trusted approval/prompt UI or CLI.
    User,
    /// An AI model or subagent (strictly forbidden from answering elicitations).
    Agent,
}

/// Typed representation of a server-initiated `elicitation/create` request
/// (`INT-033`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ElicitationRequest {
    Form {
        message: String,
        schema: serde_json::Value,
    },
    Url {
        message: String,
        url: String,
        elicitation_id: String,
    },
}

/// User decision for a server-initiated elicitation request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElicitationAction {
    Accept,
    Decline,
    Cancel,
}

/// Response returned to the MCP server for an `elicitation/create` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElicitationResponse {
    pub action: ElicitationAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<serde_json::Value>,
}

/// Validate a server-initiated elicitation request and ensure it is answered
/// only by the human user—never auto-answered by an agent (`INT-033`).
pub fn validate_elicitation(
    server: &McpServerConfig,
    thread: &Thread,
    request: &ElicitationRequest,
    actor: ElicitationActor,
) -> Result<(), McpError> {
    server_callable(server, thread)?;
    if actor != ElicitationActor::User {
        return Err(McpError::ElicitationAgentForbidden);
    }
    match request {
        ElicitationRequest::Form { message, schema } => {
            let schema_len = serde_json::to_vec(schema).map_err(McpError::Schema)?.len();
            if message.is_empty()
                || message.len() + schema_len > MAX_ELICITATION_BYTES
                || !schema.is_object()
            {
                return Err(McpError::InvalidElicitationRequest);
            }
        }
        ElicitationRequest::Url {
            message,
            url,
            elicitation_id,
        } => {
            if message.is_empty()
                || message.len() > MAX_ELICITATION_BYTES
                || elicitation_id.is_empty()
                || elicitation_id.len() > 256
                || elicitation_id.chars().any(char::is_control)
            {
                return Err(McpError::InvalidElicitationRequest);
            }
            let parsed = Url::parse(url).map_err(|_| McpError::InvalidElicitationRequest)?;
            if parsed.scheme() != "https"
                || !parsed.username().is_empty()
                || parsed.password().is_some()
                || parsed.fragment().is_some()
                || parsed.host().is_none()
            {
                return Err(McpError::InvalidElicitationRequest);
            }
        }
    }
    Ok(())
}

/// Policy-gated callback invoked when an MCP server sends `sampling/createMessage`.
///
/// The default session hook refuses all sampling requests (`McpError::SamplingDenied`).
pub trait SamplingHandler: Send + Sync + 'static {
    fn create_message(
        &self,
        request: SamplingRequest,
    ) -> BoxFuture<'static, Result<SamplingResponse, McpError>>;
}

/// User-bridged callback invoked when an MCP server sends `elicitation/create`.
///
/// The default session hook declines all elicitation requests so an agent can
/// never auto-answer them.
pub trait ElicitationHandler: Send + Sync + 'static {
    fn elicit(
        &self,
        request: ElicitationRequest,
    ) -> BoxFuture<'static, Result<ElicitationResponse, McpError>>;
}

/// List all server resources (`resources/list`) with bounded pagination, count,
/// and byte size (`INT-033`).
pub(crate) async fn list_resources(
    peer: &Peer<RoleClient>,
    limits: &Limits,
) -> Result<Vec<McpResourceInfo>, McpError> {
    let mut resources = Vec::new();
    let mut bytes = 0usize;
    let mut cursor = None;
    for _ in 0..MAX_LISTING_PAGES {
        let mut params = PaginatedRequestParams::default();
        params.cursor = cursor;
        let page = peer
            .list_resources(Some(params))
            .await
            .map_err(McpError::Service)?;
        for resource in page.resources {
            if resources.len() == limits.max_resources {
                return Err(McpError::TooManyResources {
                    limit: limits.max_resources,
                });
            }
            let info = McpResourceInfo {
                uri: resource.uri,
                name: resource.name,
                title: resource.title,
                description: resource.description,
                mime_type: resource.mime_type,
                size: resource.size,
            };
            bytes += info.uri.len()
                + info.name.len()
                + info.title.as_ref().map_or(0, String::len)
                + info.description.as_ref().map_or(0, String::len)
                + info.mime_type.as_ref().map_or(0, String::len);
            if bytes > limits.max_listing_bytes {
                return Err(McpError::ListingTooLarge {
                    limit: limits.max_listing_bytes,
                });
            }
            resources.push(info);
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(resources);
        }
    }
    Err(McpError::TooManyResources {
        limit: limits.max_resources,
    })
}

/// List all server resource templates (`resources/templates/list`) with bounded
/// pagination, count, and byte size (`INT-033`).
pub(crate) async fn list_resource_templates(
    peer: &Peer<RoleClient>,
    limits: &Limits,
) -> Result<Vec<ResourceTemplateInfo>, McpError> {
    let mut templates = Vec::new();
    let mut bytes = 0usize;
    let mut cursor = None;
    for _ in 0..MAX_LISTING_PAGES {
        let mut params = PaginatedRequestParams::default();
        params.cursor = cursor;
        let page = peer
            .list_resource_templates(Some(params))
            .await
            .map_err(McpError::Service)?;
        for template in page.resource_templates {
            if templates.len() == limits.max_resources {
                return Err(McpError::TooManyResources {
                    limit: limits.max_resources,
                });
            }
            let info = ResourceTemplateInfo {
                uri_template: template.uri_template,
                name: template.name,
                title: template.title,
                description: template.description,
                mime_type: template.mime_type,
            };
            bytes += info.uri_template.len()
                + info.name.len()
                + info.title.as_ref().map_or(0, String::len)
                + info.description.as_ref().map_or(0, String::len)
                + info.mime_type.as_ref().map_or(0, String::len);
            if bytes > limits.max_listing_bytes {
                return Err(McpError::ListingTooLarge {
                    limit: limits.max_listing_bytes,
                });
            }
            templates.push(info);
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(templates);
        }
    }
    Err(McpError::TooManyResources {
        limit: limits.max_resources,
    })
}

/// Read one resource (`resources/read`) with bounded output size and timeout
/// (`INT-033`).
pub(crate) async fn read_resource(
    peer: &Peer<RoleClient>,
    uri: &str,
    limits: &Limits,
    timeout: Option<Duration>,
) -> Result<ResourceReadOutput, McpError> {
    if uri.is_empty() || uri.chars().any(char::is_control) {
        return Err(McpError::InvalidResourceUri);
    }
    let params = ReadResourceRequestParams::new(uri.to_owned());
    let limit = timeout.unwrap_or(limits.call_timeout);
    let result = tokio::time::timeout(limit, peer.read_resource(params))
        .await
        .map_err(McpError::Timeout)?
        .map_err(McpError::Service)?;
    let mut bytes = 0usize;
    let mut contents = Vec::with_capacity(result.contents.len());
    for item in result.contents {
        let converted = match item {
            ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text,
                meta,
            } => {
                let meta_map = meta.map(|m| m.0);
                let meta_len = meta_map
                    .as_ref()
                    .map(|m| serde_json::to_vec(m).map(|v| v.len()))
                    .transpose()
                    .map_err(McpError::Schema)?
                    .unwrap_or(0);
                bytes += uri.len() + text.len() + meta_len;
                ResourceContent::Text {
                    uri,
                    mime_type,
                    text,
                    meta: meta_map,
                }
            }
            ResourceContents::BlobResourceContents {
                uri,
                mime_type,
                blob,
                meta,
            } => {
                let meta_map = meta.map(|m| m.0);
                let meta_len = meta_map
                    .as_ref()
                    .map(|m| serde_json::to_vec(m).map(|v| v.len()))
                    .transpose()
                    .map_err(McpError::Schema)?
                    .unwrap_or(0);
                bytes += uri.len() + blob.len() + meta_len;
                ResourceContent::Blob {
                    uri,
                    mime_type,
                    blob_base64: blob,
                    meta: meta_map,
                }
            }
            _ => continue,
        };
        if bytes > limits.max_output_bytes {
            return Err(McpError::OutputTooLarge {
                limit: limits.max_output_bytes,
            });
        }
        contents.push(converted);
    }
    Ok(ResourceReadOutput { contents })
}

/// List all server prompts (`prompts/list`) with bounded pagination, count,
/// and byte size (`INT-033`).
pub(crate) async fn list_prompts(
    peer: &Peer<RoleClient>,
    limits: &Limits,
) -> Result<Vec<McpPromptInfo>, McpError> {
    let mut prompts = Vec::new();
    let mut bytes = 0usize;
    let mut cursor = None;
    for _ in 0..MAX_LISTING_PAGES {
        let mut params = PaginatedRequestParams::default();
        params.cursor = cursor;
        let page = peer
            .list_prompts(Some(params))
            .await
            .map_err(McpError::Service)?;
        for prompt in page.prompts {
            if prompts.len() == limits.max_prompts {
                return Err(McpError::TooManyPrompts {
                    limit: limits.max_prompts,
                });
            }
            let arguments: Vec<McpPromptArgumentInfo> = prompt
                .arguments
                .unwrap_or_default()
                .into_iter()
                .map(|arg| McpPromptArgumentInfo {
                    name: arg.name,
                    title: arg.title,
                    description: arg.description,
                    required: arg.required.unwrap_or(false),
                })
                .collect();
            let info = McpPromptInfo {
                name: prompt.name,
                title: prompt.title,
                description: prompt.description,
                arguments,
            };
            bytes += info.name.len()
                + info.title.as_ref().map_or(0, String::len)
                + info.description.as_ref().map_or(0, String::len)
                + info
                    .arguments
                    .iter()
                    .map(|a| {
                        a.name.len()
                            + a.title.as_ref().map_or(0, String::len)
                            + a.description.as_ref().map_or(0, String::len)
                    })
                    .sum::<usize>();
            if bytes > limits.max_listing_bytes {
                return Err(McpError::ListingTooLarge {
                    limit: limits.max_listing_bytes,
                });
            }
            prompts.push(info);
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(prompts);
        }
    }
    Err(McpError::TooManyPrompts {
        limit: limits.max_prompts,
    })
}

/// Fetch one rendered prompt (`prompts/get`) with bounded output size and
/// timeout (`INT-033`).
pub(crate) async fn get_prompt(
    peer: &Peer<RoleClient>,
    name: &str,
    arguments: Option<serde_json::Map<String, serde_json::Value>>,
    limits: &Limits,
    timeout: Option<Duration>,
    convert_block: fn(ContentBlock) -> Content,
) -> Result<PromptOutput, McpError> {
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(McpError::UnknownPrompt);
    }
    let mut params = GetPromptRequestParams::new(name.to_owned());
    if let Some(args) = arguments {
        params = params.with_arguments(args);
    }
    let limit = timeout.unwrap_or(limits.call_timeout);
    let result = tokio::time::timeout(limit, peer.get_prompt(params))
        .await
        .map_err(McpError::Timeout)?
        .map_err(McpError::Service)?;
    let size = serde_json::to_vec(&result.messages)
        .map_err(McpError::Schema)?
        .len()
        + result.description.as_ref().map_or(0, String::len);
    if size > limits.max_output_bytes {
        return Err(McpError::OutputTooLarge {
            limit: limits.max_output_bytes,
        });
    }
    let messages = result
        .messages
        .into_iter()
        .map(|msg| PromptMessage {
            role: msg.role.into(),
            content: convert_block(msg.content),
        })
        .collect();
    Ok(PromptOutput {
        description: result.description,
        messages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{Capability, Id, Mode, ToolPolicy};

    fn test_server() -> McpServerConfig {
        McpServerConfig {
            name: "srv".into(),
            enabled: true,
            executable: "/opt/srv/bin".into(),
            runtime_root: "/opt/srv".into(),
            http: None,
            args: vec![],
            env: Default::default(),
            capabilities: [Capability::Network].into(),
            project: None,
            default_policy: ToolPolicy::Ask,
            tools: Default::default(),
            timeout_seconds: None,
            program_directories: false,
        }
    }

    fn test_model() -> ModelKey {
        ModelKey {
            provider: Id::new_v4(),
            model: format!("m-{}", uuid::Uuid::new_v4().simple()),
        }
    }

    /// INT-033: Sampling policy enforces opt-in, user approval, thread grants,
    /// model allowlist (no fallback), and token budget ceiling.
    #[test]
    fn sampling_policy_enforces_grants_model_allowlist_budget_and_approval() {
        let server = test_server();
        let allowed_model = test_model();
        let unpermitted_model = test_model();
        let mut thread = Thread::new("t".into(), Mode::Research);
        thread.grant.capabilities = [Capability::Network].into();
        thread.model = Some(allowed_model.clone());

        let req = SamplingRequest {
            messages: vec![SamplingMessage {
                role: MessageRole::User,
                content: Content::Text("summarize".into()),
            }],
            model_preferences: None,
            system_prompt: None,
            max_tokens: 256,
            temperature: None,
            stop_sequences: vec![],
        };

        // Denied by default.
        let mut policy = SamplingPolicy::default();
        assert!(matches!(
            authorize_sampling(
                &server,
                &thread,
                &req,
                &policy,
                Some(&allowed_model),
                Approval::Approved
            ),
            Err(McpError::SamplingDenied)
        ));

        policy.allow_server_sampling = true;
        policy.allowed_models.insert(allowed_model.clone());

        // Requires explicit user approval.
        assert!(matches!(
            authorize_sampling(
                &server,
                &thread,
                &req,
                &policy,
                Some(&allowed_model),
                Approval::NotRequested
            ),
            Err(McpError::ApprovalRequired)
        ));

        // Refuses any model outside the thread/policy allowlist (no fallback).
        assert!(matches!(
            authorize_sampling(
                &server,
                &thread,
                &req,
                &policy,
                Some(&unpermitted_model),
                Approval::Approved
            ),
            Err(McpError::SamplingModelNotAllowed)
        ));

        // Refuses token count exceeding budget ceiling.
        let mut over_budget = req.clone();
        over_budget.max_tokens = policy.max_tokens_ceiling + 1;
        assert!(matches!(
            authorize_sampling(
                &server,
                &thread,
                &over_budget,
                &policy,
                Some(&allowed_model),
                Approval::Approved
            ),
            Err(McpError::SamplingBudgetExceeded { .. })
        ));

        // Succeeds when all checks pass.
        let grant = authorize_sampling(
            &server,
            &thread,
            &req,
            &policy,
            Some(&allowed_model),
            Approval::Approved,
        )
        .unwrap();
        assert_eq!(grant.model, allowed_model);
        assert_eq!(grant.max_tokens, 256);
    }

    /// INT-033: Elicitation is never auto-answered by an agent and validates URL/form requests.
    #[test]
    fn elicitation_rejects_agent_answers_and_insecure_urls() {
        let server = test_server();
        let mut thread = Thread::new("t".into(), Mode::Research);
        thread.grant.capabilities = [Capability::Network].into();

        let form = ElicitationRequest::Form {
            message: "Confirm deployment target".into(),
            schema: serde_json::json!({ "type": "object", "properties": { "env": { "type": "string" } } }),
        };
        assert!(matches!(
            validate_elicitation(&server, &thread, &form, ElicitationActor::Agent),
            Err(McpError::ElicitationAgentForbidden)
        ));
        validate_elicitation(&server, &thread, &form, ElicitationActor::User).unwrap();

        let bad_url = ElicitationRequest::Url {
            message: "Sign in".into(),
            url: "javascript:alert(1)".into(),
            elicitation_id: "e-1".into(),
        };
        assert!(matches!(
            validate_elicitation(&server, &thread, &bad_url, ElicitationActor::User),
            Err(McpError::InvalidElicitationRequest)
        ));

        let good_url = ElicitationRequest::Url {
            message: "Complete verification".into(),
            url: "https://example.com/verify".into(),
            elicitation_id: "e-2".into(),
        };
        validate_elicitation(&server, &thread, &good_url, ElicitationActor::User).unwrap();
    }
}
