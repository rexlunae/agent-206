//! Following one gateway (GW-008): how it stands and what it holds, told as
//! it changes. The gateway pushes an event for every change it keeps; the
//! follower reads the state again after one, and otherwise only makes sure now
//! and then that the gateway is still there. An older gateway, which pushes
//! nothing, is polled.
use crate::client::{ClientSubscription, PushEvent, PushReceiver};
use crate::control::GatewayController;
use a206_core::{
    Command, ErrorKind, ErrorReport, GatewayAction, GatewayPhase, GatewayReport, Reply, Snapshot,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};
use tokio::time::{Instant, sleep_until};

/// How often a gateway that pushes nothing, or is not there, is asked.
const POLL: Duration = Duration::from_secs(2);
/// The least time between two reads of the state, but for one that was asked
/// for: events come many a second while a reply streams.
const REST: Duration = Duration::from_millis(400);
/// How often one that pushes is asked how it stands, which no event tells.
const CHECK: Duration = Duration::from_secs(5);
/// How long what was read last is trusted without an event.
const TRUST: Duration = Duration::from_secs(60);

/// What a follower tells.
#[derive(Debug)]
pub enum News {
    Report(Result<GatewayReport, ErrorReport>),
    /// The answer to ask number `ask` (see [`Asks`]).
    Snapshot {
        ask: u64,
        snapshot: Result<Box<Snapshot>, ErrorReport>,
    },
}

/// How often a follower asked for the state, shared with whom it tells.
#[derive(Debug, Clone, Default)]
pub struct Asks {
    count: Arc<AtomicU64>,
    soon: Arc<Notify>,
}

impl Asks {
    /// The first ask whose answer holds everything changed so far.
    pub fn next(&self) -> u64 {
        self.count.load(Ordering::SeqCst) + 1
    }

    /// Have the follower ask now, after an action changed something.
    pub fn now(&self) {
        self.soon.notify_one();
    }

    fn begin(&self) -> u64 {
        self.count.fetch_add(1, Ordering::SeqCst) + 1
    }
}

/// The gateway a follower asks.
pub trait Source: Send + Sync + 'static {
    fn status(&self) -> impl Future<Output = Result<GatewayReport, ErrorReport>> + Send;
    fn snapshot(&self) -> impl Future<Output = Result<Box<Snapshot>, ErrorReport>> + Send;
    fn subscribe(
        &self,
        since: u64,
    ) -> impl Future<Output = Result<ClientSubscription, ErrorReport>> + Send;
}

impl Source for GatewayController {
    async fn status(&self) -> Result<GatewayReport, ErrorReport> {
        let report = self.control(GatewayAction::Status).await;
        report.map_err(|error| crate::error::report(&error))
    }

    async fn snapshot(&self) -> Result<Box<Snapshot>, ErrorReport> {
        let reply = self.call(Command::Snapshot).await;
        state(reply.map_err(|error| crate::error::report(&error))?)
    }

    async fn subscribe(&self, since: u64) -> Result<ClientSubscription, ErrorReport> {
        let stream = GatewayController::subscribe(self, since).await;
        stream.map_err(|error| crate::error::report(&error))
    }
}

/// The state that `reply` holds.
fn state(reply: Reply) -> Result<Box<Snapshot>, ErrorReport> {
    match reply.into_result()? {
        Reply::Snapshot(snapshot) => Ok(snapshot),
        _ => Err(ErrorReport::new(
            ErrorKind::Protocol,
            "the gateway answered something other than its state",
        )),
    }
}

/// Follow the gateway of `source` until nobody hears the `news` any more.
pub async fn follow(source: impl Source, asks: Asks, news: mpsc::Sender<News>) {
    let mut follower = Follower {
        source,
        asks,
        news,
        pushes: None,
        may_push: false,
        seen: 0,
        streams: false,
        stale: true,
        checked: None,
        read: None,
    };
    while follower.round().await.is_ok() {}
}

