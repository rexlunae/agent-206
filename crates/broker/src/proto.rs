//! Versioned MessagePack messages between trusted clients, the gateway and the
//! vault broker. Secret-bearing fields use [`WireSecret`], which zeroizes and
//! never prints its value.
use a206_vault::{AccessPolicy, CredentialMeta, CredentialValue, Secret};
pub use a206_vault_channel::IMPORT_REVIEW_VERSION as IMPORT_REVIEW_SCHEMA_VERSION;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use zeroize::Zeroizing;

/// Bump on any change to [`Request`] or [`Reply`]: a broker outlives the CLI
/// that started it, so an upgraded client may reach an older broker.
/// `Request::Hello`, `Request::Shutdown` (accepted before `Hello`) and
/// `Reply::Ok`/`Reply::Error` must stay compatible across versions; variants
/// are encoded by name.
///
/// Version 4 adds [`Request::ProviderStream`], version 5
/// [`Request::ImportVault`], version 6 [`AuthScheme::TelegramBot`] and
/// version 7 [`HttpMethod::Put`], version 8 [`Request::SocketOpen`] with
/// [`AuthScheme::DiscordBot`], version 9 [`SocketScheme::IrcSasl`], and version
/// 10 encrypted setup channels and TOTP cancellation, 11 reviewed vault
/// imports, 12 [`AuthScheme::WebhookUrl`], 13 [`Request::GitReceivePack`], 14
/// [`Request::GitUploadPack`], 15 [`AuthScheme::SubscriptionToken`], 16
/// [`Request::SshAgent`], and 17 bounded credential metadata pages and
/// fixed-policy API-key creation; 18 adds encrypted-panel agent-access changes,
/// 19 adds encrypted-panel credential enable/disable changes, and 20 adds
/// encrypted-panel destination edits; 21 adds encrypted-panel policy edits;
/// 22 was the initial authenticator-removal preview. 23 adds an explicit local
/// channel scope, required by the encrypted removal UI. The native
/// UpdateCredential and RemoveTotp requests are unchanged.
/// 24 adds encrypted-panel credential deletion; native DeleteCredential is unchanged.
/// 25 adds [`Request::AgentList`] and [`Request::SetAgentList`]; 26 adds
/// [`UseFor`] to provider, git and SSH key calls; 27 adds credential leases
/// ([`Request::Lend`] and the requests after it); 28 lets the gateway choose
/// a lease's ID ([`Request::Lend`]'s `id`) and withdraw a lend it never
/// heard the answer to ([`Request::WithdrawLease`]); 29 adds
/// [`Request::AgentCredentials`]; 30 adds [`Request::SwitchAgentEntries`];
/// 31 adds [`Request::McpStream`]; 32 adds credential owners
/// ([`Request::Owners`], [`Request::SetOwner`], [`Request::DisableOwned`]);
/// 33 adds [`Request::ChangeOwned`]; 34 adds [`Request::StoreOwned`]; 35 adds
/// [`Request::StoredBy`]; 36 refuses a second open lease of one credential to
/// one agent for one ticket with [`a206_vault::LeaseRefusal::AlreadyLent`];
/// 37 shows and replaces agent access lists through the encrypted panel
/// ([`a206_vault_channel::AGENT_LISTS_BROKER_VERSION`]); 38 adds sealed
/// environments ([`Request::Environments`] and the requests after it); 39
/// locks idle environments and adds [`Request::EnvironmentInput`],
/// [`Request::VouchEnvironment`] and [`Request::VouchedStepUp`]; 40 lets
/// an environment use the main profile's providers
/// ([`Request::EnvironmentRelay`], [`Request::SharedProviders`],
/// [`ProviderCall::shared`]); 41 negotiates MessagePack bodies for provider calls
/// ([`ProviderCall::msgpack`]); 42 adds [`Request::CheckInbound`].
/// A broker accepts greetings from
/// [`MIN_BROKER_VERSION`] up to this version, and a client falls back to the
/// newest version an older broker accepts (see `Client::version`), so streams
/// are only requested from brokers that understand them.
pub const BROKER_VERSION: u16 = 42;
pub use a206_vault_channel::CREDENTIALS_BROKER_VERSION as CREDENTIALS_VERSION;
/// First version with connection-held source reviews and guarded vault import.
pub use a206_vault_channel::REVIEWED_IMPORT_BROKER_VERSION as REVIEWED_IMPORT_VERSION;
/// The oldest protocol version this broker still serves and this client still
/// speaks. Versions 3 to 28 differ only by the requests, roles and schemes they add.
pub const MIN_BROKER_VERSION: u16 = 3;
/// The first version that serves [`Request::ProviderStream`].
pub const STREAM_VERSION: u16 = 4;
/// The first version that serves [`Request::ImportVault`].
pub const IMPORT_VERSION: u16 = 5;
/// The first version that attaches messenger credentials ([`AuthScheme::TelegramBot`]).
pub const MESSENGER_VERSION: u16 = 6;
/// The first version that sends [`HttpMethod::Put`] (Matrix sends messages
/// with it).
pub const PUT_VERSION: u16 = 7;
/// The first version that opens WebSocket sessions ([`Request::SocketOpen`])
/// and attaches Discord bot tokens ([`AuthScheme::DiscordBot`]).
pub const SOCKET_VERSION: u16 = 8;
/// The first version that opens IRC sessions ([`SocketScheme::IrcSasl`]).
pub const IRC_VERSION: u16 = 9;
/// First version with authenticated encrypted setup and explicit TOTP cancellation.
pub const SETUP_CHANNEL_VERSION: u16 = 10;
/// The first version that sends to webhook URLs held in the vault
/// ([`AuthScheme::WebhookUrl`]).
pub const WEBHOOK_VERSION: u16 = 12;
/// The first version that pushes over git's smart HTTP protocol
/// ([`Request::GitReceivePack`]).
pub const GIT_VERSION: u16 = 13;
/// The first version that fetches over git's smart HTTP protocol
/// ([`Request::GitUploadPack`]).
pub const GIT_FETCH_VERSION: u16 = 14;
/// The first version that attaches web search keys
/// ([`AuthScheme::SubscriptionToken`]).
pub const SEARCH_VERSION: u16 = 15;
/// The first version that signs SSH authentication with vault-held keys
/// ([`Request::SshAgent`]).
pub const SSH_AGENT_VERSION: u16 = 16;
/// First version with credential agent access lists ([`Request::AgentList`],
/// [`Request::SetAgentList`]).
pub const AGENT_LIST_VERSION: u16 = 25;
/// First version that checks the agent a call names ([`UseFor`]). An older
/// broker would ignore the field, so a gateway never sends an agent's use
/// to one.
pub const AGENT_USE_VERSION: u16 = 26;
/// First version with credential leases (AUTH-085 – AUTH-089).
pub const LEASE_VERSION: u16 = 27;
/// First version where the gateway names a lease's ID and can withdraw a
/// lend ([`Request::WithdrawLease`]).
pub const LEASE_ID_VERSION: u16 = 28;
/// First version that lists what one agent may use
/// ([`Request::AgentCredentials`], AUTH-084).
pub const AGENT_CREDENTIALS_VERSION: u16 = 29;
/// First version where a manager switches its agents' entries
/// ([`Request::SwitchAgentEntries`], AUTH-097).
pub const SWITCH_ENTRIES_VERSION: u16 = 30;
/// First version that carries MCP's Streamable HTTP transport
/// ([`Request::McpStream`], INT-031).
pub const MCP_VERSION: u16 = 31;
/// First version with credential owners (AUTH-091, AUTH-095).
pub const OWNER_VERSION: u16 = 32;
/// First version where agents generate, rotate, bind and delete the
/// credentials they own ([`Request::ChangeOwned`], AUTH-092 – AUTH-094).
pub const OWNED_CHANGE_VERSION: u16 = 33;
/// First version where an agent stores a value it obtained elsewhere
/// ([`Request::StoreOwned`], AUTH-099).
pub const STORE_OWNED_VERSION: u16 = 34;
/// First version that tells the user which agent stored each credential an
/// agent stored ([`Request::StoredBy`], AUTH-100).
pub const STORED_BY_VERSION: u16 = 35;
/// First version that names a repeated lend as
/// [`a206_vault::LeaseRefusal::AlreadyLent`] (AGT-093); older clients get
/// [`BrokerError::AlreadyExists`] for it.
pub const ALREADY_LENT_VERSION: u16 = 36;
/// First version with sealed environments (ENV-010 – ENV-016, ENV-041):
/// [`Request::Environments`] and the requests after it.
pub const ENVIRONMENTS_VERSION: u16 = 38;
/// First version that locks an environment after its lock period without
/// user input (ENV-021) and takes [`Request::EnvironmentInput`].
pub const INACTIVITY_VERSION: u16 = 39;
/// First version that lets a sealed environment use the main profile's
/// providers (ENV-017): [`Request::EnvironmentRelay`],
/// [`Request::SharedProviders`] and [`ProviderCall::shared`].
pub const SHARED_PROVIDERS_VERSION: u16 = 40;
/// The file in a profile's directory where its gateway writes its model
/// providers, without secrets, for its vault broker to list to sealed
/// environments (ENV-017).
pub const SHARED_PROVIDERS_FILE: &str = "shared-providers.toml";
/// Written beside [`SHARED_PROVIDERS_FILE`] once the gateway has written it:
/// from then on a missing listing means none, never an older source.
pub const SHARED_PROVIDERS_MARKER: &str = "shared-providers.listed";
/// First version that negotiates MessagePack for provider calls
/// ([`ProviderCall::msgpack`], RUN-105). An older broker would ignore the
/// field and send a MessagePack body labelled as JSON, so a gateway never
/// sets it for one.
pub const MSGPACK_VERSION: u16 = 41;
/// First version that checks a key an outside caller presented to a server
/// the gateway exposes ([`Request::CheckInbound`], INT-113).
pub const INBOUND_VERSION: u16 = 42;

