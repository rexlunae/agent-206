//! Values read from the gateway rather than the snapshot: agents, a ticket's
//! trail, an agent's queue. They are read when the component mounts, when
//! it asks, and, for a view that follows changes, whenever the gateway
//! records an event, so a ticket moving from agent to agent shows without a
//! reload.
use crate::call;
use a206_core::{Command, ErrorReport, Reply};
use fc_dioxus::prelude::*;
use std::rc::Rc;

/// A value from the gateway, the reason the last read failed, and a way to
/// read it again. The value stays while it is read again, so a view does
/// not empty itself on every event.
pub(crate) struct Fresh<T: 'static> {
    pub(crate) value: Signal<Option<T>>,
    pub(crate) failure: Signal<Option<ErrorReport>>,
    asked: Signal<u64>,
    /// Asked for and not yet read: what shows may be about to change.
    stale: Signal<bool>,
}
impl<T> Clone for Fresh<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Fresh<T> {}
impl<T> PartialEq for Fresh<T> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
            && self.failure == other.failure
            && self.asked == other.asked
            && self.stale == other.stale
    }
}
impl<T> Fresh<T> {
    /// Read it again now.
    pub(crate) fn reload(mut self) {
        *self.asked.write() += 1;
        self.stale.set(true);
    }

    /// Whether a read it was asked for has not ended yet.
    pub(crate) fn reading(self) -> bool {
        (self.stale)()
    }
}

/// Reads what `command` answers, decoded by `decode`. With `follow`, it is
/// read again after every event the gateway records. Reads never overlap:
/// a change while one runs reads once more when it ends, so a stream of
/// events costs one read at a time.
pub(crate) fn use_fresh<T: 'static>(
    follow: bool,
    command: impl Fn() -> Command + 'static,
    decode: fn(Reply) -> Result<T, ErrorReport>,
) -> Fresh<T> {
    let value = use_signal(|| None::<T>);
    let failure = use_signal(|| None::<ErrorReport>);
    let asked = use_signal(|| 0u64);
    let mut stale = use_signal(|| false);
    let mut running = use_signal(|| false);
    let mut again = use_signal(|| false);
    let command: Rc<dyn Fn() -> Command> = use_hook(|| Rc::new(command));
    let last_event = crate::use_snapshot(|snapshot| snapshot.last_event);
    use_effect(move || {
        asked();
        if follow {
            last_event();
        }
        if *running.peek() {
            again.set(true);
            return;
        }
        running.set(true);
        let command = command.clone();
        let (mut value, mut failure) = (value, failure);
        spawn(async move {
            loop {
                again.set(false);
                match call(command()).await.and_then(decode) {
                    Ok(read) => {
                        failure.set(None);
                        value.set(Some(read));
                    }
                    Err(report) => failure.set(Some(report)),
                }
                if !*again.peek() {
                    break;
                }
            }
            running.set(false);
            stale.set(false);
        });
    });
    Fresh {
        value,
        failure,
        asked,
        stale,
    }
}

/// The error for a reply of the wrong kind; `what` says what was asked for.
pub(crate) fn unexpected(what: &str) -> ErrorReport {
    ErrorReport::new(
        a206_core::ErrorKind::Protocol,
        format!("the gateway did not answer with {what}"),
    )
}
