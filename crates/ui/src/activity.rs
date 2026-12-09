//! What happened on the gateway, newest first, from its event journal.
//!
//! Entries name what changed and link to where it can be seen; the journal
//! records that something changed, not what, so neither does this page.
mod describe;

use crate::{PageFrame, State, error::ErrorNotice};
use a206_core::{ActivityPage, Command, ErrorKind, ErrorReport, Event, MAX_ACTIVITY, Reply};
use describe::{ago, describe};
use fc_dioxus::prelude::*;

/// Journal events shown so far, newest first, and whether older ones remain.
/// Sequences number one gateway's journal, so `gateway` (the shell's gateway
/// generation) says which journal they came from.
#[derive(Clone, Debug, Default, PartialEq)]
struct Shown {
    gateway: u64,
    events: Vec<Event>,
    more: bool,
}
impl Shown {
    fn start(gateway: u64, page: ActivityPage) -> Self {
        Self {
            gateway,
            events: page.events,
            more: page.more,
        }
    }
    /// Put a fresh newest page from `gateway` on top. Older pages already
    /// loaded stay when the new page reaches them; otherwise events in between
    /// were never fetched (or came from another gateway), so the list restarts
    /// from the new page.
    fn refresh(&mut self, gateway: u64, page: ActivityPage) {
        let top = self.events.first().map(|event| event.sequence);
        let Some(top) = top.filter(|_| self.gateway == gateway) else {
            *self = Self::start(gateway, page);
            return;
        };
        let reaches = !page.more || page.events.last().is_some_and(|e| e.sequence <= top);
        if reaches {
            let mut events: Vec<Event> = page
                .events
                .into_iter()
                .filter(|event| event.sequence > top)
                .collect();
            events.append(&mut self.events);
            self.events = events;
        } else {
            *self = Self::start(gateway, page);
        }
    }
    /// The cursor for the page before the oldest event shown.
    fn bottom(&self) -> Option<u64> {
        self.events.last().map(|event| event.sequence)
    }
    /// Append the page `gateway` returned for events before `before`, unless
    /// the list restarted while it was being fetched.
    fn extend(&mut self, gateway: u64, before: u64, page: ActivityPage) {
        if self.gateway == gateway && self.bottom() == Some(before) {
            self.events.extend(page.events);
            self.more = page.more;
        }
    }
}

async fn fetch(before: Option<u64>) -> Result<ActivityPage, ErrorReport> {
    match crate::call(Command::Activity {
        before,
        limit: MAX_ACTIVITY,
    })
    .await?
    {
        Reply::Activity(page) => Ok(page),
        _ => Err(ErrorReport::new(
            ErrorKind::Protocol,
            "Unexpected activity response",
        )),
    }
}

/// The journal as the page shows it: what is loaded, whether a load is
/// running, and why the last one failed.
#[derive(Clone, Copy, PartialEq)]
struct Feed {
    shown: Signal<Shown>,
    loaded: Signal<bool>,
    loading_older: Signal<bool>,
    failure: Signal<Option<ErrorReport>>,
    gateway: Signal<u64>,
}

impl Feed {
    /// Keep the newest page current: each new journal event the snapshot
    /// reports refreshes it, and another gateway starts the list over.
    fn use_feed(state: State) -> Self {
        let feed = Self {
            shown: use_signal(Shown::default),
            loaded: use_signal(|| false),
            loading_older: use_signal(|| false),
            failure: use_signal(|| None),
            gateway: state.gateway_generation,
        };
        let last_event = use_memo(move || state.data.read().last_event);
        use_effect(move || {
            let _ = last_event();
            feed.refresh();
        });
        feed
    }

    fn refresh(self) {
        let Self {
            mut shown,
            mut loaded,
            mut failure,
            gateway,
            ..
        } = self;
        let generation = gateway();
        if shown.peek().gateway != generation {
            shown.set(Shown {
                gateway: generation,
                ..Shown::default()
            });
            loaded.set(false);
        }
        spawn(async move {
            let result = fetch(None).await;
            // A reply from a gateway the shell has since left is dropped.
            if *gateway.peek() != generation {
                return;
            }
            match result {
                Ok(page) => {
                    shown.write().refresh(generation, page);
                    failure.set(None);
                }
                Err(report) => failure.set(Some(report)),
            }
            loaded.set(true);
        });
    }

