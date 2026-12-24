use super::gather;
use a206_core::tickets::{Actor, TicketEntry, TicketEvent};

/// Entries `newest` down to `oldest`.
fn entries(newest: u64, oldest: u64) -> Vec<TicketEntry> {
    let entry = |seq| TicketEntry {
        seq,
        at: seq,
        by: Actor::User,
        event: TicketEvent::Comment(seq.to_string()),
    };
    (oldest..=newest).rev().map(entry).collect()
}

fn numbers(entries: &[TicketEntry]) -> Vec<u64> {
    entries.iter().map(|entry| entry.seq).collect()
}

#[test]
fn an_entry_pushed_out_of_the_latest_ones_stays_in_the_history() {
    let mut known = vec![];
    gather(&mut known, &entries(8, 5));
    known.extend(entries(4, 1));
    gather(&mut known, &entries(9, 6));
    assert_eq!(numbers(&known), numbers(&entries(9, 1)));
    // Drawing it again changes nothing.
    gather(&mut known, &entries(9, 6));
    assert_eq!(numbers(&known), numbers(&entries(9, 1)));
    // Nothing is missing when the latest ones start right after the known.
    gather(&mut known, &entries(13, 10));
    assert_eq!(numbers(&known), numbers(&entries(13, 1)));
}

#[test]
fn a_gap_drops_what_was_known_before_it() {
    let mut known = entries(8, 1);
    gather(&mut known, &entries(13, 10));
    assert_eq!(numbers(&known), numbers(&entries(13, 10)));
}
