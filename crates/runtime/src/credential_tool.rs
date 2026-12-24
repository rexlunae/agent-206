//! Credential tools for agents (AUTH-090): `credential_list`,
//! `credential_lend`, `credential_leases`, `credential_revoke`,
//! `credential_access`, `credential_generate`, `credential_rotate`,
//! `credential_destinations`, `credential_delete` and `credential_store`. An agent lists the
//! credentials it may use or lend (AUTH-084); a manager lends a vault
//! credential to another agent of this gateway for the ticket it works on,
//! sees the leases it gave and received, revokes those it gave, and switches
//! its team's access off and on (AUTH-097, AGT-095); and it has the vault
//! generate credentials it or its team own, rotates those, binds them to
//! destinations and deletes them (AUTH-092 – AUTH-094), or stores a value
//! it obtained elsewhere by the handle the gateway put in its place when it
//! removed it from a tool result (AUTH-099), never seeing a value.
//!
//! They are offered only to an agent's conversation, and only while the user
//! has a vault: `credential_list` to one whose grant holds UseSecret, the
//! others to one holding ManageCredentials, so a specialist such as a coder
//! never sees those named (RUN-025). Credential values never
//! pass through them: the broker checks and stores each lease (AUTH-085 –
//! AUTH-088), and the gateway names the lender and the ticket itself.
use crate::{
    gateway::{LendTerms, Lending},
    tools::{ToolHost, ToolListing, ToolOutput, ToolRequest, ToolScope, ToolSpec},
};
use a206_core::{Capability, ErrorKind, ErrorReport, ToolPermission};
use a206_vault::{Alphabet, Generated, OwnedChange};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};

pub const LIST: &str = "credential_list";
pub const LEND: &str = "credential_lend";
pub const LEASES: &str = "credential_leases";
pub const REVOKE: &str = "credential_revoke";
pub const ACCESS: &str = "credential_access";
pub const GENERATE: &str = "credential_generate";
pub const ROTATE: &str = "credential_rotate";
pub const DESTINATIONS: &str = "credential_destinations";
pub const DELETE: &str = "credential_delete";
pub const STORE: &str = "credential_store";
/// The longest a lease may be asked for, in hours (AUTH-085).
const MAX_HOURS: u64 = a206_vault::MAX_LEASE_SECS / 3600;

/// Why a credential tool call was refused before the gateway saw it.
#[derive(Debug, thiserror::Error)]
pub enum CredentialToolError {
    #[error("`{0}` is required")]
    Missing(&'static str),
    #[error("`{0}` has the wrong type or is out of range")]
    Type(&'static str),
    #[error("unknown argument `{0}`")]
    Unknown(String),
    #[error("unknown credential tool `{0}`")]
    UnknownTool(String),
    #[error("credential tools work only in an agent's conversation")]
    NoAgent,
    #[error("this conversation may not {0}")]
    NotGranted(&'static str),
}
impl crate::error::Classified for CredentialToolError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::UnknownTool(_) => ErrorKind::NotFound,
            Self::NoAgent | Self::NotGranted(_) => ErrorKind::PermissionDenied,
            _ => ErrorKind::InvalidRequest,
        })
    }
}
fn fail(error: CredentialToolError) -> ErrorReport {
    crate::error::report(&error)
}

/// Offers the credential tools to managers.
pub struct CredentialHost {
    lending: Lending,
}
impl CredentialHost {
    pub fn new(lending: Lending) -> Self {
        Self { lending }
    }

    /// Whether `scope` may be offered the managing tools.
    pub fn offered(scope: &ToolScope) -> bool {
        scope.agent.is_some() && scope.capabilities.contains(&Capability::ManageCredentials)
    }

    /// Whether `scope` may be offered `credential_list`.
    pub fn lists(scope: &ToolScope) -> bool {
        scope.agent.is_some() && scope.capabilities.contains(&Capability::UseSecret)
    }