struct Follower<S> {
    source: S,
    asks: Asks,
    news: mpsc::Sender<News>,
    /// The gateway's events, while it pushes them.
    pushes: Option<PushReceiver>,
    may_push: bool,
    /// The last event that the state read last holds.
    seen: u64,
    /// A run was under way in it.
    streams: bool,
    /// Something changed since.
    stale: bool,
    /// When the gateway was last asked how it stands, and for its state.
    checked: Option<Instant>,
    read: Option<Instant>,
}

/// Nobody hears the news any more.
struct Gone;

impl<S: Source> Follower<S> {
    /// Tell what is due, then wait until something is.
    async fn round(&mut self) -> Result<(), Gone> {
        if self
            .checked
            .is_none_or(|at| at.elapsed() >= self.checks_every())
            && !self.check().await?
        {
            return self.rest(POLL).await;
        }
        let read = self.read;
        if (self.stale || read.is_none_or(|at| at.elapsed() >= self.reads_every()))
            && !self.read().await?
        {
            return self.rest(POLL).await;
        }
        if self.may_push && self.pushes.is_none() {
            self.subscribe().await;
        }
        if self.stale {
            return Ok(());
        }
        self.wait().await
    }

    fn checks_every(&self) -> Duration {
        if self.pushes.is_some() { CHECK } else { POLL }
    }

    fn reads_every(&self) -> Duration {
        match (&self.pushes, self.streams) {
            (Some(_), _) => TRUST,
            (None, true) => REST,
            (None, false) => POLL,
        }
    }

    async fn tell(&self, news: News) -> Result<(), Gone> {
        self.news.send(news).await.map_err(|_| Gone)
    }

    /// Ask how the gateway stands. Returns whether it runs.
    async fn check(&mut self) -> Result<bool, Gone> {
        let report = self.source.status().await;
        self.checked = Some(Instant::now());
        let known = report.as_ref().ok();
        let runs = known.is_some_and(|report| report.phase == GatewayPhase::Running);
        let info = known.and_then(|report| report.info.as_ref());
        self.may_push = info.is_some_and(|info| info.pushes);
        if !runs {
            self.lost();
        }
        self.tell(News::Report(report)).await?;
        Ok(runs)
    }

    /// Ask for the state. Returns whether it came.
    async fn read(&mut self) -> Result<bool, Gone> {
        let ask = self.asks.begin();
        let snapshot = self.source.snapshot().await;
        self.read = Some(Instant::now());
        self.stale = false;
        let came = match &snapshot {
            Ok(snapshot) => {
                self.seen = snapshot.last_event;
                self.streams = snapshot.threads.iter().any(|t| t.state.is_active());
                true
            }
            Err(_) => {
                self.lost();
                false
            }
        };
        self.tell(News::Snapshot { ask, snapshot }).await?;
        Ok(came)
    }

    /// Hear the events after the state that was read.
    async fn subscribe(&mut self) {
        match self.source.subscribe(self.seen).await {
            Ok(ClientSubscription::Subscribed { replay, events, .. }) => {
                self.stale = !replay.is_empty();
                self.pushes = Some(events);
            }
            // More happened meanwhile than the gateway tells again.
            Ok(ClientSubscription::ResyncRequired { .. }) => self.stale = true,
            Err(error) => {
                // Polled until it is next asked how it stands.
                tracing::debug!(%error, "the gateway's events are not heard");
                self.may_push = false;
            }
        }
    }

    /// The gateway is not there: everything about it is to be read again.
    fn lost(&mut self) {
        self.pushes = None;
        self.stale = true;
        self.checked = None;
    }

    /// Wait until something changed or is to be asked again.
    async fn wait(&mut self) -> Result<(), Gone> {
        let start = Instant::now();
        let check = self.checked.unwrap_or(start) + self.checks_every();
        let read = self.read.unwrap_or(start) + self.reads_every();
        let next = check.min(read);
        loop {
            tokio::select! {
                () = self.news.closed() => return Err(Gone),
                () = self.asks.soon.notified() => {
                    self.asked();
                    return Ok(());
                }
                pushed = pushed(&mut self.pushes) => match pushed {
                    // The state that was read holds it.
                    Some(PushEvent::Event(event)) if event.sequence <= self.seen => {}
                    Some(PushEvent::Event(_)) => {
                        self.stale = true;
                        break;
                    }
                    Some(PushEvent::ResyncRequired { .. }) | None => {
                        self.pushes = None;
                        self.stale = true;
                        // The connection may have ended with the gateway.
                        self.checked = None;
                        break;
                    }
                },
                () = sleep_until(next) => return Ok(()),
            }
        }
        // More of the same may follow at once.
        let rest = self.read.unwrap_or(start) + REST;
        self.rest(rest.saturating_duration_since(Instant::now()))
            .await
    }