/// Whose work a brokered use is for (AUTH-082): the agent, its conversation
/// and the ticket, if any. The broker refuses the use unless agent access
/// is on and the agent may use the credential (AUTH-081), and records it.
/// Absent for the gateway's own uses, such as model calls and messengers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UseFor {
    pub agent: String,
    pub conversation: uuid::Uuid,
    pub ticket: Option<uuid::Uuid>,
}
/// Largest data the broker signs for SSH authentication: a session
/// identifier and a user authentication request are far smaller.
pub const MAX_SSH_SIGN_DATA: usize = 16 * 1024;
/// Longest IRC line the gateway may send, without its CR LF (RFC 1459's
/// 512 bytes, less the line ending).
pub const MAX_IRC_LINE: usize = 510;
/// Largest text message relayed in either direction of a socket session.
/// Larger upstream messages end the session; the rest of the frame is
/// reserved for the envelope.
pub const MAX_SOCKET_MESSAGE: usize = 2 * 1024 * 1024;
/// Largest response body slice carried by one [`Reply::ProviderChunk`]. Small
/// frames keep a stream responsive and bound what either side buffers.
pub const MAX_STREAM_CHUNK: usize = 64 * 1024;
/// Largest provider request or response body the broker carries. The rest of
/// the 4 MiB frame is reserved for the envelope, so a body at this limit still
/// fits in one frame.
pub const MAX_PROVIDER_BODY: usize = a206_protocol::MAX_FRAME - 64 * 1024;

pub struct WireSecret(Zeroizing<String>);
impl WireSecret {
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
    fn secret(&self) -> Secret {
        Secret::new(self.0.to_string())
    }
    fn from_secret(secret: &Secret) -> Self {
        Self::new(secret.expose(str::to_owned))
    }
}
impl std::fmt::Debug for WireSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}
impl Serialize for WireSecret {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}
impl<'de> Deserialize<'de> for WireSecret {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(Self::new)
    }
}

/// Who a connection acts for. The gateway role can only ask the broker to
/// perform destination-bound requests, after presenting a pairing a trusted
/// user client minted for the current unlock; it never receives a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    User,
    Gateway,
    /// Carries only authenticated ciphertext for the browser setup surface.
    Relay,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum WireValue {
    Single(WireSecret),
    UserPass {
        username: WireSecret,
        password: WireSecret,
    },
    SshKeyPair {
        private_key: WireSecret,
        public_key: WireSecret,
    },
    FormFields(BTreeMap<String, WireSecret>),
    PaymentCard {
        cardholder: WireSecret,
        number: WireSecret,
        expiry: WireSecret,
        cvv: WireSecret,
        extra: BTreeMap<String, WireSecret>,
    },
}

fn to_secrets(map: &BTreeMap<String, WireSecret>) -> BTreeMap<String, Secret> {
    map.iter().map(|(k, v)| (k.clone(), v.secret())).collect()
}
fn to_wire(map: &BTreeMap<String, Secret>) -> BTreeMap<String, WireSecret> {
    map.iter()
        .map(|(k, v)| (k.clone(), WireSecret::from_secret(v)))
        .collect()
}

impl From<&WireValue> for CredentialValue {
    fn from(value: &WireValue) -> Self {
        match value {
            WireValue::Single(v) => Self::Single(v.secret()),
            WireValue::UserPass { username, password } => Self::UserPass {
                username: username.secret(),
                password: password.secret(),
            },
            WireValue::SshKeyPair {
                private_key,
                public_key,
            } => Self::SshKeyPair {
                private_key: private_key.secret(),
                public_key: public_key.secret(),
            },
            WireValue::FormFields(f) => Self::FormFields(to_secrets(f)),
            WireValue::PaymentCard {
                cardholder,
                number,
                expiry,
                cvv,
                extra,
            } => Self::PaymentCard {
                cardholder: cardholder.secret(),
                number: number.secret(),
                expiry: expiry.secret(),
                cvv: cvv.secret(),
                extra: to_secrets(extra),
            },
        }
    }
}
impl From<&CredentialValue> for WireValue {
    fn from(value: &CredentialValue) -> Self {
        let w = WireSecret::from_secret;
        match value {
            CredentialValue::Single(v) => Self::Single(w(v)),
            CredentialValue::UserPass { username, password } => Self::UserPass {
                username: w(username),
                password: w(password),
            },
            CredentialValue::SshKeyPair {
                private_key,
                public_key,
            } => Self::SshKeyPair {
                private_key: w(private_key),
                public_key: w(public_key),
            },
            CredentialValue::FormFields(f) => Self::FormFields(to_wire(f)),
            CredentialValue::PaymentCard {
                cardholder,
                number,
                expiry,
                cvv,
                extra,
            } => Self::PaymentCard {
                cardholder: w(cardholder),
                number: w(number),
                expiry: w(expiry),
                cvv: w(cvv),
                extra: to_wire(extra),
            },
        }
    }
}

