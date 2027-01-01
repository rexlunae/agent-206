//! The vault of the window's gateway: what its broker reports, and the
//! changes the user asks of it.
//!
//! The broker belongs to this computer and answers the window over a
//! connection of its own, never through the gateway: passwords and keys go
//! straight to it. Confirming who the user is lasts for that connection, so
//! everything the window does shares one.
mod access;
mod confirm;
mod credential;
pub mod import;
mod key;
pub mod leases;
pub mod page;
pub mod pair;
pub mod pick;
mod rules;
mod secret;
pub mod setup;
pub mod unlock;

pub use secret::{Kind, SecretLine};

use crate::forms::Form;
use crate::gateway::{Failure as Refused, Gateway};
use a206_core::{ErrorReport, Id};
use a206_runtime::environments::{self, EnvironmentState};
use a206_runtime::vault::own::{self, Lease};
use a206_runtime::vault::panel::{Session, stopped};
use a206_vault_channel::panel::unexpected;
use a206_vault_channel::{
    CREDENTIALS_SCHEMA_VERSION, Code, CredentialMeta, CredentialOrigin, Failure,
    MAX_CREDENTIAL_PAGE, Reply, Request, Secret, Status,
};
use gpui_kit::component::WindowExt;
use gpui_kit::{App, AsyncWindowContext, Context, Entity, Task, WeakEntity, Window};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Where the vault of a gateway is.
#[derive(Clone)]
pub enum Place {
    /// On this computer.
    Here(Broker),
    /// On the gateway's computer, where this window cannot reach it.
    There,
    /// No gateway is set up.
    Nowhere,
}

/// The program that holds the vault.
#[derive(Clone)]
pub enum Broker {
    Real {
        root: PathBuf,
        session: Session,
        /// The environment whose vault it holds, if it holds one's.
        sealed: Option<Sealed>,
    },
    #[cfg(any(test, feature = "preview"))]
    Sample(crate::sample::SharedVault),
}

/// The environment an environment's own vault belongs to, and the main vault,
/// which alone knows its user: its password is a key they never see.
#[derive(Clone)]
pub struct Sealed {
    pub main: Session,
    pub id: Id,
}

impl Broker {
    /// The broker of the profile at `root`.
    pub fn open(root: PathBuf) -> Self {
        let session = Session::open(root.clone());
        Self::Real {
            root,
            session,
            sealed: None,
        }
    }

    /// The broker of the unlocked environment `id`, whose key this one
    /// holds.
    pub fn sealed(&self, id: Id) -> Option<Self> {
        match self {
            Self::Real { root, session, .. } => {
                let (root, main) = (environments::root(root, id), session.clone());
                Some(Self::Real {
                    session: Session::open(root.clone()),
                    root,
                    sealed: Some(Sealed { main, id }),
                })
            }
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(_) => None,
        }
    }

    /// The data folder of the profile it serves.
    pub fn root(&self) -> Option<&Path> {
        match self {
            Self::Real { root, .. } => Some(root),
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(_) => None,
        }
    }

    pub async fn call(&self, request: Request) -> Result<Reply, Failure> {
        match self {
            Self::Real { session, .. } => session.call(request).await,
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(vault) => vault.borrow_mut().answer(request),
        }
    }

    /// Prove that it is the user, with the password or a code.
    async fn step_up(&self, password: Option<Secret>, totp: Option<Secret>) -> Result<(), Failure> {
        let request = Request::StepUp { password, totp };
        let Self::Real {
            session,
            sealed: Some(Sealed { main, id }),
            ..
        } = self
        else {
            return self.call(request).await.map(drop);
        };
        main.call(request).await?;
        main.vouch(*id, session).await
    }

    /// Ask the main vault about its environments.
    pub async fn environments(
        &self,
        ask: environments::Ask,
    ) -> Result<environments::Answer, Failure> {
        match self {
            Self::Real { session, .. } => session.environments(ask).await,
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(vault) => vault.borrow_mut().environments(ask),
        }
    }

    /// Ask what only the user's own programs may.
    async fn own(&self, ask: own::Ask) -> Result<own::Answer, Failure> {
        match self {
            Self::Real { session, .. } => session.own(ask).await,
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(vault) => vault.borrow_mut().own(ask),
        }
    }

    /// Open the window of environment `id` (ENV-030).
    pub async fn open_window(&self, id: Id) -> Result<(), environments::OpenError> {
        match self {
            Self::Real { root, .. } => {
                environments::open_window(root, id, environments::Renderer::Gpui).await
            }
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(vault) => {
                vault.borrow_mut().opened.push(id);
                Ok(())
            }
        }
    }

