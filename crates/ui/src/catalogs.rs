//! Catalog freshness: which discovered models may start new work now.
use crate::State;
use a206_core::{ModelInfo, Snapshot};
use dioxus::prelude::*;

/// Seconds since the Unix epoch, for judging catalog freshness. A clock set
/// before the epoch makes every catalog stale rather than every one fresh.
pub(crate) fn now() -> u64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map_or(u64::MAX, |elapsed| elapsed.as_secs())
}

/// The time for judging catalog freshness, as a signal. Catalogs expire
/// without the snapshot changing, so this wakes at the next expiry (at most
/// a minute away) and components reading it render with the new time.
pub(crate) fn use_catalog_clock(state: State) -> Signal<u64> {
    let mut clock = use_signal(now);
    use_future(move || async move {
        loop {
            let at = *clock.peek();
            let next = state
                .data
                .peek()
                .catalogs
                .iter()
                .map(|c| c.expires_at)
                .filter(|&expires| expires > at)
                .min();
            let wait = next.map_or(60, |expires| (expires - at).min(60));
            futures_timer::Delay::new(std::time::Duration::from_secs(wait)).await;
            clock.set(now());
        }
    });
    clock
}

/// Models of catalogs that have not expired at `now`: the gateway creates a
/// chat thread only for one of these.
pub(crate) fn current_models(snapshot: &Snapshot, now: u64) -> impl Iterator<Item = &ModelInfo> {
    snapshot
        .catalogs
        .iter()
        .filter(move |c| !c.stale(now))
        .flat_map(|c| &c.models)
}
