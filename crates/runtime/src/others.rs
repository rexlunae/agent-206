//! Reading the profile's other gateways beside the one in use (GW-022).
//! Reading attaches to a gateway that is already running; it never starts
//! one, and nothing here answers or changes anything on another gateway.
use crate::connection;
use crate::control::{ControlError, GatewayController};
use a206_core::others::{Other, Seen};
use a206_core::{Command, ErrorKind, ErrorReport, GatewayTarget, Reply};
use futures_util::{FutureExt as _, StreamExt as _, future::Either, stream::FuturesUnordered};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

/// The connections to them, each with the target it was attached at, and
/// what each showed last: pages share both, and one opened while a gateway
/// is away still shows the last of it.
pub struct OtherGateways {
    attached: Mutex<BTreeMap<String, (GatewayTarget, GatewayController)>>,
    shown: Mutex<BTreeMap<String, Other>>,
}

impl Default for OtherGateways {
    fn default() -> Self {
        Self::new()
    }
}

/// What a panic elsewhere left is whole: each change is one insertion.
fn whole<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl OtherGateways {
    pub const fn new() -> Self {
        Self {
            attached: Mutex::new(BTreeMap::new()),
            shown: Mutex::new(BTreeMap::new()),
        }
    }

    /// What `names` showed last, in that order.
    pub fn shown(&self, names: &[String]) -> Vec<Other> {
        let shown = whole(&self.shown);
        names
            .iter()
            .map(|name| {
                shown
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| Other::unread(name))
            })
            .collect()
    }

    /// Keep what gateway `name` showed when it was read.
    pub fn record(&self, name: &str, read: Result<Seen, ErrorReport>) {
        whole(&self.shown)
            .entry(name.to_owned())
            .or_insert_with(|| Other::unread(name))
            .take(read);
    }

    /// The connection to gateway `name` of the profile at `root`. A name the
    /// profile points somewhere else is attached afresh.
    fn attach(&self, root: &Path, name: &str) -> Result<GatewayController, ErrorReport> {
        let selection = connection::Selection {
            remote: None,
            gateway: Some(name.to_owned()),
        };
        let target = connection::require(root, selection).map_err(|e| crate::error::report(&e))?;
        let mut attached = whole(&self.attached);
        if let Some((at, controller)) = attached.get(name)
            && *at == target
        {
            return Ok(controller.clone());
        }
        let remote = target.remote().map(str::to_owned);
        let controller = GatewayController::attach(root.to_owned(), remote);
        attached.insert(name.to_owned(), (target, controller.clone()));
        // What the name showed before was another gateway's.
        whole(&self.shown).remove(name);
        Ok(controller)
    }

    /// Ask gateway `name` of the profile at `root` what it shows now.
    pub async fn ask(&self, root: &Path, name: &str) -> Result<Seen, ErrorReport> {
        let controller = self.attach(root, name)?;
        let identity = match call(&controller, Command::GatewayStatus).await? {
            Reply::Gateway(info) => info.identity,
            _ => return Err(unexpected()),
        };
        match call(&controller, Command::Snapshot).await? {
            Reply::Snapshot(snapshot) => Ok(Seen::of(&snapshot, identity)),
            _ => Err(unexpected()),
        }
    }
}

async fn call(controller: &GatewayController, command: Command) -> Result<Reply, ErrorReport> {
    controller
        .call(command)
        .await
        .map_err(|error: ControlError| crate::error::report(&error))?
        .into_result()
}

fn unexpected() -> ErrorReport {
    ErrorReport::new(
        ErrorKind::Protocol,
        "the gateway answered with something other than what was asked",
    )
}

/// Read each of `names` at once, each cut off when its `deadline` ends, and
/// hand each result to `done` as it arrives: a gateway that stops answering
/// never holds back another's entries.
pub async fn round<F, T>(
    names: Vec<String>,
    read: impl Fn(String) -> F,
    deadline: impl Fn() -> T,
    mut done: impl FnMut(&str, Result<Seen, ErrorReport>),
) where
    F: Future<Output = Result<Seen, ErrorReport>>,
    T: Future<Output = ()>,
{
    let mut reads: FuturesUnordered<_> = names
        .into_iter()
        .map(|name| {
            let reading = Box::pin(read(name.clone()));
            let ends = Box::pin(deadline());
            futures_util::future::select(reading, ends).map(move |first| {
                let result = match first {
                    Either::Left((result, _)) => result,
                    Either::Right(((), _)) => Err(ErrorReport::new(
                        ErrorKind::Timeout,
                        format!("gateway {name} did not answer in time"),
                    )),
                };
                (name, result)
            })
        })
        .collect();
    while let Some((name, result)) = reads.next().await {
        done(&name, result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::Id;
    use std::cell::RefCell;
    use std::pin::pin;
    use std::task::{Context, Waker};

    fn seen() -> Seen {
        Seen {
            identity: Some(Id::new_v4()),
            ..Seen::default()
        }
    }

    #[test]
    fn what_a_gateway_showed_is_kept_for_the_next_page() {
        let others = OtherGateways::new();
        let [read, never] = [(); 2].map(|()| Id::new_v4().to_string());
        let seen = seen();
        others.record(&read, Ok(seen.clone()));
        let unreachable = ErrorReport::new(ErrorKind::Unavailable, Id::new_v4().to_string());
        others.record(&read, Err(unreachable.clone()));
        let shown = others.shown(&[read, never.clone()]);
        assert_eq!(shown[0].seen, Some(seen));
        assert_eq!(shown[0].failure, Some(unreachable));
        assert_eq!(shown[1], Other::unread(never));
    }

    #[test]
    fn a_gateway_that_stops_answering_never_holds_back_another() {
        let answered = seen();
        let read = |name: String| {
            let answered = answered.clone();
            async move {
                if name == "stalled" {
                    std::future::pending::<()>().await;
                }
                Ok(answered)
            }
        };
        let names = || vec!["stalled".to_owned(), "office".to_owned()];
        let mut context = Context::from_waker(Waker::noop());
        // While the deadline has not passed, the answer that came is handed
        // on and the stalled read still waits.
        let done = RefCell::new(Vec::new());
        let mut waiting = pin!(round(
            names(),
            read,
            std::future::pending::<()>,
            |name, result| done.borrow_mut().push((name.to_owned(), result)),
        ));
        assert!(waiting.as_mut().poll(&mut context).is_pending());
        assert_eq!(
            *done.borrow(),
            vec![("office".to_owned(), Ok(answered.clone()))]
        );
        // Once it has, the stalled gateway is told apart as out of time.
        let done = RefCell::new(Vec::new());
        let mut ended = pin!(round(
            names(),
            read,
            || std::future::ready(()),
            |name, result| done.borrow_mut().push((name.to_owned(), result)),
        ));
        assert!(ended.as_mut().poll(&mut context).is_ready());
        let done = done.borrow();
        assert_eq!(done.len(), 2);
        let (_, stalled) = done.iter().find(|(name, _)| name == "stalled").unwrap();
        assert_eq!(
            stalled.as_ref().map_err(|error| error.kind),
            Err(ErrorKind::Timeout)
        );
    }
}
