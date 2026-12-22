//! The broker process: owns the decrypted vault, enforces authentication,
//! throttling and step-up, and performs destination-bound requests so the
//! gateway never receives a credential value.
use crate::proto::*;
use a206_protocol::{Decoder, Response, encode};
use a206_vault::{
    AuthThrottle, CredentialMeta, Error as VaultError, ImportCheck, PendingTotp, Secret,
    StepUpWindow, TotpOutcome, Vault, unix_now,
};
use futures_util::StreamExt;
use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

mod credentials;
mod environments;
pub use environments::{
    ENVIRONMENT_MARKER, InProcessLauncher, Launched, Launcher, ProcessLauncher, environment_root,
    serve_environment,
};
mod import;
mod irc;
mod socket;

const MAX_NAME: usize = a206_vault_channel::MAX_CREDENTIAL_NAME_BYTES;
const MAX_DESTINATIONS: usize = 16;

struct Shared {
    root: std::path::PathBuf,
    /// This broker serves an environment's vault, opened with its key by
    /// the main broker; user unlock, step-up and environment requests are
    /// refused (ENV-012).
    sealed: bool,
    environments: environments::Environments,
    identity: a206_vault_channel::Identity,
    vault: Mutex<Vault>,
    throttle: AuthThrottle<()>,
    stop: CancellationToken,
    /// For HTTPS, through the system proxy if one is configured: a proxy
    /// sees only the tunnelled, encrypted request.
    http: reqwest::Client,
    /// For plain HTTP, which is only ever loopback: never through a proxy,
    /// which would see the credential in the clear.
    direct: reqwest::Client,
    /// Like `http` and `direct`, for MCP exchanges: no overall time limit,
    /// since a tool call's response stream may run as long as the user lets
    /// it. The gateway bounds each call and abandons the exchange by closing
    /// its connection.
    open_http: reqwest::Client,
    open_direct: reqwest::Client,
    /// Cancels provider requests started under an earlier vault generation.
    in_flight: Mutex<(u64, CancellationToken)>,
    pairing: Mutex<Option<Pairing>>,
    /// Numbers pairings so a replaced one stops working for sessions that proved it.
    serials: std::sync::atomic::AtomicU64,
    /// Counts pairing replacements and voids; changed only under the pairing lock.
    revocations: std::sync::atomic::AtomicU64,
    /// Lease IDs the gateway withdrew ([`Request::WithdrawLease`]), newest
    /// last, so a lend naming one that runs later is refused. Read and
    /// changed only under the vault lock, which every lend holds while it
    /// makes its lease. Kept in memory: a lend only outlives its session
    /// within one broker process.
    withdrawn: Mutex<std::collections::VecDeque<uuid::Uuid>>,
    /// On an environment's broker: the one step-up token the main broker
    /// vouched for, with when it expires (ENV-015).
    vouch: Mutex<Option<(Zeroizing<String>, Instant)>>,
    /// On an environment's broker: how to reach the main broker for the
    /// main profile's providers (ENV-017), set once as it opens.
    relay: std::sync::OnceLock<environments::RelayTo>,
}

/// How many withdrawn lease IDs the broker remembers. A withdrawal follows
/// its lend within seconds, so the oldest are long settled.
const MAX_WITHDRAWN: usize = 1024;

/// The current gateway pairing. The first process to prove it becomes its
/// holder; a copied token is useless to any other process afterwards. The
/// holder's first connection anchors it: when that connection closes (the
/// gateway exited), the pairing is void, so a reused pid finds nothing.
struct Pairing {
    serial: u64,
    token: Zeroizing<String>,
    /// The vault generation it was minted under; any lock or unlock voids it.
    generation: u64,
    holder: Option<i32>,
}

impl Shared {
    fn vault(&self) -> MutexGuard<'_, Vault> {
        self.vault.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take only while holding the vault lock.
    fn withdrawn(&self) -> MutexGuard<'_, std::collections::VecDeque<uuid::Uuid>> {
        self.withdrawn.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pairing(&self) -> MutexGuard<'_, Option<Pairing>> {
        self.pairing.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Advances with every lock, unlock, pairing replacement and pairing void.
    /// Read the revocation count under the pairing lock it was checked with.
    fn epoch(&self, generation: u64) -> u64 {
        generation + self.revocations.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn revoke(&self) {
        self.revocations
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// The token for requests sent under `epoch`. Moving to a newer epoch
    /// cancels every older request.
    fn in_flight(&self, epoch: u64) -> CancellationToken {
        let mut current = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        // Epochs only grow; a stale reader must not cancel newer sends, and
        // gets a token that is already cancelled.
        if epoch < current.0 {
            let stale = CancellationToken::new();
            stale.cancel();
            return stale;
        }
        if epoch > current.0 {
            current.1.cancel();
            *current = (epoch, CancellationToken::new());
        }
        current.1.clone()
    }
}

#[derive(Default)]
struct Session {
    version: u16,
    import_review: Option<a206_vault_channel::ImportReview>,
    channel: Option<a206_vault_channel::Channel>,
    channel_opened: bool,
    /// Granted only by a trusted local bridge's explicit channel handshake.
    allow_totp_removal: bool,
    role: Option<Role>,
    step_up: StepUpWindow,
    /// A pending enrollment and the vault generation it was started under.
    pending: Option<(PendingTotp, u64)>,
    /// The serial of the pairing this gateway connection proved.
    paired: Option<u64>,
    /// This connection is the holder's anchor for that pairing.
    anchor: Option<u64>,
    /// The connected process, from the kernel's socket credentials.
    peer: Option<i32>,
    /// On the main broker: the environment, and its run, this connection
    /// relays shared provider calls for (ENV-017). It may do nothing else.
    relay: Option<(uuid::Uuid, u64)>,
}

struct Outbound {
    method: reqwest::Method,
    url: url::Url,
    /// The credential header, or `None` when the credential is in `url`.
    header: Option<(&'static str, Zeroizing<String>)>,
    anthropic_version: Option<String>,
    /// The `Accept` header to send, if any.
    accept: Option<&'static str>,
    /// The call asked for MessagePack, so a MessagePack reply is reported
    /// as one (RUN-105).
    msgpack: bool,
    body: Option<Vec<u8>>,
    /// Sent as the body's `Content-Type`.
    content_type: &'static str,
    /// For a git call, the `Content-Type` a successful response must have;
    /// it is also sent as `Accept`.
    expect: Option<&'static str>,
    cancel: CancellationToken,
    /// Relay the body as it arrives (`Request::ProviderStream`).
    stream: bool,
    /// An MCP exchange: its session and extra headers. Always streamed.
    mcp: Option<McpOut>,
    /// Removes the credential from the reply wherever it appears.
    redact: Option<Redactor>,
    /// A relayed send's own token, cancelled once it is done so its watch
    /// on the environment's run ends too.
    finished: Option<CancellationToken>,
}

/// The shortest key a relay connection may use (ENV-017): any shorter
/// could match a protocol word such as `data`, and removing it would break
/// the reply.
const MIN_RELAYED_SECRET: usize = 16;

/// What a redacted credential becomes in a reply.
const REDACTED: &[u8] = b"[redacted]";

/// Whether a relay may use `secret`: long enough not to match a reply's
/// own protocol words, and printable ASCII without the characters JSON
/// writes another way except `/`, whose escaped form is removed too.
fn relayable(secret: &[u8]) -> bool {
    secret.len() >= MIN_RELAYED_SECRET
        && secret
            .iter()
            .all(|byte| (0x20..0x7f).contains(byte) && !matches!(byte, b'"' | b'\\'))
}

/// Removes a secret, as written and as JSON escapes it, from a body that
/// arrives in parts: it holds back only a tail of each part that could
/// begin one until the next part shows whether it does.
struct Redactor {
    forms: Vec<Zeroizing<Vec<u8>>>,
    held: Zeroizing<Vec<u8>>,
}

impl Redactor {
    fn new(secret: Zeroizing<Vec<u8>>) -> Self {
        let mut forms = vec![];
        if secret.contains(&b'/') {
            let mut escaped = Zeroizing::new(Vec::with_capacity(secret.len() * 2));
            for &byte in secret.iter() {
                if byte == b'/' {
                    escaped.push(b'\\');
                }
                escaped.push(byte);
            }
            forms.push(escaped);
        }
        forms.push(secret);
        Self {
            forms,
            held: Zeroizing::new(vec![]),
        }
    }

    /// `part`, with every whole secret replaced, less what is held back.
    fn feed(&mut self, part: &[u8]) -> Vec<u8> {
        self.held.extend_from_slice(part);
        let mut replaced = Zeroizing::new(self.held.to_vec());
        for form in &self.forms {
            *replaced = replace(&replaced, form);
        }
        // The longest tail that a form begins with.
        let keep = self
            .forms
            .iter()
            .map(|form| {
                (1..form.len().min(replaced.len() + 1))
                    .rev()
                    .find(|&n| replaced.ends_with(&form[..n]))
                    .unwrap_or(0)
            })
            .max()
            .unwrap_or(0);
        let (out, rest) = replaced.split_at(replaced.len() - keep);
        let out = out.to_vec();
        *self.held = rest.to_vec();
        out
    }

    /// What was held back: too short to hold the secret.
    fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut *self.held)
    }

    /// A whole body, redacted.
    fn whole(&mut self, body: &[u8]) -> Vec<u8> {
        let mut out = self.feed(body);
        out.extend(self.finish());
        out
    }
}

/// `body` with every `secret` replaced by [`REDACTED`].
fn replace(body: &[u8], secret: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    let mut at = 0;
    while at < body.len() {
        if body[at..].starts_with(secret) {
            out.extend_from_slice(REDACTED);
            at += secret.len();
        } else {
            out.push(body[at]);
            at += 1;
        }
    }
    out
}

/// What an MCP exchange sends besides an ordinary call.
struct McpOut {
    session: Option<String>,
    headers: Vec<(reqwest::header::HeaderName, reqwest::header::HeaderValue)>,
}

/// A socket session to open: the credential is attached for `url`'s origin.
struct SocketOut {
    url: url::Url,
    scheme: SocketScheme,
    token: Zeroizing<String>,
    cancel: CancellationToken,
}

enum Outcome {
    Reply(Reply),
    Send(Box<Outbound>),
    Socket(Box<SocketOut>),
    /// Start or re-pair an environment's broker, which awaits its pipe.
    Environment(Box<environments::Unlock>),
    /// A vouched step-up token from the unlocked environment's broker.
    Vouch(uuid::Uuid),
    /// On an environment's broker: ask the main broker (ENV-017).
    Forward(Box<environments::Forward>),
}

type Handled = Result<Outcome, BrokerError>;

/// Refuse an agent's use of `credential` unless the vault lets that agent
/// use it (AUTH-081), and record the use with whose work it was for
/// (AUTH-082). The gateway's own uses name no agent and pass, except from a
/// gateway too old to name agents: it cannot tell its agents' uses apart,
/// so it may not use a credential whose access list names any agent.
fn agent_use(
    vault: &mut a206_vault::Vault,
    session: &Session,
    credential: &str,
    destination: &str,
    on_behalf: Option<&UseFor>,
) -> Result<(), BrokerError> {
    let Some(on_behalf) = on_behalf else {
        if session.version < crate::proto::AGENT_USE_VERSION
            && !vault
                .agent_list(credential)
                .map_err(vault_error)?
                .is_empty()
        {
            return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
        }
        return Ok(());
    };
    let checked = vault.check_agent_use(
        credential,
        &on_behalf.agent,
        on_behalf.ticket,
        destination,
        unix_now(),
    );
    let lease = checked.as_ref().ok().and_then(Option::as_ref);
    tracing::info!(
        credential,
        destination,
        agent = on_behalf.agent.as_str(),
        conversation = %on_behalf.conversation,
        ticket = on_behalf.ticket.map(tracing::field::display),
        allowed = checked.is_ok(),
        lease = lease.map(|l| tracing::field::display(l.id)),
        lender = lease.map(|l| l.lender.as_str()),
        business_case = lease.map(|l| l.terms.business_case.as_str()),
        "agent credential use"
    );
    checked.map(drop).map_err(vault_error)
}

/// Record a lease change with everything the user needs to judge it,
/// business case included (AUTH-089). No credential value is involved.
fn record_lease(change: &'static str, lease: &a206_vault::Lease) {
    tracing::info!(
        change,
        lease = %lease.id,
        credential = lease.terms.credential.as_str(),
        lender = lease.lender.as_str(),
        recipient = lease.terms.recipient.as_str(),
        ticket = %lease.terms.ticket,
        destinations = ?lease.terms.destinations,
        expires_at = lease.terms.expires_at,
        max_uses = lease.terms.max_uses,
        state = ?lease.state,
        business_case = lease.terms.business_case.as_str(),
        "credential lease"
    );
}

/// Leases as a session's client can read them: one older than
/// [`crate::proto::LEASE_ID_VERSION`] knows no [`a206_vault::LeaseEnd::Withdrawn`],
/// so a withdrawn lease reads as revoked by its lender, for whom the
/// gateway withdrew it.
fn leases_for(session: &Session, mut leases: Vec<a206_vault::Lease>) -> Vec<a206_vault::Lease> {
    if session.version < crate::proto::LEASE_ID_VERSION {
        for lease in &mut leases {
            if let a206_vault::LeaseState::Revoked { by, .. } = &mut lease.state
                && *by == a206_vault::LeaseEnd::Withdrawn
            {
                *by = a206_vault::LeaseEnd::Lender;
            }
        }
    }
    leases
}

/// Gateway-chosen lease IDs are new in [`crate::proto::LEASE_ID_VERSION`].
fn lease_id_version(session: &Session) -> Result<(), BrokerError> {
    if session.version < crate::proto::LEASE_ID_VERSION {
        return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
    }
    Ok(())
}

/// Leases are new in [`crate::proto::LEASE_VERSION`].
fn lease_version(session: &Session) -> Result<(), BrokerError> {
    if session.version < crate::proto::LEASE_VERSION {
        return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
    }
    Ok(())
}

/// Agent access lists are new in [`crate::proto::AGENT_LIST_VERSION`]; an
/// older client never sends them, and a broker refuses them below it.
fn agent_list_version(session: &Session) -> Result<(), BrokerError> {
    if session.version < crate::proto::AGENT_LIST_VERSION {
        return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
    }
    Ok(())
}

fn environments_version(session: &Session) -> Result<(), BrokerError> {
    if session.version < crate::proto::ENVIRONMENTS_VERSION {
        return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
    }
    Ok(())
}

fn shared_providers_version(session: &Session) -> Result<(), BrokerError> {
    if session.version < crate::proto::SHARED_PROVIDERS_VERSION {
        return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
    }
    Ok(())
}

fn inactivity_version(session: &Session) -> Result<(), BrokerError> {
    if session.version < crate::proto::INACTIVITY_VERSION {
        return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
    }
    Ok(())
}

fn owner_version(session: &Session) -> Result<(), BrokerError> {
    if session.version < crate::proto::OWNER_VERSION {
        return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
    }
    Ok(())
}

fn vault_error(error: VaultError) -> BrokerError {
    use InvalidRequest as I;
    if matches!(
        error,
        VaultError::Io(_) | VaultError::Crypto | VaultError::Corrupted
    ) {
        tracing::error!(
            error = &error as &dyn std::error::Error,
            "vault operation failed"
        );
    }
    match error {
        VaultError::Locked => BrokerError::Locked,
        VaultError::NotFound => BrokerError::NotFound,
        VaultError::Denied(denial) => BrokerError::Denied(denial),
        VaultError::Lease(refusal) => BrokerError::Lease(refusal),
        VaultError::InvalidName => BrokerError::Invalid(I::Name),
        VaultError::KindMismatch => BrokerError::Invalid(I::KindMismatch),
        VaultError::TooManyOwned => BrokerError::Invalid(I::TooManyOwned),
        VaultError::NameTaken => BrokerError::Invalid(I::NameTaken),
        VaultError::NotOwned => BrokerError::Invalid(I::NotOwned),
        VaultError::NotGenerated => BrokerError::Invalid(I::NotGenerated),
        VaultError::AgentListFull => BrokerError::Invalid(I::AgentList),
        VaultError::TotpEnrolled => BrokerError::Invalid(I::TotpEnrolled),
        VaultError::TotpNotEnrolled => BrokerError::Invalid(I::TotpNotEnrolled),
        VaultError::EnrollmentExpired => BrokerError::Invalid(I::EnrollmentExpired),
        VaultError::TotpRejected => BrokerError::AuthenticationFailed,
        VaultError::Corrupted => BrokerError::Vault(VaultFailure::Corrupted),
        VaultError::Crypto => BrokerError::Vault(VaultFailure::Crypto),
        VaultError::Io(_) | VaultError::ImportLeftInPlace(_) => {
            BrokerError::Vault(VaultFailure::Storage)
        }
        VaultError::Exists => BrokerError::VaultExists,
        VaultError::ImportSource(_) => BrokerError::Invalid(I::ImportSource),
        VaultError::SshKey(error) => BrokerError::SshKey(error),
        VaultError::Environment(error) => BrokerError::Environment(match error {
            a206_vault::EnvironmentError::Draft(defect) => EnvironmentFailure::Draft(defect),
            a206_vault::EnvironmentError::NameTaken => EnvironmentFailure::NameTaken,
            a206_vault::EnvironmentError::TooMany => EnvironmentFailure::TooMany,
            a206_vault::EnvironmentError::NotFound => EnvironmentFailure::NotFound,
        }),
    }
}

fn upstream(error: reqwest::Error) -> BrokerError {
    let error = error.without_url();
    tracing::warn!(
        error = &error as &dyn std::error::Error,
        "provider request failed"
    );
    BrokerError::Upstream(if error.is_timeout() {
        UpstreamFailure::Timeout
    } else if error.is_connect() {
        UpstreamFailure::Connect
    } else {
        UpstreamFailure::Transfer
    })
}

/// Bind a pairing to the first process that proves it: `Some(true)` for that
/// first claim, `Some(false)` for its holder again, `None` for anyone else. A
/// caller the kernel cannot identify is refused rather than trusted.
fn claim(holder: &mut Option<i32>, peer: Option<i32>) -> Option<bool> {
    match (*holder, peer) {
        (_, None) => None,
        (None, Some(pid)) => {
            *holder = Some(pid);
            Some(true)
        }
        (Some(holder), Some(pid)) => (holder == pid).then_some(false),
    }
}

/// Compare without an early exit on the first differing byte.
fn same_secret(expected: &str, given: &str) -> bool {
    expected.len() == given.len()
        && expected
            .bytes()
            .zip(given.bytes())
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

fn ok() -> Handled {
    Ok(Outcome::Reply(Reply::Ok))
}

/// Normalize user-entered destinations to exact origins.
fn origins(destinations: Vec<String>) -> Result<Vec<String>, BrokerError> {
    if destinations.len() > MAX_DESTINATIONS {
        return Err(BrokerError::Invalid(InvalidRequest::TooManyDestinations));
    }
    destinations
        .iter()
        .map(|d| {
            if d.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("ssh:")) {
                return a206_core::ssh_host::SshHost::parse(d)
                    .map(|host| host.origin())
                    .map_err(|_| BrokerError::Invalid(InvalidRequest::Destination));
            }
            if d.starts_with("ircs:") || d.starts_with("irc:") {
                return a206_core::messengers::IrcServer::parse(d)
                    .map(|server| server.origin())
                    .map_err(|_| BrokerError::Invalid(InvalidRequest::Destination));
            }
            let url = url::Url::parse(d)
                .map_err(|_| BrokerError::Invalid(InvalidRequest::Destination))?;
            allowed_scheme(&url).map_err(|_| BrokerError::Invalid(InvalidRequest::Destination))?;
            Ok(url.origin().ascii_serialization())
        })
        .collect()
}

fn allowed_scheme(url: &url::Url) -> Result<(), BrokerError> {
    let loopback = url
        .host_str()
        .is_some_and(|h| matches!(h, "localhost" | "127.0.0.1" | "[::1]" | "::1"));
    if url.username().is_empty()
        && url.password().is_none()
        && (url.scheme() == "https" || (url.scheme() == "http" && loopback))
    {
        Ok(())
    } else {
        Err(BrokerError::Invalid(InvalidRequest::ProviderUrl))
    }
}

fn check_name(name: &str) -> Result<(), BrokerError> {
    if name.len() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(BrokerError::Invalid(InvalidRequest::Name));
    }
    Ok(())
}