/// How the broker attaches a token. Header names are fixed here, never
/// supplied by the gateway.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthScheme {
    /// `Authorization: Bearer …`
    Bearer,
    /// `x-api-key: …` (Anthropic)
    ApiKeyHeader,
    /// `x-goog-api-key: …` (Gemini)
    GoogleApiKey,
    /// `/bot…` prefixed to the request path (Telegram Bot API). Since
    /// [`MESSENGER_VERSION`].
    TelegramBot,
    /// `Authorization: Bot …` (Discord). Since [`SOCKET_VERSION`].
    DiscordBot,
    /// The credential is a whole webhook URL, whose path and query carry its
    /// key (Slack, Discord, Google Chat and Teams incoming webhooks). The
    /// call names only the URL's origin, with an empty path and no query; the
    /// broker sends to the stored URL, which must be on that same origin.
    /// Since [`WEBHOOK_VERSION`].
    WebhookUrl,
    /// `X-Subscription-Token: …` with `Accept: application/json` (Brave
    /// Search). Since [`SEARCH_VERSION`].
    SubscriptionToken,
}

/// How the broker opens an authenticated WebSocket session. The service is
/// first asked, with the credential, where to connect; the socket URL it
/// answers with (which may itself carry a session ticket) never leaves the
/// broker. Since [`SOCKET_VERSION`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SocketScheme {
    /// `GET` the call's URL (Discord's `/gateway/bot`) with
    /// [`AuthScheme::DiscordBot`] and connect to the `url` it names, with
    /// Discord's version and JSON encoding. The service's first message
    /// (Hello) is relayed, then the broker sends the Identify message that
    /// carries the token, with these gateway intents.
    DiscordGateway { intents: u64 },
    /// `POST` the call's URL (Slack's `apps.connections.open`) with the
    /// app-level token as a bearer, and connect to the `url` it names.
    SlackSocketMode,
    /// Connect to the IRC server the call's URL names (`ircs://host:port`,
    /// or `irc://` on loopback), over TLS unless on loopback. The broker
    /// requests the `sasl` and `account-tag` capabilities (and
    /// `message-tags` when offered), registers with `login` as nickname,
    /// and signs in to that services account with SASL PLAIN, the credential
    /// being its password. Lines are relayed only once sign-in succeeded:
    /// each frame is one line without its line ending, and each
    /// `SocketSend` is one line of at most [`MAX_IRC_LINE`] bytes that the
    /// broker ends with CR LF. A refusal has status 0 and one of the codes
    /// `sasl_unavailable`, `account_tag_unavailable`, `sasl_failed`,
    /// `nick_in_use` or `registration_failed`. Since [`IRC_VERSION`].
    IrcSasl { login: String },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SocketCall {
    pub credential: String,
    /// The HTTPS (or loopback HTTP) URL that names the socket, or the IRC
    /// server for [`SocketScheme::IrcSasl`]. The credential must be bound to
    /// its origin (for IRC, `ircs://host:port`).
    pub url: String,
    pub scheme: SocketScheme,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HttpMethod {
    Get,
    Post,
    /// Since [`PUT_VERSION`].
    Put,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProviderCall {
    pub credential: String,
    pub method: HttpMethod,
    pub url: String,
    pub auth: AuthScheme,
    /// The only extra header the broker forwards (Anthropic's API version).
    pub anthropic_version: Option<String>,
    /// Request body, sent with `content-type: application/json`, or
    /// `application/msgpack` when [`Self::msgpack`] says the body is.
    #[serde(with = "serde_bytes")]
    pub body: Option<Vec<u8>>,
    /// Since [`AGENT_USE_VERSION`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf: Option<UseFor>,
    /// Since [`SHARED_PROVIDERS_VERSION`], from a sealed environment's
    /// gateway to its own broker only: `credential` is one of the main
    /// vault's, and the call goes to the main broker, which attaches it
    /// (ENV-017). The key never reaches the environment.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
    /// MessagePack negotiation, since [`MSGPACK_VERSION`].
    #[serde(default, skip_serializing_if = "MsgPack::is_off")]
    pub msgpack: MsgPack,
}

/// How a provider call negotiates MessagePack (RUN-100 – RUN-105).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MsgPack {
    /// Plain JSON: no preference is stated and the body is JSON.
    #[default]
    Off,
    /// Prefer a MessagePack reply; the body is JSON.
    Accept,
    /// Prefer a MessagePack reply; the body is MessagePack.
    Body,
}

impl MsgPack {
    pub fn is_off(&self) -> bool {
        *self == Self::Off
    }
}

/// One HTTP exchange of MCP's Streamable HTTP transport with a server the
/// user configured. The broker sends `Accept: application/json,
/// text/event-stream`, a JSON body's content type, the session and the
/// extra MCP headers, and the credential as `Authorization: Bearer …` for
/// the URL's exact origin. Since [`MCP_VERSION`].
#[derive(Debug, Serialize, Deserialize)]
pub struct McpCall {
    /// `None` for a server that takes no credential: nothing is attached.
    pub credential: Option<String>,
    pub method: McpMethod,
    /// HTTPS (or loopback HTTP), without credentials or a fragment.
    pub url: String,
    /// The `Mcp-Session-Id` the server assigned: at most
    /// [`MAX_MCP_SESSION`] visible ASCII characters.
    pub session: Option<String>,
    /// Further request headers. Only names starting with `mcp-` (any case;
    /// not `mcp-session-id`) and `last-event-id` are allowed, at most
    /// [`MAX_MCP_HEADERS`], each value at most [`MAX_MCP_HEADER`] bytes of
    /// visible ASCII and spaces.
    pub headers: Vec<(String, String)>,
    /// A JSON-RPC message for `Post`; nothing for `Get` and `Delete`.
    #[serde(with = "serde_bytes")]
    pub body: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum McpMethod {
    /// Send one JSON-RPC message.
    Post,
    /// Open, or resume, a stream of server messages.
    Get,
    /// End the session.
    Delete,
}

/// Longest `Mcp-Session-Id` the broker carries either way.
pub const MAX_MCP_SESSION: usize = 256;
/// Most extra headers one [`McpCall`] names.
pub const MAX_MCP_HEADERS: usize = 16;
/// Longest value of one extra header of an [`McpCall`].
pub const MAX_MCP_HEADER: usize = 1024;

/// One round of a push or fetch over git's smart HTTP protocol, to the
/// `git-receive-pack` or `git-upload-pack` service of a repository. The
/// credential, a token, is sent as the password of HTTP Basic
/// authentication; forges each expect a particular username with it, which
/// is not secret. Since [`GIT_VERSION`] for pushes, [`GIT_FETCH_VERSION`]
/// for fetches.
#[derive(Debug, Serialize, Deserialize)]
pub struct GitCall {
    pub credential: String,
    pub username: String,
    /// The repository URL as a git remote names it: HTTPS (or loopback
    /// HTTP), without credentials, a query or a fragment. The credential
    /// must be bound to its origin.
    pub repository: String,
    /// `None` asks for the repository's references
    /// (`GET <repository>/info/refs?service=<service>`); `Some` sends the
    /// service its request (`POST <repository>/<service>`): a push's update
    /// commands and pack, or a fetch's wants and haves. A successful reply is the
    /// service's own answer; any other content type is refused as
    /// [`UpstreamFailure::NotGit`].
    #[serde(with = "serde_bytes")]
    pub request: Option<Vec<u8>>,
    /// Since [`AGENT_USE_VERSION`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf: Option<UseFor>,
}

/// One use of an SSH key held in the vault, for an SSH client the gateway
/// runs (an SSH agent's work). Since [`SSH_AGENT_VERSION`].
#[derive(Debug, Serialize, Deserialize)]
pub struct SshAgentCall {
    pub credential: String,
    /// The `ssh://host:port` server the client is connecting to; the key
    /// must be bound to it.
    pub destination: String,
    /// `None` asks only for the public key; `Some` asks for a signature of
    /// what the client signs to authenticate with that key (a session
    /// identifier and user authentication request), and of nothing else.
    #[serde(with = "serde_bytes")]
    pub sign: Option<Vec<u8>>,
    /// Since [`AGENT_USE_VERSION`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf: Option<UseFor>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ApiKeyInput {
    pub version: u16,
    pub name: String,
    pub label: String,
    pub destinations: Vec<String>,
    pub value: WireSecret,
}

#[derive(Serialize, Deserialize)]
pub enum Request {
    CredentialPage {
        version: u16,
        after: Option<String>,
        limit: u16,
    },
    AddApiKey(ApiKeyInput),
    ReviewVaultImport {
        version: u16,
        source: std::path::PathBuf,
    },
    ApplyVaultImport {
        version: u16,
        review: uuid::Uuid,
        password: WireSecret,
        totp: Option<WireSecret>,
    },
    CancelVaultImport {
        version: u16,
    },
    /// Must be the first message on every connection.
    Hello {
        role: Role,
        version: u16,
    },
    Status,
    ChannelKey,
    OpenChannel {
        #[serde(with = "serde_bytes")]
        first: Vec<u8>,
    },
    /// A trusted loopback web bridge may allow authenticator removal. Ordinary
    /// channels, including those opened by older bridges, never allow it.
    /// Since broker v23; network bridges must keep using OpenChannel.
    OpenLocalChannel {
        #[serde(with = "serde_bytes")]
        first: Vec<u8>,
    },
    ChannelMessage {
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
    },
    /// Adopt an existing password-protected SecureStore vault (such as
    /// RustyClaw's) as this profile's vault when none exists yet. The broker
    /// copies the encrypted file and opens only its copy; the source is never
    /// written. `totp` is required when the source has two-factor enrolled.
    /// On success the vault is unlocked, as after `Unlock`.
    ImportVault {
        source: std::path::PathBuf,
        password: WireSecret,
        totp: Option<String>,
    },
    /// `create` permits creating a vault when none exists.
    Unlock {
        password: WireSecret,
        totp: Option<String>,
        create: bool,
    },
    Lock,
    Shutdown,
    /// Re-verify the user for this connection: the authenticator code when
    /// enrolled, otherwise the vault password.
    StepUp {
        password: Option<WireSecret>,
        totp: Option<String>,
    },
    BeginTotp {
        account: String,
    },
    ConfirmTotp {
        code: String,
    },
    CancelTotp,
    /// Needs both factors: the vault password and a current code.
    RemoveTotp {
        password: WireSecret,
        code: String,
    },
    Credentials,
    /// Convert a raw entry from before typed credentials into a typed one
    /// named `name`, which may differ from the legacy key.
    AdoptLegacy {
        legacy: String,
        name: String,
        meta: CredentialMeta,
    },
    PutCredential {
        name: String,
        meta: CredentialMeta,
        value: WireValue,
        /// Overwrite an existing credential of this name; otherwise refuse.
        replace: bool,
    },
    UpdateCredential {
        name: String,
        policy: Option<AccessPolicy>,
        disabled: Option<bool>,
        destinations: Option<Vec<String>>,
    },
    DeleteCredential {
        name: String,
    },
    SetAgentAccess {
        enabled: bool,
    },
    /// User role, version 25: a credential's agent access list (AUTH-080).
    AgentList {
        name: String,
    },
    /// User role, version 25, after step-up: replace a credential's agent
    /// access list, if it is still `expected`, the list the user opened, on
    /// the same credential (`incarnation`, from [`Reply::AgentList`])
    /// (AUTH-083). Answered `Ok`, or `AgentListChanged` when either changed.
    SetAgentList {
        name: String,
        incarnation: Option<String>,
        expected: a206_vault::AgentList,
        agents: a206_vault::AgentList,
    },
    Reveal {
        name: String,
    },
    /// Gateway role, version 27: `lender` lends a credential on `terms`
    /// (AUTH-085). The gateway names the lender and the ticket it works on.
    /// Answered with the [`Reply::Lease`] made, live or waiting for the user.
    /// From version 28 the gateway names the lease's `id`, so it can
    /// withdraw a lend whose answer it never got; without one the broker
    /// chooses.
    Lend {
        lender: String,
        terms: a206_vault::LeaseTerms,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<uuid::Uuid>,
    },
    /// Gateway role, version 28: the gateway gave up on the [`Request::Lend`]
    /// that named lease `id` without hearing its answer. A lease made with
    /// that ID ends, and a lend naming it that arrives later is refused, so
    /// a lend still running in an abandoned session cannot leave a lease
    /// behind (AUTH-085). Answered `Ok`, whether or not the lease was made.
    WithdrawLease {
        id: uuid::Uuid,
    },
    /// Gateway role, version 27: the leases `agent` gave or received.
    AgentLeases {
        agent: String,
    },
    /// Gateway role, version 29: the credentials `agent` may use or lend
    /// now, by name, kind and destinations, never values (AUTH-084).
    /// Answered `AgentCredentials`.
    AgentCredentials {
        agent: String,
    },
    /// Gateway role, version 30: `manager` disables or re-enables `agent`'s
    /// entry on `credential`, or on every list naming it, with `reason`
    /// (AUTH-097). Entries the user disabled stay (AUTH-098); disabling
    /// ends the leases the agent gave of the changed credentials. The
    /// gateway checks that `manager` manages `agent`. Answered
    /// `EntriesSwitched`.
    SwitchAgentEntries {
        agent: String,
        credential: Option<String>,
        manager: String,
        enabled: bool,
        reason: String,
    },
    /// Gateway role, version 27: every open lease for `ticket` ends, because
    /// it closed (AUTH-085). Answered `Ok`.
    EndTicketLeases {
        ticket: uuid::Uuid,
    },
    /// Version 27: revoke a lease (AUTH-088). The gateway names the lender,
    /// which may revoke only its own; the user names none and may revoke any.
    RevokeLease {
        id: uuid::Uuid,
        lender: Option<String>,
    },
    /// User role, version 27: every lease the vault holds (AUTH-089).
    Leases,
    /// User role, version 27: approve or refuse a lease waiting for the user
    /// (AUTH-086). Approving needs step-up.
    DecideLease {
        id: uuid::Uuid,
        approve: bool,
    },
    /// User role, version 26, after step-up: take a deleted agent off every
    /// credential's access list, so an agent created later with its id
    /// starts with no access. Answered `Ok`.
    ForgetAgent {
        agent: String,
    },
    /// User role, version 32: which agent owns each agent-owned credential
    /// (AUTH-091). Answered `Owners`; a credential not named is the user's.
    Owners,
    /// User role, version 35: which agent stored each credential an agent
    /// stored from a value it obtained elsewhere (AUTH-100). Answered
    /// `StoredBy`; a credential not named was entered or generated.
    StoredBy,
    /// User role, version 32, after step-up: give credential `name` to agent
    /// `owner`, or back to the user (`None`). The agent's entry on its
    /// access list becomes an enabled `lend` (AUTH-093). Answered `Ok`.
    SetOwner {
        name: String,
        owner: Option<String>,
    },
    /// Gateway role, version 32: disable every credential `agent` owns,
    /// because the agent is being disabled, or deleted (`to_user`), when they
    /// also pass to the user (AUTH-095). Answered `DisabledOwned` with the
    /// credentials it owned.
    DisableOwned {
        agent: String,
        to_user: bool,
    },
    /// Gateway role, version 33: `actor` changes a credential `owner` owns,
    /// or creates one for it (AUTH-092, AUTH-093). The gateway checks that
    /// `actor` is `owner` or manages it; the broker checks that `owner` owns
    /// the credential, normalizes destinations and records the change
    /// (AUTH-094). Answered `OwnedChanged`.
    ChangeOwned {
        owner: String,
        actor: String,
        change: a206_vault::OwnedChange,
    },
    /// Gateway role, version 34: store `value`, which `actor` obtained
    /// elsewhere, as token `name` owned by `owner` (AUTH-099). The gateway
    /// took it from a tool result the model saw only a handle in, and checks
    /// that `actor` is `owner` or manages it. It starts with no
    /// destinations (AUTH-100). Answered `Ok`.
    StoreOwned {
        owner: String,
        actor: String,
        name: String,
        label: String,
        value: WireSecret,
    },
    /// Gateway role, version 26: whether any credential's access list names
    /// `agent`, asked before an agent is created with a deleted agent's id.
    /// Answered `AgentNamed`.
    AgentNamed {
        agent: String,
    },
    /// Gateway role, version 26: check and record an agent's use of a
    /// credential that the gateway then spends through a session it already
    /// holds, such as a messenger's (AUTH-081, AUTH-082). Answered `Ok`, or
    /// `Denied` with the reason.
    AgentUse {
        credential: String,
        /// The origin the session sends to, which the credential must be
        /// bound to, as for a `Provider` call.
        destination: String,
        on_behalf: UseFor,
    },
    /// Mint the gateway pairing for this unlock (user role, step-up). It
    /// replaces any earlier pairing; locking the vault voids it.
    PairGateway,
    /// Gateway role: present the pairing before any `Provider` call.
    GatewayAuth {
        token: WireSecret,
    },
    Provider(ProviderCall),
    /// Gateway role, version 4: like `Provider`, but the successful response
    /// body is relayed as it arrives. The broker answers with one
    /// `ProviderHead`, then `ProviderChunk`s numbered from 0, then
    /// `ProviderEnd`; or with an `Error` at any point, which ends the stream.
    /// A lock, pairing replacement or pairing void ends it with an `Error`; a
    /// closed connection abandons the upstream request.
    ProviderStream(ProviderCall),
    /// Gateway role, version 31: one MCP Streamable HTTP exchange, relayed
    /// like `ProviderStream` but headed by `McpHead`, which also carries the
    /// response's content type and session. Upstream error bodies are never
    /// relayed.
    McpStream(McpCall),
    /// Gateway role, version 8: open a WebSocket session for the rest of
    /// this connection. The broker answers with `SocketOpened` or
    /// `SocketRefused`, then relays each upstream text message as a
    /// `SocketFrame` numbered from 0, until `SocketClosed` or an `Error`
    /// ends the session. A lock, pairing replacement or pairing void ends it
    /// with an `Error`; a closed connection closes the socket. The broker
    /// sends WebSocket pings and ends a session that stays silent too long.
    SocketOpen(SocketCall),
    /// Send one text message on this connection's open socket; at most
    /// [`MAX_SOCKET_MESSAGE`] bytes. Never answered on its own id: a failure
    /// ends the session with an `Error` on the `SocketOpen` id.
    SocketSend {
        text: String,
    },
    /// Gateway role, version 13: one round of a git push. Answered with
    /// `Provider`, whose body is empty for an unsuccessful status.
    GitReceivePack(GitCall),
    /// Gateway role, version 14: one round of a git fetch. Answered like
    /// `GitReceivePack`.
    GitUploadPack(GitCall),
    /// Gateway role, version 16: the public key of an SSH key bound to a
    /// destination, and a signature of an authentication request. Answered
    /// with `SshAgent`; the private key never leaves the broker.
    SshAgent(SshAgentCall),
    /// User role, version 38: every environment the main vault holds, with
    /// whether its broker is running unlocked (ENV-035). Answered
    /// `Environments`.
    Environments,
    /// User role, version 38, after step-up: record a new environment and
    /// make its keys (ENV-010, ENV-011). Answered `Environment`.
    CreateEnvironment {
        draft: a206_vault::EnvironmentDraft,
    },
    /// User role, version 38: change an environment's name, look or lock
    /// period (ENV-032). Answered `Environment`.
    UpdateEnvironment {
        id: uuid::Uuid,
        draft: a206_vault::EnvironmentDraft,
    },
    /// User role, version 38, after step-up: lock the environment, forget
    /// its record and keys, then remove its directory (ENV-016). Answered
    /// `Ok`.
    DeleteEnvironment {
        id: uuid::Uuid,
    },
    /// User role, version 38, after step-up: start the environment's own
    /// broker, hand it the environment key over a private pipe (ENV-012,
    /// ENV-020), and return a pairing for the environment's gateway, which
    /// the client hands to that gateway. Asked again while the environment
    /// is unlocked, it returns a fresh pairing. Answered
    /// `EnvironmentPairing`.
    UnlockEnvironment {
        id: uuid::Uuid,
    },
    /// User role, version 38: lock one environment (ENV-024). Answered `Ok`,
    /// also when it was already locked.
    LockEnvironment {
        id: uuid::Uuid,
    },
    /// User role, version 38: lock every environment (ENV-024). Answered
    /// `Ok`.
    LockEnvironments,
    /// User role, version 39: the user gave input in one of the
    /// environment's windows, which restarts its lock period (ENV-021).
    /// Clients send it for real input only, never for polling or agent
    /// activity, and at most every few seconds. Answered `Ok`;
    /// `Environment(Locked)` once the environment has locked.
    EnvironmentInput {
        id: uuid::Uuid,
    },
    /// User role, version 39, after step-up on the main broker: a one-use
    /// token, good for 60 seconds, that steps up one user connection on the
    /// unlocked environment's own broker ([`Request::VouchedStepUp`]), whose
    /// vault has no password the user knows (ENV-015). Answered
    /// `EnvironmentVouch`.
    VouchEnvironment {
        id: uuid::Uuid,
    },
    /// User role, version 39, only on an environment's own broker: step up
    /// with a token from [`Request::VouchEnvironment`]. Failures count
    /// against the throttle like a wrong password. Answered `Ok`.
    VouchedStepUp {
        token: WireSecret,
    },
    /// Gateway role, version 38, paired, and only on an environment's own
    /// broker: the key that seals the environment's state (ENV-013), held
    /// only in the gateway's memory. Answered `StoreKey`.
    StoreKey,
    /// Gateway role, version 40, on the main broker only: an environment's
    /// broker proves the relay token the main broker gave it over its pipe.
    /// The connection may then only list shared providers and make their
    /// calls, as the user's own use, while that environment stays unlocked
    /// (ENV-017).
    EnvironmentRelay {
        environment: uuid::Uuid,
        token: WireSecret,
    },
    /// Gateway role, version 40: the main profile's provider accounts an
    /// environment may use (ENV-017), without secrets. Asked of an
    /// environment's broker by its paired gateway, which asks the main
    /// broker on a relay connection. Answered `SharedProviders`; refused
    /// with `Environment(Relay)` when the environment may not use them.
    SharedProviders,
    /// Gateway role, version 42: whether `presented`, a key an outside
    /// caller sent to a server the gateway exposes (INT-113), equals the
    /// value of `credential`, an API key or token bound to `destination`,
    /// that server's own origin. Compared in constant time inside the
    /// broker; the value never leaves it. Answered `Inbound`.
    CheckInbound {
        credential: String,
        destination: String,
        presented: WireSecret,
    },
}

// Native authentication codes retain their existing string wire representation.
// Never delegate diagnostics to request fields: codes, user-controlled URLs and
// message bodies can contain secrets even when they are not WireSecret values.
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let operation = match self {
            Self::CredentialPage { .. } => "CredentialPage",
            Self::AddApiKey(_) => "AddApiKey",
            Self::ReviewVaultImport { .. } => "ReviewVaultImport",
            Self::ApplyVaultImport { .. } => "ApplyVaultImport",
            Self::CancelVaultImport { .. } => "CancelVaultImport",
            Self::Hello { .. } => "Hello",
            Self::Status => "Status",
            Self::ChannelKey => "ChannelKey",
            Self::OpenChannel { .. } => "OpenChannel",
            Self::OpenLocalChannel { .. } => "OpenLocalChannel",
            Self::ChannelMessage { .. } => "ChannelMessage",
            Self::ImportVault { .. } => "ImportVault",
            Self::Unlock { .. } => "Unlock",
            Self::Lock => "Lock",
            Self::Environments => "Environments",
            Self::CreateEnvironment { .. } => "CreateEnvironment",
            Self::UpdateEnvironment { .. } => "UpdateEnvironment",
            Self::DeleteEnvironment { .. } => "DeleteEnvironment",
            Self::UnlockEnvironment { .. } => "UnlockEnvironment",
            Self::LockEnvironment { .. } => "LockEnvironment",
            Self::LockEnvironments => "LockEnvironments",
            Self::EnvironmentInput { .. } => "EnvironmentInput",
            Self::VouchEnvironment { .. } => "VouchEnvironment",
            Self::VouchedStepUp { .. } => "VouchedStepUp",
            Self::StoreKey => "StoreKey",
            Self::EnvironmentRelay { .. } => "EnvironmentRelay",
            Self::SharedProviders => "SharedProviders",
            Self::CheckInbound { .. } => "CheckInbound",
            Self::Shutdown => "Shutdown",
            Self::StepUp { .. } => "StepUp",
            Self::BeginTotp { .. } => "BeginTotp",
            Self::ConfirmTotp { .. } => "ConfirmTotp",
            Self::CancelTotp => "CancelTotp",
            Self::RemoveTotp { .. } => "RemoveTotp",
            Self::Credentials => "Credentials",
            Self::AdoptLegacy { .. } => "AdoptLegacy",
            Self::PutCredential { .. } => "PutCredential",
            Self::UpdateCredential { .. } => "UpdateCredential",
            Self::DeleteCredential { .. } => "DeleteCredential",
            Self::SetAgentAccess { .. } => "SetAgentAccess",
            Self::AgentList { .. } => "AgentList",
            Self::SetAgentList { .. } => "SetAgentList",
            Self::Reveal { .. } => "Reveal",
            Self::Lend { .. } => "Lend",
            Self::AgentLeases { .. } => "AgentLeases",
            Self::AgentCredentials { .. } => "AgentCredentials",
            Self::SwitchAgentEntries { .. } => "SwitchAgentEntries",
            Self::EndTicketLeases { .. } => "EndTicketLeases",
            Self::WithdrawLease { .. } => "WithdrawLease",
            Self::RevokeLease { .. } => "RevokeLease",
            Self::Leases => "Leases",
            Self::DecideLease { .. } => "DecideLease",
            Self::ForgetAgent { .. } => "ForgetAgent",
            Self::Owners => "Owners",
            Self::StoredBy => "StoredBy",
            Self::SetOwner { .. } => "SetOwner",
            Self::DisableOwned { .. } => "DisableOwned",
            Self::ChangeOwned { .. } => "ChangeOwned",
            Self::StoreOwned { .. } => "StoreOwned",
            Self::AgentUse { .. } => "AgentUse",
            Self::AgentNamed { .. } => "AgentNamed",
            Self::PairGateway => "PairGateway",
            Self::GatewayAuth { .. } => "GatewayAuth",
            Self::Provider(_) => "Provider",
            Self::ProviderStream(_) => "ProviderStream",
            Self::SocketOpen(_) => "SocketOpen",
            Self::SocketSend { .. } => "SocketSend",
            Self::GitReceivePack(_) => "GitReceivePack",
            Self::GitUploadPack(_) => "GitUploadPack",
            Self::SshAgent(_) => "SshAgent",
            Self::McpStream(_) => "McpStream",
        };
        f.debug_struct(operation).finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerStatus {
    pub exists: bool,
    pub unlocked: bool,
    /// Unknown while locked: enrollment lives inside the encrypted vault.
    pub totp_enrolled: Option<bool>,
    pub agent_access: Option<bool>,
    pub step_up_active: bool,
    /// Whether a gateway has claimed a current pairing for this unlock; unknown while
    /// locked or from an older broker. Locking voids every pairing.
    #[serde(default)]
    pub gateway_paired: Option<bool>,
}

/// Structured broker failures. Clients render these with `Display`; nothing
/// is flattened to a string before it reaches the client or tracing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum BrokerError {
    #[error("environment: {0}")]
    Environment(#[source] EnvironmentFailure),
    #[error("vault import failed")]
    ImportFailure(#[source] a206_core::ErrorReport),
    #[error("vault import review is unavailable; preview the source again")]
    ImportReviewUnavailable,
    #[error("source vault changed; preview it again before importing")]
    ImportSourceChanged,
    #[error("encrypted vault channel failed")]
    Channel(#[source] a206_core::ErrorReport),
    #[error("the vault is locked")]
    Locked,
    #[error("no vault exists yet; create one first")]
    NoVault,
    #[error("too many failed attempts; retry in {retry_after_secs} seconds")]
    LockedOut { retry_after_secs: u64 },
    #[error("authentication failed")]
    AuthenticationFailed,
    #[error("an authenticator code is required")]
    TotpRequired,
    #[error("authenticator code rejected: clocks differ by about {seconds} seconds")]
    ClockDrift { seconds: u64 },
    #[error("authenticator code was already used")]
    TotpReplayed,
    #[error("confirm it is you first (step-up authentication)")]
    StepUpRequired,
    #[error("this connection's role cannot make that request")]
    Forbidden,
    #[error(
        "authenticator removal is unavailable on this web channel; use the desktop, an updated loopback web server or the trusted CLI after arranging access"
    )]
    TotpRemovalUnavailable,
    #[error("the gateway is not paired with the unlocked vault; run `agent206 vault pair`")]
    GatewayNotPaired,
    #[error("no two-factor enrollment is pending on this connection")]
    NoPendingEnrollment,
    #[error("credential use denied")]
    Denied(#[source] a206_vault::Denial),
    #[error("credential not found")]
    NotFound,
    #[error("a credential with that name already exists")]
    AlreadyExists,
    #[error("the credential's agent access list changed since it was read; read it again")]
    AgentListChanged,
    #[error("this profile already has a vault; an import never replaces or merges into it")]
    VaultExists,
    #[error("lease refused")]
    Lease(#[source] a206_vault::LeaseRefusal),
    #[error("invalid request")]
    Invalid(#[source] InvalidRequest),
    #[error("vault storage failed")]
    Vault(#[source] VaultFailure),
    #[error("provider request failed")]
    Upstream(#[source] UpstreamFailure),
    #[error("the SSH key could not be used")]
    SshKey(#[source] a206_vault::SshKeyError),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum InvalidRequest {
    #[error("credential page limit or cursor is invalid")]
    CredentialPage,
    #[error("API key is empty or exceeds the credential setup size limit")]
    ApiKeyValue,
    #[error("credential label is empty, too long or contains control characters")]
    CredentialLabel,
    #[error("unsupported broker protocol version")]
    UnsupportedVersion,
    #[error("the connection already identified itself")]
    AlreadyGreeted,
    #[error("credential name is empty, reserved, too long or has control characters")]
    Name,
    #[error("credential value does not match its kind")]
    KindMismatch,
    #[error("an agent owns at most 32 credentials")]
    TooManyOwned,
    #[error("a credential of that name already exists")]
    NameTaken,
    #[error("the credential is not owned by that agent")]
    NotOwned,
    #[error("the credential's value was not generated by the vault, so it cannot be rotated")]
    NotGenerated,
    #[error(
        "destinations must be HTTPS (or loopback HTTP) URLs, ircs:// servers or ssh://host[:port] servers, without embedded credentials"
    )]
    Destination,
    #[error("at most 16 destinations may be bound")]
    TooManyDestinations,
    #[error(
        "an agent access list names at most 256 agents by valid ids, and a manager's disable names the manager and a reason of 1–512 bytes"
    )]
    AgentList,
    #[error(
        "a panel policy allows at most 64 nonempty skill or trigger identifiers, each at most 256 bytes without control characters"
    )]
    CredentialPolicy,
    #[error("provider URLs must be HTTPS (or loopback HTTP) without credentials or fragments")]
    ProviderUrl,
    #[error("the provider request body is too large for the vault broker")]
    ProviderBody,
    #[error("the vault password is required")]
    PasswordRequired,
    #[error("two-factor authentication is already enrolled")]
    TotpEnrolled,
    #[error("two-factor authentication is not enrolled")]
    TotpNotEnrolled,
    #[error("the two-factor enrollment expired; start again")]
    EnrollmentExpired,
    #[error("this connection has no open socket")]
    NoSocket,
    #[error("this connection carries a socket session and takes no other requests")]
    SocketBusy,
    #[error("a socket message is larger than the vault broker relays")]
    SocketMessage,
    #[error("IRC servers are ircs:// (or loopback irc://) URLs without credentials or paths")]
    IrcServer,
    #[error("an IRC login must be a valid nickname")]
    IrcLogin,
    #[error("an IRC message must be one line of at most 510 bytes without NUL")]
    IrcLine,
    #[error("a webhook call names only the webhook's origin, without a path or query")]
    WebhookPath,
    #[error(
        "git repositories are HTTPS (or loopback HTTP) URLs without credentials, a query or a fragment"
    )]
    GitRepository,
    #[error("a git username must be 1 to 256 characters without a colon or control characters")]
    GitUsername,
    #[error("an SSH key use names an ssh://host:port server and at most 16 KiB to sign")]
    SshAgent,
    #[error(
        "an MCP call names a session of visible ASCII, only mcp- and last-event-id headers, and a body only when it posts"
    )]
    McpCall,
    #[error(
        "the vault to import must be an absolute path to a readable regular file of at most 16 MiB"
    )]
    ImportSource,
    #[error(
        "an access list sent through the panel is at most 24 KiB encoded; change a longer one with `agent206 vault agents`"
    )]
    PanelAgentList,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum VaultFailure {
    #[error(
        "credential metadata exceeds the private page limit; inspect it with a trusted local tool"
    )]
    MetadataTooLarge,
    #[error("stored vault data is corrupted")]
    Corrupted,
    #[error("vault encryption failed")]
    Crypto,
    #[error("the vault file could not be written; it has been locked")]
    Storage,
}

