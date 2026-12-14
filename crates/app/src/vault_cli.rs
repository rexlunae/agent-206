//! `agent206 vault …`: a trusted terminal surface for the vault broker. It uses
//! the same broker requests, throttling and step-up rules as the GUI.
use a206_broker::{BrokerError, Client, ClientError, Reply, Request, WireSecret, WireValue};
use a206_runtime::vault;
use a206_vault::{
    AccessPolicy, AgentEntry, AgentLevel, AgentList, CredentialKind, CredentialMeta, EntryDisabler,
};
use anyhow::{Context, Result, bail};
use clap::{Subcommand, ValueEnum};
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub enum VaultAction {
    /// Preview a whole password vault on this computer; --apply authenticates
    /// and imports the reviewed bytes without starting a gateway.
    Import {
        /// Absolute source vault file, not a directory.
        source: PathBuf,
        #[arg(long)]
        apply: bool,
    },
    /// Create a new encrypted vault and unlock it.
    Init,
    /// Show the public broker key to verify browser vault setup.
    ChannelKey,
    /// Unlock the vault in the broker (asks for an authenticator code when enrolled).
    Unlock,
    /// Lock the vault and revoke every step-up.
    Lock,
    /// Let the running gateway use credentials for this unlock (`unlock`
    /// does this automatically when the gateway is already running).
    Pair,
    /// Show whether the vault exists, is unlocked and has two-factor enrolled.
    Status,
    /// Lock the vault and stop the broker process.
    Stop,
    /// List credential names, kinds and policies (never values).
    List,
    /// Add a credential; the value is read from a hidden prompt.
    Add {
        name: String,
        #[arg(long, value_enum, default_value = "api-key")]
        kind: Kind,
        #[arg(long)]
        label: Option<String>,
        #[arg(long, value_enum, default_value = "ask")]
        policy: Policy,
        /// Skill allowed by `--policy skill` (repeatable).
        #[arg(long = "skill")]
        skills: Vec<String>,
        /// Trigger allowed by `--policy trigger` (repeatable).
        #[arg(long = "trigger")]
        triggers: Vec<String>,
        /// Exact origin the broker may send this credential to (repeatable);
        /// for an SSH key, the ssh://host[:port] servers it signs in to.
        #[arg(long = "destination")]
        destinations: Vec<String>,
        /// For `--kind ssh-key`: an OpenSSH private key file to store
        /// (decrypted with a prompted passphrase when it has one) instead of
        /// generating a new Ed25519 key.
        #[arg(long)]
        key_file: Option<std::path::PathBuf>,
    },
    /// Turn an untyped entry from an older vault into a typed credential.
    Adopt {
        name: String,
        /// Store it under a different name (required when the old name
        /// contains `:` or starts with `messenger/`).
        #[arg(long = "as")]
        rename: Option<String>,
        #[arg(long, value_enum, default_value = "api-key")]
        kind: Kind,
        #[arg(long, value_enum, default_value = "ask")]
        policy: Policy,
        #[arg(long = "skill")]
        skills: Vec<String>,
        #[arg(long = "trigger")]
        triggers: Vec<String>,
        #[arg(long = "destination")]
        destinations: Vec<String>,
    },
    /// Change who may use a credential.
    Policy {
        name: String,
        #[arg(value_enum)]
        policy: Policy,
        #[arg(long = "skill")]
        skills: Vec<String>,
        #[arg(long = "trigger")]
        triggers: Vec<String>,
    },
    /// Replace the origins the broker may send a credential to.
    Bind {
        name: String,
        destinations: Vec<String>,
    },
    Disable {
        name: String,
    },
    Enable {
        name: String,
    },
    Delete {
        name: String,
    },
    /// Allow or forbid agents to request any credential use.
    AgentAccess {
        #[arg(value_enum)]
        state: Switch,
    },
    /// Show which agents may use a credential, and at which level.
    Agents {
        name: String,
    },
    /// Put an agent on a credential's access list, change its level, enable
    /// or disable its entry, or take it off (needs step-up).
    Agent {
        name: String,
        agent: String,
        #[arg(value_enum)]
        change: AgentChange,
    },
    /// List credential leases: who lent what to whom, for which ticket,
    /// why, and whether each is live, waiting for you or ended.
    Leases {
        /// Only leases of this credential.
        #[arg(long)]
        credential: Option<String>,
        /// Only leases this agent gave or received.
        #[arg(long)]
        agent: Option<String>,
        /// Only leases for this ticket.
        #[arg(long)]
        ticket: Option<uuid::Uuid>,
    },
    /// Approve a lease waiting for you (needs step-up), refuse it, or
    /// revoke a lease at once.
    Lease {
        #[arg(value_enum)]
        decision: LeaseDecision,
        id: uuid::Uuid,
    },
    /// Show who owns a credential, or give it to an agent or back to you
    /// (needs step-up). An owning agent may use and lend it; deleting the
    /// agent disables it, and forgetting the agent gives it back to you.
    Owner {
        name: String,
        /// Give it to this agent.
        #[arg(long, conflicts_with = "user")]
        agent: Option<String>,
        /// Take it back from its owning agent.
        #[arg(long)]
        user: bool,
    },
    /// Take a deleted agent off every credential's access list (needs
    /// step-up), so an agent created with its ID starts without its access.
    /// The credentials it owned become yours, disabled.
    ForgetAgent {
        agent: String,
    },
    /// Print a credential's value after step-up authentication.
    Reveal {
        name: String,
    },
    /// Manage authenticator (TOTP) two-factor authentication.
    Totp {
        #[command(subcommand)]
        command: TotpAction,
    },
    /// Serve the vault broker for this profile.
    #[command(hide = true)]
    Broker {
        /// Serve a sealed environment's vault: its key arrives from the
        /// main broker on standard input, and the broker ends when that
        /// pipe closes.
        #[arg(long)]
        environment: bool,
    },
}

