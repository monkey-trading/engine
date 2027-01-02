//! The price feed tasks a node runs: the mock feed, or one task per venue connection. A rotation-set
//! member opens its warm venue connections a lead before its own turn's boundary (`Warm`), with their
//! quotes held back (`feeds::venue::live`) on the request channel the node it starts then sequences
//! from, so its first commands have fresh quotes from those venues. A connection that carries a key
//! opens only as the node starts, since the members share a vendor's one live connection per account.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow};
use engine_core::Engine;
use engine_core::session::Schedule;
use engine_core::types::{MarketId, Millis};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tracing::info;

use crate::clock::Clock;
use crate::config::{FeedProvider, FeedsSection, VenueConnection};
use crate::feeds;
use crate::feeds::status::{Connection, FeedStatus, SymbolState, SymbolStatus};
use crate::feeds::venue::{self, Held, Listings, Timing};
use crate::node::CHANNEL_CAPACITY;
use crate::node::secrets::Delivered;
use crate::node::shutdown::TaskResult;
use crate::sequencer::Request;
use crate::trusted_time::Sample;

/// How long before its own turn's boundary a member opens its venue connections: past a connection's
/// subscription, its first books and its first answered pings, with time to spare for a reconnect.
pub(crate) const WARM_LEAD: Duration = Duration::from_secs(60);

/// A node's request channel, which its sequencer reads.
type Channel = (mpsc::Sender<Request>, mpsc::Receiver<Request>);
/// Trusted time's latest sample, which the node's venue connections wait for before they open.
type Samples = watch::Receiver<Option<Sample>>;

/// Venue feeds a member opened ahead of its turn, on the request channel the node it starts sequences
/// from, their quotes held back until that node lets them through (`Live::start`). Dropping it closes
/// the connections.
pub(crate) struct Warm {
    channel: Channel,
    feeds: Live,
}

/// Warm feeds' tasks, the switch that lets their quotes through, the sources they hold their symbols to as it does,
/// and what they report to the API.
pub(crate) struct Live {
    tasks: JoinSet<TaskResult>,
    live: watch::Sender<bool>,
    listings: watch::Sender<Arc<Listings>>,
    status: FeedStatus,
}

impl Warm {
    /// Opens `feeds`' warm venue connections with their quotes held back, on a channel of their own, judging
    /// their markets' hours and sources by `view` until the engine answers and their quotes' times by `clock`; `None`
    /// for the mock feed, which opens nothing.
    /// Error cases:
    /// - as `spawn`
    pub(crate) fn open(
        feeds: &FeedsSection,
        delivered: &Delivered,
        (hours, listings): View,
        clock: &Arc<dyn Clock>,
    ) -> anyhow::Result<Option<Self>> {
        if feeds.provider != FeedProvider::Venues {
            return Ok(None);
        }
        let (channel, (live, switch)) = (mpsc::channel(CHANNEL_CAPACITY), watch::channel(false));
        let (mut tasks, status) = (JoinSet::new(), FeedStatus::default());
        let (listings, held_listings) = watch::channel(Arc::new(listings));
        let held = Held { live: switch, hours: Arc::new(hours), listings: held_listings, send_held: false };
        // The member's own samples set the clock before it opens them (`member::warm`).
        let reading = (&status, clock, None);
        spawn(&mut tasks, feeds.clone(), delivered, (&channel.0, &held), reading, Opens::Warm)?;
        Ok(Some(Self { channel, feeds: Live { tasks, live, listings, status } }))
    }
}

impl Live {
    /// Lets the feeds' quotes through to the sequencer now reading their channel, holding their symbols to
    /// `listings`, the sources its engine names, and supervises their tasks among `tasks`, as the node's own feeds
    /// are: one stopping stops the node. With every connection off for want of its delivered secret, there is no
    /// task to supervise.
    fn start(self, tasks: &mut JoinSet<TaskResult>, listings: Listings) {
        let Live { tasks: mut feeds, live, listings: held, .. } = self;
        held.send_replace(Arc::new(listings));
        live.send_replace(true);
        info!(connections = feeds.len(), "the venue feeds opened before the turn send their quotes");
        if feeds.is_empty() {
            return;
        }
        tasks.spawn(async move {
            match feeds.join_next().await {
                Some(Ok(stopped)) => stopped,
                Some(Err(e)) => ("feeds", Err(anyhow!("a venue feed task failed: {e}"))),
                None => ("feeds", Ok(())),
            }
        });
    }
}