    /// Load the page before the oldest event shown, unless one is loading.
    fn older(self) {
        let Self {
            mut shown,
            mut loading_older,
            mut failure,
            gateway,
            ..
        } = self;
        if *loading_older.peek() {
            return;
        }
        let (generation, bottom) = {
            let shown = shown.peek();
            (shown.gateway, shown.bottom())
        };
        let Some(before) = bottom else {
            return;
        };
        loading_older.set(true);
        spawn(async move {
            let result = fetch(Some(before)).await;
            if *gateway.peek() == generation {
                match result {
                    Ok(page) => {
                        shown.write().extend(generation, before, page);
                        failure.set(None);
                    }
                    Err(report) => failure.set(Some(report)),
                }
            }
            loading_older.set(false);
        });
    }
}

/// Unix seconds, renewed every 30 seconds: ages are relative, so the page
/// keeps its own clock.
fn use_age_clock() -> Signal<u64> {
    let mut clock = use_signal(crate::catalogs::now);
    use_future(move || async move {
        loop {
            futures_timer::Delay::new(std::time::Duration::from_secs(30)).await;
            clock.set(crate::catalogs::now());
        }
    });
    clock
}

#[component]
pub(crate) fn Activity() -> Element {
    let state = use_context::<State>();
    let feed = Feed::use_feed(state);
    let now = use_age_clock()();
    let current = (feed.shown)();
    let failure = (feed.failure)();
    rsx! { PageFrame { icon: IconName::Clock, title: "Activity", description: "Approvals, questions, downloads and changes to extensions, connections and settings, from the gateway's event log.",
        if let Some(report) = failure.clone() {
            ErrorNotice { report, title: "Could not read activity".to_string() }
        }
        if !(feed.loaded)() {
            Text { tone: TextTone::Muted, role: "status", "Reading activity…" }
        } else if current.events.is_empty() && failure.is_none() {
            EmptyState { title: rsx! { "Nothing yet" }, icon: rsx! { Icon { name: IconName::Clock } },
                body: rsx! { "Approvals, questions, downloads and configuration changes appear here as they happen." } }
        } else {
            ActivityList { now, events: current.events.clone() }
            if current.more {
                Button { variant: ButtonVariant::Secondary, busy: (feed.loading_older)(), onclick: move |_| feed.older(), "Show older activity" }
            } else if !current.events.is_empty() {
                Text { tone: TextTone::Muted, "This is the start of the retained log." }
            }
        }
    } }
}