    /// How the vault stands. A stopped broker stays stopped.
    async fn status(&self) -> Result<Status, Failure> {
        match self {
            Self::Real {
                root,
                session,
                sealed,
            } => {
                let status = session.status_if_running().await?;
                let mut status = status.unwrap_or_else(|| stopped(root));
                if let Some(Sealed { main, .. }) = sealed {
                    // How the user confirms it is them is the main vault's.
                    let main = main.status_if_running().await?;
                    status.totp_enrolled = main.and_then(|main| main.totp_enrolled);
                }
                Ok(status)
            }
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(vault) => Ok(vault.borrow().status.clone()),
        }
    }

    /// Let the running gateway use the vault. `Ok(false)` when none runs.
    pub async fn pair(&self) -> Result<bool, Failure> {
        match self {
            Self::Real { session, .. } => session.pair_if_running().await,
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(vault) => vault
                .borrow_mut()
                .answer(Request::PairGateway)
                .map(|_| true),
        }
    }
}

/// What to ask of the vault. It may have to be asked twice, with the user
/// confirming who they are in between.
pub enum Ask {
    Request(Box<dyn Fn() -> Request>),
    Pair,
    Environments(environments::Ask),
    Own(own::Ask),
}

impl Ask {
    pub fn of(request: impl Fn() -> Request + 'static) -> Self {
        Self::Request(Box::new(request))
    }

    async fn send(&self, broker: &Broker) -> Result<Reply, Failure> {
        match self {
            Self::Request(request) => broker.call(request()).await,
            Self::Pair => broker.pair().await.map(|_| Reply::Ok),
            Self::Environments(ask) => {
                let answer = broker.environments(ask.clone()).await;
                answer.map(|_| Reply::Ok)
            }
            Self::Own(ask) => broker.own(ask.clone()).await.map(|_| Reply::Ok),
        }
    }
}

/// A stored credential, without its value: that never leaves the broker.
#[derive(Debug, Clone, PartialEq)]
pub struct Credential {
    pub name: String,
    pub meta: CredentialMeta,
    pub origin: CredentialOrigin,
}

/// Every credential of an unlocked vault, by name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Credentials {
    pub entries: Vec<Credential>,
    /// Entries of an older kind that only the command line shows.
    pub legacy: usize,
}

impl Credentials {
    pub fn get(&self, name: &str) -> Option<&Credential> {
        self.entries.iter().find(|entry| entry.name == name)
    }

    async fn read(broker: &Broker) -> Result<Self, Failure> {
        let (mut all, mut after) = (Self::default(), None);
        loop {
            let request = Request::CredentialPage {
                version: CREDENTIALS_SCHEMA_VERSION,
                after,
                limit: MAX_CREDENTIAL_PAGE,
            };
            let page = match broker.call(request).await? {
                // Each page starts after the name the one before ended on, so
                // the next one is always further on.
                Reply::CredentialPage(page) if page.valid() => page,
                _ => return Err(unexpected()),
            };
            let mut origins = page.origins.into_iter();
            for (name, meta) in page.entries {
                let origin = origins.next().unwrap_or_default();
                all.entries.push(Credential { name, meta, origin });
            }
            all.legacy = page.legacy_count;
            after = page.next;
            if after.is_none() {
                return Ok(all);
            }
        }
    }
}

/// The vault as the window last heard of it.
pub struct Vault {
    pub place: Place,
    /// Whether it is a sealed environment's own, which that one's window
    /// shows.
    pub sealed: bool,
    pub gateway: Entity<Gateway>,
    pub status: Option<Status>,
    /// Why its state could not be read.
    pub failure: Option<ErrorReport>,
    /// What it holds, while it is unlocked.
    pub credentials: Option<Rc<Credentials>>,
    /// Why what it holds could not be read.
    pub unread: Option<ErrorReport>,
    /// The environments whose keys it holds, while it is unlocked.
    pub environments: Option<Result<Rc<[EnvironmentState]>, ErrorReport>>,
    /// What agents lent each other, while it is unlocked.
    pub lent: Option<Result<Rc<[Lease]>, ErrorReport>>,
    /// Something a page asked of it is on its way.
    pub busy: bool,
    /// How often its state was asked for, and the newest answer shown.
    asked: u64,
    shown: u64,
    /// Which read of its credentials counts.
    reading: u64,
    _poll: Task<()>,
}

impl Vault {
    pub fn new(gateway: Entity<Gateway>, cx: &mut Context<Self>) -> Self {
        let (place, sealed) = {
            let gateway = gateway.read(cx);
            (gateway.vault.clone(), gateway.is_sealed())
        };
        // Other clients and the command line lock and unlock it too.
        let poll = cx.spawn(async move |this, cx| {
            while this.update(cx, Self::look).is_ok() {
                cx.background_executor().timer(environments::POLL).await;
            }
        });
        Self {
            place,
            sealed,
            gateway,
            status: None,
            failure: None,
            credentials: None,
            unread: None,
            environments: None,
            lent: None,
            busy: false,
            asked: 0,
            shown: 0,
            reading: 0,
            _poll: poll,
        }
    }