/// Replace the gateway pairing with a new one for vault `generation`; the
/// caller holds the vault lock and has checked the vault is unlocked.
/// Two v4 UUIDs: 244 bits from the OS CSPRNG.
fn random_token() -> WireSecret {
    WireSecret::new(format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    ))
}

fn mint_pairing(shared: &Shared, generation: u64) -> WireSecret {
    let reply = random_token();
    let token = reply.expose().to_owned();
    let mut pairing = shared.pairing();
    if pairing.is_some() {
        shared.revoke();
    }
    *pairing = Some(Pairing {
        serial: shared
            .serials
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        token: Zeroizing::new(token),
        generation,
        holder: None,
    });
    reply
}

fn require_step_up(session: &Session, generation: u64, now: Instant) -> Result<(), BrokerError> {
    if session.step_up.is_active(now, generation) {
        Ok(())
    } else {
        Err(BrokerError::StepUpRequired)
    }
}

/// Record an authentication failure and translate a triggered lockout.
fn failed(shared: &Shared, now: Instant, error: BrokerError) -> BrokerError {
    match shared.throttle.failure(&(), now) {
        Some(lock) => BrokerError::LockedOut {
            retry_after_secs: lock.retry_after.as_secs().max(1),
        },
        None => error,
    }
}

fn totp_error(outcome: TotpOutcome) -> BrokerError {
    match outcome {
        TotpOutcome::Replayed => BrokerError::TotpReplayed,
        TotpOutcome::ClockDrift { steps } => BrokerError::ClockDrift {
            seconds: steps.unsigned_abs() * 30,
        },
        _ => BrokerError::AuthenticationFailed,
    }
}

fn open_channel(shared: &Shared, session: &mut Session, first: &[u8], local: bool) -> Handled {
    if session.channel_opened {
        return Err(BrokerError::Forbidden);
    }
    // One attempt per socket: no context replacement may inherit a channel's
    // authentication or pending seed, including after a failed handshake.
    session.channel_opened = true;
    let (channel, response) = shared
        .identity
        .accept(first)
        .map_err(crate::channel::channel_error)?;
    session.channel = Some(channel);
    session.allow_totp_removal = local;
    Ok(Outcome::Reply(Reply::ChannelOpened(response)))
}

