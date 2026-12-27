//! What this computer's profile holds about its gateways, and the checks and
//! repairs that run here. None of it goes through a gateway.
use crate::gateway::on_io;
use a206_core::doctor::{DoctorReport, Repair};
use a206_core::others::{Other, Seen};
use a206_core::{ErrorKind, ErrorReport, GatewayConnection, GatewayProbe, GatewayTarget};
use a206_runtime::connection::{self, ConnectionError};
use a206_runtime::doctor::{self, DoctorError};
use a206_runtime::error::report;
use a206_runtime::others::OtherGateways;
use std::path::PathBuf;
#[cfg(any(test, feature = "preview"))]
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

/// A gateway the profile names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    pub name: String,
    pub target: GatewayTarget,
    /// Whether windows open on it.
    pub default: bool,
}

impl Known {
    fn all(connection: &GatewayConnection) -> Vec<Self> {
        connection
            .all()
            .map(|(name, target)| Self {
                name: name.to_owned(),
                target: target.clone(),
                default: name == connection.default_name(),
            })
            .collect()
    }
}

/// Where a gateway runs, in words.
pub fn place(target: &GatewayTarget) -> String {
    match target {
        GatewayTarget::Local => "This computer".to_owned(),
        GatewayTarget::Ssh { endpoint } => endpoint.clone(),
    }
}

#[derive(Clone)]
pub enum Profile {
    Real(PathBuf),
    #[cfg(any(test, feature = "preview"))]
    Sample(SharedProfile),
}

/// The window's connections to the gateways it does not show.
static OTHERS: OtherGateways = OtherGateways::new();

fn lost() -> ErrorReport {
    ErrorReport::new(ErrorKind::Internal, "the check stopped before it answered")
}

/// Run a check that uses SSH where the window's other I/O runs.
async fn check(
    work: impl Future<Output = Result<GatewayProbe, ConnectionError>> + Send + 'static,
) -> Result<GatewayProbe, ErrorReport> {
    let checked = on_io(work).await.ok_or_else(lost)?;
    checked.map_err(|error| report(&error))
}

impl Profile {
    /// Every gateway it names, the default first; none before setup.
    pub fn gateways(&self) -> Result<Vec<Known>, ErrorReport> {
        let connection = match self {
            Self::Real(root) => connection::load(root).map_err(|error| report(&error))?,
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(profile) => profile.borrow().connection.clone(),
        };
        Ok(connection.as_ref().map(Known::all).unwrap_or_default())
    }

    /// Whether a gateway answers at `endpoint`, or which keys its unknown
    /// host offers.
    pub async fn probe(&self, endpoint: String) -> Result<GatewayProbe, ErrorReport> {
        match self {
            Self::Real(root) => {
                let root = root.clone();
                check(async move { connection::probe(&root, &endpoint).await }).await
            }
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(profile) => {
                let held = profile.borrow_mut().held.take();
                if let Some(held) = held {
                    held.await.ok();
                }
                profile.borrow().probe(&endpoint)
            }
        }
    }

    /// Trust the key of `endpoint`'s host that has `fingerprint`, which the
    /// user compared, then ask again.
    pub async fn trust(
        &self,
        endpoint: String,
        fingerprint: String,
    ) -> Result<GatewayProbe, ErrorReport> {
        match self {
            Self::Real(root) => {
                let root = root.clone();
                check(async move {
                    connection::trust_fingerprints(&root, &endpoint, &[fingerprint]).await
                })
                .await
            }
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(profile) => {
                profile.borrow_mut().trusted.push(fingerprint);
                profile.borrow().probe(&endpoint)
            }
        }
    }

    /// Add `target` as gateway `name`, which none has yet.
    pub fn add(&self, name: &str, target: GatewayTarget) -> Result<(), ErrorReport> {
        match self {
            Self::Real(root) => {
                connection::add_target(root, name, target).map_err(|error| report(&error))
            }
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(profile) => {
                let known = &mut profile.borrow_mut().connection;
                let known = known.as_mut().ok_or_else(lost)?;
                if known.all().any(|(taken, _)| taken == name) {
                    let name = name.to_owned();
                    return Err(report(&ConnectionError::NameTaken { name }));
                }
                known.gateways.insert(name.to_owned(), target);
                Ok(())
            }
        }
    }

    /// Save `target` as gateway `name`, or as the default one.
    pub fn save(&self, name: Option<&str>, target: GatewayTarget) -> Result<(), ErrorReport> {
        match self {
            Self::Real(root) => {
                connection::save_target(root, name, target).map_err(|error| report(&error))
            }
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(profile) => {
                let known = &mut profile.borrow_mut().connection;
                match (known, name) {
                    (Some(known), Some(name)) if name != known.default_name() => {
                        known.gateways.insert(name.to_owned(), target);
                    }
                    (Some(known), _) => known.target = target,
                    (known, _) => *known = Some(GatewayConnection::new(target)),
                }
                Ok(())
            }
        }
    }

