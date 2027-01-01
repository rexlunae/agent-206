//! A made-up vault that answers like the broker does, as far as the window
//! can tell.
use super::name;
use a206_core::{ErrorKind, ErrorReport, Id};
use a206_runtime::environments::{
    Answer, Ask, COLORS, EnvironmentDraft, EnvironmentRecord, EnvironmentState, ICONS,
};
use a206_runtime::vault::own::{self, Lease, LeaseState, LeaseTerms, Part};
use a206_vault_channel::{
    AccessPolicy, AgentEntry, AgentLevel, AgentList, CREDENTIALS_SCHEMA_VERSION, Code,
    CredentialKind, CredentialMeta, CredentialOrigin, CredentialPage, Failure, ImportApplied,
    ImportReview, Reply, Request, Secret, Status,
};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

pub type SharedVault = Rc<RefCell<SampleVault>>;

struct Held {
    meta: CredentialMeta,
    origin: CredentialOrigin,
    agents: AgentList,
}

pub struct SampleVault {
    pub status: Status,
    pub password: String,
    /// The value of whatever is revealed.
    pub value: String,
    /// The code the user's app shows now. Each works once.
    pub code: String,
    /// The code is used up.
    pub used: bool,
    held: BTreeMap<String, Held>,
    /// The enrollment that waits for a code.
    enrolling: bool,
    reviewed: Option<ImportReview>,
    /// The requests taken since a test last looked, without the reads.
    pub taken: Vec<Request>,
    /// The environments whose keys it holds.
    pub environments: Vec<EnvironmentState>,
    /// What was asked about them, without the reads.
    pub asked: Vec<Ask>,
    /// The environments a window was opened of.
    pub opened: Vec<Id>,
    /// What agents lent each other.
    pub leases: Vec<Lease>,
    /// What only the user's own programs ask, without the reads.
    pub owned: Vec<own::Ask>,
    /// Refuse the next change with this.
    pub refuses: Option<Failure>,
    /// Ask who the user is for every change, and not once for two minutes,
    /// so that a test sees each being confirmed.
    pub once: bool,
}

fn failure(code: Code, kind: ErrorKind, text: &str) -> Failure {
    Failure {
        code,
        report: ErrorReport::new(kind, text),
    }
}

fn meta(label: &str, kind: CredentialKind, policy: AccessPolicy, to: &[&str]) -> CredentialMeta {
    CredentialMeta {
        label: label.to_owned(),
        kind,
        policy,
        description: None,
        disabled: false,
        destinations: to.iter().map(|to| (*to).to_owned()).collect(),
    }
}

/// An environment that looks like `(name, icon, color)`, and locks in
/// `locks_in` seconds if it is unlocked.
fn environment((name, icon, color): (&str, &str, &str), locks_in: Option<u32>) -> EnvironmentState {
    EnvironmentState {
        record: EnvironmentRecord {
            id: super::id(),
            draft: EnvironmentDraft::new(name, icon, color),
            created: 0,
        },
        unlocked: locks_in.is_some(),
        locks_in,
    }
}