    /// The tools `scope` is offered.
    pub fn specs_for(scope: &ToolScope) -> Vec<ToolSpec> {
        let mut specs = Vec::new();
        if Self::lists(scope) {
            specs.push(Self::list_spec());
        }
        if Self::offered(scope) {
            specs.extend(Self::specs());
        }
        specs
    }

    pub fn list_spec() -> ToolSpec {
        ToolSpec {
            name: LIST.into(),
            description: "List the vault credentials you may use or lend now: each one's name, kind and the destinations you may use it at, your level on its access list (or none, when you hold it only through leases), and the leases you hold for it. Values are never shown; tools that need a credential use it through the vault by name.".into(),
            parameters: json!({"type": "object", "properties": {}, "additionalProperties": false}),
            capabilities: [Capability::UseSecret].into(),
            permission: ToolPermission::Allow,
            whole_output: true,
            side_effects: false,
            waits_for_user: false,
        }
    }

    /// The managing tools, for a scope holding ManageCredentials.
    pub fn specs() -> Vec<ToolSpec> {
        let spec = |name: &str, description: String, parameters: Value, side_effects| ToolSpec {
            name: name.into(),
            description,
            parameters,
            capabilities: [Capability::ManageCredentials].into(),
            // ManageCredentials changes things, so an unset tool asks; the
            // user may still allow it.
            permission: ToolPermission::Allow,
            whole_output: true,
            side_effects,
            waits_for_user: false,
        };
        vec![
            spec(
                LEND,
                format!(
                    "Lend a vault credential you may lend to another agent of this gateway, for the ticket you work on in this conversation. The lease ends when the ticket closes, when its time runs out (at most {MAX_HOURS} hours), after its maximum uses, or when you or the user revoke it. A recipient not on the credential's access list gets it only once the user approves. Lend no more than the ticket needs: only the destinations its work uses and the shortest time that covers it. A ticket holds one lease of a credential per recipient; to change its terms, revoke it and lend again. Values are never shown; the recipient's tools use the credential through the vault."
                ),
                json!({
                    "type": "object",
                    "properties": {
                        "credential": {"type": "string", "description": "The credential's name in the vault."},
                        "recipient": {"type": "string", "description": "The ID of the agent to lend it to."},
                        "destinations": {"type": "array", "items": {"type": "string"}, "minItems": 1, "description": "Where the recipient may use it: some or all of the credential's destinations, each once."},
                        "hours": {"type": "integer", "minimum": 1, "maximum": MAX_HOURS, "description": "How long the lease lasts."},
                        "max_uses": {"type": "integer", "minimum": 1, "maximum": u32::MAX, "description": "The most uses it allows; leave out for no limit."},
                        "business_case": {"type": "string", "minLength": 1, "maxLength": a206_vault::MAX_BUSINESS_CASE, "description": "Why the ticket needs the recipient to have it. The user sees this."}
                    },
                    "required": ["credential", "recipient", "destinations", "hours", "business_case"],
                    "additionalProperties": false
                }),
                true,
            ),
            spec(
                LEASES,
                "List the credential leases you gave and received, open and recently ended, with their terms and state. Values are never shown.".into(),
                json!({"type": "object", "properties": {}, "additionalProperties": false}),
                false,
            ),
            spec(
                REVOKE,
                "Revoke a credential lease you gave, by its ID from `credential_leases`. The recipient's uses stop at once.".into(),
                json!({
                    "type": "object",
                    "properties": {"lease": {"type": "string", "description": "The lease's ID."}},
                    "required": ["lease"],
                    "additionalProperties": false
                }),
                true,
            ),
            spec(
                ACCESS,
                "Switch an agent of your team's credential access off or on, with a reason the user sees: on one credential, or on every credential whose access list names it, for example to cut it off while its ticket is paused. You cannot add access, raise levels, or turn on access the user turned off. Turning access off also ends the leases that agent gave of those credentials.".into(),
                json!({
                    "type": "object",
                    "properties": {
                        "agent": {"type": "string", "description": "The ID of an agent you route tickets to."},
                        "enabled": {"type": "boolean", "description": "false to switch its access off, true to switch it back on."},
                        "reason": {"type": "string", "minLength": 1, "maxLength": a206_vault::MAX_DISABLE_REASON, "description": "Why, for the user's record."},
                        "credential": {"type": "string", "description": "One credential's name; leave out for every credential that lists the agent."}
                    },
                    "required": ["agent", "enabled", "reason"],
                    "additionalProperties": false
                }),
                true,
            ),
            spec(
                GENERATE,
                format!(
                    "Have the vault generate a new credential owned by you or by an agent you route tickets to: a random token or password of {}–{} characters, which nobody is shown, or an Ed25519 SSH key, of which you receive only the public key to register with a service. The owner may use and lend it; each use waits for the user's approval until the user decides otherwise. It may be used only at the destinations you give.",
                    a206_vault::MIN_GENERATED_LENGTH,
                    a206_vault::MAX_GENERATED_LENGTH
                ),
                json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "A new name for it in the vault."},
                        "label": {"type": "string", "minLength": 1, "maxLength": a206_vault::MAX_OWNED_LABEL, "description": "What it is for. The user sees this."},
                        "kind": {"type": "string", "enum": ["token", "ssh_key"]},
                        "length": {"type": "integer", "minimum": a206_vault::MIN_GENERATED_LENGTH, "maximum": a206_vault::MAX_GENERATED_LENGTH, "description": "For a token: how many characters."},
                        "alphabet": {"type": "string", "enum": ["alphanumeric", "hex", "base64_url", "printable"], "description": "For a token: the characters to draw from."},
                        "destinations": {"type": "array", "items": {"type": "string"}, "maxItems": 16, "description": "The origins (https://host, ssh://host:port) where it may be used."},
                        "owner": {"type": "string", "description": "The ID of the agent that owns it: yours when left out, or an agent you route tickets to."}
                    },
                    "required": ["name", "label", "kind", "destinations"],
                    "additionalProperties": false
                }),
                true,
            ),
            spec(
                ROTATE,
                "Replace the value of a credential the vault generated for you or an agent you route tickets to with a new one of the same shape. Returns the new public key of an SSH key; register it before the old one stops working.".into(),
                json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "The credential's name in the vault."},
                        "owner": {"type": "string", "description": "The ID of the agent that owns it: yours when left out, or an agent you route tickets to."}
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }),
                true,
            ),
            spec(
                DESTINATIONS,
                "Set where a credential you or an agent you route tickets to own may be used, replacing its destinations.".into(),
                json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "The credential's name in the vault."},
                        "destinations": {"type": "array", "items": {"type": "string"}, "maxItems": 16, "description": "The origins (https://host, ssh://host:port) where it may be used."},
                        "owner": {"type": "string", "description": "The ID of the agent that owns it: yours when left out, or an agent you route tickets to."}
                    },
                    "required": ["name", "destinations"],
                    "additionalProperties": false
                }),
                true,
            ),
            spec(
                DELETE,
                "Delete a credential you or an agent you route tickets to own. It cannot be recovered.".into(),
                json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "The credential's name in the vault."},
                        "owner": {"type": "string", "description": "The ID of the agent that owns it: yours when left out, or an agent you route tickets to."}
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }),
                true,
            ),
            spec(
                STORE,
                "Store a credential you obtained elsewhere, such as an API key a service issued when you signed up, as a credential owned by you or an agent you route tickets to. Tool results never show you such a value: it appears as `[redacted KIND, handle HANDLE]`, and you name it by that handle. Only values removed from this run's tool results can be stored; they are forgotten when the run ends. It starts with no destinations: set them with credential_destinations before it can be used. The user sees each one you store.".into(),
                json!({
                    "type": "object",
                    "properties": {
                        "handle": {"type": "string", "description": "The handle in the value's `[redacted …]` marker."},
                        "name": {"type": "string", "description": "A new name for it in the vault."},
                        "label": {"type": "string", "minLength": 1, "maxLength": a206_vault::MAX_OWNED_LABEL, "description": "What it is for. The user sees this."},
                        "owner": {"type": "string", "description": "The ID of the agent that owns it: yours when left out, or an agent you route tickets to."}
                    },
                    "required": ["handle", "name", "label"],
                    "additionalProperties": false
                }),
                true,
            ),
        ]
    }

    async fn run(&self, scope: &ToolScope, request: &ToolRequest) -> Result<Value, ErrorReport> {
        let allowed: &[&str] = match request.name.as_str() {
            LEND => &[
                "credential",
                "recipient",
                "destinations",
                "hours",
                "max_uses",
                "business_case",
            ],
            LIST | LEASES => &[],
            REVOKE => &["lease"],
            ACCESS => &["agent", "enabled", "reason", "credential"],
            GENERATE => &[
                "name",
                "label",
                "kind",
                "length",
                "alphabet",
                "destinations",
                "owner",
            ],
            ROTATE | DELETE => &["name", "owner"],
            DESTINATIONS => &["name", "destinations", "owner"],
            STORE => &["handle", "name", "label", "owner"],
            other => return Err(fail(CredentialToolError::UnknownTool(other.to_owned()))),
        };
        // The gateway denies the call without the grant; never act on one.
        let (needs, what) = match request.name.as_str() {
            LIST => (Capability::UseSecret, "use credentials"),
            _ => (Capability::ManageCredentials, "manage credentials"),
        };
        if !scope.capabilities.contains(&needs) {
            return Err(fail(CredentialToolError::NotGranted(what)));
        }
        let agent = scope
            .agent
            .as_deref()
            .ok_or_else(|| fail(CredentialToolError::NoAgent))?;
        let args = &request.arguments;
        if let Some(key) = args.keys().find(|key| !allowed.contains(&key.as_str())) {
            return Err(fail(CredentialToolError::Unknown(key.clone())));
        }
        let report = |error: crate::gateway::GatewayError| crate::error::report(&error);
        match request.name.as_str() {
            LIST => {
                let (credentials, more) = self.lending.credentials(agent).await.map_err(report)?;
                Ok(json!({ "credentials": credentials, "more": more }))
            }
            LEND => {
                let terms = lend_terms(args)?;
                let lease = self
                    .lending
                    .lend(agent, scope.ticket, terms)
                    .await
                    .map_err(report)?;
                Ok(json!({ "lease": lease }))
            }
            LEASES => {
                let leases = self.lending.leases(agent).await.map_err(report)?;
                Ok(json!({ "leases": leases }))
            }
            ACCESS => {
                let target = text(args, "agent")?;
                let enabled = args
                    .get("enabled")
                    .ok_or_else(|| fail(CredentialToolError::Missing("enabled")))?
                    .as_bool()
                    .ok_or_else(|| fail(CredentialToolError::Type("enabled")))?;
                let reason = text(args, "reason")?.to_owned();
                let credential = match args.get("credential") {
                    None => None,
                    Some(_) => Some(text(args, "credential")?.to_owned()),
                };
                let (outcome, ended) = self
                    .lending
                    .switch(agent, target, credential, enabled, reason)
                    .await
                    .map_err(report)?;
                Ok(json!({
                    "changed": outcome.changed,
                    "already": outcome.unchanged,
                    "kept_by_user": outcome.kept_by_user,
                    "leases_ended": ended,
                }))
            }
            STORE => {
                let owner = match args.get("owner").filter(|value| !value.is_null()) {
                    None => agent.to_owned(),
                    Some(_) => text(args, "owner")?.to_owned(),
                };
                let name = text(args, "name")?.to_owned();
                self.lending
                    .store_owned(
                        agent,
                        &owner,
                        scope.thread,
                        text(args, "handle")?,
                        name.clone(),
                        text(args, "label")?.to_owned(),
                    )
                    .await
                    .map_err(report)?;
                Ok(json!({ "name": name, "owner": owner, "destinations": [] }))
            }
            GENERATE | ROTATE | DESTINATIONS | DELETE => {
                let change = owned_change(&request.name, args)?;
                let owner = match args.get("owner").filter(|value| !value.is_null()) {
                    None => agent.to_owned(),
                    Some(_) => text(args, "owner")?.to_owned(),
                };
                let name = change.name().to_owned();
                let public_key = self
                    .lending
                    .change_owned(agent, &owner, change)
                    .await
                    .map_err(report)?;
                Ok(match public_key {
                    Some(key) => json!({ "name": name, "owner": owner, "public_key": key }),
                    None => json!({ "name": name, "owner": owner }),
                })
            }
            _ => {
                let id = text(args, "lease")?
                    .parse()
                    .map_err(|_| fail(CredentialToolError::Type("lease")))?;
                self.lending.revoke(agent, id).await.map_err(report)?;
                Ok(json!({ "revoked": id }))
            }
        }
    }
}