    /// Have windows open on gateway `name` from now on.
    pub fn make_default(&self, name: &str) -> Result<(), ErrorReport> {
        match self {
            Self::Real(root) => {
                connection::make_default(root, name).map_err(|error| report(&error))
            }
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(profile) => {
                if let Some(known) = &mut profile.borrow_mut().connection
                    && let Some(target) = known.gateways.remove(name)
                {
                    let old = known.default_name().to_owned();
                    let before = std::mem::replace(&mut known.target, target);
                    known.gateways.insert(old, before);
                    known.name = Some(name.to_owned());
                }
                Ok(())
            }
        }
    }

    /// Take gateway `name` off the list. The gateway itself stays as it is.
    pub fn forget(&self, name: &str) -> Result<(), ErrorReport> {
        match self {
            Self::Real(root) => connection::forget(root, name).map_err(|error| report(&error)),
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(profile) => {
                if let Some(known) = &mut profile.borrow_mut().connection {
                    known.gateways.remove(name);
                }
                Ok(())
            }
        }
    }

    /// What `names` showed when they were read last.
    pub fn shown(&self, names: &[String]) -> Vec<Other> {
        match self {
            Self::Real(_) => OTHERS.shown(names),
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(profile) => profile.borrow().others.shown(names),
        }
    }

    /// Keep what gateway `name` showed.
    pub fn record(&self, name: &str, read: Result<Seen, ErrorReport>) {
        match self {
            Self::Real(_) => OTHERS.record(name, read),
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(profile) => profile.borrow().others.record(name, read),
        }
    }

    /// Ask gateway `name` what it shows now. One that is stopped stays so.
    pub async fn ask(&self, name: String) -> Result<Seen, ErrorReport> {
        match self {
            Self::Real(root) => {
                let root = root.clone();
                on_io(async move { OTHERS.ask(&root, &name).await })
                    .await
                    .unwrap_or_else(|| Err(lost()))
            }
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(profile) => {
                let elsewhere = &profile.borrow().elsewhere;
                elsewhere.get(&name).cloned().ok_or_else(|| {
                    ErrorReport::new(ErrorKind::Unavailable, "no route to its computer")
                })
            }
        }
    }

    /// Check this computer's side and the gateway at `target`. Nothing is
    /// started or changed.
    pub async fn examine(
        &self,
        target: Option<GatewayTarget>,
    ) -> Result<DoctorReport, ErrorReport> {
        match self {
            Self::Real(root) => doctor::check_detached(root.clone(), target, None)
                .await
                .map_err(|error: DoctorError| report(&error)),
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(profile) => Ok(profile.borrow().health.clone()),
        }
    }

    /// Make one of the repairs a check offered on this computer's files.
    pub async fn repair(&self, repair: Repair) -> Result<(), ErrorReport> {
        match self {
            Self::Real(root) => doctor::repair_detached(root.clone(), None, repair)
                .await
                .map_err(|error| report(&error))?
                .map_err(|error| report(&error)),
            #[cfg(any(test, feature = "preview"))]
            Self::Sample(profile) => {
                let health = &mut profile.borrow_mut().health;
                health.repairs.retain(|offered| *offered != repair);
                Ok(())
            }
        }
    }
}

/// A made-up profile, for previews and tests.
#[cfg(any(test, feature = "preview"))]
pub type SharedProfile = Rc<RefCell<SampleProfile>>;

#[cfg(any(test, feature = "preview"))]
pub struct SampleProfile {
    pub connection: Option<GatewayConnection>,
    /// What each other gateway shows; the ones missing cannot be reached.
    pub elsewhere: BTreeMap<String, Seen>,
    /// The keys every host offers, and the ones trusted already.
    pub keys: Vec<a206_core::HostKey>,
    pub trusted: Vec<String>,
    /// What the next check waits for before it answers.
    pub held: Option<tokio::sync::oneshot::Receiver<()>>,
    pub version: String,
    pub health: DoctorReport,
    pub others: OtherGateways,
}

#[cfg(any(test, feature = "preview"))]
impl SampleProfile {
    fn probe(&self, endpoint: &str) -> Result<GatewayProbe, ErrorReport> {
        connection::validate(&GatewayTarget::Ssh {
            endpoint: endpoint.to_owned(),
        })
        .map_err(|error| report(&error))?;
        let known = |key: &a206_core::HostKey| self.trusted.contains(&key.fingerprint);
        Ok(if self.keys.iter().any(known) {
            GatewayProbe::Reachable {
                version: self.version.clone(),
            }
        } else {
            GatewayProbe::Unverified {
                keys: self.keys.clone(),
            }
        })
    }
}