fn handle(shared: &Shared, session: &mut Session, request: Request) -> Handled {
    let now = Instant::now();
    let Some(role) = session.role else {
        return match request {
            Request::Hello { role, version }
                if (MIN_BROKER_VERSION..=BROKER_VERSION).contains(&version) =>
            {
                session.role = Some(role);
                session.version = version;
                ok()
            }
            Request::Hello { .. } => Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion)),
            // Version-independent so an upgraded client can stop an older
            // broker. Any same-user client could already greet and stop it.
            Request::Shutdown => {
                shared.vault().lock();
                shared.stop.cancel();
                ok()
            }
            _ => Err(BrokerError::Forbidden),
        };
    };
    if matches!(request, Request::ChannelKey) && matches!(role, Role::User | Role::Relay) {
        return Ok(Outcome::Reply(Reply::ChannelKey(
            shared.identity.public.clone(),
        )));
    }
    if role == Role::Relay && shared.sealed {
        // The web panel never reaches an environment (ENV-007).
        return Err(BrokerError::Environment(EnvironmentFailure::Sealed));
    }
    if role == Role::Relay {
        return match request {
            Request::OpenChannel { first } => open_channel(shared, session, &first, false),
            Request::OpenLocalChannel { first }
                if session.version >= a206_vault_channel::TOTP_REMOVAL_BROKER_VERSION =>
            {
                open_channel(shared, session, &first, true)
            }
            Request::ChannelMessage { bytes } => {
                // Take first: every crypto/protocol failure permanently voids this channel.
                let mut channel = session.channel.take().ok_or(BrokerError::Forbidden)?;
                let operation = channel
                    .open::<a206_vault_channel::Request>(&bytes)
                    .map_err(crate::channel::channel_error)?;
                session.role = Some(Role::User);
                let outcome = if (matches!(
                    operation,
                    a206_vault_channel::Request::DeleteCredential { .. }
                ) && session.version
                    < a206_vault_channel::CREDENTIAL_DELETE_BROKER_VERSION)
                    || (matches!(
                        operation,
                        a206_vault_channel::Request::AgentList { .. }
                            | a206_vault_channel::Request::SetAgentList { .. }
                    ) && session.version < a206_vault_channel::AGENT_LISTS_BROKER_VERSION)
                {
                    // This is a new encrypted-panel capability; the native
                    // User deletion opcode keeps its existing compatibility.
                    Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion))
                } else if matches!(operation, a206_vault_channel::Request::RemoveTotp { .. })
                    && !session.allow_totp_removal
                {
                    Err(BrokerError::TotpRemovalUnavailable)
                } else {
                    crate::channel::validate(&operation)
                        .and_then(|()| handle(shared, session, crate::channel::request(operation)))
                };
                session.role = Some(Role::Relay);
                let reply = crate::channel::reply(outcome.map(|outcome| match outcome {
                    Outcome::Reply(reply) => reply,
                    // The typed setup surface cannot send or open provider sockets.
                    Outcome::Send(_)
                    | Outcome::Socket(_)
                    | Outcome::Environment(_)
                    | Outcome::Vouch(_)
                    | Outcome::Forward(_) => Reply::Error(BrokerError::Forbidden),
                }));
                let bytes = channel
                    .seal(&reply)
                    .map_err(crate::channel::channel_error)?;
                session.channel = Some(channel);
                Ok(Outcome::Reply(Reply::ChannelMessage(bytes)))
            }
            _ => Err(BrokerError::Forbidden),
        };
    }
    match (role, &request) {
        (_, Request::Hello { .. }) => {
            return Err(BrokerError::Invalid(InvalidRequest::AlreadyGreeted));
        }
        (_, Request::Status)
        | (
            Role::Gateway,
            Request::GatewayAuth { .. }
            | Request::Provider(_)
            | Request::ProviderStream(_)
            | Request::McpStream(_)
            | Request::SocketOpen(_)
            | Request::SocketSend { .. }
            | Request::GitReceivePack(_)
            | Request::GitUploadPack(_)
            | Request::SshAgent(_)
            | Request::Lend { .. }
            | Request::AgentLeases { .. }
            | Request::AgentCredentials { .. }
            | Request::SwitchAgentEntries { .. }
            | Request::EndTicketLeases { .. }
            | Request::WithdrawLease { .. }
            | Request::AgentUse { .. }
            | Request::DisableOwned { .. }
            | Request::ChangeOwned { .. }
            | Request::StoreOwned { .. }
            | Request::AgentNamed { .. }
            | Request::StoreKey
            | Request::EnvironmentRelay { .. }
            | Request::SharedProviders
            | Request::CheckInbound { .. },
        )
        | (Role::Gateway | Role::User, Request::RevokeLease { .. }) => {}
        (Role::Gateway, _)
        | (
            Role::User,
            Request::GatewayAuth { .. }
            | Request::Provider(_)
            | Request::ProviderStream(_)
            | Request::McpStream(_)
            | Request::SocketOpen(_)
            | Request::SocketSend { .. }
            | Request::GitReceivePack(_)
            | Request::GitUploadPack(_)
            | Request::SshAgent(_)
            | Request::Lend { .. }
            | Request::AgentLeases { .. }
            | Request::AgentCredentials { .. }
            | Request::SwitchAgentEntries { .. }
            | Request::EndTicketLeases { .. }
            | Request::WithdrawLease { .. }
            | Request::AgentUse { .. }
            | Request::DisableOwned { .. }
            | Request::ChangeOwned { .. }
            | Request::StoreOwned { .. }
            | Request::AgentNamed { .. }
            | Request::StoreKey
            | Request::EnvironmentRelay { .. }
            | Request::SharedProviders
            | Request::CheckInbound { .. },
        ) => {
            return Err(BrokerError::Forbidden);
        }
        _ => {}
    }
    // A relay connection lists shared providers and makes their calls,
    // nothing else (ENV-017).
    if session.relay.is_some()
        && !matches!(
            request,
            Request::Status
                | Request::Provider(_)
                | Request::ProviderStream(_)
                | Request::SharedProviders
        )
    {
        return Err(BrokerError::Forbidden);
    }
    if shared.sealed {
        match request {
            // Opened only with its key, by the main broker (ENV-012); the
            // user steps up and pairs through the main broker.
            Request::Unlock { .. }
            | Request::ImportVault { .. }
            | Request::ReviewVaultImport { .. }
            | Request::ApplyVaultImport { .. }
            | Request::StepUp { .. }
            | Request::BeginTotp { .. }
            | Request::ConfirmTotp { .. }
            | Request::RemoveTotp { .. }
            | Request::PairGateway
            | Request::Environments
            | Request::CreateEnvironment { .. }
            | Request::UpdateEnvironment { .. }
            | Request::DeleteEnvironment { .. }
            | Request::UnlockEnvironment { .. }
            | Request::LockEnvironment { .. }
            | Request::LockEnvironments
            | Request::EnvironmentInput { .. }
            | Request::VouchEnvironment { .. }
            | Request::EnvironmentRelay { .. } => {
                return Err(BrokerError::Environment(EnvironmentFailure::Sealed));
            }
            // A locked environment cannot be unlocked here: it ends.
            Request::Lock => {
                shared.vault().lock();
                shared.stop.cancel();
                return ok();
            }
            _ => {}
        }
    }
    // Step-ups are bound to the vault generation, so any lock voids them.
    let require_step_up =
        |session: &Session, generation: u64| require_step_up(session, generation, now);
    match request {
        Request::Environments => {
            environments_version(session)?;
            let vault = shared.vault();
            let records = vault.environments().map_err(vault_error)?;
            drop(vault);
            let moment = environments::Moment::now();
            let timed = session.version >= crate::proto::INACTIVITY_VERSION;
            Ok(Outcome::Reply(Reply::Environments(
                records
                    .into_iter()
                    .map(|record| a206_vault::EnvironmentState {
                        unlocked: shared.environments.is_unlocked(record.id),
                        locks_in: shared
                            .environments
                            .locks_in(record.id, moment)
                            .filter(|_| timed)
                            .map(|left| u32::try_from(left.as_secs()).unwrap_or(u32::MAX)),
                        record,
                    })
                    .collect(),
            )))
        }
        Request::CreateEnvironment { draft } => {
            environments_version(session)?;
            let mut vault = shared.vault();
            require_step_up(session, vault.generation())?;
            let record = vault
                .create_environment(draft, unix_now())
                .map_err(vault_error)?;
            Ok(Outcome::Reply(Reply::Environment(record)))
        }
        Request::UpdateEnvironment { id, draft } => {
            environments_version(session)?;
            let record = shared
                .vault()
                .update_environment(id, draft)
                .map_err(vault_error)?;
            shared
                .environments
                .set_lock_period(id, environments::lock_period(record.draft.lock_minutes));
            Ok(Outcome::Reply(Reply::Environment(record)))
        }
        Request::DeleteEnvironment { id } => {
            environments_version(session)?;
            let mut vault = shared.vault();
            require_step_up(session, vault.generation())?;
            vault.environment(id).map_err(vault_error)?;
            shared.environments.lock(id);
            // The keys go first: what is left of the directory can never be
            // opened again (ENV-016).
            vault.remove_environment(id).map_err(vault_error)?;
            drop(vault);
            match std::fs::remove_dir_all(environments::environment_root(&shared.root, id)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    let error: &(dyn std::error::Error + 'static) = &error;
                    tracing::warn!(error, "could not remove a deleted environment's directory");
                    Err(BrokerError::Environment(EnvironmentFailure::Remove))
                }
                _ => ok(),
            }
        }
        Request::UnlockEnvironment { id } => {
            environments_version(session)?;
            let vault = shared.vault();
            require_step_up(session, vault.generation())?;
            let record = vault.environment(id).map_err(vault_error)?;
            let key = if shared.environments.is_unlocked(id) {
                None
            } else {
                Some(
                    vault
                        .with_environment_key(id, |key| Secret::new(key.expose(str::to_owned)))
                        .map_err(vault_error)?,
                )
            };
            Ok(Outcome::Environment(Box::new(environments::Unlock {
                id,
                root: environments::environment_root(&shared.root, id),
                key,
                lock_after: environments::lock_period(record.draft.lock_minutes),
                generation: vault.generation(),
            })))
        }
        Request::LockEnvironment { id } => {
            environments_version(session)?;
            shared.environments.lock(id);
            ok()
        }
        Request::LockEnvironments => {
            environments_version(session)?;
            shared.environments.lock_all();
            ok()
        }
        Request::EnvironmentRelay { environment, token } => {
            shared_providers_version(session)?;
            let serial = shared
                .environments
                .relay(environment, token.expose())
                .ok_or(BrokerError::Forbidden)?;
            session.relay = Some((environment, serial));
            ok()
        }
        Request::SharedProviders => {
            shared_providers_version(session)?;
            if shared.sealed {
                drop(paired(shared, session)?);
                return Ok(Outcome::Forward(Box::new(environments::Forward::List)));
            }
            drop(relayed(shared, session)?);
            environments::main_providers(&shared.root)
                .map(|providers| Outcome::Reply(Reply::SharedProviders(providers)))
        }
        Request::VouchEnvironment { id } => {
            inactivity_version(session)?;
            let vault = shared.vault();
            require_step_up(session, vault.generation())?;
            vault.environment(id).map_err(vault_error)?;
            Ok(Outcome::Vouch(id))
        }
        Request::VouchedStepUp { token } => {
            inactivity_version(session)?;
            // Only an environment's broker takes the main broker's word.
            if !shared.sealed {
                return Err(BrokerError::Forbidden);
            }
            shared
                .throttle
                .check(&(), now)
                .map_err(|l| BrokerError::LockedOut {
                    retry_after_secs: l.retry_after.as_secs().max(1),
                })?;
            let vault = shared.vault();
            if vault.is_locked() {
                return Err(BrokerError::Locked);
            }
            // One use: taken whether or not it matches.
            let held = shared
                .vouch
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            let good = held
                .is_some_and(|(held, expires)| now < expires && same_secret(&held, token.expose()));
            if !good {
                return Err(failed(shared, now, BrokerError::AuthenticationFailed));
            }
            let generation = vault.generation();
            drop(vault);
            shared.throttle.success(&());
            session.step_up.grant(now, generation);
            ok()
        }
        Request::EnvironmentInput { id } => {
            inactivity_version(session)?;
            if !shared.environments.input(id, environments::Moment::now()) {
                return Err(BrokerError::Environment(EnvironmentFailure::Locked));
            }
            ok()
        }
        Request::StoreKey => {
            environments_version(session)?;
            // The main vault holds no store key; only an environment's does.
            if !shared.sealed {
                return Err(BrokerError::Forbidden);
            }
            let (mut vault, _) = paired(shared, session)?;
            let key = vault.store_key().map_err(vault_error)?;
            Ok(Outcome::Reply(Reply::StoreKey {
                key: WireSecret::new(key.expose(str::to_owned)),
            }))
        }
        Request::CredentialPage {
            version,
            after,
            limit,
        } => credentials::page(shared, session, version, after, limit),
        Request::AddApiKey(input) => credentials::add(shared, session, input, now),
        Request::ReviewVaultImport { version, source } => {
            import::version(session, version)?;
            import::review(shared, session, source)
        }
        Request::ApplyVaultImport {
            version,
            review,
            password,
            totp,
        } => {
            import::version(session, version)?;
            let held = session
                .import_review
                .as_ref()
                .filter(|held| held.id == review)
                .cloned()
                .ok_or(BrokerError::ImportReviewUnavailable)?;
            let source = held.source.clone();
            import::apply(
                shared,
                session,
                &source,
                &password,
                totp.as_ref().map(WireSecret::expose),
                now,
                Some(held),
            )
        }
        Request::CancelVaultImport { version } => {
            import::version(session, version)?;
            session.import_review = None;
            ok()
        }
        Request::Hello { .. }
        | Request::ChannelKey
        | Request::OpenChannel { .. }
        | Request::OpenLocalChannel { .. }
        | Request::ChannelMessage { .. } => Err(BrokerError::Forbidden),
        Request::CancelTotp => {
            session.pending = None;
            ok()
        }
        Request::Status => {
            let vault = shared.vault();
            let unlocked = !vault.is_locked();
            let gateway_paired = unlocked.then(|| {
                shared.pairing().as_ref().is_some_and(|pairing| {
                    pairing.generation == vault.generation() && pairing.holder.is_some()
                })
            });
            Ok(Outcome::Reply(Reply::Status(BrokerStatus {
                exists: vault.exists(),
                unlocked,
                totp_enrolled: vault.totp_enrolled().ok(),
                agent_access: vault.agent_access().ok(),
                step_up_active: unlocked && session.step_up.is_active(now, vault.generation()),
                gateway_paired,
            })))
        }
        Request::Unlock {
            password,
            totp,
            create,
        } => {
            shared
                .throttle
                .check(&(), now)
                .map_err(|l| BrokerError::LockedOut {
                    retry_after_secs: l.retry_after.as_secs().max(1),
                })?;
            let mut vault = shared.vault();
            if !vault.exists() && !create {
                return Err(BrokerError::NoVault);
            }
            let secret = Secret::new(password.expose().to_owned());
            let was_locked = vault.is_locked();
            if was_locked {
                if vault.unlock(&secret).is_err() {
                    vault.lock();
                    return Err(failed(shared, now, BrokerError::AuthenticationFailed));
                }
            } else if !vault.verify_password(&secret) {
                return Err(failed(shared, now, BrokerError::AuthenticationFailed));
            }
            if vault.totp_enrolled().map_err(vault_error)? {
                let relock = |vault: &mut Vault| {
                    if was_locked {
                        vault.lock();
                    }
                };
                let Some(code) = totp else {
                    relock(&mut vault);
                    return Err(BrokerError::TotpRequired);
                };
                let outcome = vault.verify_totp(&code, unix_now()).map_err(vault_error)?;
                if outcome != TotpOutcome::Valid {
                    relock(&mut vault);
                    return Err(failed(shared, now, totp_error(outcome)));
                }
            }
            let generation = vault.generation();
            drop(vault);
            shared.throttle.success(&());
            session.step_up.grant(now, generation);
            session.import_review = None;
            ok()
        }
        Request::ImportVault {
            source,
            password,
            totp,
        } => import::apply(
            shared,
            session,
            &source,
            &password,
            totp.as_deref(),
            now,
            None,
        ),
        Request::Lock => {
            session.import_review = None;
            shared.vault().lock();
            session.step_up.revoke();
            session.pending = None;
            ok()
        }
        Request::Shutdown => {
            shared.vault().lock();
            shared.stop.cancel();
            ok()
        }
        Request::StepUp { password, totp } => {
            shared
                .throttle
                .check(&(), now)
                .map_err(|l| BrokerError::LockedOut {
                    retry_after_secs: l.retry_after.as_secs().max(1),
                })?;
            let mut vault = shared.vault();
            if vault.is_locked() {
                return Err(BrokerError::Locked);
            }
            if vault.totp_enrolled().map_err(vault_error)? {
                let code = totp.ok_or(BrokerError::TotpRequired)?;
                let outcome = vault.verify_totp(&code, unix_now()).map_err(vault_error)?;
                if outcome != TotpOutcome::Valid {
                    return Err(failed(shared, now, totp_error(outcome)));
                }
            } else {
                let password =
                    password.ok_or(BrokerError::Invalid(InvalidRequest::PasswordRequired))?;
                if !vault.verify_password(&Secret::new(password.expose().to_owned())) {
                    return Err(failed(shared, now, BrokerError::AuthenticationFailed));
                }
            }
            let generation = vault.generation();
            drop(vault);
            shared.throttle.success(&());
            session.step_up.grant(now, generation);
            ok()
        }
        Request::BeginTotp { account } => {
            check_name(&account)?;
            let vault = shared.vault();
            let generation = vault.generation();
            require_step_up(session, generation)?;
            let pending = vault
                .begin_totp_enrollment(&account, unix_now())
                .map_err(vault_error)?;
            drop(vault);
            let reply = Reply::TotpEnrollment {
                otpauth_url: WireSecret::new(
                    pending
                        .otpauth_url()
                        .map_err(vault_error)?
                        .expose(str::to_owned),
                ),
                manual_key: WireSecret::new(pending.manual_key().expose(str::to_owned)),
                expires_at: pending.expires_at(),
            };
            session.pending = Some((pending, generation));
            Ok(Outcome::Reply(reply))
        }
        Request::ConfirmTotp { code } => {
            shared
                .throttle
                .check(&(), now)
                .map_err(|l| BrokerError::LockedOut {
                    retry_after_secs: l.retry_after.as_secs().max(1),
                })?;
            let mut vault = shared.vault();
            // A lock since enrollment began discards it.
            let Some((pending, _)) = session
                .pending
                .as_ref()
                .filter(|(_, generation)| *generation == vault.generation())
            else {
                session.pending = None;
                return Err(BrokerError::NoPendingEnrollment);
            };
            let confirmed = vault.confirm_totp_enrollment(pending, &code, unix_now());
            drop(vault);
            match confirmed {
                Ok(()) => {
                    session.pending = None;
                    shared.throttle.success(&());
                    ok()
                }
                Err(VaultError::TotpRejected) => {
                    Err(failed(shared, now, BrokerError::AuthenticationFailed))
                }
                Err(error) => {
                    session.pending = None;
                    Err(vault_error(error))
                }
            }
        }
        Request::RemoveTotp { password, code } => {
            shared
                .throttle
                .check(&(), now)
                .map_err(|l| BrokerError::LockedOut {
                    retry_after_secs: l.retry_after.as_secs().max(1),
                })?;
            let mut vault = shared.vault();
            if vault.is_locked() {
                return Err(BrokerError::Locked);
            }
            if !vault.verify_password(&Secret::new(password.expose().to_owned())) {
                return Err(failed(shared, now, BrokerError::AuthenticationFailed));
            }
            match vault.remove_totp(&code, unix_now()) {
                Ok(()) => {
                    drop(vault);
                    shared.throttle.success(&());
                    ok()
                }
                Err(VaultError::TotpRejected) => {
                    Err(failed(shared, now, BrokerError::AuthenticationFailed))
                }
                Err(error) => Err(vault_error(error)),
            }
        }
        Request::Credentials => {
            let vault = shared.vault();
            Ok(Outcome::Reply(Reply::Credentials {
                typed: vault.credentials().map_err(vault_error)?,
                legacy: vault.names().map_err(vault_error)?,
            }))
        }
        Request::AdoptLegacy {
            legacy,
            name,
            mut meta,
        } => {
            check_name(&name)?;
            meta.destinations = origins(meta.destinations)?;
            let mut vault = shared.vault();
            require_step_up(session, vault.generation())?;
            vault
                .adopt_raw(&legacy, &name, &meta)
                .map_err(vault_error)?;
            ok()
        }
        Request::PutCredential {
            name,
            meta,
            value,
            replace,
        } => credentials::put(shared, session, name, meta, value, replace, now),
        Request::UpdateCredential {
            name,
            policy,
            disabled,
            destinations,
        } => {
            let destinations = destinations.map(origins).transpose()?;
            let mut vault = shared.vault();
            require_step_up(session, vault.generation())?;
            let previous = vault.credential(&name).map_err(vault_error)?;
            let mut updated = previous.clone();
            if let Some(policy) = policy {
                updated.policy = policy;
            }
            if let Some(disabled) = disabled {
                updated.disabled = disabled;
            }
            if let Some(destinations) = destinations {
                updated.destinations = destinations;
            }
            // Preserve recovery of oversized imports while keeping policy and
            // destination expansions from stranding a readable panel entry.
            credentials::validate_updated_metadata(&name, &previous, updated.clone())?;
            vault
                .update_credential(&name, |meta: &mut CredentialMeta| {
                    *meta = updated;
                })
                .map_err(vault_error)?;
            ok()
        }
        Request::DeleteCredential { name } => {
            let mut vault = shared.vault();
            require_step_up(session, vault.generation())?;
            vault.delete_credential(&name).map_err(vault_error)?;
            ok()
        }
        Request::SetAgentAccess { enabled } => {
            let mut vault = shared.vault();
            require_step_up(session, vault.generation())?;
            vault.set_agent_access(enabled).map_err(vault_error)?;
            ok()
        }
        Request::AgentList { name } => {
            agent_list_version(session)?;
            let vault = shared.vault();
            Ok(Outcome::Reply(Reply::AgentList {
                incarnation: vault.credential_incarnation(&name).map_err(vault_error)?,
                agents: vault.agent_list(&name).map_err(vault_error)?,
            }))
        }
        Request::SetAgentList {
            name,
            incarnation,
            expected,
            agents,
        } => {
            agent_list_version(session)?;
            if !a206_vault::valid_agent_list(&agents) {
                return Err(BrokerError::Invalid(InvalidRequest::AgentList));
            }
            let mut vault = shared.vault();
            require_step_up(session, vault.generation())?;
            // The same list on another credential of the same name is a
            // different list (a delete and re-add since the user read it).
            if vault.credential_incarnation(&name).map_err(vault_error)? != incarnation
                || vault.agent_list(&name).map_err(vault_error)? != expected
            {
                return Err(BrokerError::AgentListChanged);
            }
            let ended = vault
                .set_agent_list(&name, &agents, unix_now())
                .map_err(vault_error)?;
            for lease in &ended {
                record_lease("ended", lease);
            }
            ok()
        }
        Request::Lend { lender, terms, id } => {
            lease_version(session)?;
            if id.is_some() {
                lease_id_version(session)?;
            }
            // The vault lock is held from here until the lease is stored,
            // so a withdrawal either comes first and refuses this lend, or
            // after and ends its lease.
            let (mut vault, _) = paired(shared, session)?;
            let made = match id {
                Some(id) if shared.withdrawn().contains(&id) => {
                    Err(a206_vault::LeaseRefusal::Withdrawn.into())
                }
                id => vault.lend(
                    &lender,
                    terms,
                    id.unwrap_or_else(uuid::Uuid::new_v4),
                    unix_now(),
                ),
            };
            if let Ok(lease) = &made {
                record_lease("lent", lease);
            }
            let made = made.map_err(vault_error);
            // An older client cannot read the newer refusal.
            if matches!(
                made,
                Err(BrokerError::Lease(a206_vault::LeaseRefusal::AlreadyLent))
            ) && session.version < crate::proto::ALREADY_LENT_VERSION
            {
                return Err(BrokerError::AlreadyExists);
            }
            Ok(Outcome::Reply(Reply::Lease(Box::new(made?))))
        }
        Request::AgentLeases { agent } => {
            lease_version(session)?;
            let (vault, _) = paired(shared, session)?;
            let mut leases = vault.listed_leases(unix_now()).map_err(vault_error)?;
            leases.retain(|l| l.lender == agent || l.terms.recipient == agent);
            Ok(Outcome::Reply(Reply::Leases(leases_for(session, leases))))
        }
        Request::AgentCredentials { agent } => {
            if session.version < crate::proto::AGENT_CREDENTIALS_VERSION {
                return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
            }
            let (vault, _) = paired(shared, session)?;
            let (credentials, more) = vault
                .agent_credentials(&agent, unix_now())
                .map_err(vault_error)?;
            Ok(Outcome::Reply(Reply::AgentCredentials {
                credentials,
                more,
            }))
        }
        Request::SwitchAgentEntries {
            agent,
            credential,
            manager,
            enabled,
            reason,
        } => {
            if session.version < crate::proto::SWITCH_ENTRIES_VERSION {
                return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
            }
            if !a206_vault::valid_agent_id(&agent)
                || !a206_vault::valid_agent_id(&manager)
                || !a206_vault::valid_reason(&reason)
            {
                return Err(BrokerError::Invalid(InvalidRequest::AgentList));
            }
            let (mut vault, _) = paired(shared, session)?;
            let (outcome, ended) = vault
                .switch_agent_entries(
                    &agent,
                    credential.as_deref(),
                    &manager,
                    enabled,
                    &reason,
                    unix_now(),
                )
                .map_err(vault_error)?;
            tracing::info!(
                agent = agent.as_str(),
                manager = manager.as_str(),
                enabled,
                reason = reason.as_str(),
                changed = ?outcome.changed,
                kept_by_user = ?outcome.kept_by_user,
                "manager switched agent credential access"
            );
            for lease in &ended {
                record_lease("ended", lease);
            }
            Ok(Outcome::Reply(Reply::EntriesSwitched {
                outcome,
                ended: u32::try_from(ended.len()).unwrap_or(u32::MAX),
            }))
        }
        Request::EndTicketLeases { ticket } => {
            lease_version(session)?;
            let (mut vault, _) = paired(shared, session)?;
            let ended = vault
                .end_ticket_leases(ticket, unix_now())
                .map_err(vault_error)?;
            for lease in &ended {
                record_lease("ended", lease);
            }
            ok()
        }
        Request::WithdrawLease { id } => {
            lease_id_version(session)?;
            let (mut vault, _) = paired(shared, session)?;
            {
                let mut withdrawn = shared.withdrawn();
                if !withdrawn.contains(&id) {
                    if withdrawn.len() == MAX_WITHDRAWN {
                        withdrawn.pop_front();
                    }
                    withdrawn.push_back(id);
                }
            }
            let ended = vault.withdraw_lease(id, unix_now()).map_err(vault_error)?;
            for lease in &ended {
                record_lease("withdrawn", lease);
            }
            ok()
        }
        Request::RevokeLease { id, lender } => {
            lease_version(session)?;
            // The gateway revokes for a lender; the user for no one else.
            let mut vault = match (session.role, &lender) {
                (Some(Role::Gateway), Some(_)) => paired(shared, session)?.0,
                (Some(Role::User), None) => shared.vault(),
                _ => return Err(BrokerError::Forbidden),
            };
            let lease = vault
                .revoke_lease(id, lender.as_deref(), unix_now())
                .map_err(vault_error)?;
            record_lease("revoked", &lease);
            ok()
        }
        Request::Leases => {
            lease_version(session)?;
            let vault = shared.vault();
            Ok(Outcome::Reply(Reply::Leases(leases_for(
                session,
                vault.listed_leases(unix_now()).map_err(vault_error)?,
            ))))
        }
        Request::DecideLease { id, approve } => {
            lease_version(session)?;
            let mut vault = shared.vault();
            // Approving widens access, so it needs the user's step-up;
            // refusing only narrows it.
            if approve {
                require_step_up(session, vault.generation())?;
            }
            let lease = vault
                .decide_lease(id, approve, unix_now())
                .map_err(vault_error)?;
            record_lease(if approve { "approved" } else { "refused" }, &lease);
            ok()
        }
        Request::AgentUse {
            credential,
            destination,
            on_behalf,
        } => {
            if session.version < crate::proto::AGENT_USE_VERSION {
                return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
            }
            let (mut vault, _) = paired(shared, session)?;
            agent_use(
                &mut vault,
                session,
                &credential,
                &destination,
                Some(&on_behalf),
            )?;
            // The session the gateway sends through must still go where the
            // user bound the credential.
            vault
                .check_destination(&credential, &destination)
                .map_err(vault_error)?;
            ok()
        }
        Request::CheckInbound {
            credential,
            destination,
            presented,
        } => {
            if session.version < crate::proto::INBOUND_VERSION {
                return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
            }
            let (vault, _) = paired(shared, session)?;
            // Bound like a provider call: only a credential the user bound to
            // this server's origin opens it.
            let matched = vault
                .use_for_destination(&credential, &destination, |secret| {
                    secret.expose(|value| inbound_matches(value, presented.expose()))
                })
                .map_err(vault_error)?;
            if !matched {
                tracing::info!(
                    destination = destination.as_str(),
                    "outside caller presented a key that does not match"
                );
            }
            Ok(Outcome::Reply(Reply::Inbound(matched)))
        }
        Request::AgentNamed { agent } => {
            if session.version < crate::proto::AGENT_USE_VERSION {
                return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
            }
            let (vault, _) = paired(shared, session)?;
            Ok(Outcome::Reply(Reply::AgentNamed(
                vault.agent_named(&agent, unix_now()).map_err(vault_error)?,
            )))
        }
        Request::ForgetAgent { agent } => {
            if session.version < crate::proto::AGENT_USE_VERSION {
                return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
            }
            // It changes what the user granted, so it needs the user's
            // step-up, like any access list change.
            let mut vault = shared.vault();
            require_step_up(session, vault.generation())?;
            let (lists, ended) = vault
                .forget_agent(&agent, unix_now())
                .map_err(vault_error)?;
            for lease in &ended {
                record_lease("ended", lease);
            }
            tracing::info!(
                agent = agent.as_str(),
                lists,
                "deleted agent taken off access lists"
            );
            ok()
        }
        Request::Owners => {
            owner_version(session)?;
            let vault = shared.vault();
            let mut owners = std::collections::BTreeMap::new();
            for (name, _) in vault.credentials().map_err(vault_error)? {
                if let Some(owner) = vault.credential_owner(&name).map_err(vault_error)? {
                    owners.insert(name, owner);
                }
            }
            Ok(Outcome::Reply(Reply::Owners(owners)))
        }
        Request::StoredBy => {
            if session.version < crate::proto::STORED_BY_VERSION {
                return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
            }
            let vault = shared.vault();
            let mut stored = std::collections::BTreeMap::new();
            for (name, _) in vault.credentials().map_err(vault_error)? {
                if let Some(agent) = vault.stored_by(&name).map_err(vault_error)? {
                    stored.insert(name, agent);
                }
            }
            Ok(Outcome::Reply(Reply::StoredBy(stored)))
        }
        Request::SetOwner { name, owner } => {
            owner_version(session)?;
            if owner
                .as_deref()
                .is_some_and(|o| !a206_vault::valid_agent_id(o))
            {
                return Err(BrokerError::Invalid(InvalidRequest::AgentList));
            }
            // Ownership widens or moves access, so it needs step-up.
            let mut vault = shared.vault();
            require_step_up(session, vault.generation())?;
            vault
                .set_credential_owner(&name, owner.as_deref())
                .map_err(vault_error)?;
            tracing::info!(
                credential = name.as_str(),
                owner = owner.as_deref().unwrap_or("user"),
                "credential owner set"
            );
            ok()
        }
        Request::DisableOwned { agent, to_user } => {
            owner_version(session)?;
            if !a206_vault::valid_agent_id(&agent) {
                return Err(BrokerError::Invalid(InvalidRequest::AgentList));
            }
            let (mut vault, _) = paired(shared, session)?;
            let disabled = vault.disable_owned(&agent, to_user).map_err(vault_error)?;
            tracing::info!(
                agent = agent.as_str(),
                disabled = ?disabled,
                to_user,
                "an agent's own credentials were disabled with it"
            );
            Ok(Outcome::Reply(Reply::DisabledOwned(disabled)))
        }
        Request::ChangeOwned {
            owner,
            actor,
            mut change,
        } => {
            if session.version < crate::proto::OWNED_CHANGE_VERSION {
                return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
            }
            if !a206_vault::valid_agent_id(&owner) || !a206_vault::valid_agent_id(&actor) {
                return Err(BrokerError::Invalid(InvalidRequest::AgentList));
            }
            // The name becomes a generated SSH key's comment, which a line
            // break would turn into a second `authorized_keys` line.
            check_name(change.name())?;
            if let a206_vault::OwnedChange::Generate { label, .. } = &change
                && label.chars().any(char::is_control)
            {
                return Err(BrokerError::Invalid(InvalidRequest::CredentialLabel));
            }
            match &mut change {
                a206_vault::OwnedChange::Generate { destinations, .. }
                | a206_vault::OwnedChange::Destinations { destinations, .. } => {
                    *destinations = origins(std::mem::take(destinations))?;
                }
                a206_vault::OwnedChange::Rotate { .. } | a206_vault::OwnedChange::Delete { .. } => {
                }
            }
            let (mut vault, _) = paired(shared, session)?;
            let result = vault.change_owned(&owner, &change);
            // Every change an agent asks for is recorded, refused or not
            // (AUTH-094); values never are.
            tracing::info!(
                credential = change.name(),
                change = change.label(),
                owner = owner.as_str(),
                actor = actor.as_str(),
                destinations = ?match &change {
                    a206_vault::OwnedChange::Generate { destinations, .. }
                    | a206_vault::OwnedChange::Destinations { destinations, .. } => Some(destinations),
                    _ => None,
                },
                done = result.is_ok(),
                "agent changed an owned credential"
            );
            let public_key = result.map_err(vault_error)?;
            Ok(Outcome::Reply(Reply::OwnedChanged { public_key }))
        }
        Request::StoreOwned {
            owner,
            actor,
            name,
            label,
            value,
        } => {
            if session.version < crate::proto::STORE_OWNED_VERSION {
                return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
            }
            if !a206_vault::valid_agent_id(&owner) || !a206_vault::valid_agent_id(&actor) {
                return Err(BrokerError::Invalid(InvalidRequest::AgentList));
            }
            check_name(&name)?;
            if label.chars().any(char::is_control) {
                return Err(BrokerError::Invalid(InvalidRequest::CredentialLabel));
            }
            let (mut vault, _) = paired(shared, session)?;
            let result = vault.store_owned(
                &owner,
                &actor,
                &name,
                &label,
                a206_vault::Secret::new(value.expose().to_owned()),
            );
            tracing::info!(
                credential = name.as_str(),
                change = "store",
                owner = owner.as_str(),
                actor = actor.as_str(),
                done = result.is_ok(),
                "agent stored a credential it obtained"
            );
            result.map_err(vault_error)?;
            ok()
        }
        Request::Reveal { name } => {
            let vault = shared.vault();
            require_step_up(session, vault.generation())?;
            let value = vault
                .reveal_credential(&name, &session.step_up, now, |v| WireValue::from(v))
                .map_err(vault_error)?;
            Ok(Outcome::Reply(Reply::Value(value)))
        }
        Request::PairGateway => {
            let vault = shared.vault();
            let generation = vault.generation();
            require_step_up(session, generation)?;
            if vault.is_locked() {
                return Err(BrokerError::Locked);
            }
            Ok(Outcome::Reply(Reply::GatewayPairing {
                token: mint_pairing(shared, generation),
            }))
        }
        Request::GatewayAuth { token } => {
            let vault = shared.vault();
            let generation = vault.generation();
            let mut pairing = shared.pairing();
            let claimed = match pairing.as_mut() {
                Some(pairing)
                    if !vault.is_locked()
                        && pairing.generation == generation
                        && same_secret(&pairing.token, token.expose()) =>
                {
                    claim(&mut pairing.holder, session.peer).map(|first| (pairing.serial, first))
                }
                _ => None,
            };
            let Some((serial, first)) = claimed else {
                return Err(BrokerError::GatewayNotPaired);
            };
            session.paired = Some(serial);
            if first {
                session.anchor = Some(serial);
            }
            ok()
        }
        Request::Provider(call) if call.shared => forward(shared, session, call, false),
        Request::ProviderStream(call) if call.shared => forward(shared, session, call, true),
        Request::Provider(call) => provider(shared, session, call, false),
        Request::ProviderStream(call) => provider(shared, session, call, true),
        Request::McpStream(call) => mcp(shared, session, call),
        Request::SocketOpen(call) => socket(shared, session, call),
        // A connection carrying a socket never reaches here with one.
        Request::SocketSend { .. } => Err(BrokerError::Invalid(InvalidRequest::NoSocket)),
        Request::GitReceivePack(call) => git(shared, session, call, GitService::ReceivePack),
        Request::GitUploadPack(call) => git(shared, session, call, GitService::UploadPack),
        Request::SshAgent(call) => ssh_agent(shared, session, call),
    }
}