/// The change a `credential_generate`, `credential_rotate`,
/// `credential_destinations` or `credential_delete` call asks for.
fn owned_change(tool: &str, args: &Map<String, Value>) -> Result<OwnedChange, ErrorReport> {
    let name = text(args, "name")?.to_owned();
    Ok(match tool {
        GENERATE => {
            let secret = match text(args, "kind")? {
                "token" => {
                    let length = whole(args, "length")?
                        .ok_or_else(|| fail(CredentialToolError::Missing("length")))?;
                    let length = u16::try_from(length)
                        .map_err(|_| fail(CredentialToolError::Type("length")))?;
                    let alphabet = match args.get("alphabet").filter(|value| !value.is_null()) {
                        None => Alphabet::Alphanumeric,
                        Some(value) => serde_json::from_value(value.clone())
                            .map_err(|_| fail(CredentialToolError::Type("alphabet")))?,
                    };
                    Generated::Random { length, alphabet }
                }
                "ssh_key" => {
                    if let Some(key) = ["length", "alphabet"]
                        .into_iter()
                        .find(|key| args.get(*key).is_some_and(|value| !value.is_null()))
                    {
                        return Err(fail(CredentialToolError::Unknown(key.to_owned())));
                    }
                    Generated::SshKey
                }
                _ => return Err(fail(CredentialToolError::Type("kind"))),
            };
            if !secret.valid() {
                return Err(fail(CredentialToolError::Type("length")));
            }
            OwnedChange::Generate {
                name,
                label: text(args, "label")?.to_owned(),
                secret,
                destinations: strings(args, "destinations")?,
            }
        }
        ROTATE => OwnedChange::Rotate { name },
        DESTINATIONS => OwnedChange::Destinations {
            name,
            destinations: strings(args, "destinations")?,
        },
        _ => OwnedChange::Delete { name },
    })
}

