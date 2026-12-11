//! Ticket watchers (TKT-080 – TKT-082): the user's messenger destinations
//! for a ticket, an agent's tickets or a project's tickets. Each post goes
//! through the same outbox as `send_message`, so the messenger must still
//! be enabled and the chat allowed, and its delivery is recorded on the
//! history entry it reports. A failed post never changes the ticket. Only
//! the user's commands reach watchers; agents have no tool for them.
use super::{Gateway, GatewayError, Result, check, ticket_desk::scrub, tickets::stored};
use crate::{
    provider::now,
    store::watchers::{Claimed, cut},
};
use a206_core::{
    Id,
    tickets::Party,
    watchers::{MAX_QUOTE, MAX_WATCHERS, WatchEvent, WatchScope, Watcher, WatcherDraft},
};

/// Queued entries claimed in one pass; the next pass takes the rest.
const ENTRIES_PER_PASS: u32 = 64;

impl Gateway {
    /// See [`a206_core::Command::Watchers`].
    pub(super) fn list_watchers(&self) -> Result<Vec<Watcher>> {
        Ok(self.lock()?.watchers()?)
    }

    /// See [`a206_core::Command::AddWatcher`]. What it watches must exist,
    /// and its destination must be one the outbox can post to now.
    pub(super) fn add_watcher(&self, draft: WatcherDraft) -> Result<Watcher> {
        check(
            !draft.events.is_empty(),
            GatewayError::Invalid("events: name at least one event to post"),
        )?;
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.lock()?;
        match &draft.scope {
            WatchScope::Ticket(id) => {
                stored(&store, *id)?;
            }
            WatchScope::Agent(agent) => {
                crate::agents::find(&agents, agent)?;
            }
            WatchScope::Project(id) => check(
                store.state.projects.iter().any(|p| p.id == *id),
                GatewayError::NotFound("project: no such project"),
            )?,
        }
        check(
            a206_core::messengers::post_destinations(&store.state.settings.messengers)
                .contains(&draft.destination),
            GatewayError::Invalid(
                "destination: post to a webhook, or to an allowed chat of a messenger that can post, by its name or name/chat",
            ),
        )?;
        check(
            store.watchers()?.len() < MAX_WATCHERS,
            GatewayError::Conflict("the gateway keeps at most 256 watchers; remove one first"),
        )?;
        let watcher = Watcher {
            id: Id::new_v4(),
            scope: draft.scope,
            destination: draft.destination,
            events: draft.events,
            created: now(),
        };
        store.add_watcher(&watcher)?;
        Ok(watcher)
    }

    /// See [`a206_core::Command::RemoveWatcher`].
    pub(super) fn remove_watcher(&self, id: Id) -> Result<()> {
        check(
            self.lock()?.remove_watcher(id)?,
            GatewayError::NotFound("no such watcher"),
        )
    }

    /// Claim the posts queued ticket changes call for and send them in the
    /// background, one after another, recording each delivery as it ends.
    /// Nothing is claimed once the gateway drains: the queue keeps it, and
    /// a post claimed but cut short by a stop ends `Unrecorded`.
    pub fn post_to_watchers(&self) -> Result<()> {
        let Some(work) = self.begin_background_work()? else {
            return Ok(());
        };
        let claimed = self.lock()?.claim_watched(ENTRIES_PER_PASS)?;
        if claimed.is_empty() {
            return Ok(());
        }
        let gateway = self.clone();
        // Detached: each delivery is recorded as it ends, and `work` keeps a
        // graceful stop waiting until the last is.
        drop(tokio::spawn(async move {
            for post in claimed {
                let delivery = gateway
                    .deliver(&post.watcher.destination, &post_text(&post))
                    .await;
                let recorded = gateway.lock().and_then(|mut store| {
                    Ok(store.record_post(
                        post.watched.ticket.id,
                        post.watched.seq,
                        post.watcher.id,
                        delivery,
                    )?)
                });
                if let Err(error) = recorded {
                    crate::error::handle("watcher_post", &error);
                }
            }
            drop(work);
        }));
        Ok(())
    }
}

/// What a watcher posts about the entry it was claimed for.
pub(super) fn post_text(post: &Claimed) -> String {
    let ticket = &post.watched.ticket;
    let has = |event| post.events.contains(&event);
    let what = if has(WatchEvent::Failed) {
        "failed and waits on you".to_owned()
    } else if has(WatchEvent::WaitingOnUser) {
        "waits on you".to_owned()
    } else if has(WatchEvent::Closed) {
        format!("closed as {}", ticket.status.label())
    } else {
        match &ticket.assignee {
            Party::Agent(agent) => format!("was sent to {agent} for review"),
            Party::User => "was sent to you for review".to_owned(),
        }
    };
    // Each piece of ticket text is redacted on its own, as for a brief,
    // and the quote before it is cut: a post leaves the gateway.
    let (title, _) = scrub(&ticket.title);
    let mut text = format!("{} {title}: {what}", ticket.key);
    if (has(WatchEvent::Failed) || has(WatchEvent::WaitingOnUser))
        && let Some(quote) = &post.watched.quote
    {
        text.push_str("\n\n");
        text.push_str(&cut(&scrub(quote).0, MAX_QUOTE));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::watchers::Watched;
    use std::collections::BTreeSet;

    #[test]
    fn a_post_redacts_the_title_and_the_quote_before_cutting_it() {
        let token = || {
            let random = format!("{}{}", Id::new_v4().simple(), Id::new_v4().simple());
            format!("ghp_{}", &random[..36])
        };
        let (in_title, in_quote) = (token(), token());
        let mut ticket = crate::store::test_ticket("rae", Default::default());
        ticket.title = format!("Rotate {in_title}");
        // The credential straddles the cut: cut first, its start would
        // no longer look like one.
        let pad = "x".repeat(MAX_QUOTE - 10);
        let events = BTreeSet::from([WatchEvent::Failed, WatchEvent::WaitingOnUser]);
        let post = Claimed {
            watched: Watched {
                ticket,
                seq: 1,
                events: events.clone(),
                quote: Some(format!("{pad} {in_quote}")),
                handed_from: None,
            },
            watcher: Watcher {
                id: Id::new_v4(),
                scope: WatchScope::Agent("rae".into()),
                destination: "hook".into(),
                events: events.clone(),
                created: 1,
            },
            events,
        };
        let text = post_text(&post);
        assert!(!text.contains(&in_title), "{text}");
        assert!(!text.contains(&in_quote[..8]), "{text}");
        assert!(text.contains("[redacted github_token]"), "{text}");
        assert!(text.contains("failed and waits on you"), "{text}");
    }
}