/// Why an environment request failed, since version 38.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum EnvironmentFailure {
    #[error(transparent)]
    Draft(a206_vault::DraftDefect),
    #[error("another environment already has that name")]
    NameTaken,
    #[error("the vault already holds the most environments it may")]
    TooMany,
    #[error("no such environment")]
    NotFound,
    #[error("the environment's vault broker did not start; see its broker.log")]
    Start,
    #[error("the environment's vault could not be opened with its key")]
    Open,
    #[error("this request is not available inside an environment")]
    Sealed,
    #[error("the environment's directory could not be removed")]
    Remove,
    /// Since version 39.
    #[error("the environment is locked")]
    Locked,
    /// Since version 40: a shared provider's call could not reach the main
    /// vault broker, or the environment may not use shared providers.
    #[error("the main profile's providers are not available to this environment now")]
    Relay,
    /// A shared provider's key cannot be kept out of its replies: it is
    /// too short, or has characters a reply could write another way
    /// (ENV-017).
    #[error(
        "this main profile provider's key can't be shared with an environment safely; give it a longer, plain key in the main profile, or add the provider inside the environment"
    )]
    UnsharableKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum UpstreamFailure {
    #[error("the provider did not respond in time")]
    Timeout,
    #[error("could not connect to the provider")]
    Connect,
    #[error("the provider connection failed during transfer")]
    Transfer,
    #[error("the provider response is too large for the vault broker")]
    TooLarge,
    #[error("the stored credential is not a valid header value")]
    InvalidHeader,
    #[error("the stored credential is not a valid bot token")]
    InvalidBotToken,
    #[error("the stored credential cannot be sent as an IRC account password")]
    InvalidPassword,
    #[error("the stored credential is not a webhook URL on the origin it is bound to")]
    InvalidWebhookUrl,
    #[error("the service named a socket URL that is not allowed")]
    SocketUrl,
    #[error("the service broke its socket protocol")]
    SocketProtocol,
    #[error("the server did not answer as a git smart HTTP service")]
    NotGit,
    #[error("the MCP server named a session that is not visible ASCII of at most 256 characters")]
    McpSession,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    CredentialPage(a206_vault_channel::CredentialPage),
    Ok,
    VaultImportReview(a206_vault_channel::ImportReview),
    VaultImportApplied(a206_vault_channel::ImportApplied),
    ChannelKey(Vec<u8>),
    ChannelOpened(#[serde(with = "serde_bytes")] Vec<u8>),
    ChannelMessage(#[serde(with = "serde_bytes")] Vec<u8>),
    Status(BrokerStatus),
    TotpEnrollment {
        otpauth_url: WireSecret,
        manual_key: WireSecret,
        expires_at: u64,
    },
    /// Typed credential metadata, plus names of raw entries written before
    /// typed credentials existed (adoptable with `AdoptLegacy`). No values.
    Credentials {
        typed: Vec<(String, CredentialMeta)>,
        legacy: Vec<String>,
    },
    Value(WireValue),
    /// A credential's agent access list, since version 25.
    AgentList {
        /// Which credential of that name the list belongs to; it changes
        /// when the credential is deleted and created again.
        incarnation: Option<String>,
        agents: a206_vault::AgentList,
    },
    /// One lease, since version 27.
    Lease(Box<a206_vault::Lease>),
    /// Leases, since version 27.
    Leases(Vec<a206_vault::Lease>),
    GatewayPairing {
        token: WireSecret,
    },
    /// What one agent may use or lend, since version 29; `more` when the
    /// list was cut at [`a206_vault::MAX_AGENT_CREDENTIALS`].
    AgentCredentials {
        credentials: Vec<a206_vault::AgentCredential>,
        more: bool,
    },
    /// What a manager's switch changed, and how many leases it ended, since
    /// version 30.
    EntriesSwitched {
        outcome: a206_vault::SwitchOutcome,
        ended: u32,
    },
    /// Whether any access list names the agent asked about, since version 26.
    AgentNamed(bool),
    /// Whether the key an outside caller presented matched, since version 42.
    Inbound(bool),
    /// Agent-owned credentials by name, with their owner, since version 32.
    Owners(std::collections::BTreeMap<String, String>),
    /// Agent-stored credentials by name, with the agent that stored them,
    /// since version 35.
    StoredBy(std::collections::BTreeMap<String, String>),
    /// The credentials `DisableOwned` disabled, since version 32.
    DisabledOwned(Vec<String>),
    /// What `ChangeOwned` returns, since version 33: a generated or rotated
    /// SSH key's public key, never a secret.
    OwnedChanged {
        public_key: Option<String>,
    },
    /// Every environment, since version 38.
    Environments(Vec<a206_vault::EnvironmentState>),
    /// One environment's record, since version 38.
    Environment(a206_vault::EnvironmentRecord),
    /// The pairing for an unlocked environment's gateway, since version 38.
    EnvironmentPairing {
        token: WireSecret,
    },
    /// A token that steps up on the environment's own broker, since
    /// version 39.
    /// The main profile's provider accounts, without secrets (ENV-017).
    SharedProviders(Vec<a206_core::ProviderConfig>),
    EnvironmentVouch {
        token: WireSecret,
    },
    /// An environment's store key, to its own paired gateway, since
    /// version 38.
    StoreKey {
        key: WireSecret,
    },
    Provider {
        status: u16,
        #[serde(with = "serde_bytes")]
        body: Vec<u8>,
        /// The upstream reply was MessagePack (only when the call asked
        /// for it, since [`MSGPACK_VERSION`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        msgpack: bool,
    },
    /// An SSH key's public key and, when asked for, a signature, both in SSH
    /// wire format.
    SshAgent {
        #[serde(with = "serde_bytes")]
        public_key: Vec<u8>,
        #[serde(with = "serde_bytes")]
        signature: Option<Vec<u8>>,
    },
    /// The upstream status of a streamed call. Like `Provider`, an
    /// unsuccessful status is followed directly by `ProviderEnd`: upstream
    /// error bodies are never relayed.
    ProviderHead {
        status: u16,
        /// The upstream reply is MessagePack (only when the call asked for
        /// it, since [`MSGPACK_VERSION`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        msgpack: bool,
    },
    /// The upstream status of an `McpStream` exchange, with the response's
    /// media type (lowercase, without parameters) and the `Mcp-Session-Id`
    /// it assigned, if any. Chunks and `ProviderEnd` follow as for
    /// `ProviderHead`; an unsuccessful status is followed directly by
    /// `ProviderEnd`.
    McpHead {
        status: u16,
        content_type: Option<String>,
        session: Option<String>,
    },
    /// At most [`MAX_STREAM_CHUNK`] bytes of a streamed body. `seq` counts
    /// chunks from 0 without gaps.
    ProviderChunk {
        seq: u64,
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
    },
    /// A streamed body ended normally, after `chunks` chunks totalling `bytes`.
    ProviderEnd {
        chunks: u64,
        bytes: u64,
    },
    /// The socket is connected; frames follow.
    SocketOpened,
    /// The service refused to name a socket: its HTTP status, and for Slack
    /// the error code it reported (lowercase letters, digits and
    /// underscores only; anything else is dropped). The session is over.
    SocketRefused {
        status: u16,
        code: Option<String>,
    },
    /// One upstream text message. `seq` counts frames from 0 without gaps.
    SocketFrame {
        seq: u64,
        text: String,
    },
    /// The service closed the socket, with its close code if it sent one.
    /// Close reasons are not relayed. The session is over.
    SocketClosed {
        code: Option<u16>,
    },
    Error(BrokerError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authentication_request_diagnostics_never_print_codes_or_passwords() {
        let password = uuid::Uuid::new_v4().to_string();
        let code = format!("{:06}", uuid::Uuid::new_v4().as_u128() % 1_000_000);
        let requests = [
            Request::Unlock {
                password: WireSecret::new(password.clone()),
                totp: Some(code.clone()),
                create: false,
            },
            Request::ImportVault {
                source: std::path::PathBuf::from(uuid::Uuid::new_v4().to_string()),
                password: WireSecret::new(password.clone()),
                totp: Some(code.clone()),
            },
            Request::StepUp {
                password: Some(WireSecret::new(password.clone())),
                totp: Some(code.clone()),
            },
            Request::ConfirmTotp { code: code.clone() },
            Request::RemoveTotp {
                password: WireSecret::new(password.clone()),
                code: code.clone(),
            },
            Request::ApplyVaultImport {
                version: IMPORT_REVIEW_SCHEMA_VERSION,
                review: uuid::Uuid::new_v4(),
                password: WireSecret::new(password.clone()),
                totp: Some(WireSecret::new(code.clone())),
            },
        ];
        for request in requests {
            // Decoded requests must be equally safe to inspect. Serialization
            // still carries the actual code to the isolated broker.
            let bytes = a206_protocol::encode(&request).unwrap();
            let decoded: Request = a206_protocol::Decoder::default()
                .feed(&bytes)
                .unwrap()
                .pop()
                .unwrap();
            for diagnostic in [format!("{decoded:?}"), format!("{decoded:#?}")] {
                assert!(!diagnostic.contains(&password));
                assert!(!diagnostic.contains(&code));
            }
            match decoded {
                Request::Unlock { totp, .. }
                | Request::ImportVault { totp, .. }
                | Request::StepUp { totp, .. } => assert_eq!(totp.as_deref(), Some(code.as_str())),
                Request::ConfirmTotp { code: actual }
                | Request::RemoveTotp { code: actual, .. } => assert_eq!(actual, code),
                Request::ApplyVaultImport { totp, .. } => {
                    assert_eq!(totp.unwrap().expose(), code);
                }
                _ => panic!("unexpected authentication request"),
            }
        }
    }

    #[test]
    fn request_diagnostics_identify_operation_without_user_payload() {
        let payload = uuid::Uuid::new_v4().to_string();
        let request = Request::SocketSend {
            text: payload.clone(),
        };
        assert_eq!(format!("{request:?}"), "SocketSend { .. }");
        assert!(!format!("{request:#?}").contains(&payload));
    }
}