/// A required list of strings.
fn strings(args: &Map<String, Value>, name: &'static str) -> Result<Vec<String>, ErrorReport> {
    args.get(name)
        .filter(|value| !value.is_null())
        .ok_or_else(|| fail(CredentialToolError::Missing(name)))?
        .as_array()
        .and_then(|list| {
            list.iter()
                .map(|d| d.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| fail(CredentialToolError::Type(name)))
}

/// The terms a `credential_lend` call asks for.
fn lend_terms(args: &Map<String, Value>) -> Result<LendTerms, ErrorReport> {
    let destinations = strings(args, "destinations")?;
    let hours = whole(args, "hours")?.ok_or_else(|| fail(CredentialToolError::Missing("hours")))?;
    if !(1..=MAX_HOURS).contains(&hours) {
        return Err(fail(CredentialToolError::Type("hours")));
    }
    let max_uses = whole(args, "max_uses")?
        .map(|uses| u32::try_from(uses).ok().filter(|uses| *uses > 0))
        .map(|uses| uses.ok_or_else(|| fail(CredentialToolError::Type("max_uses"))))
        .transpose()?;
    Ok(LendTerms {
        credential: text(args, "credential")?.to_owned(),
        recipient: text(args, "recipient")?.to_owned(),
        destinations,
        lasts_secs: hours * 3600,
        max_uses,
        business_case: text(args, "business_case")?.to_owned(),
    })
}

fn text<'a>(args: &'a Map<String, Value>, name: &'static str) -> Result<&'a str, ErrorReport> {
    args.get(name)
        .filter(|value| !value.is_null())
        .ok_or_else(|| fail(CredentialToolError::Missing(name)))?
        .as_str()
        .ok_or_else(|| fail(CredentialToolError::Type(name)))
}

fn whole(args: &Map<String, Value>, name: &'static str) -> Result<Option<u64>, ErrorReport> {
    match args.get(name).filter(|value| !value.is_null()) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| fail(CredentialToolError::Type(name))),
    }
}

