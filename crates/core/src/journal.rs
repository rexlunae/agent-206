//! The part of a gateway's journal a client has read, as it reads more.
use crate::{ActivityPage, Event};

/// Journal events read so far, newest first, and whether older ones remain.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Journal {
    pub events: Vec<Event>,
    pub more: bool,
}
impl Journal {
    /// Put a fresh newest page on top. Older pages already read stay when the
    /// new page reaches them; otherwise events in between were never read, so
    /// the journal restarts from the new page.
    pub fn refresh(&mut self, page: ActivityPage) {
        let top = self.events.first().map(|event| event.sequence);
        let reaches = |top| !page.more || page.events.last().is_some_and(|e| e.sequence <= top);
        let Some(top) = top.filter(|top| reaches(*top)) else {
            self.events = page.events;
            self.more = page.more;
            return;
        };
        let mut events: Vec<Event> = page
            .events
            .into_iter()
            .filter(|event| event.sequence > top)
            .collect();
        events.append(&mut self.events);
        self.events = events;
    }
    /// The cursor for the page before the oldest event read.
    pub fn bottom(&self) -> Option<u64> {
        self.events.last().map(|event| event.sequence)
    }
    /// Append the page of events before `before`, unless the journal
    /// restarted while it was being read.
    pub fn extend(&mut self, before: u64, page: ActivityPage) {
        if self.bottom() == Some(before) {
            self.events.extend(page.events);
            self.more = page.more;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EventKind, Id};

    fn page(sequences: &[u64], more: bool) -> ActivityPage {
        let events = sequences.iter().map(|sequence| Event {
            sequence: *sequence,
            at: 0,
            kind: EventKind::ProjectChanged { id: Id::new_v4() },
        });
        ActivityPage {
            events: events.collect(),
            more,
        }
    }

    #[test]
    fn a_new_page_joins_what_was_read_only_when_nothing_is_skipped() {
        let read = |journal: &Journal| {
            let sequences = journal.events.iter().map(|e| e.sequence);
            sequences.collect::<Vec<_>>()
        };
        let mut journal = Journal::default();
        journal.refresh(page(&[5, 3], true));
        journal.extend(3, page(&[2], false));
        assert!(!journal.more);
        // Overlaps the top: only the new events go on top, the rest stays.
        journal.refresh(page(&[8, 6, 5], true));
        assert_eq!(read(&journal), [8, 6, 5, 3, 2]);
        assert!(!journal.more);
        // A full page that stops above the top skipped events: start over.
        journal.refresh(page(&[20, 19], true));
        assert_eq!(read(&journal), [20, 19]);
        assert!(journal.more);
        // An older page asked for before that restart no longer fits.
        journal.extend(2, page(&[], false));
        assert!(journal.more);
    }
}
