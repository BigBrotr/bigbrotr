//! The place of one key as another sees it: the graph of the newest converged run, in memory once for every request, and
//! the few estimates at once over it. The graph is read in the name of the installation. What it needs is counted against
//! its bound before the read: one that does not fit is refused, and the graph of a new run stands beside the old one only
//! where the two fit.

use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bigbrotr_core::PubKey;
use bigbrotr_core::rank::{OutGraph, Source};
use bigbrotr_pages::pubkey::SeenFrom;
use bigbrotr_query::{Budget, Query, ReadError, Walked, walk};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::{Instant, sleep_until, timeout};

use crate::http::Problem;

/// The estimates at once, of all callers together (start value).
const AT_ONCE: u8 = 2;
/// The graph goes after this time with no request (start value).
const IDLE: Duration = Duration::from_secs(3_600);
/// When a refused request can come again: an estimate takes less than a second (start value).
const RETRY_S: u32 = 1;
/// The unit in which the bound is counted.
const KIB: u64 = 1_024;

/// The estimates of one serve.
pub(crate) struct RankFrom {
    bound: u64,
    /// The longest wait for the graph, where the time of the request is shorter.
    patience: Duration,
    places: Arc<Semaphore>,
    graphs: Arc<Graphs>,
}

impl RankFrom {
    /// The graphs and the counters over them take at most `bound` bytes. `core` reads the graphs.
    pub(crate) fn new(core: Arc<Query>, bound: u64, patience: Duration) -> RankFrom {
        let read = move |run| -> Reading {
            let core = Arc::clone(&core);
            Box::pin(async move { core.out_graph(run).await })
        };
        RankFrom {
            bound,
            patience,
            places: Arc::new(Semaphore::new(AT_ONCE.into())),
            graphs: Graphs::new(Box::new(read), bound, IDLE),
        }
    }

    /// The place of `key` in the ranking from `from`. `core` and `budget` are those of the caller.
    pub(crate) async fn seen(
        &self,
        core: &Query,
        from: PubKey,
        key: PubKey,
        budget: Budget,
    ) -> Result<SeenFrom, Problem> {
        // Before any read, so a flood of these costs the engines nothing.
        let place = Arc::clone(&self.places).try_acquire_owned();
        let place = place.map_err(|_| Problem::too_many_estimates(RETRY_S))?;
        let runs = core.walked(budget).await?;
        let newest = *runs.first().ok_or_else(Problem::internal)?;
        let need = need(newest);
        if need > self.bound {
            return Err(core
                .too_large(newest, (need, self.bound), budget)
                .await
                .into());
        }
        let held = self.graphs.held(&runs);
        if held.as_ref().is_some_and(|held| held.run != newest) {
            self.graphs.read(newest);
        }
        let run = held.as_ref().map_or(newest, |held| held.run);
        let seen = |place: Option<u32>, distance: Option<u32>| SeenFrom {
            pubkey: hex::encode(from.0),
            place: place.map(u64::from),
            distance: distance.map(u64::from),
        };
        // Before the graph: a key that is not in it makes nobody read one.
        let [Some(node), Some(of)] = core.nodes(run, [from, key], budget).await? else {
            return Ok(seen(None, None));
        };
        let graph = match held {
            Some(held) => held,
            None => {
                let most = budget.max_time.max(self.patience);
                self.graphs.wait(newest, most).await?
            }
        };
        let walking = Walking {
            graph,
            _place: place,
        };
        let (place, distance) = walk(walking, run, Source { node, key: from }, of).await?;
        Ok(seen(place, distance))
    }
}

/// The memory of the graph of `run` with the counters of every estimate at once.
fn need(run: Walked) -> u64 {
    run.need_bytes(AT_ONCE.into())
}

/// The graph of an estimate and its place among those at once, until its walks end.
struct Walking {
    graph: Arc<Loaded>,
    _place: OwnedSemaphorePermit,
}

impl AsRef<OutGraph> for Walking {
    fn as_ref(&self) -> &OutGraph {
        &self.graph.graph
    }
}

/// A graph in memory.
struct Loaded {
    run: Walked,
    graph: OutGraph,
    _room: OwnedSemaphorePermit,
}

type Reading = Pin<Box<dyn Future<Output = Result<OutGraph, ReadError>> + Send>>;

/// What came of a read, for each request that waits for it.
type Read = Result<Arc<Loaded>, Arc<ReadError>>;

/// The graph in memory, and the one on its way.
struct Graphs {
    read: Box<dyn Fn(Walked) -> Reading + Send + Sync>,
    /// The bound in KiB: a graph takes its part before its read, and gives it back when its last walk ends.
    room: Arc<Semaphore>,
    idle: Duration,
    now: Mutex<Now>,
}

struct Now {
    held: Option<Arc<Loaded>>,
    reading: Option<(Walked, watch::Receiver<Option<Read>>)>,
    /// The last request.
    used: Instant,
}