impl ToolHost for CredentialHost {
    fn list<'a>(&'a self, scope: &'a ToolScope) -> BoxFuture<'a, ToolListing> {
        Box::pin(async move {
            ToolListing {
                tools: match Self::specs_for(scope) {
                    specs if !specs.is_empty() && self.lending.has_vault() => specs,
                    _ => vec![],
                },
                unavailable: vec![],
            }
        })
    }
    fn call<'a>(
        &'a self,
        scope: &'a ToolScope,
        request: ToolRequest,
    ) -> BoxFuture<'a, Result<ToolOutput, ErrorReport>> {
        Box::pin(async move {
            self.run(scope, &request).await.map(|value| ToolOutput {
                text: value.to_string(),
                is_error: false,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn lend_terms_take_hours_uses_and_destinations() {
        let destination = uuid::Uuid::new_v4().to_string();
        let terms = lend_terms(&args(json!({
            "credential": "deploy",
            "recipient": "coder",
            "destinations": [destination],
            "hours": 2,
            "max_uses": 3,
            "business_case": "ship the fix",
        })))
        .unwrap();
        assert_eq!(terms.lasts_secs, 7200);
        assert_eq!(terms.max_uses, Some(3));
        assert_eq!(terms.destinations, vec![destination]);
    }

    #[test]
    fn lend_terms_refuse_what_the_vault_would_refuse_later() {
        let base = json!({
            "credential": "deploy",
            "recipient": "coder",
            "destinations": ["https://example.invalid"],
            "hours": 1,
            "business_case": "why",
        });
        for (key, bad) in [
            ("hours", json!(0)),
            ("hours", json!(MAX_HOURS + 1)),
            ("hours", json!(-1)),
            ("max_uses", json!(0)),
            ("max_uses", json!(u64::from(u32::MAX) + 1)),
            ("destinations", json!("https://example.invalid")),
            ("destinations", json!([1])),
        ] {
            let mut call = base.clone();
            call[key] = bad.clone();
            assert!(lend_terms(&args(call)).is_err(), "{key} = {bad}");
        }
        let mut call = base.clone();
        call.as_object_mut().unwrap().remove("hours");
        assert!(lend_terms(&args(call)).is_err());
        assert!(lend_terms(&args(base)).is_ok());
    }

    #[test]
    fn owned_changes_take_only_what_the_vault_can_generate() {
        let name = uuid::Uuid::new_v4().to_string();
        let generate = |extra: Value| {
            let mut call = json!({
                "name": name,
                "label": "deploy key",
                "destinations": ["ssh://git.example.invalid"],
            });
            call.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            owned_change(GENERATE, &args(call))
        };
        assert_eq!(
            generate(json!({"kind": "token", "length": 24, "alphabet": "hex"})).unwrap(),
            OwnedChange::Generate {
                name: name.clone(),
                label: "deploy key".into(),
                secret: Generated::Random {
                    length: 24,
                    alphabet: Alphabet::Hex
                },
                destinations: vec!["ssh://git.example.invalid".into()],
            }
        );
        assert!(matches!(
            generate(json!({"kind": "token", "length": 24})).unwrap(),
            OwnedChange::Generate {
                secret: Generated::Random {
                    alphabet: Alphabet::Alphanumeric,
                    ..
                },
                ..
            }
        ));
        assert!(matches!(
            generate(json!({"kind": "ssh_key"})).unwrap(),
            OwnedChange::Generate {
                secret: Generated::SshKey,
                ..
            }
        ));
        for bad in [
            json!({"kind": "token"}),
            json!({"kind": "token", "length": a206_vault::MIN_GENERATED_LENGTH - 1}),
            json!({"kind": "token", "length": a206_vault::MAX_GENERATED_LENGTH + 1}),
            json!({"kind": "token", "length": 70000}),
            json!({"kind": "token", "length": 24, "alphabet": "emoji"}),
            json!({"kind": "ssh_key", "length": 24}),
            json!({"kind": "password"}),
        ] {
            assert!(generate(bad.clone()).is_err(), "{bad}");
        }
        assert_eq!(
            owned_change(ROTATE, &args(json!({"name": name}))).unwrap(),
            OwnedChange::Rotate { name: name.clone() }
        );
        assert_eq!(
            owned_change(DELETE, &args(json!({"name": name}))).unwrap(),
            OwnedChange::Delete { name: name.clone() }
        );
        assert!(owned_change(DESTINATIONS, &args(json!({"name": name}))).is_err());
        assert_eq!(
            owned_change(
                DESTINATIONS,
                &args(json!({"name": name, "destinations": []}))
            )
            .unwrap(),
            OwnedChange::Destinations {
                name,
                destinations: vec![]
            }
        );
    }

    #[test]
    fn specialists_are_not_offered_the_tools() {
        let mut scope = ToolScope {
            thread: uuid::Uuid::new_v4(),
            workspace: None,
            capabilities: [Capability::UseSecret].into(),
            programs: vec![],
            folders: vec![],
            folder_expiries: vec![],
            agent: Some("coder".into()),
            ticket: None,
        };
        let names = |scope: &ToolScope| -> Vec<String> {
            CredentialHost::specs_for(scope)
                .into_iter()
                .map(|spec| spec.name)
                .collect()
        };
        // A specialist using credentials sees only what it may use.
        assert_eq!(names(&scope), [LIST]);
        scope.capabilities.insert(Capability::ManageCredentials);
        assert_eq!(
            names(&scope),
            [
                LIST,
                LEND,
                LEASES,
                REVOKE,
                ACCESS,
                GENERATE,
                ROTATE,
                DESTINATIONS,
                DELETE,
                STORE
            ]
        );
        scope.capabilities.remove(&Capability::UseSecret);
        assert_eq!(
            names(&scope),
            [
                LEND,
                LEASES,
                REVOKE,
                ACCESS,
                GENERATE,
                ROTATE,
                DESTINATIONS,
                DELETE,
                STORE
            ]
        );
        // Outside an agent's conversation there is no lender to name.
        scope.agent = None;
        assert!(names(&scope).is_empty());
        assert_eq!(
            CredentialHost::list_spec().capabilities,
            [Capability::UseSecret].into()
        );
        for spec in CredentialHost::specs() {
            assert_eq!(spec.capabilities, [Capability::ManageCredentials].into());
            assert!(serde_json::to_vec(&spec.parameters).unwrap().len() < 4096);
        }
    }
}