/// The unlocked vault, still held, and the epoch, once this connection is
/// shown to hold the current pairing. Unpaired callers learn nothing else,
/// not even whether a URL is valid.
fn paired<'a>(
    shared: &'a Shared,
    session: &Session,
) -> Result<(MutexGuard<'a, Vault>, u64), BrokerError> {
    let vault = shared.vault();
    if vault.is_locked() {
        return Err(BrokerError::Locked);
    }
    let (current, epoch) = {
        let pairing = shared.pairing();
        let current = pairing.as_ref().and_then(|pairing| {
            (pairing.generation == vault.generation()).then_some(pairing.serial)
        });
        (current, shared.epoch(vault.generation()))
    };
    if current.is_none() || session.paired != current {
        return Err(BrokerError::GatewayNotPaired);
    }
    Ok((vault, epoch))
}

/// On the main broker, for a relay connection (ENV-017): the unlocked
/// vault and its epoch, while the environment it relays for is still the
/// same unlocked run.
fn relayed<'a>(
    shared: &'a Shared,
    session: &Session,
) -> Result<(MutexGuard<'a, Vault>, u64), BrokerError> {
    let Some((environment, serial)) = session.relay else {
        return Err(BrokerError::Forbidden);
    };
    let vault = shared.vault();
    if vault.is_locked() {
        return Err(BrokerError::Locked);
    }
    if !shared.environments.relaying(environment, serial) {
        return Err(BrokerError::Environment(EnvironmentFailure::Locked));
    }
    let epoch = shared.epoch(vault.generation());
    Ok((vault, epoch))
}