#[derive(Subcommand)]
pub enum TotpAction {
    /// Enroll an authenticator app; requires a valid code before it takes effect.
    Enroll {
        #[arg(long, default_value = "agent206")]
        account: String,
    },
    /// Remove two-factor authentication; requires a current code.
    Remove,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Kind {
    ApiKey,
    Token,
    Login,
    Passkey,
    Note,
    Other,
    /// An SSH private key (Ed25519 or ECDSA), generated unless
    /// `--key-file` names one.
    SshKey,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Policy {
    /// Agents may use it without asking (Always).
    Open,
    /// Each agent use needs approval (WithApproval).
    Ask,
    /// Each agent use needs fresh authentication (WithAuth).
    Auth,
    /// Only the listed skills (SkillOnly).
    Skill,
    /// Only the listed triggers (TriggerOnly).
    Trigger,
}

/// `vault agents` output: the credential's access list as TOML, one
/// `[agents.<id>]` table per listed agent, and an empty `agents` table when
/// none is listed.
fn agents_toml(agents: AgentList) -> Result<String> {
    #[derive(serde::Serialize)]
    struct Listing {
        agents: AgentList,
    }
    Ok(toml::to_string(&Listing { agents })?)
}

/// A change to one agent's entry on a credential's access list.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AgentChange {
    /// May use it in any of its work.
    Use,
    /// May use it only under a live lease.
    Lease,
    /// May use it and lend it.
    Lend,
    Enable,
    Disable,
    Remove,
}

/// What the user does with one lease.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LeaseDecision {
    Approve,
    Refuse,
    Revoke,
}

/// `vault leases` output: one `[[leases]]` table per lease, with its state
/// in words, and an empty `leases` array when there are none.
fn leases_toml(leases: Vec<a206_vault::Lease>, now: u64) -> Result<String> {
    #[derive(serde::Serialize)]
    struct Row {
        id: String,
        credential: String,
        lender: String,
        recipient: String,
        ticket: String,
        destinations: Vec<String>,
        expires: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        max_uses: Option<u32>,
        uses: u32,
        state: String,
        business_case: String,
    }
    #[derive(serde::Serialize)]
    struct Listing {
        leases: Vec<Row>,
    }
    let leases = leases
        .into_iter()
        .map(|lease| Row {
            id: lease.id.to_string(),
            state: lease_state(&lease, now),
            expires: i64::try_from(lease.terms.expires_at)
                .ok()
                .and_then(|s| jiff::Timestamp::from_second(s).ok())
                .map_or_else(|| lease.terms.expires_at.to_string(), |t| t.to_string()),
            credential: lease.terms.credential,
            lender: lease.lender,
            recipient: lease.terms.recipient,
            ticket: lease.terms.ticket.to_string(),
            destinations: lease.terms.destinations,
            max_uses: lease.terms.max_uses,
            uses: lease.uses,
            business_case: lease.terms.business_case,
        })
        .collect();
    Ok(toml::to_string(&Listing { leases })?)
}

fn lease_state(lease: &a206_vault::Lease, now: u64) -> String {
    use a206_vault::{LeaseEnd, LeaseState};
    match lease.state {
        LeaseState::Pending if lease.is_open(now) => "waiting for you".to_owned(),
        LeaseState::Live if lease.is_live(now) => "live".to_owned(),
        LeaseState::Pending | LeaseState::Live => {
            if now >= lease.terms.expires_at {
                "expired".to_owned()
            } else {
                "used up".to_owned()
            }
        }
        LeaseState::Refused { .. } => "refused".to_owned(),
        LeaseState::Revoked { by, .. } => match by {
            LeaseEnd::User => "revoked by you",
            LeaseEnd::Lender => "revoked by its lender",
            LeaseEnd::LendRemoved => "ended: its lender may no longer lend",
            LeaseEnd::TicketClosed => "ended: its ticket closed",
            LeaseEnd::AgentDeleted => "ended: its lender or recipient was deleted",
            LeaseEnd::Withdrawn => "ended: the gateway withdrew the lend that made it",
        }
        .to_owned(),
    }
}

/// `list` with `change` made to `agent`'s entry.
fn changed_list(mut list: AgentList, agent: &str, change: AgentChange) -> Result<AgentList> {
    let level = match change {
        AgentChange::Use => Some(AgentLevel::Use),
        AgentChange::Lease => Some(AgentLevel::Lease),
        AgentChange::Lend => Some(AgentLevel::Lend),
        _ => None,
    };
    if let Some(level) = level {
        list.entry(agent.to_owned())
            .and_modify(|entry| entry.level = level)
            .or_insert(AgentEntry {
                level,
                disabled: None,
            });
        return Ok(list);
    }
    if change == AgentChange::Remove {
        if list.remove(agent).is_none() {
            bail!("{agent} is not on the credential's access list");
        }
        return Ok(list);
    }
    let Some(entry) = list.get_mut(agent) else {
        bail!("{agent} is not on the credential's access list");
    };
    // The user's choice replaces a manager's (AUTH-098).
    entry.disabled = (change == AgentChange::Disable).then_some(EntryDisabler::User);
    Ok(list)
}