    pub fn broker(&self) -> Option<Broker> {
        match &self.place {
            Place::Here(broker) => Some(broker.clone()),
            Place::There | Place::Nowhere => None,
        }
    }

    /// What agents lent each other, as far as the vault says.
    pub fn leases(&self) -> &[Lease] {
        match &self.lent {
            Some(Ok(lent)) => lent,
            _ => &[],
        }
    }

    /// How many of those wait for the user's approval.
    pub fn waiting(&self) -> usize {
        let now = crate::ui::now();
        let leases = self.leases().iter();
        leases.filter(|lease| leases::waits(lease, now)).count()
    }

    /// What the user calls the credential `name`.
    pub fn label_of(&self, name: &str) -> String {
        let known = self.credentials.as_ref().and_then(|all| all.get(name));
        known.map_or(name, |known| &known.meta.label).to_owned()
    }

    pub fn is_unlocked(&self) -> bool {
        self.status.as_ref().is_some_and(|status| status.unlocked)
    }

    /// Whether confirming who the user is takes a code of their app.
    fn has_code(&self) -> bool {
        let status = self.status.as_ref();
        status.is_some_and(|status| status.totp_enrolled == Some(true))
    }

    /// Ask how the vault stands.
    pub fn look(&mut self, cx: &mut Context<Self>) {
        let Some(broker) = self.broker() else {
            return;
        };
        self.asked += 1;
        let ask = self.asked;
        let sealed = self.sealed;
        cx.spawn(async move |this, cx| {
            let status = broker.status().await;
            let unlocked = status.as_ref().is_ok_and(|status| status.unlocked);
            let environments = if unlocked && !sealed {
                let answer = broker.environments(environments::Ask::List).await;
                Some(answer.map_err(|failure| failure.report).and_then(listed))
            } else {
                None
            };
            let lent = if unlocked {
                let answer = broker.own(own::Ask::Leases).await;
                Some(answer.map_err(|failure| failure.report).and_then(lent))
            } else {
                None
            };
            this.update(cx, |this, cx| {
                this.take_status(ask, status, environments, lent, cx);
            })
            .ok();
        })
        .detach();
    }

    fn take_status(
        &mut self,
        ask: u64,
        status: Result<Status, Failure>,
        environments: Option<Result<Rc<[EnvironmentState]>, ErrorReport>>,
        lent: Option<Result<Rc<[Lease]>, ErrorReport>>,
        cx: &mut Context<Self>,
    ) {
        // A newer answer is shown already.
        if ask < self.shown {
            return;
        }
        self.shown = ask;
        let (status, failure) = match status {
            Ok(status) => (Some(status), None),
            Err(failure) => (None, Some(failure.report)),
        };
        let same = self.status == status
            && self.failure == failure
            && self.environments == environments
            && self.lent == lent;
        if !same {
            self.status = status;
            self.failure = failure;
            self.environments = environments;
            self.lent = lent;
            cx.notify();
        }
        if !self.is_unlocked() {
            self.reading += 1;
            self.credentials = None;
            self.unread = None;
        } else if self.credentials.is_none() && self.unread.is_none() {
            self.read_credentials(cx);
        }
    }