/// On an environment's broker: a shared provider's call from its paired
/// gateway, sent on to the main broker (ENV-017).
fn forward(shared: &Shared, session: &Session, call: ProviderCall, stream: bool) -> Handled {
    shared_providers_version(session)?;
    if !shared.sealed {
        return Err(BrokerError::Forbidden);
    }
    let (vault, epoch) = paired(shared, session)?;
    drop(vault);
    // A lock, or the gateway's pairing replaced or voided, ends it.
    let cancel = shared.in_flight(epoch);
    Ok(Outcome::Forward(Box::new(environments::Forward::Call {
        call,
        stream,
        cancel,
    })))
}

/// An HTTPS (or loopback HTTP) URL without credentials or a fragment.
fn request_url(url: &str) -> Result<url::Url, BrokerError> {
    let url =
        url::Url::parse(url).map_err(|_| BrokerError::Invalid(InvalidRequest::ProviderUrl))?;
    allowed_scheme(&url)?;
    if url.fragment().is_some() {
        return Err(BrokerError::Invalid(InvalidRequest::ProviderUrl));
    }
    Ok(url)
}

/// Validate a socket call and take its credential for the exact origin.
fn socket(shared: &Shared, session: &Session, call: SocketCall) -> Handled {
    let (vault, epoch) = paired(shared, session)?;
    let (url, origin) = match &call.scheme {
        SocketScheme::IrcSasl { login } => {
            if !a206_core::messengers::valid_irc_nick(login) {
                return Err(BrokerError::Invalid(InvalidRequest::IrcLogin));
            }
            let server = a206_core::messengers::IrcServer::parse(&call.url)
                .map_err(|_| BrokerError::Invalid(InvalidRequest::IrcServer))?;
            let origin = server.origin();
            let url = url::Url::parse(&origin)
                .map_err(|_| BrokerError::Invalid(InvalidRequest::IrcServer))?;
            (url, origin)
        }
        SocketScheme::DiscordGateway { .. } | SocketScheme::SlackSocketMode => {
            let url = request_url(&call.url)?;
            let origin = url.origin().ascii_serialization();
            (url, origin)
        }
    };
    // Read with the pairing check, so a later lock, replacement or void
    // always ends this session.
    let cancel = shared.in_flight(epoch);
    let token = vault
        .use_for_destination(&call.credential, &origin, |s| {
            Zeroizing::new(s.expose(str::to_owned))
        })
        .map_err(vault_error)?;
    Ok(Outcome::Socket(Box::new(SocketOut {
        url,
        scheme: call.scheme,
        token,
        cancel,
    })))
}

