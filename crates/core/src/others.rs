//! What a profile's other gateways show beside the one in use (GW-020,
//! GW-022, GW-023): what waits on the user there and what runs there, and
//! the last of it, stale, while a gateway cannot be reached.
use crate::{ErrorReport, Id, Snapshot, Thread, waiting, words};

/// A conversation on another gateway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub thread: Id,
    pub title: String,
    /// What it waits on the user for, in words; empty when nothing.
    pub asks: String,
}

impl Entry {
    fn of(thread: &Thread) -> Self {
        Self {
            thread: thread.id,
            title: thread.title.clone(),
            asks: words::asks(thread),
        }
    }
}

/// What a gateway showed when it was read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Seen {
    pub identity: Option<Id>,
    /// Conversations that wait on the user, the longest-waiting first.
    pub waiting: Vec<Entry>,
    /// How many tickets the user has to act on.
    pub tickets: usize,
    /// Running conversations.
    pub running: Vec<Entry>,
}

impl Seen {
    pub fn of(snapshot: &Snapshot, identity: Option<Id>) -> Self {
        Self {
            identity,
            waiting: waiting::conversations(snapshot)
                .into_iter()
                .map(Entry::of)
                .collect(),
            tickets: snapshot.user_tickets.len(),
            running: snapshot
                .threads
                .iter()
                .filter(|thread| thread.state.is_active())
                .map(Entry::of)
                .collect(),
        }
    }
}

/// One of the profile's gateways that is not the one in use.
#[derive(Debug, Clone, PartialEq)]
pub struct Other {
    pub name: String,
    /// What it showed last, if it was ever reached.
    pub seen: Option<Seen>,
    /// Why the latest read failed; `seen`, if any, is then stale.
    pub failure: Option<ErrorReport>,
}

impl Other {
    /// A gateway nothing was read from yet.
    pub fn unread(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            seen: None,
            failure: None,
        }
    }

    /// What was read replaces what it showed before; a failure keeps that.
    pub fn take(&mut self, read: Result<Seen, ErrorReport>) {
        match read {
            Ok(seen) => {
                self.seen = Some(seen);
                self.failure = None;
            }
            Err(failure) => self.failure = Some(failure),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ErrorKind, Mode, RunState};

    #[test]
    fn what_a_gateway_showed_stays_while_it_cannot_be_reached() {
        let mut busy = Thread::new(Id::new_v4().to_string(), Mode::default());
        busy.state = RunState::Running;
        let idle = Thread::new(Id::new_v4().to_string(), Mode::default());
        let id = busy.id;
        let snapshot = Snapshot {
            threads: vec![busy, idle],
            ..Snapshot::default()
        };
        let seen = Seen::of(&snapshot, Some(Id::new_v4()));
        assert!(seen.waiting.is_empty());
        assert_eq!(
            seen.running.iter().map(|e| e.thread).collect::<Vec<_>>(),
            [id]
        );
        let mut other = Other::unread(Id::new_v4().to_string());
        other.take(Ok(seen.clone()));
        let unreachable = ErrorReport::new(ErrorKind::Unavailable, Id::new_v4().to_string());
        other.take(Err(unreachable.clone()));
        assert_eq!(other.seen, Some(seen));
        assert_eq!(other.failure, Some(unreachable));
        other.take(Ok(Seen::default()));
        assert_eq!(other.failure, None, "a fresh read is no longer stale");
    }
}