    /// Wait for `time`, or until the state is asked for.
    async fn rest(&mut self, time: Duration) -> Result<(), Gone> {
        tokio::select! {
            () = self.news.closed() => return Err(Gone),
            () = self.asks.soon.notified() => self.asked(),
            () = tokio::time::sleep(time) => {}
        }
        Ok(())
    }

    /// An action changed something: how the gateway stands, maybe.
    fn asked(&mut self) {
        self.stale = true;
        self.checked = None;
    }
}

/// The next thing that is pushed; never one while nothing is.
async fn pushed(pushes: &mut Option<PushReceiver>) -> Option<PushEvent> {
    match pushes {
        Some(pushes) => pushes.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{Client, tests::duplex_client};
    use crate::gateway::Gateway;
    use a206_core::{EventKind, Mode};
    use std::sync::Mutex;
    use tokio::task::JoinHandle;

    /// A gateway in this process, over a connection that a test may cut.
    struct Near {
        client: Arc<Mutex<Client>>,
        pushes: bool,
    }

    impl Near {
        fn client(&self) -> Client {
            self.client.lock().unwrap().clone()
        }

        async fn call(&self, command: Command) -> Result<Reply, ErrorReport> {
            let reply = self.client().call(command).await;
            reply.map_err(|error| crate::error::report(&error))
        }
    }

    impl Source for Near {
        async fn status(&self) -> Result<GatewayReport, ErrorReport> {
            let Reply::Gateway(mut info) = self.call(Command::GatewayStatus).await? else {
                panic!("not how it stands");
            };
            info.pushes &= self.pushes;
            let runs = GatewayPhase::Running;
            Ok(GatewayReport::new(String::new(), runs, Some(info), None))
        }

        async fn snapshot(&self) -> Result<Box<Snapshot>, ErrorReport> {
            state(self.call(Command::Snapshot).await?)
        }

        async fn subscribe(&self, since: u64) -> Result<ClientSubscription, ErrorReport> {
            assert!(self.pushes, "an older gateway must not be asked");
            let stream = self.client().subscribe(since).await;
            stream.map_err(|error| crate::error::report(&error))
        }
    }

    /// A follower and the gateway it follows.
    struct Followed {
        _dir: tempfile::TempDir,
        gateway: Gateway,
        client: Arc<Mutex<Client>>,
        server: JoinHandle<Result<(), crate::gateway::GatewayError>>,
        asks: Asks,
        news: mpsc::Receiver<News>,
    }

    fn followed(pushes: bool) -> Followed {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();
        let (client, server, _) = duplex_client(&gateway);
        let client = Arc::new(Mutex::new(client));
        let asks = Asks::default();
        let (sender, news) = mpsc::channel(1);
        let near = Near {
            client: client.clone(),
            pushes,
        };
        tokio::spawn(follow(near, asks.clone(), sender));
        Followed {
            _dir: dir,
            gateway,
            client,
            server,
            asks,
            news,
        }
    }

    impl Followed {
        /// The next state that is told, with its ask and how long it took.
        async fn state(&mut self) -> (u64, Snapshot, Duration) {
            let start = Instant::now();
            loop {
                if let News::Snapshot { ask, snapshot } = self.news.recv().await.unwrap() {
                    return (ask, *snapshot.unwrap(), start.elapsed());
                }
            }
        }

        /// How often each kind of news comes within `time`.
        async fn count(&mut self, time: Duration) -> (usize, usize) {
            let (mut reports, mut states) = (0, 0);
            let end = Instant::now() + time;
            while let Ok(news) = tokio::time::timeout_at(end, self.news.recv()).await {
                match news.unwrap() {
                    News::Report(_) => reports += 1,
                    News::Snapshot { .. } => states += 1,
                }
            }
            (reports, states)
        }

        async fn conversation(&self) -> a206_core::Id {
            let title = uuid::Uuid::new_v4().to_string();
            let mode = Mode::Chat;
            let create = Command::CreateThread { title, mode };
            let client = self.client.lock().unwrap().clone();
            match client.call(create).await.unwrap() {
                Reply::Thread(thread) => thread.id,
                other => panic!("{other:?}"),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_is_told_as_it_happens_and_nothing_is_asked_without_one() {
        let mut followed = followed(true);
        assert_eq!(followed.state().await.1.threads, []);
        let quiet = TRUST - CHECK;
        let (reports, states) = followed.count(quiet).await;
        assert_eq!(states, 0);
        assert!(reports <= 12, "{reports}");
        let made = followed.conversation().await;
        let (_, state, took) = followed.state().await;
        assert_eq!(state.threads[0].id, made);
        assert!(took <= REST, "{took:?}");
        // What no event told shows in the end.
        assert_eq!(followed.count(TRUST + CHECK).await.1, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_burst_of_events_is_one_read_at_a_time() {
        let mut followed = followed(true);
        followed.state().await;
        let thread = followed.conversation().await;
        followed.state().await;
        // More at once than a subscriber's queue holds, too.
        for burst in [10, 1_000] {
            let events = vec![EventKind::ThreadChanged { id: thread }; burst];
            let last = {
                let mut store = followed.gateway.store_for_test();
                store.persist_all(events).unwrap();
                store.state.last_event
            };
            let mut reads = 0;
            while followed.state().await.1.last_event < last {
                reads += 1;
            }
            assert!(reads <= 1, "{reads}");
            assert!(followed.count(REST * 4).await.1 <= 1);
        }
        // Its events are heard on.
        followed.conversation().await;
        assert!(followed.state().await.2 <= REST);
    }

    #[tokio::test(start_paused = true)]
    async fn a_gateway_that_pushes_nothing_is_polled() {
        let mut followed = followed(false);
        followed.state().await;
        let made = followed.conversation().await;
        let (_, state, took) = followed.state().await;
        assert_eq!(state.threads[0].id, made);
        assert!(took <= POLL, "{took:?}");
        let (reports, states) = followed.count(POLL * 5).await;
        assert!((4..=6).contains(&states), "{states}");
        assert!((4..=6).contains(&reports), "{reports}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_connection_is_told_and_then_followed_again() {
        let mut followed = followed(true);
        followed.state().await;
        followed.server.abort();
        let told = loop {
            match followed.news.recv().await.unwrap() {
                News::Report(Ok(_))
                | News::Snapshot {
                    snapshot: Ok(_), ..
                } => {}
                News::Report(Err(error)) => break error,
                News::Snapshot {
                    snapshot: Err(error),
                    ..
                } => break error,
            }
        };
        assert_eq!(told.kind, ErrorKind::Unavailable);
        let (client, ..) = duplex_client(&followed.gateway);
        *followed.client.lock().unwrap() = client;
        let made = followed.conversation().await;
        // Errors told meanwhile are of the connection that was lost.
        let state = loop {
            if let News::Snapshot {
                snapshot: Ok(snapshot),
                ..
            } = followed.news.recv().await.unwrap()
            {
                break snapshot;
            }
        };
        assert_eq!(state.threads[0].id, made);
        followed.conversation().await;
        let (_, state, took) = followed.state().await;
        assert_eq!(state.threads.len(), 2);
        assert!(took <= REST, "{took:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn what_an_action_changed_is_asked_for_at_once() {
        let mut followed = followed(true);
        followed.state().await;
        followed.count(CHECK).await;
        let from = followed.asks.next();
        followed.asks.now();
        let (ask, _, took) = followed.state().await;
        assert!(ask >= from && took.is_zero(), "{ask} {took:?}");
        // Nobody hears it any more.
        followed.news.close();
        while followed.news.recv().await.is_some() {}
        assert!(followed.news.is_closed());
    }
}