/// Validate a provider call and attach its credential for the exact origin.
fn provider(shared: &Shared, session: &Session, call: ProviderCall, stream: bool) -> Handled {
    let (mut vault, epoch) = if session.relay.is_some() {
        relayed(shared, session)?
    } else {
        paired(shared, session)?
    };
    // A relayed call is the user's own use: an environment's agents are not
    // the main vault's to know (ENV-017).
    let on_behalf = if session.relay.is_some() {
        None
    } else {
        call.on_behalf.as_ref()
    };
    let url = request_url(&call.url)?;
    if call
        .body
        .as_ref()
        .is_some_and(|b| b.len() > MAX_PROVIDER_BODY)
    {
        return Err(BrokerError::Invalid(InvalidRequest::ProviderBody));
    }
    if call.auth == AuthScheme::WebhookUrl && (url.path() != "/" || url.query().is_some()) {
        return Err(BrokerError::Invalid(InvalidRequest::WebhookPath));
    }
    let origin = url.origin().ascii_serialization();
    if session.relay.is_some() {
        environments::shared_call(&shared.root, &call.credential, &origin)?;
    }
    agent_use(&mut vault, session, &call.credential, &origin, on_behalf)?;
    // The epoch was read with the pairing check, so a later lock,
    // replacement or void always cancels this send.
    let cancel = shared.in_flight(epoch);
    let relayed = session.relay.is_some();
    // A relayed send also ends with the environment's run (ENV-017).
    let mut watch = None;
    let cancel = match session.relay {
        Some((environment, serial)) => {
            let own = cancel.child_token();
            let run = shared
                .environments
                .run_ended(environment, serial)
                .ok_or(BrokerError::Environment(EnvironmentFailure::Locked))?;
            let ended = own.clone();
            // Any refusal below ends the watch with it.
            watch = Some(own.clone().drop_guard());
            tokio::spawn(async move {
                tokio::select! {
                    () = run.cancelled() => ended.cancel(),
                    () = ended.cancelled() => {}
                }
            });
            own
        }
        None => cancel,
    };
    let (value, redact) = vault
        .use_for_destination(&call.credential, &origin, |s| {
            let value = Zeroizing::new(match call.auth {
                AuthScheme::Bearer => format!("Bearer {}", s.expose(str::to_owned)),
                AuthScheme::DiscordBot => format!("Bot {}", s.expose(str::to_owned)),
                _ => s.expose(str::to_owned),
            });
            // A relayed reply crosses into an environment, which must never
            // see the main vault's key, even echoed back (ENV-017).
            let redact = relayed.then(|| Zeroizing::new(s.expose(|s| s.as_bytes().to_vec())));
            (value, redact)
        })
        .map_err(vault_error)?;
    drop(vault);
    // A key that cannot be removed from a reply safely is not relayed.
    if redact.as_ref().is_some_and(|secret| !relayable(secret)) {
        return Err(BrokerError::Environment(EnvironmentFailure::UnsharableKey));
    }
    let (url, header) = match call.auth {
        AuthScheme::Bearer | AuthScheme::DiscordBot => (url, Some(("authorization", value))),
        AuthScheme::ApiKeyHeader => (url, Some(("x-api-key", value))),
        AuthScheme::GoogleApiKey => (url, Some(("x-goog-api-key", value))),
        AuthScheme::SubscriptionToken => (url, Some(("x-subscription-token", value))),
        AuthScheme::TelegramBot => (telegram_url(url, &value)?, None),
        AuthScheme::WebhookUrl => (webhook_url(&url, &value)?, None),
    };
    let method = match call.method {
        HttpMethod::Get => reqwest::Method::GET,
        HttpMethod::Post => reqwest::Method::POST,
        HttpMethod::Put => reqwest::Method::PUT,
    };
    let finished = relayed.then(|| cancel.clone());
    // From here the send's own guard ends the watch.
    watch.map(tokio_util::sync::DropGuard::disarm);
    Ok(Outcome::Send(Box::new(Outbound {
        method,
        url,
        header,
        anthropic_version: call.anthropic_version,
        accept: if call.msgpack != MsgPack::Off {
            Some(if stream {
                "application/msgpack, text/event-stream;q=0.9"
            } else {
                "application/msgpack, application/json;q=0.9"
            })
        } else if call.auth == AuthScheme::SubscriptionToken {
            Some("application/json")
        } else {
            None
        },
        msgpack: call.msgpack != MsgPack::Off,
        body: call.body,
        content_type: if call.msgpack == MsgPack::Body {
            "application/msgpack"
        } else {
            "application/json"
        },
        expect: None,
        cancel,
        stream,
        mcp: None,
        redact: redact.map(Redactor::new),
        finished,
    })))
}

/// Validate one MCP exchange and attach its credential, if it has one, as a
/// bearer token for the URL's exact origin. Always relayed as a stream.
fn mcp(shared: &Shared, session: &Session, call: McpCall) -> Handled {
    if session.version < crate::proto::MCP_VERSION {
        return Err(BrokerError::Invalid(InvalidRequest::UnsupportedVersion));
    }
    let (mut vault, epoch) = paired(shared, session)?;
    let url = request_url(&call.url)?;
    let invalid = || BrokerError::Invalid(InvalidRequest::McpCall);
    if call
        .body
        .as_ref()
        .is_some_and(|b| b.len() > MAX_PROVIDER_BODY)
    {
        return Err(BrokerError::Invalid(InvalidRequest::ProviderBody));
    }
    let method = match (call.method, &call.body) {
        (McpMethod::Post, Some(_)) => reqwest::Method::POST,
        (McpMethod::Get, None) => reqwest::Method::GET,
        (McpMethod::Delete, None) => reqwest::Method::DELETE,
        _ => return Err(invalid()),
    };
    if call
        .session
        .as_deref()
        .is_some_and(|session| !valid_mcp_session(session))
    {
        return Err(invalid());
    }
    if call.headers.len() > MAX_MCP_HEADERS {
        return Err(invalid());
    }
    let headers = call
        .headers
        .into_iter()
        .map(|(name, value)| mcp_header(&name, &value).ok_or_else(invalid))
        .collect::<Result<Vec<_>, _>>()?;
    let origin = url.origin().ascii_serialization();
    let cancel = shared.in_flight(epoch);
    let header = match &call.credential {
        None => None,
        Some(credential) => {
            agent_use(&mut vault, session, credential, &origin, None)?;
            let value = vault
                .use_for_destination(credential, &origin, |s| {
                    Zeroizing::new(format!("Bearer {}", s.expose(str::to_owned)))
                })
                .map_err(vault_error)?;
            Some(("authorization", value))
        }
    };
    drop(vault);
    Ok(Outcome::Send(Box::new(Outbound {
        method,
        url,
        header,
        anthropic_version: None,
        accept: None,
        msgpack: false,
        body: call.body,
        content_type: "application/json",
        expect: None,
        cancel,
        stream: true,
        mcp: Some(McpOut {
            session: call.session,
            headers,
        }),
        redact: None,
        finished: None,
    })))
}

/// An `Mcp-Session-Id`: visible ASCII, as MCP requires, and bounded.
fn valid_mcp_session(session: &str) -> bool {
    (1..=MAX_MCP_SESSION).contains(&session.len())
        && session.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

/// One extra header of an MCP call, if it is one the broker forwards: never
/// one that could carry or replace a credential, the session or the media
/// types the broker sets itself.
fn mcp_header(
    name: &str,
    value: &str,
) -> Option<(reqwest::header::HeaderName, reqwest::header::HeaderValue)> {
    let lower = name.to_ascii_lowercase();
    let allowed =
        (lower.starts_with("mcp-") && lower != "mcp-session-id") || lower == "last-event-id";
    if !allowed
        || value.len() > MAX_MCP_HEADER
        || !value
            .bytes()
            .all(|b| b == b' ' || (0x21..=0x7e).contains(&b))
    {
        return None;
    }
    Some((
        reqwest::header::HeaderName::from_bytes(lower.as_bytes()).ok()?,
        reqwest::header::HeaderValue::from_str(value).ok()?,
    ))
}

/// The head of a relayed response: an MCP exchange also learns its media
/// type and session.
fn stream_head(
    mcp: bool,
    msgpack: bool,
    response: &reqwest::Response,
) -> Result<Reply, BrokerError> {
    let status = response.status().as_u16();
    if !mcp {
        return Ok(Reply::ProviderHead {
            status,
            msgpack: msgpack_reply(msgpack, response),
        });
    }
    let header = |name| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
    };
    let content_type = header(reqwest::header::CONTENT_TYPE.as_str())
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty() && value.len() <= 128);
    let session = match response.headers().get("mcp-session-id") {
        None => None,
        Some(value) => match value.to_str() {
            Ok(session) if valid_mcp_session(session) => Some(session.to_owned()),
            _ => return Err(BrokerError::Upstream(UpstreamFailure::McpSession)),
        },
    };
    Ok(Reply::McpHead {
        status,
        content_type,
        session,
    })
}

/// Validate one round of a git push and attach the token, as HTTP Basic
/// authentication, for the repository's exact origin.
/// The smart HTTP service a [`GitCall`] is for.
#[derive(Clone, Copy)]
enum GitService {
    ReceivePack,
    UploadPack,
}
impl GitService {
    fn name(self) -> &'static str {
        match self {
            Self::ReceivePack => "git-receive-pack",
            Self::UploadPack => "git-upload-pack",
        }
    }
    /// The content types of its advertisement, its request and its result.
    fn types(self) -> [&'static str; 3] {
        match self {
            Self::ReceivePack => [
                "application/x-git-receive-pack-advertisement",
                "application/x-git-receive-pack-request",
                "application/x-git-receive-pack-result",
            ],
            Self::UploadPack => [
                "application/x-git-upload-pack-advertisement",
                "application/x-git-upload-pack-request",
                "application/x-git-upload-pack-result",
            ],
        }
    }
}