/// The node's request channel: the one the feeds a member opened before its turn write to, with those
/// feeds, which report to `status` from then on, or a fresh one.
pub(super) fn channel(warm: Option<Warm>, status: &mut FeedStatus) -> (Channel, Option<Live>) {
    match warm {
        Some(Warm { channel, feeds }) => {
            *status = feeds.status.clone();
            (channel, Some(feeds))
        }
        None => (mpsc::channel(CHANNEL_CAPACITY), None),
    }
}

/// Starts the node's price feeds: lets through the quotes of those a member opened before its turn and
/// spawns the rest, the connections that open only at the turn (`VenueConnection::warms`), or spawns
/// all of `feeds`', sending to `tx`, reporting to `status` and reading their quotes' times by `clock`,
/// which the venue connections it opens wait for `sampled`'s first trusted time sample to set, each holding its
/// symbols to `listings`, the sources the engine names at the start, until the engine first answers it.
/// Error cases:
/// - as `spawn`
pub(super) fn start(
    tasks: &mut JoinSet<TaskResult>,
    warm: Option<Live>,
    (feeds, delivered, listings): (FeedsSection, &Delivered, Listings),
    tx: &mpsc::Sender<Request>,
    status: &FeedStatus,
    (clock, sampled): (&Arc<dyn Clock>, &Samples),
) -> anyhow::Result<()> {
    let held = Held { listings: watch::channel(Arc::new(listings.clone())).1, ..Held::never() };
    let reading = (status, clock, Some(sampled));
    match warm {
        Some(warm) => {
            warm.start(tasks, listings);
            spawn(tasks, feeds, delivered, (tx, &held), reading, Opens::Rest)
        }
        None => spawn(tasks, feeds, delivered, (tx, &held), reading, Opens::All),
    }
}

/// What a member's warm feeds start from: each market's trading hours, which they judge closures by, and the sources
/// each market's listing names, which they hold their symbols to (`venue::listings`), until the engine answers them.
pub(crate) type View = (BTreeMap<MarketId, Schedule>, Listings);

/// The `View` of `engine`.
pub(crate) fn engine_view(engine: &Engine) -> View {
    let hours = engine.markets().iter().map(|(id, market)| (*id, market.spec.schedule.clone())).collect();
    (hours, venue::listings(engine))
}

/// Whether a member whose trusted time has reached `reached` opens its venue connections for its own
/// turn at `boundary`: within `WARM_LEAD` of it, or past it while it takes the turn.
pub(crate) fn warm_due(boundary: Millis, reached: Millis) -> bool {
    let lead = Millis::try_from(WARM_LEAD.as_millis()).expect("the lead fits in milliseconds");
    boundary.saturating_sub(reached) <= lead
}

/// Which of the venue connections a config names a call opens. A member opens the warm ones ahead of
/// its turn and the rest as its turn starts, so connections to a vendor whose account the members
/// share are never open on two nodes at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Opens {
    All,
    Warm,
    Rest,
}

impl Opens {
    fn includes(self, conn: &VenueConnection) -> bool {
        match self {
            Opens::All => true,
            Opens::Warm => conn.warms(),
            Opens::Rest => !conn.warms(),
        }
    }
}