impl SampleVault {
    /// An unlocked vault with a few credentials.
    pub fn new(agent: &str) -> Self {
        let holds = |level| {
            let entry = AgentEntry {
                level,
                disabled: None,
            };
            AgentList::from([(agent.to_owned(), entry)])
        };
        let key = CredentialKind::ApiKey;
        let skills = AccessPolicy::SkillOnly(vec!["release-notes".to_owned()]);
        let mut off = meta(
            "Old billing login",
            CredentialKind::UsernamePassword,
            AccessPolicy::WithAuth,
            &[],
        );
        off.disabled = true;
        // The keys of the sample's provider and search service.
        let used = |name: &'static str, label: &str, to: &str| {
            let meta = meta(label, key, AccessPolicy::Always, &[to]);
            (name, meta, CredentialOrigin::default(), AgentList::new())
        };
        let held = [
            used(
                "work-account",
                "Work account key",
                "https://models.example.com",
            ),
            used("search-key", "Search key", "https://api.search.brave.com"),
            used("telegram-bot", "Telegram bot", "https://api.telegram.org"),
            used("matrix-bot", "Matrix bot", "https://matrix.example.org"),
            used("release-hook", "Release hook", "https://hooks.example.com"),
            used(
                "outside-tools",
                "Other programs",
                "https://workstation.local:11500",
            ),
            (
                "openrouter-key",
                meta(
                    "OpenRouter key",
                    key,
                    AccessPolicy::Always,
                    &["https://openrouter.ai"],
                ),
                CredentialOrigin::default(),
                AgentList::new(),
            ),
            (
                "github-token",
                meta(
                    "GitHub token",
                    CredentialKind::Token,
                    AccessPolicy::WithApproval,
                    &["https://api.github.com", "https://github.com"],
                ),
                CredentialOrigin::default(),
                holds(AgentLevel::Lend),
            ),
            (
                "deploy-key",
                meta(
                    "Deploy key",
                    CredentialKind::SshKey,
                    AccessPolicy::Always,
                    &["ssh://git.example.com:22"],
                ),
                CredentialOrigin::default(),
                AgentList::new(),
            ),
            (
                "tracker-token",
                meta(
                    "Tracker token",
                    CredentialKind::Token,
                    skills,
                    &["https://mcp.example.com"],
                ),
                CredentialOrigin {
                    owner: Some(agent.to_owned()),
                    stored_by: None,
                },
                holds(AgentLevel::Use),
            ),
            (
                "billing-login",
                off,
                CredentialOrigin::default(),
                AgentList::new(),
            ),
        ];
        Self {
            status: Status {
                exists: true,
                unlocked: true,
                totp_enrolled: Some(true),
                agent_access: Some(true),
                step_up_active: false,
                gateway_paired: Some(true),
            },
            password: name("password"),
            value: name("value"),
            code: name("code"),
            used: false,
            held: held
                .into_iter()
                .map(|(name, meta, origin, agents)| {
                    let held = Held {
                        meta,
                        origin,
                        agents,
                    };
                    (name.to_owned(), held)
                })
                .collect(),
            enrolling: false,
            reviewed: None,
            taken: vec![],
            environments: vec![
                environment(("Research", ICONS[4].0, COLORS[0].0), Some(540)),
                environment(("Side project", ICONS[2].0, COLORS[1].0), None),
            ],
            asked: vec![],
            opened: vec![],
            leases: vec![],
            owned: vec![],
            refuses: None,
            once: false,
        }
    }

    /// Have agent `lender` lend the GitHub token to agent `recipient` for
    /// `ticket`: once live, and once waiting for the user.
    pub fn lend(mut self, lender: &str, recipient: &str, ticket: Id, now: u64) -> Self {
        let lease =
            |credential: &str, to: &str, hours: u64, max_uses, business_case: &str, state| Lease {
                id: super::id(),
                lender: lender.to_owned(),
                terms: LeaseTerms {
                    credential: credential.to_owned(),
                    recipient: recipient.to_owned(),
                    ticket,
                    destinations: vec![to.to_owned()],
                    expires_at: now + hours * 60 * super::MINUTE + 30,
                    max_uses,
                    business_case: business_case.to_owned(),
                },
                made_at: now - 20 * super::MINUTE,
                uses: 0,
                spent_at: None,
                state,
            };
        self.leases = vec![
            lease(
                "github-token",
                "https://api.github.com",
                4,
                Some(5),
                "The ticket asks to publish the release notes with the build.",
                LeaseState::Pending,
            ),
            lease(
                "deploy-key",
                "ssh://git.example.com:22",
                26,
                None,
                "Pushes the signed build to the release server.",
                LeaseState::Live,
            ),
        ];
        self
    }

    /// Answer what only the user's own programs ask.
    pub fn own(&mut self, ask: own::Ask) -> Result<own::Answer, Failure> {
        let missing = || failure(Code::Other, ErrorKind::NotFound, "no such lease");
        if ask == own::Ask::Leases {
            return Ok(own::Answer::Leases(self.leases.clone()));
        }
        self.may(!matches!(
            ask,
            own::Ask::Revoke(_) | own::Ask::Decide { approve: false, .. }
        ))?;
        self.owned.push(ask.clone());
        let at = crate::ui::now();
        let mut set = |id, state| {
            let lease = self.leases.iter_mut().find(|lease| lease.id == id);
            lease.ok_or_else(missing)?.state = state;
            Ok(own::Answer::Done)
        };
        match ask {
            own::Ask::Leases => Ok(own::Answer::Done),
            own::Ask::Decide { lease, approve } => set(
                lease,
                match approve {
                    true => LeaseState::Live,
                    false => LeaseState::Refused { at },
                },
            ),
            own::Ask::Revoke(id) => set(
                id,
                LeaseState::Revoked {
                    by: own::LeaseEnd::User,
                    at,
                },
            ),
            own::Ask::Give { credential, owner } => {
                self.held(&credential)?.origin.owner = owner;
                Ok(own::Answer::Done)
            }
            own::Ask::Reveal(credential) => {
                let part = |label: &str, value| Part {
                    label: label.to_owned(),
                    secret: Secret::new(value),
                };
                let secret = self.value.clone();
                let login = self.held(&credential)?.meta.kind == CredentialKind::UsernamePassword;
                Ok(own::Answer::Value(match login {
                    true => vec![part("Username", name("me")), part("Password", secret)],
                    false => vec![part("Value", secret)],
                }))
            }
        }
    }

    pub fn lock(&mut self) {
        self.status.unlocked = false;
        self.status.totp_enrolled = None;
        self.status.agent_access = None;
        self.status.gateway_paired = None;
        self.status.step_up_active = false;
    }

    /// What the vault says of the credential `name`.
    #[cfg(test)]
    pub fn meta(&self, name: &str) -> Option<&CredentialMeta> {
        self.held.get(name).map(|held| &held.meta)
    }

    /// Take on `meta` as `name`, as if it was added from the command line.
    #[cfg(test)]
    pub fn hold(&mut self, name: &str, meta: CredentialMeta) {
        let held = Held {
            meta,
            origin: CredentialOrigin::default(),
            agents: AgentList::default(),
        };
        self.held.insert(name.to_owned(), held);
    }

    #[cfg(test)]
    pub fn holders(&self, name: &str) -> Option<&AgentList> {
        self.held.get(name).map(|held| &held.agents)
    }

    fn check_password(&self, password: Option<&Secret>) -> Result<(), Failure> {
        let right = password.is_some_and(|given| given.expose() == self.password);
        right.then_some(()).ok_or_else(|| {
            failure(
                Code::AuthenticationFailed,
                ErrorKind::PermissionDenied,
                "wrong password",
            )
        })
    }

    fn check_code(&mut self, code: Option<&Secret>) -> Result<(), Failure> {
        let kind = ErrorKind::PermissionDenied;
        let Some(code) = code else {
            return Err(failure(Code::TotpRequired, kind, "a code is needed"));
        };
        if code.expose() != self.code {
            return Err(failure(Code::AuthenticationFailed, kind, "wrong code"));
        }
        if std::mem::replace(&mut self.used, true) {
            return Err(failure(Code::TotpReplayed, kind, "the code was used"));
        }
        Ok(())
    }

    fn unlocked(&mut self) {
        self.status.exists = true;
        self.status.unlocked = true;
        self.status.step_up_active = true;
        self.status.agent_access = Some(false);
        self.status.gateway_paired = Some(false);
    }

    fn held(&mut self, name: &str) -> Result<&mut Held, Failure> {
        let missing = || failure(Code::Other, ErrorKind::NotFound, "no such credential");
        self.held.get_mut(name).ok_or_else(missing)
    }

    /// Answer `request` as the broker would.
    pub fn answer(&mut self, request: Request) -> Result<Reply, Failure> {
        // Whether the vault has two-factor, which it says only once unlocked.
        let two_factor = !self.code.is_empty();
        match request {
            Request::CredentialPage { .. } => {
                let mut entries = vec![];
                let mut origins = vec![];
                for (name, held) in &self.held {
                    entries.push((name.clone(), held.meta.clone()));
                    origins.push(held.origin.clone());
                }
                return Ok(Reply::CredentialPage(CredentialPage {
                    version: CREDENTIALS_SCHEMA_VERSION,
                    total: entries.len(),
                    entries,
                    next: None,
                    legacy_count: 1,
                    origins,
                }));
            }
            Request::Status => return Ok(Reply::Status(self.status.clone())),
            Request::AgentList { name } => {
                let agents = self.held(&name)?.agents.clone();
                return Ok(Reply::AgentList {
                    incarnation: Some(name),
                    agents,
                });
            }
            Request::StepUp { password, totp } => {
                if two_factor {
                    self.check_code(totp.as_ref())?;
                } else {
                    self.check_password(password.as_ref())?;
                }
                self.status.step_up_active = true;
                return Ok(Reply::Ok);
            }
            Request::Unlock {
                password,
                totp,
                create,
            } => {
                if create {
                    self.password = password.expose().to_owned();
                    self.code.clear();
                    self.held.clear();
                } else {
                    self.check_password(Some(&password))?;
                    if two_factor {
                        self.check_code(totp.as_ref())?;
                    }
                }
                self.unlocked();
                self.status.totp_enrolled = Some(!self.code.is_empty());
                return Ok(Reply::Ok);
            }
            Request::ReviewVaultImport { version, source } => {
                let review = ImportReview {
                    version,
                    id: super::id(),
                    source,
                    bytes: 1,
                    sha256: [0; 32],
                };
                self.reviewed = Some(review.clone());
                return Ok(Reply::VaultImportReview(review));
            }
            Request::ApplyVaultImport { password, totp, .. } => {
                self.check_password(Some(&password))?;
                if two_factor {
                    self.check_code(totp.as_ref())?;
                }
                let gone = failure(
                    Code::ImportReviewUnavailable,
                    ErrorKind::Conflict,
                    "nothing was reviewed",
                );
                let review = self.reviewed.take().ok_or(gone)?;
                self.unlocked();
                self.status.totp_enrolled = Some(two_factor);
                return Ok(Reply::VaultImportApplied(ImportApplied {
                    version: review.version,
                    review,
                    receipt: None,
                    receipt_error: None,
                }));
            }
            Request::RemoveTotp { password, code } => {
                self.check_password(Some(&password))?;
                self.check_code(Some(&code))?;
                self.code.clear();
                self.status.totp_enrolled = Some(false);
                return Ok(Reply::Ok);
            }
            _ => {}
        }
        self.change(request)
    }

    /// Whether something can be changed now, which it `confirms` who the user
    /// is for.
    fn may(&mut self, confirms: bool) -> Result<(), Failure> {
        let confirmed = self.status.step_up_active;
        if confirms && self.once {
            self.status.step_up_active = false;
        }
        if confirms && !confirmed {
            return Err(failure(
                Code::StepUpRequired,
                ErrorKind::PermissionDenied,
                "confirm it is you",
            ));
        }
        self.refuses.take().map_or(Ok(()), Err)
    }

    fn environment(&mut self, id: Id) -> Result<&mut EnvironmentState, Failure> {
        let missing = || failure(Code::Other, ErrorKind::NotFound, "no such environment");
        let mut all = self.environments.iter_mut();
        all.find(|known| known.record.id == id).ok_or_else(missing)
    }

    /// Answer what is asked about the environments.
    pub fn environments(&mut self, ask: Ask) -> Result<Answer, Failure> {
        if ask == Ask::List {
            return Ok(Answer::Listed(self.environments.clone()));
        }
        self.may(matches!(
            ask,
            Ask::Create(_) | Ask::Delete(_) | Ask::Unlock(_)
        ))?;
        self.asked.push(ask.clone());
        let period = |draft: &EnvironmentDraft| Some(u32::from(draft.lock_minutes) * 60);
        match ask {
            Ask::List => {}
            Ask::Create(draft) => {
                let record = EnvironmentRecord {
                    id: super::id(),
                    draft,
                    created: 0,
                };
                self.environments.push(EnvironmentState {
                    record: record.clone(),
                    unlocked: false,
                    locks_in: None,
                });
                return Ok(Answer::Kept(record));
            }
            Ask::Change(id, draft) => {
                let known = self.environment(id)?;
                known.record.draft = draft;
                return Ok(Answer::Kept(known.record.clone()));
            }
            Ask::Delete(id) => self.environments.retain(|known| known.record.id != id),
            Ask::Unlock(id) | Ask::Input(id) => {
                let known = self.environment(id)?;
                known.unlocked = true;
                known.locks_in = period(&known.record.draft);
            }
            Ask::Lock(id) => {
                let known = self.environment(id)?;
                (known.unlocked, known.locks_in) = (false, None);
            }
            Ask::LockAll => {
                for known in &mut self.environments {
                    (known.unlocked, known.locks_in) = (false, None);
                }
            }
        }
        Ok(Answer::Done)
    }

    /// Take a request that changes something, if it is known who the user is.
    fn change(&mut self, request: Request) -> Result<Reply, Failure> {
        let confirms = !matches!(
            request,
            Request::Lock
                | Request::ConfirmTotp { .. }
                | Request::CancelTotp
                | Request::CancelVaultImport { .. }
        );
        self.may(confirms)?;
        match &request {
            Request::Lock => self.lock(),
            Request::PairGateway => self.status.gateway_paired = Some(true),
            Request::SetAgentAccess { enabled } => self.status.agent_access = Some(*enabled),
            Request::SetCredentialDisabled { name, disabled } => {
                self.held(name)?.meta.disabled = *disabled;
            }
            Request::SetCredentialDestinations { name, destinations } => {
                self.held(name)?.meta.destinations = destinations.clone();
            }
            Request::SetCredentialPolicy { name, policy } => {
                self.held(name)?.meta.policy = policy.clone();
            }
            Request::SetAgentList { name, agents, .. } => {
                self.held(name)?.agents = agents.clone();
            }
            Request::DeleteCredential { name } => {
                self.held.remove(name);
            }
            Request::AddApiKey {
                name,
                label,
                destinations,
                ..
            } => {
                let to: Vec<&str> = destinations.iter().map(String::as_str).collect();
                let held = Held {
                    meta: meta(
                        label,
                        CredentialKind::ApiKey,
                        AccessPolicy::WithApproval,
                        &to,
                    ),
                    origin: CredentialOrigin::default(),
                    agents: AgentList::new(),
                };
                self.held.insert(name.clone(), held);
            }
            Request::BeginTotp { account } => {
                self.enrolling = true;
                self.code = name("code");
                self.used = false;
                let key = super::id().simple().to_string().to_uppercase();
                let url = format!("otpauth://totp/Agent%20206:{account}?secret={key}");
                self.taken.push(request);
                return Ok(Reply::TotpEnrollment {
                    otpauth_url: Secret::new(url),
                    manual_key: Secret::new(key),
                    expires_at: 0,
                });
            }
            Request::ConfirmTotp { code } => {
                let code = Secret::new(code.expose().to_owned());
                self.check_code(Some(&code))?;
                self.enrolling = false;
                self.status.totp_enrolled = Some(true);
            }
            Request::CancelTotp => {
                if std::mem::take(&mut self.enrolling) {
                    self.code.clear();
                }
            }
            Request::CancelVaultImport { .. } => self.reviewed = None,
            _ => {
                return Err(failure(
                    Code::Other,
                    ErrorKind::Unavailable,
                    "the sample vault does not do this",
                ));
            }
        }
        self.taken.push(request);
        Ok(Reply::Ok)
    }
}