fn git(shared: &Shared, session: &Session, call: GitCall, service: GitService) -> Handled {
    use base64::Engine as _;
    let (mut vault, epoch) = paired(shared, session)?;
    let invalid = || BrokerError::Invalid(InvalidRequest::GitRepository);
    let mut url = request_url(&call.repository).map_err(|_| invalid())?;
    if url.query().is_some() || !url.username().is_empty() || url.password().is_some() {
        return Err(invalid());
    }
    let username = &call.username;
    if username.is_empty()
        || username.chars().count() > 256
        || username.chars().any(|c| c == ':' || c.is_control())
    {
        return Err(BrokerError::Invalid(InvalidRequest::GitUsername));
    }
    if call
        .request
        .as_ref()
        .is_some_and(|b| b.len() > MAX_PROVIDER_BODY)
    {
        return Err(BrokerError::Invalid(InvalidRequest::ProviderBody));
    }
    let origin = url.origin().ascii_serialization();
    agent_use(
        &mut vault,
        session,
        &call.credential,
        &origin,
        call.on_behalf.as_ref(),
    )?;
    let cancel = shared.in_flight(epoch);
    let value = vault
        .use_for_destination(&call.credential, &origin, |s| {
            let pair = Zeroizing::new(s.expose(|token| format!("{username}:{token}")));
            Zeroizing::new(format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(pair.as_bytes())
            ))
        })
        .map_err(vault_error)?;
    drop(vault);
    let base = url.path().trim_end_matches('/').to_owned();
    let [advertisement, request, result] = service.types();
    let (method, expect, content_type) = match call.request {
        None => {
            url.set_path(&format!("{base}/info/refs"));
            url.set_query(Some(&format!("service={}", service.name())));
            (reqwest::Method::GET, advertisement, "application/json")
        }
        Some(_) => {
            url.set_path(&format!("{base}/{}", service.name()));
            (reqwest::Method::POST, result, request)
        }
    };
    Ok(Outcome::Send(Box::new(Outbound {
        method,
        url,
        header: Some(("authorization", value)),
        anthropic_version: None,
        accept: None,
        msgpack: false,
        body: call.request,
        content_type,
        expect: Some(expect),
        cancel,
        stream: false,
        mcp: None,
        redact: None,
        finished: None,
    })))
}

/// Use an SSH key for the client the gateway runs: the vault checks the
/// destination binding and signs only an authentication request for that
/// key.
fn ssh_agent(shared: &Shared, session: &Session, call: SshAgentCall) -> Handled {
    let invalid = || BrokerError::Invalid(InvalidRequest::SshAgent);
    let destination = a206_core::ssh_host::SshHost::parse(&call.destination)
        .map_err(|_| invalid())?
        .origin();
    if destination != call.destination
        || call
            .sign
            .as_ref()
            .is_some_and(|d| d.len() > MAX_SSH_SIGN_DATA)
    {
        return Err(invalid());
    }
    let (mut vault, _) = paired(shared, session)?;
    agent_use(
        &mut vault,
        session,
        &call.credential,
        &destination,
        call.on_behalf.as_ref(),
    )?;
    let used = vault
        .ssh_for_destination(&call.credential, &destination, call.sign.as_deref())
        .map_err(vault_error)?;
    Ok(Outcome::Reply(Reply::SshAgent {
        public_key: used.public_key,
        signature: used.signature,
    }))
}

/// Telegram takes the bot token as the first path segment. A token that could
/// change the path's shape is refused rather than escaped. The URL is not
/// zeroized, but it lives only until the request is sent, and transport
/// errors drop it (see `upstream`).
fn telegram_url(mut url: url::Url, token: &str) -> Result<url::Url, BrokerError> {
    let valid = !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-'));
    if !valid {
        return Err(BrokerError::Upstream(UpstreamFailure::InvalidBotToken));
    }
    let path = format!("/bot{token}{}", url.path());
    url.set_path(&path);
    Ok(url)
}

/// A webhook credential is the whole URL to send to. It must be one the
/// broker would accept as a request URL, on the origin the call named (which
/// the credential is bound to), so a stored URL cannot redirect the request
/// elsewhere. Like a Telegram URL, it lives only until the request is sent.
fn webhook_url(called: &url::Url, stored: &str) -> Result<url::Url, BrokerError> {
    let invalid = || BrokerError::Upstream(UpstreamFailure::InvalidWebhookUrl);
    let url = request_url(stored).map_err(|_| invalid())?;
    if url.origin() != called.origin() {
        return Err(invalid());
    }
    Ok(url)
}

/// The user agent of git calls.
const GIT_AGENT: &str = concat!("git/agent206-", env!("CARGO_PKG_VERSION"));

fn http_client() -> reqwest::ClientBuilder {
    open_client().timeout(Duration::from_secs(180))
}

fn open_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        // Forge APIs refuse requests that do not name their client.
        .user_agent(concat!("agent206/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
}

impl Shared {
    /// The client for `url`: plain HTTP never goes through a proxy.
    fn client(&self, url: &url::Url) -> &reqwest::Client {
        if url.scheme() == "https" {
            &self.http
        } else {
            &self.direct
        }
    }

    /// The client for an outbound call: MCP exchanges have no overall limit.
    fn client_for(&self, out: &Outbound) -> &reqwest::Client {
        match (out.url.scheme() == "https", out.mcp.is_some()) {
            (true, false) => &self.http,
            (false, false) => &self.direct,
            (true, true) => &self.open_http,
            (false, true) => &self.open_direct,
        }
    }
}

/// Why a send was abandoned: the vault locked, or the pairing it was sent
/// under was replaced or voided.
fn revoked(shared: &Shared) -> BrokerError {
    if shared.vault().is_locked() {
        BrokerError::Locked
    } else {
        BrokerError::GatewayNotPaired
    }
}

/// Send a prepared request unless its epoch ended first; a lock, pairing
/// replacement or pairing void while it is in flight abandons it.
async fn send(shared: &Shared, mut out: Outbound) -> Result<Reply, BrokerError> {
    let _finished = out.finished.take().map(CancellationToken::drop_guard);
    let cancel = out.cancel.clone();
    if !cancel.is_cancelled() {
        tokio::select! {
            reply = transmit(shared.client_for(&out), out) => return reply,
            _ = cancel.cancelled() => {}
        }
    }
    Err(revoked(shared))
}

/// Attach the credential and send; resolves once the upstream status arrives.
async fn request(http: &reqwest::Client, out: Outbound) -> Result<reqwest::Response, BrokerError> {
    let standing = out.method == reqwest::Method::GET;
    let mut request = http.request(out.method, out.url);
    if let Some((name, value)) = &out.header {
        let mut header = reqwest::header::HeaderValue::from_str(value)
            .map_err(|_| BrokerError::Upstream(UpstreamFailure::InvalidHeader))?;
        header.set_sensitive(true);
        request = request.header(*name, header);
    }
    if let Some(version) = out.anthropic_version {
        request = request.header("anthropic-version", version);
    }
    if let Some(accept) = out.accept {
        request = request.header(reqwest::header::ACCEPT, accept);
    }
    if let Some(expect) = out.expect {
        // Some forges serve git only to clients that name themselves git.
        request = request
            .header(reqwest::header::ACCEPT, expect)
            .header(reqwest::header::USER_AGENT, GIT_AGENT);
    }
    if let Some(mcp) = out.mcp {
        // The broker owns the media types: a standing or resumed stream
        // (GET) accepts only events; a post may be answered either way.
        let accept = if standing {
            "text/event-stream"
        } else {
            "application/json, text/event-stream"
        };
        request = request.header(reqwest::header::ACCEPT, accept);
        if let Some(session) = mcp.session {
            request = request.header("mcp-session-id", session);
        }
        for (name, value) in mcp.headers {
            request = request.header(name, value);
        }
    }
    if let Some(body) = out.body {
        request = request
            .header(reqwest::header::CONTENT_TYPE, out.content_type)
            .body(body);
    }
    request.send().await.map_err(upstream)
}

/// Whether a reply to a call that asked for MessagePack is MessagePack.
fn msgpack_reply(asked: bool, response: &reqwest::Response) -> bool {
    asked
        && response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| {
                [
                    "application/msgpack",
                    "application/x-msgpack",
                    "application/vnd.msgpack",
                ]
                .iter()
                .any(|t| t.eq_ignore_ascii_case(value.trim()))
            })
}

async fn transmit(http: &reqwest::Client, mut out: Outbound) -> Result<Reply, BrokerError> {
    let expect = out.expect;
    let asked = out.msgpack;
    let redact = out.redact.take();
    let response = request(http, out).await?;
    let status = response.status().as_u16();
    let msgpack = msgpack_reply(asked, &response);
    // Never relay upstream error bodies: they can echo credentials or prompts.
    if !response.status().is_success() {
        return Ok(Reply::Provider {
            status,
            body: vec![],
            msgpack,
        });
    }
    // A sign-in page or a dumb HTTP server is not git's answer.
    if let Some(expect) = expect {
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim);
        if content_type != Some(expect) {
            return Err(BrokerError::Upstream(UpstreamFailure::NotGit));
        }
    }
    let mut stream = response.bytes_stream();
    let mut body = vec![];
    while let Some(part) = stream.next().await {
        let part = part.map_err(upstream)?;
        if body.len() + part.len() > MAX_PROVIDER_BODY {
            return Err(BrokerError::Upstream(UpstreamFailure::TooLarge));
        }
        body.extend_from_slice(&part);
    }
    if let Some(mut redact) = redact {
        body = redact.whole(&body);
    }
    Ok(Reply::Provider {
        status,
        body,
        msgpack,
    })
}

/// Relay a streamed provider call as `ProviderHead`, `ProviderChunk`s and a
/// final `ProviderEnd` or `Error`. Returns `false` when the connection must
/// close: the peer went away (which abandons the upstream request), the
/// broker is stopping, or a revocation interrupted a frame mid-write.
async fn relay(
    shared: &Shared,
    mut out: Outbound,
    id: uuid::Uuid,
    writer: &mut OwnedWriteHalf,
    inbox: &mut Inbox,
) -> std::io::Result<bool> {
    let _finished = out.finished.take().map(CancellationToken::drop_guard);
    let cancel = out.cancel.clone();
    let mut redact = out.redact.take();
    let mcp = out.mcp.is_some();
    let msgpack = out.msgpack;
    let response = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(revoked(shared)),
        _ = shared.stop.cancelled() => return Ok(false),
        closed = inbox.closed() => return closed.map(|()| false),
        response = request(shared.client_for(&out), out) => response,
    };
    let response = match response {
        Ok(response) => response,
        Err(error) => return write(writer, id, Reply::Error(error)).await.map(|()| true),
    };
    let status = response.status();
    let head = match stream_head(mcp, msgpack, &response) {
        Ok(head) => head,
        Err(error) => return write(writer, id, Reply::Error(error)).await.map(|()| true),
    };
    write(writer, id, head).await?;
    // Never relay upstream error bodies: they can echo credentials or prompts.
    if !status.is_success() {
        let end = Reply::ProviderEnd {
            chunks: 0,
            bytes: 0,
        };
        return write(writer, id, end).await.map(|()| true);
    }
    let mut body = response.bytes_stream();
    // `total` counts what upstream sent, `sent` what this relays.
    let (mut chunks, mut total, mut sent) = (0u64, 0usize, 0u64);
    let error = loop {
        let part = tokio::select! {
            biased;
            _ = cancel.cancelled() => break revoked(shared),
            _ = shared.stop.cancelled() => return Ok(false),
            closed = inbox.closed() => return closed.map(|()| false),
            part = body.next() => part,
        };
        let (part, last) = match part {
            None => match redact.as_mut().map(Redactor::finish) {
                Some(rest) if !rest.is_empty() => (rest, true),
                _ => {
                    let end = Reply::ProviderEnd {
                        chunks,
                        bytes: sent,
                    };
                    return write(writer, id, end).await.map(|()| true);
                }
            },
            Some(Err(error)) => break upstream(error),
            Some(Ok(part)) => {
                total += part.len();
                if total > MAX_PROVIDER_BODY {
                    break BrokerError::Upstream(UpstreamFailure::TooLarge);
                }
                match redact.as_mut() {
                    Some(redact) => (redact.feed(&part), false),
                    None => (part.to_vec(), false),
                }
            }
        };
        for piece in part.chunks(MAX_STREAM_CHUNK) {
            let frame = Reply::ProviderChunk {
                seq: chunks,
                bytes: piece.to_vec(),
            };
            // A peer that stops reading must not keep a revoked send alive.
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(false),
                written = write(writer, id, frame) => written?,
            }
            chunks += 1;
            sent += piece.len() as u64;
        }
        if last {
            let end = Reply::ProviderEnd {
                chunks,
                bytes: sent,
            };
            return write(writer, id, end).await.map(|()| true);
        }
    };
    tracing::info!(
        error = &error as &dyn std::error::Error,
        "vault broker ended a provider stream early"
    );
    write(writer, id, Reply::Error(error)).await.map(|()| true)
}

/// Encode one reply frame; a reply too large for a frame becomes an error.
async fn write(writer: &mut OwnedWriteHalf, id: uuid::Uuid, body: Reply) -> std::io::Result<()> {
    let frame = match encode(&Response { id, body }) {
        Err(a206_protocol::Error::TooLarge) => encode(&Response {
            id,
            body: Reply::Error(BrokerError::Upstream(UpstreamFailure::TooLarge)),
        }),
        frame => frame,
    }
    .map_err(std::io::Error::other)?;
    writer.write_all(&frame).await
}