/// Spawns into `tasks` the feeds `feeds` configures that `opens` includes, each sending its prices to
/// `tx` as `held` lets it, reporting to `status` and reading the time from `clock`, each venue connection
/// waiting first for `sampled`'s first trusted time sample if given.
/// Error cases:
/// - `provider = "venues"` without `[feeds.venues]`, or the venues' TLS config or a connection's
///   credentials do not read
fn spawn(
    tasks: &mut JoinSet<TaskResult>,
    feeds: FeedsSection,
    delivered: &Delivered,
    (tx, held): (&mpsc::Sender<Request>, &Held),
    (status, clock, sampled): (&FeedStatus, &Arc<dyn Clock>, Option<&Samples>),
    opens: Opens,
) -> anyhow::Result<()> {
    match feeds.provider {
        FeedProvider::Mock => {
            let (feed_tx, clock) = (tx.clone(), clock.clone());
            tasks.spawn(async move {
                feeds::run_mock(&feeds, feed_tx, clock.as_ref()).await;
                ("feeds", Ok(()))
            });
        }
        FeedProvider::Venues => {
            let venues = feeds.venues.context("feeds.provider = \"venues\" needs [feeds.venues]")?;
            let timing = Timing::for_venues(&venues);
            let tls = venue::tls_config()?;
            for (index, conn) in venues.connections.into_iter().enumerate() {
                if !opens.includes(&conn) {
                    continue;
                }
                let (name, tls, feed_tx) = (conn.venue.name(), tls.clone(), tx.clone());
                // Off under the `secret_missing` startup raised; the monitor pages its markets.
                if delivered.withholds(&conn) {
                    let symbols = conn
                        .symbols
                        .iter()
                        .map(|s| SymbolStatus {
                            symbol: s.symbol.clone(),
                            market: s.market,
                            contract: s.contract.clone(),
                            state: SymbolState::Off,
                        })
                        .collect();
                    status.publish(name, index, Connection { symbols });
                    continue;
                }
                let credentials = delivered.credentials(&conn, &tls, timing.timeout)?;
                info!(venue = name, url = %conn.url, symbols = conn.symbols.len(), "starting venue feed");
                let (report, held, wall, sampled) =
                    ((status.clone(), index), held.clone(), clock.clone(), sampled.cloned());
                tasks.spawn(async move {
                    let quotes = (feed_tx, held, wall);
                    (name, venue::run_reporting(conn, credentials, timing, tls, quotes, report, sampled).await)
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;
    use tokio::time::timeout;

    use super::*;
    use crate::clock::test_clock::TestClock;
    use crate::feeds::tests::fake::{FakeEngine, WAIT, accept, kraken_book, listen, send};

    /// The venue connections a node starts read the time from the node's clock, not the host's: a book its
    /// venue dates five seconds past the host's clock is sequenced once a sample has come, when the node's
    /// clock reads that time.
    #[tokio::test]
    async fn the_venue_feeds_a_node_starts_read_its_clock() {
        let (listener, url) = listen().await;
        let feeds = kraken_feeds(&url);
        let clock: Arc<dyn Clock> = Arc::new(TestClock::at(crate::clock::now_ms() + 5_000));
        let sampled = watch::channel(Some(crate::test_support::sample_around(clock.as_ref()))).1;
        let ((tx, mut rx), mut tasks) = (mpsc::channel(64), JoinSet::new());
        let status = FeedStatus::default();
        let feeds = (feeds, &Delivered::default(), Listings::default());
        start(&mut tasks, None, feeds, &tx, &status, (&clock, &sampled)).unwrap();
        let (mut ws, _) = accept(&listener).await;
        let venue_ts = clock.now_ms();
        send(&mut ws, &[kraken_book("BTC/USD", "200", "201", venue_ts)]).await;
        let engine = FakeEngine::new();
        let sequenced = async {
            loop {
                match rx.recv().await.expect("the feed running") {
                    Request::Quote { cmd: engine_core::command::Command::Prices { quotes, .. }, .. } => {
                        return quotes[0].ts;
                    }
                    Request::Query(query) => engine.answer(query),
                    _ => {}
                }
            }
        };
        // Reading the venue's side answers the feed's pings.
        let answering = async { while ws.next().await.is_some() {} };
        let ts = tokio::select! {
            ts = timeout(WAIT, sequenced) => ts.expect("the book sequenced in time"),
            () = answering => panic!("the venue connection closed"),
        };
        assert_eq!(ts, venue_ts);
    }

    /// Warm feeds go live when the node starts them, and their tasks join the node's: a feed task's
    /// stopping ends the node's supervising task with its result, but with every connection off for
    /// want of its secret no task is added, so none stops the node at once.
    #[tokio::test]
    async fn starting_warm_feeds_lets_them_through_and_supervises_only_their_tasks() {
        for running in [false, true] {
            let (live, switch) = watch::channel(false);
            let (mut feeds, stop) = (JoinSet::new(), tokio::sync::oneshot::channel::<()>());
            if running {
                let stopped = stop.1;
                feeds.spawn(async move {
                    let _ = stopped.await;
                    ("kraken", Err(anyhow!("the venue task stopped")))
                });
            }
            let mut node = JoinSet::new();
            let (listings, held) = watch::channel(Arc::new(Listings::default()));
            let started = Listings::from([(1, Default::default())]);
            Live { tasks: feeds, live, listings, status: FeedStatus::default() }.start(&mut node, started.clone());
            assert!(*switch.borrow(), "the switch was not set");
            assert_eq!(**held.borrow(), started, "the feeds were not given the start's listings");
            assert_eq!(node.len(), usize::from(running), "running {running}: the node supervises {} tasks", node.len());
            if running {
                let _ = stop.0.send(());
                let (name, result) = node.join_next().await.expect("a task").expect("no panic");
                assert_eq!(
                    (name, result.is_err()),
                    ("kraken", true),
                    "the stopped feed's result did not reach the node"
                );
            }
        }
    }

    #[test]
    fn a_member_opens_its_feeds_within_the_lead_of_its_turn_and_while_it_takes_it() {
        const BOUNDARY: Millis = 1_800_000_000_000;
        let lead = Millis::try_from(WARM_LEAD.as_millis()).unwrap();
        assert!(!warm_due(BOUNDARY, BOUNDARY - lead - 1), "before the lead");
        assert!(warm_due(BOUNDARY, BOUNDARY - lead), "at the lead");
        assert!(warm_due(BOUNDARY, BOUNDARY), "at the boundary");
        assert!(warm_due(BOUNDARY, BOUNDARY + 30_000), "past it, while it takes the turn");
    }

    /// The venue connections a node starts wait for trusted time's first sample, which sets the clock they
    /// read, before they connect: none opens while the node's samples watch holds none.
    #[tokio::test]
    async fn the_venue_feeds_a_node_starts_connect_only_once_trusted_time_has_sampled() {
        let (listener, url) = listen().await;
        let clock: Arc<dyn Clock> = Arc::new(crate::clock::SystemClock);
        let (samples, sampled) = watch::channel(None);
        let ((tx, _rx), mut tasks) = (mpsc::channel(64), JoinSet::new());
        let status = FeedStatus::default();
        let feeds = (kraken_feeds(&url), &Delivered::default(), Listings::default());
        start(&mut tasks, None, feeds, &tx, &status, (&clock, &sampled)).unwrap();
        assert!(timeout(Duration::from_millis(500), listener.accept()).await.is_err(), "connected before a sample");
        samples.send_replace(Some(crate::test_support::sample_around(clock.as_ref())));
        accept(&listener).await;
    }

    // ── Helpers ──

    /// A feeds section of one public Kraken connection to `url` for BTC/USD, with test timings.
    fn kraken_feeds(url: &str) -> FeedsSection {
        let mut feeds = crate::test_support::dev_config().feeds;
        feeds.provider = FeedProvider::Venues;
        feeds.venues = Some(
            toml::from_str(&format!(
                "timeout = '5s'\nreconnect_min = '40ms'\nreconnect_max = '200ms'\nstale_after = '3s'\n\
                 min_quote_spacing = '10ms'\nping_interval = '1s'\nmax_delay = '3s'\n[[connections]]\n\
                 venue = 'kraken'\nurl = {url:?}\nsymbols = [{{ market = 1, symbol = 'BTC/USD' }}]"
            ))
            .unwrap(),
        );
        feeds
    }
}