#[component]
fn ActivityList(now: u64, events: Vec<Event>) -> Element {
    let state = use_context::<State>();
    let snapshot = state.data.read();
    rsx! {
        List { divided: true, aria_label: "Activity",
            for event in events {
                { let entry = describe(&event.kind, &snapshot); rsx! {
                    ListItem { key: "{event.sequence}",
                        leading: rsx! { Icon { name: entry.icon, size: IconSize::Sm } },
                        headline: rsx! { "{entry.text}" },
                        supporting: rsx! { "{ago(now, event.at)}" },
                        action: match entry.link {
                            Some(describe::Link::Page(route)) => ListAction::Link(route.to_string()),
                            Some(describe::Link::Settings(section)) => ListAction::Button(
                                EventHandler::new(move |_| {
                                    if let Some(overlays) =
                                        try_consume_context::<crate::overlays::Overlays>()
                                    {
                                        overlays.open_settings(section);
                                    }
                                }),
                            ),
                            None => ListAction::None,
                        },
                    }
                } }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::Route;
    use a206_core::{EventKind, Id, Mode, PromptOutcome, RunState, Thread};

    fn event(sequence: u64, kind: EventKind) -> Event {
        Event {
            sequence,
            at: 0,
            kind,
        }
    }
    fn extension(sequence: u64) -> Event {
        event(
            sequence,
            EventKind::ExtensionChanged {
                id: Id::new_v4().to_string(),
            },
        )
    }
    fn page(events: Vec<Event>, more: bool) -> ActivityPage {
        ActivityPage { events, more }
    }

    #[test]
    fn a_new_page_joins_loaded_history_only_when_nothing_is_skipped() {
        let mut shown = Shown::default();
        shown.refresh(0, page(vec![extension(5), extension(3)], true));
        shown.extend(0, 3, page(vec![extension(2)], false));
        assert!(!shown.more);
        // Overlaps the top: only the new events go on top, history stays.
        shown.refresh(
            0,
            page(vec![extension(8), extension(6), extension(5)], true),
        );
        let sequences = |shown: &Shown| shown.events.iter().map(|e| e.sequence).collect::<Vec<_>>();
        assert_eq!(sequences(&shown), [8, 6, 5, 3, 2]);
        assert!(!shown.more);
        // A full page that stops above the top skipped events: start over.
        shown.refresh(0, page(vec![extension(20), extension(19)], true));
        assert_eq!(sequences(&shown), [20, 19]);
        assert!(shown.more);
        // An older page fetched before that restart no longer fits.
        shown.extend(0, 2, page(vec![], false));
        assert!(shown.more);
        // Another gateway's journal never merges with this one.
        shown.refresh(1, page(vec![extension(21), extension(19)], false));
        assert_eq!((shown.gateway, sequences(&shown)), (1, vec![21, 19]));
        shown.extend(0, 19, page(vec![extension(18)], false));
        assert_eq!(sequences(&shown), [21, 19]);
    }

    #[test]
    fn entries_name_the_conversation_and_link_to_it() {
        let mut snapshot = crate::empty_snapshot();
        let thread = Thread::new(Id::new_v4().simple().to_string(), Mode::Chat);
        snapshot.threads.push(thread.clone());
        let events = vec![
            event(
                2,
                EventKind::ApprovalRequested {
                    thread: thread.id,
                    approval: Id::new_v4(),
                },
            ),
            event(
                1,
                EventKind::PromptResolved {
                    thread: Id::new_v4(),
                    prompt: Id::new_v4(),
                    outcome: PromptOutcome::Declined,
                },
            ),
        ];
        let html = crate::route::tests::render_page(snapshot, move || {
            rsx! { ActivityList { now: 7_200, events: events.clone() } }
        });
        assert!(html.contains(&format!(
            "A tool call is waiting for approval in “{}”",
            thread.title
        )));
        assert!(
            html.contains(
                &Route::Chat {
                    id: thread.id,
                    split: None,
                    message: None,
                }
                .to_string()
            )
        );
        assert!(html.contains("Question declined in a conversation that no longer exists"));
        assert!(html.contains("2 hours ago"));
    }

    #[test]
    fn conversation_lifecycle_entries_say_how_a_reply_ended() {
        let mut snapshot = crate::empty_snapshot();
        let thread = Thread::new(Id::new_v4().simple().to_string(), Mode::Chat);
        snapshot.threads.push(thread.clone());
        let id = thread.id;
        let text = |kind| describe(&kind, &snapshot).text;
        let title = &thread.title;
        assert_eq!(
            text(EventKind::ThreadCreated { id }),
            format!("Conversation “{title}” started")
        );
        assert_eq!(
            text(EventKind::ThreadRenamed { id }),
            format!("Conversation renamed; now called “{title}”")
        );
        for (state, ended) in [
            (RunState::Complete, "finished"),
            (RunState::Failed, "failed"),
            (RunState::Cancelled, "was stopped"),
        ] {
            assert_eq!(
                text(EventKind::RunEnded { thread: id, state }),
                format!("Reply {ended} in “{title}”")
            );
        }
        let entry = describe(&EventKind::ThreadCreated { id }, &snapshot);
        assert_eq!(
            entry.link,
            Some(describe::Link::Page(Route::Chat {
                id,
                split: None,
                message: None
            }))
        );
    }

    #[test]
    fn scheduled_message_entries_name_the_job_and_its_conversation() {
        let mut snapshot = crate::empty_snapshot();
        let thread = Thread::new(Id::new_v4().simple().to_string(), Mode::Chat);
        let job = a206_core::schedule::Job {
            kind: a206_core::JobKind::Message,
            id: Id::new_v4(),
            name: Id::new_v4().simple().to_string(),
            thread: thread.id,
            text: String::new(),
            schedule: a206_core::schedule::Schedule::At { at: 0 },
            enabled: true,
            created: 0,
            next: None,
            last: None,
            author: Default::default(),
            history: 0,
            deliver_to: None,
            cursor: None,
        };
        snapshot.threads.push(thread.clone());
        snapshot.jobs.push(job.clone());
        let entry = describe(&EventKind::JobChanged { id: job.id }, &snapshot);
        assert_eq!(
            entry.text,
            format!(
                "Scheduled message {} changed in “{}”",
                job.name, thread.title
            )
        );
        assert_eq!(
            entry.link,
            Some(describe::Link::Page(Route::Chat {
                id: thread.id,
                split: None,
                message: None,
            }))
        );
        let removed = describe(&EventKind::JobChanged { id: Id::new_v4() }, &snapshot);
        assert_eq!(removed.text, "A removed scheduled message changed");
        assert_eq!(removed.link, None);
    }

    #[test]
    fn ages_round_down_to_the_largest_whole_unit() {
        assert_eq!(ago(100, 100), "Just now");
        assert_eq!(ago(100, 200), "Just now");
        assert_eq!(ago(3_659, 0), "1 hour ago");
        assert_eq!(ago(179, 0), "2 minutes ago");
        assert_eq!(ago(86_400 * 3, 0), "3 days ago");
    }
}