fn lease_version(client: &Client) -> Result<()> {
    if client.version() < a206_broker::LEASE_VERSION {
        bail!(
            "the running vault broker is too old for leases; run `agent206 vault stop` and unlock again"
        );
    }
    Ok(())
}

/// A credential's access list and which credential of that name it is on.
async fn agent_list(client: &mut Client, name: String) -> Result<(Option<String>, AgentList)> {
    if client.version() < a206_broker::AGENT_LIST_VERSION {
        bail!(
            "the running vault broker is too old for access lists; run `agent206 vault stop` and unlock again"
        );
    }
    match client.call(Request::AgentList { name }).await? {
        Reply::AgentList {
            incarnation,
            agents,
        } => Ok((incarnation, agents)),
        _ => bail!("unexpected broker reply"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Switch {
    On,
    Off,
}

fn policy(policy: Policy, skills: Vec<String>, triggers: Vec<String>) -> AccessPolicy {
    match policy {
        Policy::Open => AccessPolicy::Always,
        Policy::Ask => AccessPolicy::WithApproval,
        Policy::Auth => AccessPolicy::WithAuth,
        Policy::Skill => AccessPolicy::SkillOnly(skills),
        Policy::Trigger => AccessPolicy::TriggerOnly(triggers),
    }
}

/// The SSH key to store, decrypted, and its public key: read from
/// `key_file`, or a new Ed25519 key named after the credential.
fn ssh_key(
    key_file: Option<&std::path::Path>,
    name: &str,
) -> Result<(zeroize::Zeroizing<String>, String)> {
    let Some(path) = key_file else {
        return Ok(a206_vault::generate_ssh_key(name)?);
    };
    let pem = zeroize::Zeroizing::new(
        std::fs::read_to_string(path)
            .with_context(|| format!("reading the SSH key {}", path.display()))?,
    );
    match a206_vault::prepare_ssh_key(&pem, None) {
        Err(a206_vault::SshKeyError::Encrypted) => {
            let passphrase =
                zeroize::Zeroizing::new(rpassword::prompt_password("Passphrase of the SSH key: ")?);
            Ok(a206_vault::prepare_ssh_key(&pem, Some(&passphrase))?)
        }
        other => Ok(other?),
    }
}

pub(crate) fn hidden(prompt: &str) -> Result<WireSecret> {
    Ok(WireSecret::new(rpassword::prompt_password(prompt)?))
}

pub(crate) async fn connect(root: &Path) -> Result<Client> {
    Ok(vault::connect(root).await?)
}

pub(crate) async fn status(client: &mut Client) -> Result<a206_broker::BrokerStatus> {
    Ok(vault::status(client).await?)
}

/// Unlock with the password, then the authenticator code only when the
/// encrypted vault says two-factor is enrolled.
pub(crate) async fn unlock(client: &mut Client, create: bool) -> Result<()> {
    let password = hidden(if create {
        "New vault password: "
    } else {
        "Vault password: "
    })?;
    if create && hidden("Repeat password: ")?.expose() != password.expose() {
        bail!("passwords do not match");
    }
    let request = |password: &WireSecret, totp| Request::Unlock {
        password: WireSecret::new(password.expose().to_owned()),
        totp,
        create,
    };
    match client.call(request(&password, None)).await {
        Err(ClientError::Broker(BrokerError::TotpRequired)) => {
            let code = rpassword::prompt_password("Authenticator code: ")?;
            client.call(request(&password, Some(code))).await?;
        }
        result => {
            result?;
        }
    }
    Ok(())
}

/// A step-up token the main broker vouched for, for the one environment
/// broker this command talks to (`vault --environment`).
static VOUCHED: std::sync::Mutex<Option<WireSecret>> = std::sync::Mutex::new(None);

pub(crate) async fn step_up(client: &mut Client) -> Result<()> {
    let vouched = VOUCHED.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(token) = vouched {
        client.call(Request::VouchedStepUp { token }).await?;
        return Ok(());
    }
    let state = status(client).await?;
    if !state.unlocked {
        bail!("the vault is locked; run `agent206 vault unlock`");
    }
    if state.totp_enrolled != Some(true) {
        client
            .call(Request::StepUp {
                password: Some(hidden("Vault password: ")?),
                totp: None,
            })
            .await?;
        return Ok(());
    }
    loop {
        let code = rpassword::prompt_password("Authenticator code: ")?;
        match client
            .call(Request::StepUp {
                password: None,
                totp: Some(code),
            })
            .await
        {
            // Each code works once, so one just used to unlock is refused here.
            Err(ClientError::Broker(BrokerError::TotpReplayed)) => {
                eprintln!("That code was already used; enter the next one from your app.");
            }
            result => {
                result?;
                return Ok(());
            }
        }
    }
}

/// Typed credential metadata from the broker; never values.
pub(crate) async fn credentials(client: &mut Client) -> Result<Vec<(String, CredentialMeta)>> {
    let Reply::Credentials { typed, .. } = client.call(Request::Credentials).await? else {
        bail!("unexpected broker reply");
    };
    Ok(typed)
}

/// Store an API key read from a hidden prompt, which the broker sends only
/// to `destination`. Agents get it only with approval, as `vault add` does.
/// The caller steps up first.
pub(crate) async fn store_api_key(
    client: &mut Client,
    name: String,
    label: String,
    destination: String,
) -> Result<()> {
    let value = WireValue::Single(hidden("API key: ")?);
    let meta = CredentialMeta {
        label,
        kind: CredentialKind::ApiKey,
        policy: AccessPolicy::WithApproval,
        description: None,
        disabled: false,
        destinations: vec![destination],
    };
    client
        .call(Request::PutCredential {
            name,
            meta,
            value,
            replace: false,
        })
        .await?;
    Ok(())
}

pub(crate) async fn pair_if_running(client: &mut Client, root: &Path) -> Result<()> {
    if vault::gateway_running(root).await {
        // The unlock itself succeeded; a failed pairing is reported, not fatal.
        match vault::pair_gateway(client, root).await {
            Ok(()) => println!("Gateway paired with the vault"),
            Err(error) => {
                let error = anyhow::Error::from(error);
                eprintln!("Could not pair the gateway ({error:#}); run `agent206 vault pair`")
            }
        }
    } else {
        println!("After starting the gateway, run `agent206 vault pair` so it can use credentials");
    }
    Ok(())
}

fn print_value(value: &WireValue) {
    match value {
        WireValue::Single(v) => println!("{}", v.expose()),
        WireValue::UserPass { username, password } => {
            println!(
                "username\t{}\npassword\t{}",
                username.expose(),
                password.expose()
            )
        }
        WireValue::SshKeyPair {
            private_key,
            public_key,
        } => println!("{}\n{}", public_key.expose(), private_key.expose()),
        WireValue::FormFields(fields) => {
            for (k, v) in fields {
                println!("{k}\t{}", v.expose());
            }
        }
        WireValue::PaymentCard {
            cardholder,
            number,
            expiry,
            cvv,
            extra,
        } => {
            println!(
                "cardholder\t{}\nnumber\t{}\nexpiry\t{}\ncvv\t{}",
                cardholder.expose(),
                number.expose(),
                expiry.expose(),
                cvv.expose()
            );
            for (k, v) in extra {
                println!("{k}\t{}", v.expose());
            }
        }
    }
}

async fn set_disabled(client: &mut Client, name: String, disabled: bool) -> Result<()> {
    step_up(client).await?;
    client
        .call(Request::UpdateCredential {
            name,
            policy: None,
            disabled: Some(disabled),
            destinations: None,
        })
        .await?;
    println!(
        "Credential {}",
        if disabled { "disabled" } else { "enabled" }
    );
    Ok(())
}

/// Enroll an authenticator: the broker generates the seed and commits it only
/// after a code from the app matches.
pub(crate) async fn enroll_totp(client: &mut Client, account: String) -> Result<()> {
    step_up(client).await?;
    let Reply::TotpEnrollment {
        otpauth_url,
        manual_key,
        ..
    } = client.call(Request::BeginTotp { account }).await?
    else {
        bail!("unexpected broker reply");
    };
    println!("Add this account to your authenticator app.");
    println!("Setup key: {}", manual_key.expose());
    println!("Or open: {}", otpauth_url.expose());
    loop {
        let code = rpassword::prompt_password("Code from the app: ")?;
        match client.call(Request::ConfirmTotp { code }).await {
            Ok(_) => break,
            Err(ClientError::Broker(BrokerError::AuthenticationFailed)) => {
                eprintln!("That code did not match; try the next one.");
            }
            Err(error) => return Err(error.into()),
        }
    }
    println!("Two-factor authentication enrolled");
    Ok(())
}

/// Step up on the main vault and have it vouch for one step-up inside the
/// unlocked environment `name`; returns that environment's directory.
async fn vouched_environment(root: &Path, name: &str) -> Result<std::path::PathBuf> {
    let mut main = connect(root).await?;
    if main.version() < a206_broker::INACTIVITY_VERSION {
        bail!(
            "the running vault broker is too old for this; run `agent206 vault stop` and unlock again"
        );
    }
    let Reply::Environments(all) = main.call(Request::Environments).await? else {
        bail!("unexpected broker reply");
    };
    let Some(found) = all
        .into_iter()
        .find(|e| a206_vault::same_name(&e.record.draft.name, name))
    else {
        bail!("no environment is named {name}");
    };
    if !found.unlocked {
        bail!("{name} is locked; run `agent206 environments unlock {name}` first");
    }
    step_up(&mut main).await?;
    let Reply::EnvironmentVouch { token } = main
        .call(Request::VouchEnvironment {
            id: found.record.id,
        })
        .await?
    else {
        bail!("unexpected broker reply");
    };
    *VOUCHED.lock().unwrap_or_else(|e| e.into_inner()) = Some(token);
    Ok(a206_broker::environment_root(root, found.record.id))
}

pub fn run(root: &Path, environment: Option<String>, action: VaultAction) -> Result<()> {
    tokio::runtime::Runtime::new()?.block_on(async move {
        if let Some(name) = environment {
            if matches!(
                action,
                VaultAction::Broker { .. }
                    | VaultAction::Stop
                    | VaultAction::Init
                    | VaultAction::Unlock
                    | VaultAction::Import { .. }
                    | VaultAction::Pair
                    | VaultAction::ChannelKey
            ) {
                bail!(
                    "an environment's vault opens, locks and pairs only through `agent206 environments`"
                );
            }
            let inner = vouched_environment(root, &name).await?;
            // Never starts a broker there: only the main broker does.
            let Some(client) = vault::connect_running(&inner).await? else {
                bail!("{name} is locked; run `agent206 environments unlock {name}` first");
            };
            return act(&inner, client, action).await;
        }
        match action {
            VaultAction::Broker { environment: false } => return Ok(a206_broker::serve(root).await?),
            VaultAction::Broker { environment: true } => {
                return Ok(a206_broker::serve_environment(
                    root,
                    tokio::io::stdin(),
                    tokio::io::stdout(),
                )
                .await?);
            }
            // Works against a broker from any version, and never starts one.
            VaultAction::Stop => {
                match Client::shutdown(root).await {
                    // Only an absent or unbound socket means no broker.
                    Err(ClientError::Io(e))
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                        ) =>
                    {
                        println!("Vault broker is not running")
                    }
                    result => {
                        result?;
                        println!("Vault broker stopped");
                    }
                }
                return Ok(());
            }
            _ => {}
        }
        let client = connect(root).await?;
        act(root, client, action).await
    })
}

/// One vault action on `client`, the broker of `root`.
async fn act(root: &Path, mut client: Client, action: VaultAction) -> Result<()> {
    match action {
        VaultAction::Import { source, apply } => {
            import_reviewed(&mut client, root, &source, apply).await?
        }
        VaultAction::Broker { .. } | VaultAction::Stop => unreachable!(),
        VaultAction::ChannelKey => {
            if client.version() < a206_broker::SETUP_CHANNEL_VERSION {
                bail!(
                    "the running vault broker does not support encrypted web setup; run `agent206 vault stop`, then retry"
                );
            }
            let Reply::ChannelKey(key) = client.call(Request::ChannelKey).await? else {
                bail!("broker does not support encrypted browser setup; stop it and retry");
            };
            for byte in key {
                print!("{byte:02x}");
            }
            println!();
        }
        VaultAction::Init => {
            if status(&mut client).await?.exists {
                bail!("a vault already exists; use `agent206 vault unlock`");
            }
            unlock(&mut client, true).await?;
            println!("Vault created and unlocked");
            pair_if_running(&mut client, root).await?;
        }
        VaultAction::Unlock => {
            unlock(&mut client, false).await?;
            println!("Vault unlocked");
            pair_if_running(&mut client, root).await?;
        }
        VaultAction::Pair => {
            if !vault::gateway_running(root).await {
                bail!("the gateway is not running; start it with `agent206 gateway start`");
            }
            step_up(&mut client).await?;
            vault::pair_gateway(&mut client, root).await?;
            println!("Gateway paired with the vault");
        }
        VaultAction::Lock => {
            client.call(Request::Lock).await?;
            println!("Vault locked");
        }
        VaultAction::Status => {
            let s = status(&mut client).await?;
            let known = |v: Option<bool>| match v {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unknown while locked",
            };
            println!("exists\t{}", if s.exists { "yes" } else { "no" });
            println!("unlocked\t{}", if s.unlocked { "yes" } else { "no" });
            println!("two-factor\t{}", known(s.totp_enrolled));
            println!("agent access\t{}", known(s.agent_access));
        }
        VaultAction::List => match client.call(Request::Credentials).await? {
            Reply::Credentials { typed, legacy } => {
                let owners = owners(&mut client).await?;
                let stored = stored_by(&mut client).await?;
                for name in legacy {
                    println!("{name}\tuntyped (convert with `agent206 vault adopt`)");
                }
                for (name, meta) in typed {
                    let state = if meta.disabled { "\tdisabled" } else { "" };
                    let owner = owners
                        .get(&name)
                        .map(|agent| format!("\towned by {agent}"))
                        .unwrap_or_default();
                    let stored = stored
                        .get(&name)
                        .map(|agent| format!("\tstored by {agent}"))
                        .unwrap_or_default();
                    println!(
                        "{name}\t{:?}\t{:?}\t{}{state}{owner}{stored}",
                        meta.kind,
                        meta.policy,
                        meta.destinations.join(",")
                    );
                }
            }
            _ => bail!("unexpected broker reply"),
        },
        VaultAction::Owner { name, agent, user } => {
            if client.version() < a206_broker::OWNER_VERSION {
                bail!(
                    "the running vault broker is too old for this; run `agent206 vault stop` and unlock again"
                );
            }
            // Owners name only agent-owned credentials: a name it does
            // not list is the user's only if the credential exists.
            if !credentials(&mut client)
                .await?
                .iter()
                .any(|(known, _)| *known == name)
            {
                bail!("no credential is named {name}");
            }
            if agent.is_none() && !user {
                match owners(&mut client).await?.get(&name) {
                    Some(agent) => println!("{agent}"),
                    None => println!("you"),
                }
            } else {
                step_up(&mut client).await?;
                client
                    .call(Request::SetOwner {
                        name,
                        owner: agent.clone(),
                    })
                    .await?;
                match agent {
                    Some(agent) => println!("Credential given to {agent}"),
                    None => println!("Credential is yours"),
                }
            }
        }
        VaultAction::Add {
            name,
            kind,
            label,
            policy: chosen,
            skills,
            triggers,
            destinations,
            key_file,
        } => {
            if key_file.is_some() && !matches!(kind, Kind::SshKey) {
                bail!("--key-file is only for --kind ssh-key");
            }
            if credentials(&mut client)
                .await?
                .iter()
                .any(|(existing, _)| *existing == name)
            {
                bail!("{name} already exists; delete it first or use policy/bind");
            }
            step_up(&mut client).await?;
            let mut public = None;
            let (kind, value) = match kind {
                Kind::SshKey => {
                    let (private_key, public_key) = ssh_key(key_file.as_deref(), &name)?;
                    public = Some(public_key.clone());
                    (
                        CredentialKind::SshKey,
                        WireValue::SshKeyPair {
                            private_key: WireSecret::new(private_key.to_string()),
                            public_key: WireSecret::new(public_key),
                        },
                    )
                }
                Kind::Login => (
                    CredentialKind::UsernamePassword,
                    WireValue::UserPass {
                        username: hidden("Username: ")?,
                        password: hidden("Password: ")?,
                    },
                ),
                single => (
                    match single {
                        Kind::ApiKey => CredentialKind::ApiKey,
                        Kind::Token => CredentialKind::Token,
                        Kind::Passkey => CredentialKind::HttpPasskey,
                        Kind::Note => CredentialKind::SecureNote,
                        _ => CredentialKind::Other,
                    },
                    WireValue::Single(hidden("Secret value: ")?),
                ),
            };
            let meta = CredentialMeta {
                label: label.unwrap_or_else(|| name.clone()),
                kind,
                policy: policy(chosen, skills, triggers),
                description: None,
                disabled: false,
                destinations,
            };
            client
                .call(Request::PutCredential {
                    name,
                    meta,
                    value,
                    replace: false,
                })
                .await?;
            println!("Credential stored");
            if let Some(public) = public {
                println!(
                    "Add this public key to the server's authorized keys or the forge account:\n{public}"
                );
            }
        }
        VaultAction::Adopt {
            name: legacy,
            rename,
            kind,
            policy: chosen,
            skills,
            triggers,
            destinations,
        } => {
            let kind = match kind {
                Kind::ApiKey => CredentialKind::ApiKey,
                Kind::Token => CredentialKind::Token,
                Kind::Passkey => CredentialKind::HttpPasskey,
                Kind::Note => CredentialKind::SecureNote,
                Kind::Other => CredentialKind::Other,
                Kind::Login | Kind::SshKey => {
                    bail!("an untyped entry holds one value; choose a single-value kind")
                }
            };
            let name = rename.unwrap_or_else(|| legacy.clone());
            step_up(&mut client).await?;
            client
                .call(Request::AdoptLegacy {
                    legacy,
                    meta: CredentialMeta {
                        label: name.clone(),
                        kind,
                        policy: policy(chosen, skills, triggers),
                        description: None,
                        disabled: false,
                        destinations,
                    },
                    name,
                })
                .await?;
            println!("Credential converted");
        }
        VaultAction::Policy {
            name,
            policy: chosen,
            skills,
            triggers,
        } => {
            step_up(&mut client).await?;
            client
                .call(Request::UpdateCredential {
                    name,
                    policy: Some(policy(chosen, skills, triggers)),
                    disabled: None,
                    destinations: None,
                })
                .await?;
            println!("Policy updated");
        }
        VaultAction::Bind { name, destinations } => {
            step_up(&mut client).await?;
            client
                .call(Request::UpdateCredential {
                    name,
                    policy: None,
                    disabled: None,
                    destinations: Some(destinations),
                })
                .await?;
            println!("Destinations updated");
        }
        VaultAction::Disable { name } => set_disabled(&mut client, name, true).await?,
        VaultAction::Enable { name } => set_disabled(&mut client, name, false).await?,
        VaultAction::Delete { name } => {
            step_up(&mut client).await?;
            client.call(Request::DeleteCredential { name }).await?;
            println!("Credential deleted");
        }
        VaultAction::AgentAccess { state } => {
            step_up(&mut client).await?;
            client
                .call(Request::SetAgentAccess {
                    enabled: state == Switch::On,
                })
                .await?;
            println!(
                "Agent access {}",
                if state == Switch::On { "on" } else { "off" }
            );
        }
        VaultAction::Agents { name } => {
            let (_, agents) = agent_list(&mut client, name).await?;
            print!("{}", agents_toml(agents)?);
        }
        VaultAction::Agent {
            name,
            agent,
            change,
        } => {
            let (incarnation, expected) = agent_list(&mut client, name.clone()).await?;
            let agents = changed_list(expected.clone(), &agent, change)?;
            step_up(&mut client).await?;
            client
                .call(Request::SetAgentList {
                    name,
                    incarnation,
                    expected,
                    agents,
                })
                .await?;
            println!("Access list updated");
        }
        VaultAction::Leases {
            credential,
            agent,
            ticket,
        } => {
            lease_version(&client)?;
            let Reply::Leases(mut leases) = client.call(Request::Leases).await? else {
                bail!("unexpected broker reply");
            };
            leases.retain(|l| {
                credential.as_ref().is_none_or(|c| *c == l.terms.credential)
                    && agent
                        .as_ref()
                        .is_none_or(|a| *a == l.lender || *a == l.terms.recipient)
                    && ticket.is_none_or(|t| t == l.terms.ticket)
            });
            print!("{}", leases_toml(leases, a206_vault::unix_now())?);
        }
        VaultAction::Lease { decision, id } => {
            lease_version(&client)?;
            let request = match decision {
                LeaseDecision::Approve => {
                    step_up(&mut client).await?;
                    Request::DecideLease { id, approve: true }
                }
                LeaseDecision::Refuse => Request::DecideLease { id, approve: false },
                LeaseDecision::Revoke => Request::RevokeLease { id, lender: None },
            };
            client.call(request).await?;
            println!(
                "{}",
                match decision {
                    LeaseDecision::Approve => "Lease approved",
                    LeaseDecision::Refuse => "Lease refused",
                    LeaseDecision::Revoke => "Lease revoked",
                }
            );
        }
        VaultAction::ForgetAgent { agent } => {
            if client.version() < a206_broker::AGENT_USE_VERSION {
                bail!(
                    "the running vault broker is too old for this; run `agent206 vault stop` and unlock again"
                );
            }
            step_up(&mut client).await?;
            client.call(Request::ForgetAgent { agent }).await?;
            println!("Agent taken off every access list");
        }
        VaultAction::Reveal { name } => {
            step_up(&mut client).await?;
            match client.call(Request::Reveal { name }).await? {
                Reply::Value(value) => print_value(&value),
                _ => bail!("unexpected broker reply"),
            }
        }
        VaultAction::Totp { command } => match command {
            TotpAction::Enroll { account } => enroll_totp(&mut client, account).await?,
            TotpAction::Remove => {
                let password = hidden("Vault password: ")?;
                let code = rpassword::prompt_password("Authenticator code: ")?;
                client.call(Request::RemoveTotp { password, code }).await?;
                println!("Two-factor authentication removed");
            }
        },
    }
    Ok(())
}

pub(crate) async fn import_reviewed(
    client: &mut Client,
    root: &Path,
    source: &Path,
    apply: bool,
) -> Result<()> {
    if client.version() < a206_broker::REVIEWED_IMPORT_VERSION {
        bail!(
            "the running vault broker predates reviewed vault import; stop it with `agent206 vault stop` and rerun the import"
        );
    }
    let version = a206_broker::IMPORT_REVIEW_SCHEMA_VERSION;
    let Reply::VaultImportReview(review) = client
        .call(Request::ReviewVaultImport {
            version,
            source: source.to_owned(),
        })
        .await?
    else {
        bail!("vault broker did not return an import review");
    };
    if review.version != version {
        bail!("unsupported vault import review; update the vault broker before retrying");
    }
    let digest: String = review
        .sha256
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    println!(
        "Vault source: {} · {} bytes · SHA-256 {digest}",
        review.source.display(),
        review.bytes
    );
    if !apply {
        println!("Not imported. Use --apply to preview again and import after authentication.");
        return Ok(());
    }
    let password = hidden("Password of the RustyClaw vault: ")?;
    let request = |totp: Option<String>| Request::ApplyVaultImport {
        version,
        review: review.id,
        password: WireSecret::new(password.expose().to_owned()),
        totp: totp.map(WireSecret::new),
    };
    let applied = match client.call(request(None)).await {
        Err(ClientError::Broker(BrokerError::TotpRequired)) => {
            let code = rpassword::prompt_password("Authenticator code for that vault: ")?;
            client.call(request(Some(code))).await?
        }
        result => result?,
    };
    let Reply::VaultImportApplied(applied) = applied else {
        bail!("Vault import was not confirmed; check vault status before retrying");
    };
    if applied.version != version || applied.review != review {
        bail!(
            "Vault import reply did not match the reviewed source; check vault status before retrying"
        );
    }
    if let Reply::Credentials { typed, legacy } = client.call(Request::Credentials).await? {
        println!(
            "Vault imported and unlocked: {} typed credentials, {} untyped entries. It keeps its RustyClaw password and two-factor setting.",
            typed.len(),
            legacy.len()
        );
    }
    if let Some(path) = applied.receipt {
        println!("Vault import receipt: {}", path.display());
    }
    if let Some(error) = applied.receipt_error {
        return Err(anyhow::Error::new(error).context("Vault imported and unlocked, but its receipt could not be confirmed; remaining import steps were not applied"));
    }
    pair_import_if_running(client, root)
        .await
        .context("Vault imported and unlocked, but gateway pairing did not complete")
}

async fn pair_import_if_running(client: &mut Client, root: &Path) -> Result<()> {
    if vault::gateway_running(root).await {
        vault::pair_gateway(client, root).await?;
        println!("Gateway paired with the vault");
    } else {
        println!("After starting the gateway, run `agent206 vault pair` so it can use credentials");
    }
    Ok(())
}

/// Agent-owned credentials by name, with their owner; none from a broker
/// too old to have owners.
async fn owners(
    client: &mut a206_broker::Client,
) -> anyhow::Result<std::collections::BTreeMap<String, String>> {
    if client.version() < a206_broker::OWNER_VERSION {
        return Ok(Default::default());
    }
    match client.call(Request::Owners).await? {
        Reply::Owners(owners) => Ok(owners),
        _ => bail!("unexpected broker reply"),
    }
}

/// Credentials an agent stored from a value it obtained elsewhere, by
/// name, with that agent (AUTH-100); none from a broker too old to say.
async fn stored_by(
    client: &mut a206_broker::Client,
) -> anyhow::Result<std::collections::BTreeMap<String, String>> {
    if client.version() < a206_broker::STORED_BY_VERSION {
        return Ok(Default::default());
    }
    match client.call(Request::StoredBy).await? {
        Reply::StoredBy(stored) => Ok(stored),
        _ => bail!("unexpected broker reply"),
    }
}

#[cfg(test)]
mod import_tests {
    use super::*;
    use a206_protocol::{Request as Frame, Response};
    use a206_runtime::transport::{read_frame, write_frame};
    #[tokio::test]
    async fn imported_vault_pairing_failure_propagates() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("vault")).unwrap();
        let broker = tokio::net::UnixListener::bind(a206_broker::socket_path(root)).unwrap();
        let gateway = tokio::net::UnixListener::bind(root.join("gateway.sock")).unwrap();
        let broker_task = tokio::spawn(async move {
            let (mut socket, _) = broker.accept().await.unwrap();
            let greeting = read_frame::<Frame<Request>>(&mut socket)
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(greeting.body, Request::Hello { .. }));
            write_frame(
                &mut socket,
                &Response {
                    id: greeting.id,
                    body: Reply::Ok,
                },
            )
            .await
            .unwrap();
            let pairing = read_frame::<Frame<Request>>(&mut socket)
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(pairing.body, Request::PairGateway));
            write_frame(
                &mut socket,
                &Response {
                    id: pairing.id,
                    body: Reply::GatewayPairing {
                        token: WireSecret::new(uuid::Uuid::new_v4().to_string()),
                    },
                },
            )
            .await
            .unwrap();
        });
        let report = a206_core::ErrorReport::new(
            a206_core::ErrorKind::PermissionDenied,
            "test gateway refuses pairing",
        )
        .with_correlation(uuid::Uuid::new_v4());
        let sent = report.clone();
        let gateway_task = tokio::spawn(async move {
            // The first socket is the non-starting liveness probe.
            drop(gateway.accept().await.unwrap());
            let (mut socket, _) = gateway.accept().await.unwrap();
            let request = read_frame::<Frame<a206_core::Command>>(&mut socket)
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(
                request.body,
                a206_core::Command::PairBroker { .. }
            ));
            write_frame(
                &mut socket,
                &Response {
                    id: request.id,
                    body: a206_core::Reply::Error(sent),
                },
            )
            .await
            .unwrap();
        });
        let mut client = Client::connect(root, a206_broker::Role::User)
            .await
            .unwrap();
        let error = pair_import_if_running(&mut client, root).await.unwrap_err();
        let Some(vault::VaultError::PairingRefused(actual)) =
            error.downcast_ref::<vault::VaultError>()
        else {
            panic!("lost pairing failure: {error:?}")
        };
        assert_eq!(actual, &report);
        broker_task.await.unwrap();
        gateway_task.await.unwrap();
    }
}