/// Requests read from one connection, decoded in order.
struct Inbox {
    reader: OwnedReadHalf,
    decoder: Decoder,
    queue: VecDeque<a206_protocol::Request<Request>>,
    bytes: Vec<u8>,
}

impl Inbox {
    /// The next request, or `None` once the peer closed. Cancel-safe.
    async fn next(&mut self) -> std::io::Result<Option<a206_protocol::Request<Request>>> {
        loop {
            if let Some(request) = self.queue.pop_front() {
                return Ok(Some(request));
            }
            if !self.read().await? {
                return Ok(None);
            }
        }
    }

    /// Read once and queue what decodes; `false` once the peer closed.
    /// Cancel-safe: a dropped read consumed nothing.
    async fn read(&mut self) -> std::io::Result<bool> {
        let count = self.reader.read(&mut self.bytes).await?;
        if count == 0 {
            return Ok(false);
        }
        let requests = self
            .decoder
            .feed(&self.bytes[..count])
            .map_err(std::io::Error::other)?;
        self.queue.extend(requests);
        Ok(true)
    }

    /// Resolves when the peer closes, queueing whatever it sends meanwhile.
    /// Clients never half-close, so end of input means the peer is gone.
    async fn closed(&mut self) -> std::io::Result<()> {
        while self.read().await? {}
        Ok(())
    }
}

async fn connection(shared: Arc<Shared>, stream: tokio::net::UnixStream) -> std::io::Result<()> {
    let mut anchor = None;
    let result = session(&shared, stream, &mut anchor).await;
    if let Some(serial) = anchor {
        let vault = shared.vault();
        let mut pairing = shared.pairing();
        if pairing.as_ref().is_some_and(|p| p.serial == serial) {
            // The holding gateway went away; its pid may be reused.
            *pairing = None;
            shared.revoke();
            shared.in_flight(shared.epoch(vault.generation()));
        }
    }
    result
}

async fn session(
    shared: &Arc<Shared>,
    stream: tokio::net::UnixStream,
    anchor: &mut Option<u64>,
) -> std::io::Result<()> {
    // The socket is mode 0600 in a 0700 directory; check the kernel's view too.
    let credentials = stream.peer_cred()?;
    if credentials.uid() != nix::unistd::geteuid().as_raw() {
        tracing::warn!(
            uid = credentials.uid(),
            "refused a vault broker connection from another user"
        );
        return Ok(());
    }
    let (reader, mut writer) = stream.into_split();
    let mut inbox = Inbox {
        reader,
        decoder: Decoder::default(),
        queue: VecDeque::new(),
        bytes: vec![0; 8192],
    };
    let mut session = Session {
        peer: credentials.pid(),
        ..Session::default()
    };
    loop {
        let next = tokio::select! {
            next = inbox.next() => next?,
            _ = shared.stop.cancelled() => return Ok(()),
        };
        let Some(request) = next else {
            return Ok(());
        };
        let shared_for_task = shared.clone();
        // Password derivation is deliberately slow; keep it off the reactor.
        let (returned, outcome) = tokio::task::spawn_blocking(move || {
            let outcome = handle(&shared_for_task, &mut session, request.body);
            (session, outcome)
        })
        .await
        .map_err(std::io::Error::other)?;
        session = returned;
        *anchor = anchor.or(session.anchor);
        // Any lock or unlock during this request cancels older sends, and a
        // locked main vault locks every environment (ENV-024).
        {
            let vault = shared.vault();
            if vault.is_locked() && shared.environments.any() {
                shared.environments.lock_all();
            }
            let _pairing = shared.pairing();
            shared.in_flight(shared.epoch(vault.generation()));
        }
        let body = match outcome {
            Ok(Outcome::Reply(reply)) => reply,
            Ok(Outcome::Send(out)) if out.stream => {
                if relay(shared, *out, request.id, &mut writer, &mut inbox).await? {
                    continue;
                }
                return Ok(());
            }
            Ok(Outcome::Send(out)) => send(shared, *out).await.unwrap_or_else(Reply::Error),
            Ok(Outcome::Environment(job)) => environments::unlock(shared, *job)
                .await
                .unwrap_or_else(Reply::Error),
            Ok(Outcome::Vouch(id)) => environments::vouch(shared, id)
                .await
                .unwrap_or_else(Reply::Error),
            Ok(Outcome::Forward(job)) => {
                if environments::forward(shared, *job, request.id, &mut writer, &mut inbox).await? {
                    continue;
                }
                return Ok(());
            }
            Ok(Outcome::Socket(out)) => {
                // The session is the rest of this connection.
                socket::tunnel(shared, *out, request.id, &mut writer, &mut inbox).await?;
                return Ok(());
            }
            Err(error) => {
                tracing::info!(
                    error = &error as &dyn std::error::Error,
                    "vault broker refused a request"
                );
                Reply::Error(error)
            }
        };
        write(&mut writer, request.id, body).await?;
    }
}

/// Serve the broker for one profile until a user Shutdown. Holds an exclusive
/// lock so a profile has at most one broker. Environments are started as
/// child processes of this executable ([`ProcessLauncher`]).
pub async fn serve(root: &Path) -> std::io::Result<()> {
    serve_with(root, Box::new(ProcessLauncher)).await
}

/// [`serve`], starting environments' brokers with `launcher`.
pub async fn serve_with(root: &Path, launcher: Box<dyn Launcher>) -> std::io::Result<()> {
    let (lock, listener, shared) = bind_with(root, false, launcher)?;
    let idle = tokio::spawn(environments::lock_idle(Arc::downgrade(&shared)));
    let served = accept(&shared, listener, root, lock).await;
    idle.abort();
    shared.vault().lock();
    shared.environments.lock_all();
    served
}

fn bind(
    root: &Path,
    sealed: bool,
) -> std::io::Result<(std::fs::File, tokio::net::UnixListener, Arc<Shared>)> {
    bind_with(root, sealed, Box::new(ProcessLauncher))
}

/// Take the profile's broker lock and bind its socket.
fn bind_with(
    root: &Path,
    sealed: bool,
    launcher: Box<dyn Launcher>,
) -> std::io::Result<(std::fs::File, tokio::net::UnixListener, Arc<Shared>)> {
    use std::os::unix::fs::PermissionsExt;
    // An environment's directory is served only by its own sealed broker,
    // which the main broker starts with its key.
    if !sealed && root.join(ENVIRONMENT_MARKER).exists() {
        return Err(std::io::Error::other(
            "this data directory belongs to a sealed environment; unlock it with `agent206 environments unlock`",
        ));
    }
    let path = crate::socket_path(root);
    validate_socket_path(&path)?;
    let dir = root.join("vault");
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("broker.lock"))?;
    fs2::FileExt::try_lock_exclusive(&lock)
        .map_err(|_| std::io::Error::other("a vault broker already serves this profile"))?;
    if path.exists() {
        std::fs::remove_file(&path)?;
    }
    let listener = tokio::net::UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let shared = Arc::new(Shared {
        root: root.to_owned(),
        sealed,
        environments: environments::Environments::new(launcher),
        identity: a206_vault_channel::Identity::generate().map_err(std::io::Error::other)?,
        vault: Mutex::new(Vault::locked(crate::vault_path(root))),
        throttle: AuthThrottle::default(),
        stop: CancellationToken::new(),
        http: http_client().build().map_err(std::io::Error::other)?,
        direct: http_client()
            .no_proxy()
            .build()
            .map_err(std::io::Error::other)?,
        open_http: open_client().build().map_err(std::io::Error::other)?,
        open_direct: open_client()
            .no_proxy()
            .build()
            .map_err(std::io::Error::other)?,
        in_flight: Mutex::new((0, CancellationToken::new())),
        pairing: Mutex::new(None),
        serials: std::sync::atomic::AtomicU64::new(0),
        revocations: std::sync::atomic::AtomicU64::new(0),
        withdrawn: Mutex::default(),
        vouch: Mutex::default(),
        relay: std::sync::OnceLock::new(),
    });
    Ok((lock, listener, shared))
}

/// Accept connections until the broker stops, then clean up its socket.
async fn accept(
    shared: &Arc<Shared>,
    listener: tokio::net::UnixListener,
    root: &Path,
    lock: std::fs::File,
) -> std::io::Result<()> {
    let path = crate::socket_path(root);
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                connections.spawn(connection(shared.clone(), stream));
            }
            _ = shared.stop.cancelled() => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
    drop(listener);
    if let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // A stale socket is replaced on the next start; shutdown still completes.
        let error: &(dyn std::error::Error + 'static) = &error;
        tracing::warn!(error, "could not remove the broker socket");
    }
    let drained = tokio::time::timeout(Duration::from_secs(2), async {
        while connections.join_next().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        tracing::debug!("aborting broker connections that outlived shutdown");
    }
    connections.abort_all();
    drop(lock);
    Ok(())
}

fn validate_socket_path(path: &Path) -> std::io::Result<()> {
    nix::sys::socket::UnixAddr::new(path)
        .map(|_| ())
        .map_err(|error| {
            if error == nix::errno::Errno::ENAMETOOLONG {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Unix socket path is too long; shorten the profile's --data-dir path",
                )
            } else {
                error.into()
            }
        })
}

/// Whether a presented key equals the stored one. Both are hashed first and
/// the digests compared, so response timing reveals nothing about which
/// bytes of the stored value a guess got right.
fn inbound_matches(stored: &str, presented: &str) -> bool {
    use sha2::{Digest, Sha256};
    Sha256::digest(stored.as_bytes()) == Sha256::digest(presented.as_bytes())
}

#[cfg(test)]
mod redact_tests {
    use super::*;

    /// A relayed reply never carries the key, however upstream splits it.
    #[test]
    fn a_secret_is_redacted_across_any_split() {
        let secret = b"sk-123456";
        let body = b"a sk-123456 b sk-12345 c sk-123456";
        let want = b"a [redacted] b sk-12345 c [redacted]".to_vec();
        for split in 0..body.len() {
            for second in split..body.len() {
                let mut redactor = Redactor::new(Zeroizing::new(secret.to_vec()));
                let mut out = redactor.feed(&body[..split]);
                out.extend(redactor.feed(&body[split..second]));
                out.extend(redactor.feed(&body[second..]));
                out.extend(redactor.finish());
                assert_eq!(out, want, "split at {split} and {second}");
            }
        }
        let mut redactor = Redactor::new(Zeroizing::new(secret.to_vec()));
        assert_eq!(redactor.whole(body), want);
        // Nothing is held back that could not begin the secret.
        let mut redactor = Redactor::new(Zeroizing::new(secret.to_vec()));
        assert_eq!(redactor.feed(b"data: {}\n\n"), b"data: {}\n\n");
        assert_eq!(redactor.feed(b"x sk-1"), b"x ");
        assert_eq!(redactor.finish(), b"sk-1");
    }

    /// The key is removed as JSON escapes it too, and a key JSON would
    /// write some other way is not relayed.
    #[test]
    fn escaped_echoes_are_redacted_and_unsafe_keys_refused() {
        let secret = b"abc/def/ghi/jkl/mno";
        let mut redactor = Redactor::new(Zeroizing::new(secret.to_vec()));
        assert_eq!(
            redactor.whole(br#"{"k":"abc\/def\/ghi\/jkl\/mno","r":"abc/def/ghi/jkl/mno"}"#),
            br#"{"k":"[redacted]","r":"[redacted]"}"#.to_vec()
        );
        assert!(relayable(secret));
        assert!(!relayable(b"short"));
        assert!(!relayable(b"0123456789abcdef\""));
        assert!(!relayable("0123456789abcdefé".as_bytes()));
        assert!(!relayable(b"0123456789abcdef\n"));
    }
}

#[cfg(test)]
mod socket_path_tests {
    use super::*;

    #[test]
    fn socket_path_validation_matches_the_platform_boundary() {
        let invalid_len = (1..=4096)
            .find(|len| {
                nix::sys::socket::UnixAddr::new(Path::new(&format!("/{}", "s".repeat(*len))))
                    .is_err()
            })
            .expect("Unix socket paths have a finite platform limit");
        let valid = Path::new(&format!("/{}", "s".repeat(invalid_len - 1))).to_path_buf();
        let too_long = Path::new(&format!("/{}", "s".repeat(invalid_len))).to_path_buf();

        assert!(validate_socket_path(&valid).is_ok());
        let error = validate_socket_path(&too_long).unwrap_err();
        assert!(error.to_string().contains("shorten the profile"));
    }
}
