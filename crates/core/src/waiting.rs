//! What waits on the user: in a conversation approvals, questions, folders to
//! open and changes to the app its agent asked for, and besides them tickets.
use crate::app::{AppRequest, AppRequestState};
use crate::{Snapshot, Thread};

/// Changes the conversation's agent asked for that the user has not settled.
pub fn open_requests(thread: &Thread) -> impl Iterator<Item = &AppRequest> {
    thread
        .app_requests
        .iter()
        .filter(|request| request.state == AppRequestState::Open)
}

/// How many things `thread` waits on the user for.
pub fn count(thread: &Thread) -> usize {
    thread.approvals.len()
        + thread.prompts.len()
        + thread.folder_requests.len()
        + open_requests(thread).count()
}

/// When the oldest of them was asked, in seconds; `None` when nothing waits.
fn since(thread: &Thread) -> Option<u64> {
    let approvals = thread.approvals.iter().map(|a| a.requested_at);
    let prompts = thread.prompts.iter().map(|p| p.requested_at);
    let folders = thread.folder_requests.iter().map(|r| r.requested_at);
    let changes = open_requests(thread).map(|r| r.at);
    approvals.chain(prompts).chain(folders).chain(changes).min()
}

/// The conversations that wait on the user, the longest-waiting first, so
/// nothing asked early sinks below later asks.
pub fn conversations(snapshot: &Snapshot) -> Vec<&Thread> {
    let mut waiting: Vec<_> = snapshot
        .threads
        .iter()
        .filter_map(|thread| since(thread).map(|since| (since, thread)))
        .collect();
    waiting.sort_by_key(|(since, _)| *since);
    waiting.into_iter().map(|(_, thread)| thread).collect()
}

/// How many things wait on the user: what conversations ask, and tickets.
pub fn total(snapshot: &Snapshot) -> usize {
    let asked: usize = snapshot.threads.iter().map(count).sum();
    asked + snapshot.user_tickets.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ApprovalRequest, Id, Mode};

    fn asking(at: &[u64]) -> Thread {
        let mut thread = Thread::new(Id::new_v4().to_string(), Mode::default());
        thread.approvals = at
            .iter()
            .map(|at| ApprovalRequest {
                id: Id::new_v4(),
                message: Id::new_v4(),
                call: Id::new_v4().to_string(),
                tool: Id::new_v4().to_string(),
                arguments: "{}".into(),
                digest: Id::new_v4().to_string(),
                capabilities: Default::default(),
                requested_at: *at,
            })
            .collect();
        thread
    }

    #[test]
    fn the_longest_waiting_conversation_comes_first() {
        let (late, early, quiet) = (asking(&[7]), asking(&[9, 3]), asking(&[]));
        let ids = [early.id, late.id];
        let snapshot = Snapshot {
            threads: vec![quiet, late, early],
            ..Snapshot::default()
        };
        let shown: Vec<_> = conversations(&snapshot).iter().map(|t| t.id).collect();
        assert_eq!(shown, ids);
        assert_eq!(total(&snapshot), 3);
    }
}