#[cfg(test)]
mod access_list_tests {
    use super::*;

    #[test]
    fn entries_change_level_and_state_and_the_users_disable_replaces_a_managers() {
        let list = changed_list(AgentList::new(), "writer", AgentChange::Lease).unwrap();
        assert_eq!(list["writer"].level, AgentLevel::Lease);
        let mut list = changed_list(list, "writer", AgentChange::Lend).unwrap();
        assert_eq!(list["writer"].level, AgentLevel::Lend);
        list.get_mut("writer").unwrap().disabled = Some(EntryDisabler::Manager {
            agent: "lead".into(),
            reason: "Paused".into(),
        });
        let list = changed_list(list, "writer", AgentChange::Disable).unwrap();
        assert_eq!(list["writer"].disabled, Some(EntryDisabler::User));
        // Changing the level keeps the entry disabled.
        let list = changed_list(list, "writer", AgentChange::Use).unwrap();
        assert_eq!(list["writer"].disabled, Some(EntryDisabler::User));
        let list = changed_list(list, "writer", AgentChange::Enable).unwrap();
        assert_eq!(list["writer"].disabled, None);
        assert!(changed_list(list.clone(), "other", AgentChange::Enable).is_err());
        assert!(changed_list(list.clone(), "other", AgentChange::Remove).is_err());
        assert!(
            changed_list(list, "writer", AgentChange::Remove)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn the_access_list_prints_as_toml_that_reads_back() {
        let empty = agents_toml(AgentList::new()).unwrap();
        let read: toml::Table = toml::from_str(&empty).unwrap();
        assert!(read["agents"].as_table().unwrap().is_empty());
        let mut list = changed_list(AgentList::new(), "writer", AgentChange::Lend).unwrap();
        list.get_mut("writer").unwrap().disabled = Some(EntryDisabler::Manager {
            agent: "lead".into(),
            reason: "Paused".into(),
        });
        list = changed_list(list, "reader", AgentChange::Use).unwrap();
        #[derive(serde::Deserialize)]
        struct Listing {
            agents: AgentList,
        }
        let read: Listing = toml::from_str(&agents_toml(list.clone()).unwrap()).unwrap();
        assert_eq!(read.agents, list);
    }

    #[test]
    fn leases_print_as_toml_with_their_state() {
        let empty: toml::Table = toml::from_str(&leases_toml(vec![], 0).unwrap()).unwrap();
        assert!(empty["leases"].as_array().unwrap().is_empty());
        let lease = a206_vault::Lease {
            id: uuid::Uuid::new_v4(),
            lender: "lead".into(),
            terms: a206_vault::LeaseTerms {
                credential: "gh".into(),
                recipient: "writer".into(),
                ticket: uuid::Uuid::new_v4(),
                destinations: vec!["https://api.github.com".into()],
                expires_at: 2_000,
                max_uses: Some(2),
                business_case: "Open the release PR".into(),
            },
            made_at: 1_000,
            uses: 1,
            spent_at: None,
            state: a206_vault::LeaseState::Live,
        };
        let read: toml::Table =
            toml::from_str(&leases_toml(vec![lease.clone()], 1_500).unwrap()).unwrap();
        let row = read["leases"][0].as_table().unwrap();
        assert_eq!(row["id"].as_str(), Some(lease.id.to_string().as_str()));
        assert_eq!(row["state"].as_str(), Some("live"));
        assert_eq!(row["uses"].as_integer(), Some(1));
        assert_eq!(row["business_case"].as_str(), Some("Open the release PR"));
    }
}