    /// Read what the vault holds; what is shown stays until the answer.
    pub fn read_credentials(&mut self, cx: &mut Context<Self>) {
        let Some(broker) = self.broker().filter(|_| self.is_unlocked()) else {
            return;
        };
        self.reading += 1;
        let reading = self.reading;
        cx.spawn(async move |this, cx| {
            let read = Credentials::read(&broker).await;
            this.update(cx, |this, cx| {
                if this.reading != reading {
                    return;
                }
                match read {
                    Ok(credentials) => {
                        this.credentials = Some(Rc::new(credentials));
                        this.unread = None;
                    }
                    Err(failure) => this.unread = Some(failure.report),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Something about it changed: ask for all of it again.
    pub fn changed(&mut self, cx: &mut Context<Self>) {
        self.look(cx);
        self.read_credentials(cx);
        self.gateway.read(cx).refresh();
        cx.notify();
    }

    /// Tell in the window's banner that `doing` failed.
    pub fn tell(&self, doing: &'static str, report: ErrorReport, cx: &mut Context<Self>) {
        self.gateway.update(cx, |gateway, cx| {
            gateway.failure = Some(Refused {
                doing: doing.to_owned(),
                report,
            });
            cx.notify();
        });
    }
}

/// What the vault says its environments are.
fn listed(answer: environments::Answer) -> Result<Rc<[EnvironmentState]>, ErrorReport> {
    match answer {
        environments::Answer::Listed(all) => Ok(all.into()),
        _ => Err(unexpected().report),
    }
}

/// What the vault says agents lent each other.
fn lent(answer: own::Answer) -> Result<Rc<[Lease]>, ErrorReport> {
    match answer {
        own::Answer::Leases(all) => Ok(all.into()),
        _ => Err(unexpected().report),
    }
}

/// `ask` the vault, and ask it again each time it first wants to know that it
/// is the user: a dialog asks them. `None` when they did not confirm.
pub async fn confirmed<T>(
    vault: &WeakEntity<Vault>,
    doing: &'static str,
    ask: impl AsyncFn() -> Result<T, Failure>,
    cx: &mut AsyncWindowContext,
) -> Option<Result<T, Failure>> {
    loop {
        let answer = ask().await;
        match &answer {
            Err(failure) if failure.code == Code::StepUpRequired => {
                let vault = vault.upgrade()?;
                let confirmed = cx.update(|window, cx| confirm::open(&vault, doing, window, cx));
                confirmed.ok()?.await.ok()?;
            }
            _ => return Some(answer),
        }
    }
}

/// Ask the vault something for `view`, which shows a refusal itself; one
/// that comes after the view closed goes to the window's banner. `done` gets
/// the answer, or `None` when the user did not confirm it is them.
pub fn change<V: 'static>(
    vault: &Entity<Vault>,
    doing: &'static str,
    ask: Ask,
    window: &Window,
    cx: &mut Context<V>,
    done: impl FnOnce(&mut V, Option<Result<Reply, Failure>>, &mut Window, &mut Context<V>) + 'static,
) {
    let Some(broker) = vault.read(cx).broker() else {
        return;
    };
    send(broker, vault.downgrade(), doing, ask, window, cx, done);
}

fn send<V: 'static>(
    broker: Broker,
    vault: WeakEntity<Vault>,
    doing: &'static str,
    ask: Ask,
    window: &Window,
    cx: &mut Context<V>,
    done: impl FnOnce(&mut V, Option<Result<Reply, Failure>>, &mut Window, &mut Context<V>) + 'static,
) {
    cx.spawn_in(window, async move |view, cx| {
        let answer = confirmed(&vault, doing, || ask.send(&broker), cx).await;
        let failed = match &answer {
            Some(Err(failure)) => Some(failure.report.clone()),
            _ => None,
        };
        if let Some(report) = &failed {
            tracing::warn!(doing, error = %report, "vault request failed");
        }
        let heard = view.update_in(cx, |view, window, cx| {
            done(view, answer, window, cx);
            cx.notify();
        });
        vault
            .update(cx, |vault, cx| {
                if let (Err(_), Some(report)) = (heard, failed) {
                    vault.tell(doing, report, cx);
                }
                vault.changed(cx);
            })
            .ok();
    })
    .detach();
}

/// Ask the vault something for a page: a refusal shows in the window's
/// banner. One thing at a time.
pub fn act(vault: &Entity<Vault>, doing: &'static str, ask: Ask, window: &Window, cx: &mut App) {
    vault.update(cx, |this, cx| {
        let Some(broker) = this.broker().filter(|_| !this.busy) else {
            return;
        };
        this.busy = true;
        cx.notify();
        let me = cx.entity().downgrade();
        send(
            broker,
            me,
            doing,
            ask,
            window,
            cx,
            move |vault, answer, _, cx| {
                vault.busy = false;
                if let Some(Err(failure)) = answer {
                    vault.tell(doing, failure.report, cx);
                }
            },
        );
    });
}

/// Lock the vault.
pub fn lock(vault: &Entity<Vault>, window: &Window, cx: &mut App) {
    let ask = Ask::of(|| Request::Lock);
    act(vault, "Locking the vault", ask, window, cx);
}

/// Send what a form in a dialog asks. The dialog closes when the vault took
/// it, and `done` then gets the answer.
pub fn save<F: Form>(
    form: &mut F,
    vault: &Entity<Vault>,
    doing: &'static str,
    ask: Ask,
    window: &Window,
    cx: &mut Context<F>,
    done: impl FnOnce(&mut F, Reply, &mut Window, &mut Context<F>) + 'static,
) {
    let saving = form.saving();
    if std::mem::replace(&mut saving.busy, true) {
        return;
    }
    saving.failure = None;
    change(
        vault,
        doing,
        ask,
        window,
        cx,
        move |form, answer, window, cx| {
            form.saving().busy = false;
            match answer {
                Some(Ok(reply)) => {
                    window.close_dialog(cx);
                    done(form, reply, window, cx);
                }
                Some(Err(failure)) => form.saving().failure = Some(failure.report),
                // The user turned back: what they wrote stays.
                None => {}
            }
        },
    );
    cx.notify();
}