impl Graphs {
    fn new(
        read: Box<dyn Fn(Walked) -> Reading + Send + Sync>,
        bound: u64,
        idle: Duration,
    ) -> Arc<Graphs> {
        let room = usize::try_from(bound.div_ceil(KIB)).unwrap_or(usize::MAX);
        Arc::new(Graphs {
            read,
            room: Arc::new(Semaphore::new(room.min(Semaphore::MAX_PERMITS))),
            idle,
            now: Mutex::new(Now {
                held: None,
                reading: None,
                used: Instant::now(),
            }),
        })
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The graph in memory for a request, when it is of one of `runs`: the rows of these name its nodes.
    fn held(&self, runs: &[Walked]) -> Option<Arc<Loaded>> {
        let mut now = self.now();
        now.used = Instant::now();
        let held = now.held.as_ref();
        held.filter(|held| runs.contains(&held.run)).cloned()
    }

    /// The graph of `run` after its read: `503 busy` when that takes more than `most`, and it goes on for the next
    /// request.
    async fn wait(self: &Arc<Self>, run: Walked, most: Duration) -> Result<Arc<Loaded>, Problem> {
        let mut read = self.read(run);
        let Ok(Ok(read)) = timeout(most, read.wait_for(Option::is_some)).await else {
            return Err(Problem::reading_graph());
        };
        match &*read {
            Some(Ok(loaded)) => Ok(Arc::clone(loaded)),
            Some(Err(e)) => Err(Problem::of(e)),
            None => Err(Problem::internal()),
        }
    }

    /// The read of the graph of `run`, whose need is not over the bound: the one that ended or is on its way, else a new
    /// one.
    fn read(self: &Arc<Self>, run: Walked) -> watch::Receiver<Option<Read>> {
        let mut now = self.now();
        now.used = Instant::now();
        if let Some(held) = now.held.as_ref().filter(|held| held.run == run) {
            return watch::channel(Some(Ok(Arc::clone(held)))).1;
        }
        // One whose task is gone has no end.
        let on_its_way = now.reading.as_ref();
        let on_its_way = on_its_way.filter(|(of, read)| *of == run && read.has_changed().is_ok());
        if let Some((_, read)) = on_its_way {
            return read.clone();
        }
        let (tell, read) = watch::channel(None);
        now.reading = Some((run, read.clone()));
        let kib = u32::try_from(need(run).div_ceil(KIB)).unwrap_or(u32::MAX);
        let room = Arc::clone(&self.room).try_acquire_many_owned(kib);
        if room.is_err() {
            // The two do not fit: the old one goes when its last walk ends, and the read waits for that.
            now.held = None;
        }
        drop(now);
        let graphs = Arc::clone(self);
        tokio::spawn(async move {
            let room = match room {
                Ok(room) => Ok(room),
                Err(_) => Arc::clone(&graphs.room).acquire_many_owned(kib).await,
            };
            let Ok(room) = room else { return };
            let read = (graphs.read)(run).await;
            let read = read.map(|graph| {
                Arc::new(Loaded {
                    run,
                    graph,
                    _room: room,
                })
            });
            graphs.end(run, read.map_err(Arc::new), tell);
            // The next loop holds no graph and no cache alive.
            let idle = Arc::downgrade(&graphs);
            drop(graphs);
            while let Some(at) = idle.upgrade().and_then(|graphs| graphs.used_up(run)) {
                sleep_until(at).await;
            }
        });
        read
    }

    /// The end of the read of `run`: its graph takes the place of the old one. `tell` ends here: it holds the graph too.
    fn end(&self, run: Walked, read: Read, tell: watch::Sender<Option<Read>>) {
        let mut now = self.now();
        // A newer run can have come since.
        if now.reading.as_ref().is_some_and(|(of, _)| *of == run) {
            now.reading = None;
            if let Ok(loaded) = &read {
                now.held = Some(Arc::clone(loaded));
            }
        }
        drop(now);
        tell.send_replace(Some(read));
    }

    /// When the graph of `run` goes if no request comes; `None` once it is gone, now or before.
    fn used_up(&self, run: Walked) -> Option<Instant> {
        let mut now = self.now();
        now.held.as_ref().filter(|held| held.run == run)?;
        let at = now.used + self.idle;
        if at <= Instant::now() {
            now.held = None;
            return None;
        }
        Some(at)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use bigbrotr_core::rank::Edge;
    use tokio::sync::Notify;

    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    fn run(run: u32) -> Walked {
        Walked {
            run,
            as_of: 20_796,
            nodes: 1_000,
            edges: 2,
        }
    }

    /// The need of one of these runs, in whole KiB.
    fn one() -> u64 {
        need(run(1)).div_ceil(KIB) * KIB
    }

    /// The part of the bound that no graph has.
    fn free(graphs: &Graphs) -> u64 {
        u64::try_from(graphs.room.available_permits()).unwrap() * KIB
    }

    /// Reads that wait for a word each, and their number.
    struct Reads {
        go: Arc<Notify>,
        begun: Arc<AtomicUsize>,
    }

    fn graphs(bound: u64) -> (Arc<Graphs>, Reads) {
        let (go, begun) = (Arc::new(Notify::new()), Arc::new(AtomicUsize::new(0)));
        let reads = Reads {
            go: Arc::clone(&go),
            begun: Arc::clone(&begun),
        };
        let read = move |run: Walked| -> Reading {
            let (go, begun) = (Arc::clone(&go), Arc::clone(&begun));
            Box::pin(async move {
                begun.fetch_add(1, Ordering::Relaxed);
                go.notified().await;
                let edges = [
                    Edge {
                        source: 0,
                        target: 1,
                    },
                    Edge {
                        source: 1,
                        target: 0,
                    },
                ];
                let graph = OutGraph::from_pairs(run.nodes, edges);
                graph.map_err(|e| ReadError::Row {
                    view: "rank_edges",
                    detail: e.to_string(),
                })
            })
        };
        (Graphs::new(Box::new(read), bound, IDLE), reads)
    }

    async fn ready(graphs: &Arc<Graphs>, reads: &Reads, of: Walked) -> Arc<Loaded> {
        let wait = graphs.wait(of, WAIT);
        reads.go.notify_one();
        wait.await.unwrap_or_else(|_| panic!("no graph"))
    }

    // Property: every request that waits for a graph gets the one of one read, a request that waits too long is refused
    // while the read goes on, and the next one gets its graph. Source of truth: the number of the reads.
    #[tokio::test(start_paused = true)]
    async fn one_read_for_every_request() {
        let (graphs, reads) = graphs(one());
        assert!(graphs.wait(run(1), WAIT).await.is_err());
        let (a, b, ()) = tokio::join!(
            graphs.wait(run(1), WAIT),
            graphs.wait(run(1), WAIT),
            async { reads.go.notify_one() }
        );
        let (Ok(a), Ok(b)) = (a, b) else {
            panic!("no graph")
        };
        assert!(Arc::ptr_eq(&a, &b));
        assert!(graphs.held(&[run(1)]).is_some());
        assert_eq!(reads.begun.load(Ordering::Relaxed), 1);
    }

    // Property: where two graphs fit, the old one answers until the new one is there; where they do not fit, the read of
    // the new one begins only when the last walk over the old one ended. A graph of a run whose keys are gone answers
    // nobody. Source of truth: the bound, one need more or less.
    #[tokio::test(start_paused = true)]
    async fn two_graphs_only_where_they_fit() {
        let both = [run(2), run(1)];
        let (wide, reads) = graphs(2 * one());
        ready(&wide, &reads, run(1)).await;
        wide.read(run(2));
        assert_eq!(wide.held(&both).unwrap().run, run(1));
        ready(&wide, &reads, run(2)).await;
        assert_eq!(wide.held(&both).unwrap().run, run(2));
        assert!(wide.held(&[run(4), run(3)]).is_none());

        let (narrow, reads) = graphs(2 * one() - KIB);
        let walked = ready(&narrow, &reads, run(1)).await;
        narrow.read(run(2));
        assert!(narrow.held(&both).is_none());
        reads.go.notify_one();
        assert!(narrow.wait(run(2), WAIT).await.is_err());
        assert_eq!(
            reads.begun.load(Ordering::Relaxed),
            1,
            "a read beside the old graph"
        );
        drop(walked);
        let new = narrow.wait(run(2), WAIT).await;
        assert_eq!(new.unwrap_or_else(|_| panic!("no graph")).run, run(2));
    }

    // Property: the graph goes an hour after the last request, and not before; the next request reads it again. Source of
    // truth: the paused clock.
    #[tokio::test(start_paused = true)]
    async fn an_idle_graph_goes() {
        let (graphs, reads) = graphs(one());
        graphs.held(&[run(1)]);
        ready(&graphs, &reads, run(1)).await;
        tokio::time::sleep(IDLE - WAIT).await;
        assert!(graphs.held(&[run(1)]).is_some());
        tokio::time::sleep(IDLE - WAIT).await;
        assert!(graphs.now().held.is_some());
        tokio::time::sleep(2 * WAIT).await;
        assert!(graphs.now().held.is_none());
        assert_eq!(free(&graphs), one());
        ready(&graphs, &reads, run(1)).await;
        assert_eq!(reads.begun.load(Ordering::Relaxed), 2);
    }

    // Property: a read that fails tells it to each request, keeps no room, and the next request reads again. Source of
    // truth: the rows of the bound that are free.
    #[tokio::test(start_paused = true)]
    async fn a_failed_read_is_read_again() {
        let begun = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&begun);
        let read = move |_| -> Reading {
            count.fetch_add(1, Ordering::Relaxed);
            Box::pin(async {
                Err(ReadError::Row {
                    view: "rank_edges",
                    detail: "1 edge of the 2 of the run".to_owned(),
                })
            })
        };
        let graphs = Graphs::new(Box::new(read), one(), IDLE);
        for n in 1..=2 {
            assert!(graphs.wait(run(1), WAIT).await.is_err());
            assert_eq!(begun.load(Ordering::Relaxed), n);
            assert_eq!(free(&graphs), one());
        }
    }
}
