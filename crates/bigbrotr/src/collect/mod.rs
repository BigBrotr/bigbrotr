//! The collect role (docs/spec/collect.md#role): the start path, one actor per collected relay, the admission stage,
//! the chain and the clean stop. The only point where net and store meet (docs/spec/code.md#interfaces).
//!
//! v0.1: the relays of the `[collect] relays` list, live only (docs/spec/collect.md#relays). v0.2: the dedupe map,
//! loaded at the start, and the admission metrics in the stage; the kind policy of v0.2 and the fingerprints of the
//! map in the actors; the cursor check of the start repair; the net and store counts on the handles of the registry
//! that `/metrics` serves; the byte pools of `Derived` under the governor's credit and live state, and the cold
//! bytes of the writer (`flow`); the history plan, its sessions, the body fetch and the registry reads (`history`); the
//! bandwidth budget of history, and the relay status rows with the host pauses they share (`rows`); the stage summary
//! that the governor row carries (`stages`); the ids of the spot checks (`spot`). v0.3: the schema lock in shared mode
//! from start step 2, the pause for a migration announcement and the resume as after a start
//! (docs/spec/collect.md#start-stop-crash, "An upgrade"), the same pause for a prune that removes bodies, whose resume
//! takes the collect lock again and loads a new dedupe map (docs/spec/collect.md#prune-pause), and the kind policy of
//! `default` and `[collect.kinds]`; every `active` relay of the registry under the live budget (`relays`), and the
//! connection budget that the roles and the CLI share (`budget`).

mod admit;
mod budget;
mod evidence;
mod flow;
mod health;
mod history;
mod lists;
mod memory;
pub(crate) mod metrics;
mod relays;
mod rows;
mod scheduler;
mod spot;
mod stages;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::{ProblemType, Provenance};
use bigbrotr_core::permit::Pool;
use bigbrotr_core::policy::{LiveLists, PolicyError, Selector};
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_core::{Kind, KindPolicy, RelayId, SessionId};
use bigbrotr_net::actor::{self, Fingerprints, Ids, Limits, Shared, status as net_status};
use bigbrotr_net::addr::{Clock, Table, TokioClock};
use bigbrotr_net::bandwidth::Bandwidth;
use bigbrotr_net::dial::{Dns, Guard, HostResolver, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_net::neg::ListRoom;
use bigbrotr_store::config_log::ConfigStart;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::dedupe::{Map, fallback};
use bigbrotr_store::governor::{self, Governor};
use bigbrotr_store::metrics::StoreMetrics;
use bigbrotr_store::migrations::{self, Mode, SchemaLock};
use bigbrotr_store::ops::{LOCATORS, prune, reconcile};
use bigbrotr_store::pg::{CollectLock, SessionIds, State};
use bigbrotr_store::transfer::Received;
use bigbrotr_store::writer::{Hot, Writer};
use bigbrotr_store::{Error, Store, chain, engine_hosts};
use sha2::{Digest, Sha256};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::Instant;

use crate::cli::{Failure, Out};
use crate::config::kinds::{self, Kinds, Left};
use crate::config::{self, Config, Relays, Service, Start, seeds::Seeds};
use crate::metrics::Handles;

pub(crate) use health::{cause, readiness};

/// The reports of the actors and the rows of the chain wait in channels of this many messages; a full channel stops
/// the reads of the actors. The byte permits bound the bytes from v0.2 (docs/spec/flow.md#permits).
const QUEUE: usize = 512;
/// An engine that does not answer at start: collect tries again for this long, then exits 1
/// (docs/spec/cli.md#short-commands).
const ENGINES_WAIT: Duration = Duration::from_secs(60);
const ENGINES_RETRY: Duration = Duration::from_secs(2);
/// A database older than this binary, or a migration announced at start: collect reads again after this wait, until
/// `migrate` ran.
const SCHEMA_WAIT: Duration = Duration::from_secs(5);
/// A session id that PostgreSQL did not give is asked again after this wait; the actor waits for it.
const IDS_RETRY: Duration = Duration::from_secs(1);
/// The dedupe map holds the ids of the last 48 h (docs/spec/collect.md#dedupe-map, fill rule 1): the start loads them,
/// each held 48 h from the load.
const MAP_HOLD_MS: i64 = 48 * 3_600_000;
/// After an unclean stop, the start marks the insert days of this span for a rebuild of the locators
/// (docs/spec/collect.md#start-stop-crash, step 3.2).
const DAY_MS: i64 = 86_400_000;

/// How the role ended after a signal: SIGTERM is the clean stop of Compose (exit 0), SIGINT a Ctrl-C (exit 130,
/// docs/spec/cli.md#exit-codes). Both stop the same way. The census role stops on the same signals.
pub(crate) enum Stopped {
    Term,
    Interrupt,
}

impl Stopped {
    /// The signal, for the last line of the role.
    fn signal(&self) -> &'static str {
        match self {
            Stopped::Term => "SIGTERM",
            Stopped::Interrupt => "SIGINT",
        }
    }
}

/// How one start of the role ended: stopped by a signal, or paused for a migration announcement or a prune with its
/// last epoch acknowledged, the schema lock released and the writer closed (docs/spec/collect.md#start-stop-crash, "An
/// upgrade"; #prune-pause, step 2).
enum Outcome {
    Stopped(Stopped),
    Paused,
}

enum Ended {
    Store(Error),
    /// The resolver or the signal handlers of the host did not start.
    Host(&'static str, std::io::Error),
    /// This host of an engine URL had no address for `ENGINES_WAIT`: collect dials no relay without the addresses of
    /// its engines (docs/spec/collect.md#dial-guard).
    Engine(String),
    /// The schema lock was lost with its connection and its hold cannot be proven again (`flow::Asked::Lost`): collect
    /// ends with no clean stop (docs/spec/collect.md#start-stop-crash, "An upgrade").
    SchemaLost(Cow<'static, str>),
}

impl fmt::Display for Ended {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ended::Store(e) => write!(f, "{e}"),
            Ended::Host(what, e) => write!(f, "{what} does not start: {e}"),
            Ended::Engine(host) => write!(f, "the engine host {host} has no address"),
            Ended::SchemaLost(why) => write!(f, "{why}"),
        }
    }
}

impl From<Error> for Ended {
    fn from(e: Error) -> Ended {
        Ended::Store(e)
    }
}

/// `bigbrotr collect`: exit 0 after SIGTERM once the last epoch is acknowledged; 2 with a file or a schema that is not
/// valid for it; 1 when the database has another collect or an engine stays unreachable (docs/spec/cli.md#short-commands).
/// Every part counts on `handles`, the handles of the registry that `/metrics` serves.
pub(crate) fn role(path: &Path, out: &Out, handles: Handles) -> u8 {
    let seeds = Seeds::load();
    let Start {
        mut config,
        derived,
    } = match config::start(path, Service::Collect, seeds.clone(), out) {
        Ok(start) => start,
        Err(code) => return code,
    };
    if !config.collects() {
        tracing::info!("collect does not run: every kind is skip in [collect]");
        return 0;
    }
    // The guard of this build has no Tor proxy (#756): a Tor relay would only fail at each dial.
    config.networks.retain(|n| *n == Network::Clearnet);
    // The start refuses every rule set that core's resolver refuses, and collect reads `relays` and `memory`, so the
    // `else` never runs.
    let (Ok(policy), Some(derived)) = (policy(&config.kinds), derived) else {
        return Failure::internal(
            "a valid file gives no kind policy or shares".into(),
            String::new(),
        )
        .print(out);
    };
    let urls: Vec<RelayUrl> = match &config.relays {
        Relays::Discovered => Vec::new(),
        Relays::Listed(list) => list
            .iter()
            .filter(|u| config.networks.contains(&u.network()))
            .cloned()
            .collect(),
    };
    // `config check` keeps it at 512 KiB at most.
    let limits = Limits::start(u32::try_from(config.max_event_size).unwrap_or(u32::MAX));
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let history_kinds = bigbrotr_core::policy::Kinds::history(&policy).asked();
    let admitting = (limits, policy);
    let since = oldest_asked(derived.since);
    let setup = history::Setup {
        listed: match config.relays {
            Relays::Discovered => None,
            Relays::Listed(_) => Some(urls.iter().map(|u| u.as_str().to_owned()).collect()),
        },
        networks: config.networks.clone(),
        // `config check` read the list, so it can be read; with none the order is that of the relay ids.
        seeds: Arc::new(match seeds {
            Some(Ok(seeds)) => seeds.order(),
            Some(Err(_)) | None => HashMap::new(),
        }),
        sockets: relays::Sockets::of(&derived.collect),
        since,
        provenance: config.provenance,
        kinds: history_kinds,
        every: history::READ_EVERY,
        visit: bigbrotr_net::addr::VISIT,
        slow: history::REQUEST_SLOW,
        clock: Arc::new(std::time::SystemTime::now),
        room: history::Room::of(&derived.collect),
        wanted: config::WantedRows::of(derived.split.postgres),
    };
    let tally = stages::Tally::new(
        crate::date::now_ms(),
        &config.since.to_string(),
        derived.split.collect,
    );
    let ended = runtime.block_on(run(
        &ch,
        &pg,
        (urls, &config.identity),
        admitting,
        (&derived, config.disk_free_min),
        (setup, tally, logged(&config, since)),
        &handles,
    ));
    // The last line of a role that ends with an error, for the reader of the log: the problem below is for a terminal.
    if let Err(why) = &ended {
        tracing::error!(reason = %why, "collect ends with no clean stop");
    }
    match ended {
        Ok(Stopped::Term) => 0,
        Ok(Stopped::Interrupt) => 130,
        Err(Ended::Store(e)) => out.problem(&crate::store_problem(&e), e.exit_code()),
        Err(Ended::Host(what, e)) => {
            Failure::internal(format!("{what} does not start"), e.to_string()).print(out)
        }
        Err(Ended::Engine(host)) => no_address(&host, "collect").print(out),
        Err(Ended::SchemaLost(why)) => Failure::unavailable(
            ProblemType::SchemaLost,
            "collect lost its schema lock and ended with no clean stop".into(),
            format!(
                "{why}; its last epoch would be written with no hold of the schema lock (docs/spec/deploy.md#upgrade)"
            ),
            vec!["docker compose ps collect migrate".into()],
        )
        .print(out),
    }
}

/// What the start path leaves for the run: the store that holds the lock, the writer, the schema lock in shared mode,
/// the live gaps of the relays, and the dedupe map of the start load. The history runner starts the actors, at its
/// first read of the registry.
struct Started {
    store: Store,
    writer: Writer,
    schema: SchemaLock,
    /// The live `pos` of each `active` relay that collect reads, when it has one: the start of the gap that its first
    /// live subscription asks.
    gaps: Vec<(RelayId, Option<i64>)>,
    map: Map,
}

/// The byte pools of the actors and the room of their NIP-77 lists, the limits of the governor that sets their credit,
/// `bandwidth` with the gap between two opens of the role, and the cold quota of the chain with the part of it that one
/// relay may hold.
type Pools = (
    (Pool, ListRoom),
    governor::Limits,
    (Option<u64>, Duration),
    (u64, u64),
);

/// What every start of one process uses again: the engine URLs and the listed relays; `admitting`, what each actor
/// admits its copies with beside the map, the limits and the kind policy; and the `Pools`, which count
/// on the handles of `/metrics`, so one set lives as long as the process; so does `tally`, which every part tells what
/// it sees for the stage summary, and each start takes it as its next run. The runner reads `setup`; each start writes
/// `logged` (`start`).
struct Inputs<'a> {
    ch: &'a str,
    pg: &'a str,
    urls: Vec<RelayUrl>,
    identity: &'a config::Identity,
    admitting: (Limits, Arc<KindPolicy>),
    pools: Pools,
    setup: history::Setup,
    tally: stages::Tally,
    logged: ConfigStart,
    handles: &'a Handles,
    resolver: Arc<Resolver>,
}

async fn run(
    ch: &str,
    pg: &str,
    (urls, identity): (Vec<RelayUrl>, &config::Identity),
    (limits, policy): (Limits, KindPolicy),
    (derived, disk_free_min): (&config::Derived, config::DiskFreeMin),
    (setup, tally, logged): (history::Setup, stages::Tally, ConfigStart),
    handles: &Handles,
) -> Result<Stopped, Ended> {
    // Before any step: a SIGTERM during the start ends the role with nothing written.
    let mut signals = Signals::new().map_err(|e| Ended::Host("a signal handler", e))?;
    let resolver = Resolver::new().map_err(|e| Ended::Host("the DNS resolver", e))?;
    // After the handlers: a scrape that lists the pools shows a role that a SIGTERM stops cleanly.
    let pools = (
        (
            flow::pools(derived, &handles.core),
            ListRoom::of_rest(derived.collect.rest),
        ),
        flow::limits(derived, disk_free_min),
        (derived.bandwidth, derived.collect_gap),
        (derived.collect.cold_total, derived.collect.cold_per_relay),
    );
    let inputs = Inputs {
        ch,
        pg,
        urls,
        identity,
        admitting: (limits, Arc::new(policy)),
        pools,
        setup,
        tally,
        logged,
        handles,
        resolver: Arc::new(resolver),
    };
    loop {
        match Box::pin(inputs.once(&mut signals)).await? {
            Outcome::Stopped(how) => return Ok(how),
            // Paused: nothing is written until the announcement and the pause of a prune are gone, then the role
            // resumes as after a start.
            Outcome::Paused => {
                // No tick sets them until the resume: every live copy is acknowledged, and no relay has an actor.
                handles.bigbrotr.live_lag_seconds.set(0.0);
                handles.bigbrotr.relays_without_live.set(0);
                tokio::select! {
                    () = gone_after_free(|| connect(ch, pg)) => {}
                    how = signals.next() => {
                        tracing::info!(reason = how.signal(), "collect stopped in its pause");
                        return Ok(how);
                    }
                }
            }
        }
    }
}

impl Inputs<'_> {
    /// One start of the role and its run, to a signal or to the pause of an announcement or a prune.
    async fn once(&self, signals: &mut Signals) -> Result<Outcome, Ended> {
        let (ch, pg, handles) = (self.ch, self.pg, self.handles);
        let ((pool, lists), governed, (bandwidth, gap), (cold_quota, cold_per_relay)) =
            self.pools.clone();
        let provenance = self.setup.provenance;
        // One tally for the process, with none of the state that the run before a pause told of itself.
        let tally = self.tally.next_run();
        let begun = async {
            let started = start(
                ch,
                pg,
                (self.urls.clone(), &self.setup),
                &self.logged,
                &handles.store,
            )
            .await?;
            // The governor, the relay status rows and the connection budget have connections of their own, so a row
            // never waits behind an epoch transaction, nor a count behind a tick.
            let of_governor = (
                connect(ch, pg).await?,
                Coordination::connect(pg).await?,
                Coordination::connect(pg).await?,
            );
            let of_stage = connect(ch, pg).await?;
            // After `start`, so only the holder of the collect lock writes the rows of the lists.
            let live_lists = lists::read(&started.store, &self.admitting.1).await?;
            // After `start`: the engines answered, so a name of the Compose network has its address now.
            let engines = engines(ch, pg, &self.resolver).await?;
            Ok::<_, Ended>((started, of_governor, of_stage, engines, live_lists))
        };
        let (started, (of_governor, of_rows, of_budget), of_stage, engines, live_lists) = tokio::select! {
            begun = begun => begun?,
            how = signals.next() => {
                tracing::info!(reason = how.signal(), "collect stopped before its start ended");
                return Ok(Outcome::Stopped(how));
            }
        };
        let Started {
            store,
            writer,
            schema,
            gaps,
            map,
        } = started;
        let store = Arc::new(store);
        let map: admit::SharedMap = Arc::new(RwLock::new(map));
        let (map_of_runner, map_of_flow) = (Arc::clone(&map), Arc::clone(&map));
        let guard = self.identity.guard(engines);
        // Ends with this run of the role: a paused role writes no row.
        let mut listing = JoinSet::new();
        let live_lists = live_lists.map(|l| {
            let (lists, now) = watch::channel(Arc::new(l));
            let (store, policy) = (Arc::clone(&store), Arc::clone(&self.admitting.1));
            listing.spawn(lists::keep(store, policy, lists, lists::EVERY));
            now
        });
        let shared = shared(
            Arc::clone(&self.resolver),
            guard.clone(),
            Arc::new(StoreIds {
                block: Mutex::new(writer.session_ids()),
            }),
            (self.admitting.clone(), live_lists),
            admit::fingerprints(&map),
            (bandwidth, gap, provenance, lists),
            (Arc::new(TokioClock::default()), &handles.net),
        );

        let (reports, reports_rx) = mpsc::channel(QUEUE);
        let (items, items_rx) = mpsc::channel(QUEUE);
        // The stage confirms the ids of each acknowledged epoch in the dedupe map; readiness reads the `batch` rows.
        let (acks, acks_rx) = watch::channel(None);
        // The inputs of the chain (docs/spec/flow.md#epoch): the epoch length of the governor, the hot months of the
        // history windows, the cold quota of the collector share and the wall clock.
        let (epoch, epoch_rx) = watch::channel(governor::EPOCH_MIN);
        let (hot, hot_rx) = watch::channel(Hot::History(BTreeSet::new()));
        // With provenance `off` the chain writes no sighting and counts each copy after the first of its id
        // (docs/spec/config.md#provenance).
        let writer = writer
            .with_inputs(chain::Inputs {
                epoch: epoch_rx,
                hot: hot_rx,
                cold_quota,
                clock: Arc::new(chain::Wall),
            })
            .with_provenance(self.logged.provenance);
        let chain_out = flow::ChainOut {
            cold: writer.cold(),
            acks: acks_rx.clone(),
            running: writer.chain_running(),
            cold_per_relay,
        };
        let keys = writer.wanted_keys();
        // The governor's `neg`: new NIP-77 sessions wait for its first read of `wanted` (docs/spec/flow.md#neg).
        let (neg, neg_rx) = watch::channel(governor::State::START.neg);
        let mut chain = tokio::spawn(chain::run(items_rx, writer, acks));
        let shares = flow::Shares::default();
        let (refused, refused_rx) = mpsc::unbounded_channel();
        let account = memory::Account::new(self.setup.room);
        let (hub, toward, checks) = admit::Hub::new();
        let hub = hub.with_account(account.clone());
        let board = rows::Board::counting(handles.bigbrotr.spot_checks.clone());
        let mut evidence = evidence::Evidence::new(shared.table.clone(), Arc::clone(&shared.clock));
        evidence.after_restart(&store).await;
        let (want, announcers) = admit::wanted_of(of_stage);
        let admission = admit::Admission {
            read: admit::read_of(Arc::clone(&store)),
            want,
            announcers,
            bounds: admit::Bounds {
                rows: self.setup.wanted,
                neg: neg_rx.clone(),
            },
            metrics: handles.admission.clone(),
            queue_max: fallback::BATCH,
            map,
            shares: shares.clone(),
            hub: Some(hub.clone()),
            refused: Some(refused),
            board: board.clone(),
            tally: tally.clone(),
            evidence: Some(evidence),
            provenance,
            clock: Arc::new(chain::Wall),
            cold: chain_out.cold.clone(),
        };
        let unserved = admission.metrics.unserved_ids.clone();
        tracing::info!(relays = gaps.len(), "collect starts");
        for (relay, from) in gaps {
            board.gap(relay, from);
        }
        let actors: flow::Actors = Arc::default();
        // Before any actor dials: a host that a refusal paused stays paused across the restart.
        let rows = rows::Rows::start(
            of_rows,
            shared.table.clone(),
            board.clone(),
            Arc::clone(&actors),
            shares.clone(),
            chain_out.cold.clone(),
        )
        .await;
        // Before any actor dials too.
        let budget = budget::Budget::start(
            of_budget,
            shared.table.clone(),
            Arc::clone(&shared.clock),
            board.clone(),
        )
        .await;
        let told = budget.told();
        let (budget_stop, budget_stopped) = oneshot::channel();
        let budget = tokio::spawn(budget.run(budget_stopped));
        let (flow_stop, flow_stopped) = oneshot::channel();
        let (ask, mut asked) = oneshot::channel();
        let summary = flow::Summary {
            tally: tally.clone(),
            pool: pool.clone(),
            net: handles.net.clone(),
            map: map_of_flow,
            account,
            gauges: handles.bigbrotr.clone(),
        };
        let flow = tokio::spawn(
            governed_flow(
                (governed, self.setup.wanted.total),
                Arc::clone(&actors),
                shares.clone(),
                (chain_out, epoch, neg),
                (rows, refused_rx),
                &handles.store,
                summary,
            )
            .run(
                of_governor,
                flow::Schema::new(schema, ask),
                Until(ticks(Instant::now()), flow_stopped),
            ),
        );
        let runner = history::Runner::new(
            history::Parts {
                store: Arc::clone(&store),
                hub,
                toward,
                stage: reports.clone(),
                actors: Arc::clone(&actors),
                board,
                spawn: {
                    let (shared, pool, reports) = (shared.clone(), pool.clone(), reports.clone());
                    Box::new(move |id, url, stored| {
                        told.tell([&url]);
                        let (shared, pool, sink) = (shared.clone(), pool.clone(), reports.clone());
                        match stored {
                            Some(stored) => flow::Acting::with_live(actor::spawn(
                                id, url, stored, shared, pool, sink,
                            )),
                            None => flow::Acting::without_live(actor::spawn_probe(
                                id, url, shared, pool, sink,
                            )),
                        }
                    })
                },
                lookup: lookup(guard, Arc::clone(&self.resolver)),
                shares,
                ids: Arc::clone(&shared.ids),
                map: map_of_runner,
                credit: pool.credit(),
                table: shared.table.clone(),
                unserved,
                hot,
                tally,
                neg: neg_rx,
                keys,
            },
            self.setup.clone(),
        );
        let (runner_stop, runner_stopped) = oneshot::channel();
        let runner = tokio::spawn(runner.run(runner_stopped, checks));
        let (stopping, stopping_rx) = oneshot::channel();
        let stage = tokio::spawn(admit::stage(
            reports_rx,
            reports,
            items,
            acks_rx,
            admission,
            stopping_rx,
        ));
        // Every clone of the session ids of the writer, which hold its lock connection, is in the actors and the
        // runner: once they end, the lock goes with the writer.
        drop(shared);

        // The chain ends before the stage only when another process holds the collect lock or a prune fenced the
        // writer: collect exits 1 at once, also during the clean stop, which cannot write its last epoch then
        // (docs/spec/collect.md#role, #collect-fence). `Err`: the flow read a live announcement or a held
        // `prune_pause`.
        let how = tokio::select! {
            how = signals.next() => Ok(how),
            Ok(asked) = &mut asked => match asked {
                flow::Asked::Pause(why) => Err(why),
                flow::Asked::Lost(why) => return Err(schema_lost(chain, why).await),
            },
            ended = &mut chain => return Err(lost(ended)),
        };
        // The clean stop (docs/spec/collect.md#start-stop-crash), also for the pause: stop reading, close every
        // session, write the last epoch. The stage ends when the last actor has sent its last row; the chain ends
        // after it commits the last epoch.
        let _ = stopping.send(());
        listing.shutdown().await;
        // The governor stops first: a state that it set after this would open a live subscription again.
        let _ = flow_stop.send(());
        // The flow proved the hold of the schema lock at its end: with none, also after a signal, no session is closed
        // and no last epoch is written.
        let (rows, schema) = match flow.await {
            Ok((rows, Ok(schema))) => (Some(rows), Some(schema)),
            Ok((_, Err(why))) => return Err(schema_lost(chain, why).await),
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            Err(_) => (None, None),
        };
        let stopped = async {
            // The runner next: it ends the sessions that wait on their wanted ids, and starts no actor after this.
            let _ = runner_stop.send(());
            joined(runner).await;
            let actors =
                std::mem::take(&mut *actors.write().unwrap_or_else(PoisonError::into_inner));
            for a in actors.values() {
                a.stop(actor::Stop::Clean);
            }
            let mut last = Vec::with_capacity(actors.len());
            for (relay, a) in actors {
                last.push((relay, a.join().await));
            }
            // No actor dials any more: the budget counts the last connections.
            let _ = budget_stop.send(());
            joined(budget).await;
            joined(stage).await;
            last
        };
        stop_end(how, stopped, chain, rows, schema.map(|s| (s, &store))).await
    }
}

/// The end of the clean stop, also of the pause (`how`: `Err` with the pause), once each actor was told to stop:
/// `stopped` joins the actors, then the stage, and gives the last status of each actor; the chain commits the last
/// epoch after the stage. The chain ends `Ok` once the stage has dropped its sender of items, which can be before
/// `stopped` has joined each handle: each join takes from the cooperative budget of tokio, so `stopped` yields between
/// them. So only an error of the chain ends the stop before the joins: it wrote no last epoch then
/// (docs/spec/collect.md#role, #collect-fence). So does a hold of the schema lock that cannot be proven again before
/// the chain ends (`schema`: the lock of the role and the store on which a lost hold is taken again): the chain is
/// stopped with no last epoch (docs/spec/collect.md#start-stop-crash, "An upgrade").
async fn stop_end(
    how: Result<Stopped, flow::Pause>,
    stopped: impl Future<Output = Vec<(RelayId, net_status::Status)>>,
    mut chain: JoinHandle<Result<(), Error>>,
    rows: Option<rows::Rows>,
    mut schema: Option<(flow::Schema, &Arc<Store>)>,
) -> Result<Outcome, Ended> {
    let mut stopped = std::pin::pin!(stopped);
    // The hold stays proven until the chain has ended, after the last epoch: a connection of the lock that ends
    // meanwhile is taken again at once, and a hold that cannot be proven again ends the role with no clean stop
    // (docs/spec/deploy.md#upgrade).
    let (last, ended) = {
        let kept = async {
            match schema.as_mut() {
                Some((s, store)) => s.kept(store).await,
                None => std::future::pending().await,
            }
        };
        let mut kept = std::pin::pin!(kept);
        tokio::select! {
            last = &mut stopped => tokio::select! {
                ended = &mut chain => (last, ended),
                why = &mut kept => return Err(schema_lost(chain, why).await),
            },
            ended = &mut chain => match ended {
                Ok(Ok(())) => (stopped.await, ended),
                ended => return Err(lost(ended)),
            },
            why = &mut kept => return Err(schema_lost(chain, why).await),
        }
    };
    // The row of each relay shows how its actor ended.
    if let Some(rows) = &rows {
        rows.last(std::time::SystemTime::now(), last).await;
    }
    // The chain has ended, and the writer with it. Its connection held the collect lock, and so did each clone of its
    // session ids: those of the actors and the runner, which have ended. So the lock is free once this returns, and a
    // prune that waits for the writer of collect goes on (docs/spec/collect.md#prune-pause, step 3).
    chain_ended(ended)?;
    let why = match how {
        Ok(how) => {
            tracing::info!(
                reason = how.signal(),
                "collect stopped: the last epoch is acknowledged"
            );
            return Ok(Outcome::Stopped(how));
        }
        Err(why) => why,
    };
    // After the last epoch: `migrate` takes the lock in exclusive mode only once no row of this run can come. A release
    // that fails had lost its connection, and the lock with it.
    if let Some((schema, _)) = schema
        && let Err(e) = schema.release().await
    {
        tracing::warn!(error = %e, "the schema lock ended with its connection");
    }
    match why {
        flow::Pause::Migration => tracing::warn!(
            "collect paused for a migration: the last epoch is acknowledged and the schema lock released; it resumes \
             once the announcement is gone"
        ),
        flow::Pause::Prune => tracing::warn!(
            "collect paused for a prune: every cold row and the last epoch are acknowledged and the writer closed; it \
             resumes with a new dedupe map once the prune ends"
        ),
    }
    Ok(Outcome::Paused)
}

/// The end with no clean stop after a schema lock that cannot be proven again, as beside another holder of the collect
/// lock: no last epoch. The chain goes first, with the writer; the rest ends with the process.
async fn schema_lost(chain: JoinHandle<Result<(), Error>>, why: Cow<'static, str>) -> Ended {
    chain.abort();
    let _ = chain.await;
    Ended::SchemaLost(why)
}

/// Paused (docs/spec/collect.md#start-stop-crash, "An upgrade"; #prune-pause, step 4): at each tick of `ticks` the
/// announcement and the lock `prune_pause` are read on a store of `store` with no lock, until no live announcement is
/// there and no session holds `prune_pause`; then start step 2 takes the collect lock and the schema lock again. So the
/// paused role holds nothing that `migrate` or a prune waits for or names (docs/spec/deploy.md#upgrade, steps 2 and 4),
/// and nothing is written. A read that fails is tried again at the next tick: a lost engine pauses the role as long as
/// it is lost. Also returns when `ticks` ends.
async fn gone<F>(store: impl Fn() -> F, mut ticks: impl governor::Clock)
where
    F: Future<Output = Result<Store, Error>>,
{
    while ticks.tick().await.is_some() {
        let free = async {
            let store = store().await?;
            Ok::<_, Error>(
                migrations::announcement(&store).await?.is_none()
                    && !prune::pause_held(&store).await?,
            )
        };
        match free.await {
            Ok(true) => return,
            Ok(false) => {}
            Err(e) => tracing::warn!(
                error = %e,
                "the announcement or prune_pause is not read; read again at the next tick"
            ),
        }
    }
}

/// `gone` after this process let the collect lock go: the first read is one tick later, not at once. The next take
/// of the lock is on a new connection, which knows no backend of this process, so it reads the backend of the lock
/// that went as another collect (`CollectLocked`, exit 1) until that backend has ended. A read at once that finds the
/// announcement or `prune_pause` just gone would let the take come that early. The backend was idle when its
/// connection closed, so it ends at once; the tick (`governor::TICK`, 10 s) is twice the wait of a take for a backend
/// of its own (`LOCK_WAIT_MS` of the store).
async fn gone_after_free<F>(store: impl Fn() -> F)
where
    F: Future<Output = Result<Store, Error>>,
{
    gone(store, ticks(Instant::now() + tick())).await;
}

/// The ticks of the governor of the role and of a paused role, the first at `first`.
fn ticks(first: Instant) -> Ticks {
    let mut every = tokio::time::interval_at(first, tick());
    // A late tick does not cause a burst of ticks after it.
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    Ticks(every)
}

struct Ticks(tokio::time::Interval);

impl governor::Clock for Ticks {
    async fn tick(&mut self) -> Option<SystemTime> {
        self.0.tick().await;
        Some(SystemTime::now())
    }
}

/// `governor::TICK`, or the `BB_TEST_TICK` of a test build.
fn tick() -> Duration {
    tick_of(test_build(), std::env::var("BB_TEST_TICK").ok().as_deref())
}

/// `seconds` in a test build, so a process test does not wait 10 s for each tick; in every other build, and with no
/// whole number above 0, `governor::TICK`. A short tick is also a short wait after the free of the collect lock
/// (`gone_after_free`): a test that sets it ends a pause only once `pg_locks` shows that lock free.
fn tick_of(test_build: bool, seconds: Option<&str>) -> Duration {
    seconds
        .filter(|_| test_build)
        .and_then(|s| s.parse().ok())
        .filter(|s| *s > 0)
        .map_or(governor::TICK, Duration::from_secs)
}

/// A build of `net` with the feature `test-dial`: its guard dials loopback (docs/spec/code.md#replay).
fn test_build() -> bool {
    Guard::default()
        .check(SocketAddr::from((Ipv4Addr::LOCALHOST, 1)))
        .is_ok()
}

/// What the actors of the role share (`net::actor::Shared`), on `clock`. History: the bandwidth budget of `bandwidth`,
/// bytes a second, `None` for no limit (docs/spec/flow.md#governor, "Bandwidth"): one budget per process, empty at the
/// start, on the clock of the table. Every open over all addresses waits for its turn, one each `gap`, never zero in
/// the role (`config::Derived::collect_gap`; docs/spec/collect.md#limits, "New connections of the host"). With
/// `samples` each NIP-77 session asks the samples of its spot checks, which provenance `off` has not
/// (docs/spec/collect.md#nip77); `lists` has the room for the ids of its reconciliations (docs/spec/flow.md#neg-lists).
/// `live_lists`: the kinds that live lists (docs/spec/collect.md#live-filter).
/// The role and the tests build it here.
pub(super) fn shared<R>(
    resolver: Arc<R>,
    guard: Guard,
    ids: Arc<dyn Ids>,
    ((limits, policy), live_lists): (
        (Limits, Arc<KindPolicy>),
        Option<watch::Receiver<Arc<LiveLists>>>,
    ),
    fingerprints: Fingerprints,
    (bandwidth, gap, samples, lists): (Option<u64>, Duration, bool, ListRoom),
    (clock, net): (Arc<dyn Clock>, &NetMetrics),
) -> Shared<R> {
    let table = Table::new(Arc::clone(&clock), net);
    table.pace(gap);
    Shared {
        guard,
        resolver,
        table,
        bandwidth: bandwidth.and_then(|b| Bandwidth::new(b, Arc::clone(&clock))),
        clock,
        ids,
        limits,
        lists,
        policy,
        live_lists,
        fingerprints,
        verify: bigbrotr_net::verify::Verify::per_core(),
        samples,
        evidence: true,
        auth: None,
    }
}

/// The governor of the role over the credit of the pool of `summary`, with its limits and the bound on `wanted`, and its
/// inputs: the cold bytes, the acknowledgements and the chain in flight of the writer (`chain`). Its credit starts at 0
/// (docs/spec/flow.md#permits), and its `neg` goes to the history runner and the stage on `neg` at each tick
/// (docs/spec/flow.md#neg).
/// `rows` writes the relay status rows at its tick and the pause of each relay that `refused` names. It sends the epoch
/// length on `epoch`, the input of the chain, and builds the `collect` part of the row at each tick from `summary`
/// (docs/spec/flow.md#status). The bytes that the sockets received, as the counters of `summary` give them, go into its
/// monthly transfer before each tick (docs/spec/flow.md#transfer).
fn governed_flow(
    (limits, wanted_max): (governor::Limits, u64),
    actors: flow::Actors,
    shares: flow::Shares,
    (chain, epoch, neg): (
        flow::ChainOut,
        watch::Sender<Duration>,
        watch::Sender<governor::Neg>,
    ),
    (rows, refused): (rows::Rows, mpsc::UnboundedReceiver<RelayId>),
    metrics: &StoreMetrics,
    summary: flow::Summary,
) -> flow::Flow {
    let wanted = Pool::new(0, limits.max, 0).credit();
    let (chain_times, chain_times_rx) = flow::chain_times();
    // No value before the first tick of collect: the governor writes no `collect` key until then.
    let (collect, collect_rx) = watch::channel(serde_json::Value::Null);
    let received = Received::default();
    let transfer = flow::Transfer::new(received.clone(), &summary.net);
    let governor = Governor::new(
        wanted.clone(),
        limits,
        received,
        chain_times_rx,
        chain.running.clone(),
        epoch,
        collect_rx,
        metrics.clone(),
    )
    .with_wanted_max(wanted_max);
    let (account, map) = (summary.account.clone(), Arc::clone(&summary.map));
    flow::Flow {
        governor,
        steer: flow::Steer::new(
            summary.pool.credit(),
            wanted,
            neg,
            actors,
            shares,
            chain.cold_per_relay,
        ),
        cold: chain.cold,
        acks: chain.acks,
        running: chain.running,
        chain_times,
        rows,
        refused,
        summary,
        transfer,
        dedupe_entries: metrics.dedupe_entries.clone(),
        map_entries: None,
        collect,
        memory: memory::Guard::new(account, map, crate::machine::cgroup_folder(Path::new("/"))),
    }
}

/// The clock of the governor of the role: its ticks until the stop.
struct Until(Ticks, oneshot::Receiver<()>);

impl governor::Clock for Until {
    async fn tick(&mut self) -> Option<std::time::SystemTime> {
        tokio::select! {
            _ = &mut self.1 => None,
            at = self.0.tick() => at,
        }
    }
}

/// Start steps 1 to 6 of docs/spec/collect.md#start-stop-crash: the configuration is checked before (step 1); step 2
/// waits for the tables of this binary (`migrated`), takes the collect lock outside the pause of a prune
/// (`collect_lock`), then the schema lock in shared mode (`schema`); step 3 is `repair`; step 4 loads the dedupe map;
/// the actors dial at 4 opens per second per address in `net::addr` (step 5); for step 6 `stored` gives each relay the
/// live `pos` from which its actor asks its gap, and the flag that keeps its live part closed. A resume after a pause
/// runs the same steps, so its map is loaded after the prune. After step 3 each start, a resume too, writes the
/// `config_log` row of `logged` with its own time (docs/spec/data.md#small-record): only the holder of the collect lock
/// writes one, so each row is the start of a period of the record.
async fn start(
    ch: &str,
    pg: &str,
    (urls, setup): (Vec<RelayUrl>, &history::Setup),
    logged: &ConfigStart,
    metrics: &StoreMetrics,
) -> Result<Started, Error> {
    let store = connect(ch, pg).await?;
    migrated(&store).await?;
    // Before the lock: its take clears the mark.
    let clean = store.collect_clean().await?;
    let lock = collect_lock(&store, || connect(ch, pg)).await?;
    let schema = schema(&store).await?;
    let mut writer = store
        .collect_writer(lock)
        .await?
        .with_metrics(metrics.clone());
    let now_ms = crate::date::now_ms();
    // A kill (the memory limit, a crash of the host) lets no process write why it ends, so the next start says it.
    if !clean {
        tracing::warn!("the last run ended without a stop line");
    }
    repair(&store, &mut writer).await?;
    store
        .log_config(&ConfigStart {
            at_ms: now_ms,
            ..logged.clone()
        })
        .await?;
    let map = load_map(&store, now_ms, logged.provenance == Provenance::All).await?;
    for url in urls {
        // A listed URL is the user's permission: it enters the registry as `active`, like `relay add`.
        store.relay_host(&url, "operator").await?;
    }
    // After the repair, which closes the open sessions at this W, and before the first epoch. No `batch` row of
    // collect, or a W of 0, is a first start: an epoch sealed before the admission stage sent a W has `w` 0
    // (`chain::run`), so no live row was ever confirmed, and a gap from 0 would ask every relay for its whole history.
    let active: Vec<RelayId> = store
        .relays()
        .await?
        .into_iter()
        .filter(|r| r.state == State::Active && setup.reads(&r.url).is_some())
        .map(|r| r.id)
        .collect();
    let from: HashMap<RelayId, i64> = writer.live_gaps(&active).await?.into_iter().collect();
    let gaps = active
        .into_iter()
        .map(|relay| (relay, from.get(&relay).copied()))
        .collect();
    Ok(Started {
        store,
        writer,
        schema,
        gaps,
        map,
    })
}

/// The addresses that a dial of a relay would try, by the checks of the dial (docs/spec/collect.md#dial-guard).
fn lookup(guard: Guard, resolver: Arc<Resolver>) -> history::Lookup {
    Arc::new(move |url| {
        let (guard, resolver) = (guard.clone(), Arc::clone(&resolver));
        Box::pin(async move {
            match guard.resolve(&url, &*resolver).await {
                Ok(addresses) => addresses.iter().map(SocketAddr::ip).collect(),
                Err(_) => Vec::new(),
            }
        })
    })
}

/// Start step 2 beside a prune (docs/spec/collect.md#prune-pause, step 4): the collect lock, then one read of
/// `prune_pause`. While a session holds it, the lock goes with its connection, so the writer that it would open is
/// closed and the prune's wait for a stopped writer passes; collect waits until the pause is free (`gone_after_free`,
/// on stores of `store_of`), then takes the lock and reads once more. The take writes a new token of the collect
/// fence, and the prune writes its token before it reads the lock, so a start and a prune never both go on: the start
/// reads the pause held, or the prune reads the lock held and waits for the pause of the role (#collect-fence).
async fn collect_lock<F>(store: &Store, store_of: impl Fn() -> F) -> Result<CollectLock, Error>
where
    F: Future<Output = Result<Store, Error>>,
{
    loop {
        let lock = store.collect_lock().await?;
        if !prune::pause_held(store).await? {
            return Ok(lock);
        }
        drop(lock);
        tracing::warn!(
            "collect waits for a prune: the collect lock is free, and nothing is written until prune_pause is free"
        );
        gone_after_free(&store_of).await;
    }
}

/// Step 3: the completion of the epochs that an earlier process cut after their `events` step, the cursor part of
/// `bigbrotr reconcile`, then the close of the sessions that an unclean stop left `open`. The completion goes first, at
/// every start: any stop between the bodies of an epoch and its acknowledgement leaves a journal row, also a stop
/// that leaves no `open` session. Its error ends the start before the rest, so no key is read beside an insert of the
/// earlier process that the engine did not stop (`Error::ChainHeld` names the table, never the id). The cursor check
/// runs at every start: the `batch` rows do not name the cursors that an epoch moved, and after a clean stop no cursor
/// is ahead of its sessions, so it moves nothing then. The close goes last: an `open` row is the sign of an unclean
/// stop, so a stop during the repair leaves the sign, and the next start runs the whole repair again. Each step is
/// idempotent and deletes no row of the record.
async fn repair(store: &Store, writer: &mut Writer) -> Result<(), Error> {
    for done in writer.complete_journal().await? {
        tracing::warn!(
            epoch = done.epoch,
            sightings = done.sightings,
            not_found = done.not_found,
            "start repair: cut epoch completed, the journaled sightings of its stored bodies written"
        );
    }
    let moved = reconcile::cursors(store, None).await?;
    // Step 3.2: an `open` row is the sign of an unclean stop, which can lose the locator rows of acknowledged epochs.
    if writer.open_sessions().await? > 0 {
        let now = SystemTime::now();
        let now_ms = crate::date::unix_ms(now);
        let marked = writer
            .mark_days(&LOCATORS, now_ms - DAY_MS, now_ms + 1, now)
            .await?;
        tracing::warn!(
            marked,
            "start repair: the locator days of the last 24 h marked for a rebuild"
        );
    }
    let closed = writer.close_open_sessions().await?;
    if closed > 0 || !moved.back.is_empty() {
        tracing::warn!(
            sessions = closed,
            cursors = moved.back.len(),
            "start repair: open sessions closed as interrupted at W, cursors moved back to what the sessions prove"
        );
    }
    Ok(())
}

/// Step 4: one read of the ids with a `created_at` from 48 h before `now_ms` on, into a new map. They hold for 48 h as
/// the ids that arrive (fill rule 1), so a copy of one that arrives again is known in RAM, never asked of the fallback
/// read; the load keeps no window, so no sorted list beside the entries. With provenance `off` the read is on `events`
/// (docs/spec/collect.md#dedupe-map).
async fn load_map(store: &Store, now_ms: i64, provenance: bool) -> Result<Map, Error> {
    let from = u64::try_from((now_ms - MAP_HOLD_MS).div_euclid(1_000)).unwrap_or(0);
    let mut map = Map::new();
    map.load_held(store, from, now_ms + MAP_HOLD_MS, provenance)
        .await?;
    Ok(map)
}

/// Step 8 of the dial guard for collect: the addresses of the hosts of the two engine URLs, each tried again for
/// `ENGINES_WAIT`, as an engine that does not answer.
async fn engines(ch: &str, pg: &str, resolver: &Resolver) -> Result<Vec<IpAddr>, Ended> {
    let hosts = engine_hosts(ch, pg)?;
    engine_addresses(&hosts, resolver, ENGINES_WAIT)
        .await
        .map_err(Ended::Engine)
}

/// Step 8 of the dial guard: every address of every engine host (docs/spec/collect.md#dial-guard). A host with no
/// address is tried again until `wait` has passed since the first lookup, then is the `Err`: the guard never runs
/// without an engine address that a client can reach.
pub(crate) async fn engine_addresses(
    hosts: &[String],
    resolver: &Resolver,
    wait: Duration,
) -> Result<Vec<IpAddr>, String> {
    let first = Instant::now();
    let mut addresses = Vec::new();
    for host in hosts {
        loop {
            match resolver.engine(host).await {
                Some(ips) => {
                    addresses.extend(ips);
                    break;
                }
                None if first.elapsed() >= wait => return Err(host.clone()),
                None => {
                    tracing::warn!(host, "an engine host has no address; collect tries again");
                    tokio::time::sleep(ENGINES_RETRY).await;
                }
            }
        }
    }
    Ok(addresses)
}

/// The problem of an engine host with no address, for `who`, the command that dials no relay without it.
pub(crate) fn no_address(host: &str, who: &str) -> Failure {
    Failure::unavailable(
        ProblemType::StoreUnavailable,
        format!("the engine host {host} has no address"),
        format!(
            "{who} dials no relay before it knows every address of the engines (docs/spec/collect.md#dial-guard)"
        ),
        vec!["check the hosts of BIGBROTR_CLICKHOUSE_URL and BIGBROTR_POSTGRES_URL".into()],
    )
}

/// The engines, tried again for `ENGINES_WAIT` while they do not answer; a URL that cannot be read fails at once.
async fn connect(ch: &str, pg: &str) -> Result<Store, Error> {
    let first = Instant::now();
    loop {
        match Store::connect(ch, pg).await {
            Ok(store) => return Ok(store),
            Err(e @ Error::Url { .. }) => return Err(e),
            Err(e) if first.elapsed() >= ENGINES_WAIT => return Err(e),
            Err(e) => {
                tracing::warn!(error = %e, "an engine does not answer; collect tries again");
                tokio::time::sleep(ENGINES_RETRY).await;
            }
        }
    }
}

/// Start step 2 before the first take of the collect lock: the take writes `collect_fence` and `collect_stop`, which a
/// database has only once `migrate` applied the files of this binary. So collect waits here on an older database and
/// holds no lock between two reads. Each read is under the schema lock: in the middle of an apply a ledger can hold the
/// mark of a file that this binary does not know, which is no database to build again. An announcement does not wait
/// here but in `schema`, under the collect lock, so a second collect still ends at once.
async fn migrated(store: &Store) -> Result<(), Error> {
    let mut said = false;
    loop {
        let lock = SchemaLock::read(store, flow::ROLE).await?;
        let pending = migrations::migrate(store, Mode::Check).await?;
        lock.release().await?;
        if pending.is_empty() {
            return Ok(());
        }
        if !said {
            tracing::warn!(
                why = "the schema is older than this binary",
                "collect waits for migrate"
            );
            said = true;
        }
        tokio::time::sleep(SCHEMA_WAIT).await;
    }
}

/// Start step 2 (docs/spec/deploy.md#upgrade, the start table): the schema lock in shared mode, kept when no migration
/// is announced and both ledgers are those of this binary. The ledgers are read under the lock, so no `migrate` applies
/// between the read and the run. An announcement or an older database: the lock goes and collect waits for `migrate`,
/// reading again after `SCHEMA_WAIT`; a newer database or a changed migration is the error (exit 2).
async fn schema(store: &Store) -> Result<SchemaLock, Error> {
    let mut said = None;
    loop {
        let why = match SchemaLock::shared(store, flow::ROLE).await? {
            None => "a migration is announced",
            Some(lock) => {
                if migrations::migrate(store, Mode::Check).await?.is_empty() {
                    return Ok(lock);
                }
                lock.release().await?;
                "the schema is older than this binary"
            }
        };
        if said != Some(why) {
            tracing::warn!(why, "collect waits for migrate");
            said = Some(why);
        }
        tokio::time::sleep(SCHEMA_WAIT).await;
    }
}

/// The kind policy of `default` and `[collect.kinds]` (docs/spec/config.md#kinds): core's resolver, with the `encrypted`
/// group as its own step between the ranges and the classes.
fn policy(kinds: &Kinds) -> Result<KindPolicy, PolicyError> {
    let rules: Vec<(Selector, bigbrotr_core::Level)> = kinds
        .rules
        .iter()
        .chain([&kinds.encrypted])
        .filter_map(|r| {
            let selector = match r.left {
                Left::Kind(k) => Selector::Kind(Kind(k)),
                Left::Range(a, b) => Selector::Range(Kind(a), Kind(b)),
                Left::Encrypted => Selector::Encrypted,
                Left::Class(c) => Selector::Class(c),
                Left::Default => return None,
            };
            Some((selector, r.level))
        })
        .collect();
    KindPolicy::new(&rules, kinds.default.level)
}

/// The oldest `created_at` that history asks for with this `since`; `None`: history asks nothing.
fn oldest_asked(since: config::Window) -> Option<u64> {
    match since {
        config::Window::All => Some(0),
        config::Window::LiveOnly => None,
        config::Window::From(d) => Some(u64::try_from(d.days()).unwrap_or(0) * 86_400),
    }
}

/// The `config_log` row of `config`, with no time yet: each start writes it with its own
/// (docs/spec/data.md#small-record). `levels` maps each kind rule, its left side as the file writes it without quotes
/// (`default`, `encrypted`, `7`, `30000-30099`, a class), to its level. `config_hash` is the sha256 of the JSON text,
/// with no spaces and with sorted keys, of the `[collect]` table with each key at its value or its default: so two
/// files that say the same give the same hash, whatever their order, comments or spelling. The relays of a list are
/// canonical. `since`: what [`oldest_asked`] gives.
fn logged(config: &Config, since: Option<u64>) -> ConfigStart {
    let rule = |r: &kinds::Rule| {
        (
            r.left.key().trim_matches('"').to_owned(),
            kinds::level_name(r.level),
        )
    };
    // Sorted whatever the features of `serde_json`: its map keeps the order of insertion with `preserve_order`.
    let table: BTreeMap<String, &str> = [&config.kinds.encrypted]
        .into_iter()
        .chain(&config.kinds.rules)
        .map(rule)
        .collect();
    let mut levels = table.clone();
    levels.extend([rule(&config.kinds.default)]);
    let provenance = if config.provenance {
        Provenance::All
    } else {
        Provenance::Off
    };
    let relays = match &config.relays {
        Relays::Discovered => serde_json::json!("discovered"),
        Relays::Listed(list) => {
            serde_json::json!(list.iter().map(RelayUrl::as_str).collect::<Vec<_>>())
        }
    };
    let networks: Vec<&str> = config.networks.iter().map(|n| n.as_str()).collect();
    let collect: BTreeMap<&str, serde_json::Value> = [
        (
            "default",
            kinds::level_name(config.kinds.default.level).into(),
        ),
        ("kinds", serde_json::json!(table)),
        ("max_event_size", config.max_event_size.into()),
        ("networks", networks.into()),
        ("provenance", serde_json::json!(provenance)),
        ("relays", relays),
        ("since", config.since.to_string().into()),
    ]
    .into();
    ConfigStart {
        at_ms: 0,
        config_hash: Sha256::digest(serde_json::json!(collect).to_string()).into(),
        provenance,
        levels: serde_json::json!(levels),
        since: since.unwrap_or(u64::MAX),
    }
}

/// A task of the role ended: a panic goes on (a release build aborts before; docs/spec/code.md#roles).
async fn joined(task: JoinHandle<()>) {
    if let Err(e) = task.await
        && e.is_panic()
    {
        std::panic::resume_unwind(e.into_panic());
    }
}

/// The end of the chain: its error (`CollectLocked` when another process holds the collect lock, `CollectFenced`,
/// `ProvenanceOffRow`, or the error of the clean-stop mark at its normal end: `chain::run`); a panic goes on.
fn chain_ended(ended: Result<Result<(), Error>, JoinError>) -> Result<(), Error> {
    match ended {
        Ok(end) => end,
        Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
        Err(_) => Ok(()),
    }
}

/// The chain ended before the stage: while rows can still come, only its own error ends it (`CollectLocked`,
/// `CollectFenced` or `ProvenanceOffRow`: `chain::run`), so an end with none is taken as `CollectLocked`.
fn lost(ended: Result<Result<(), Error>, JoinError>) -> Ended {
    chain_ended(ended)
        .err()
        .unwrap_or(Error::CollectLocked)
        .into()
}

/// The session ids of the actors: blocks of 1,000 from the sequence `session_id`, taken on the connection of the
/// writer, under the collect lock (docs/spec/collect.md#sessions).
struct StoreIds {
    block: Mutex<SessionIds>,
}

impl Ids for StoreIds {
    fn next(&self) -> Pin<Box<dyn Future<Output = SessionId> + Send + '_>> {
        Box::pin(async move {
            let mut block = self.block.lock().await;
            loop {
                match block.next().await {
                    Ok(id) => return id,
                    // PostgreSQL down: the actor waits, as the epochs do (docs/spec/collect.md#start-stop-crash).
                    Err(e) => {
                        tracing::warn!(error = %e, "no session id; asked again");
                        tokio::time::sleep(IDS_RETRY).await;
                    }
                }
            }
        })
    }
}

/// The resolver of the role: the host's. A test build (`test_build`) also answers the names of `BB_TEST_HOSTS`,
/// `name=ip,…` (a name given twice has both answers), for the relays and for the engine hosts: the process tests reach
/// their replay relays by names that the URL rules accept, while the URL rules refuse a loopback address in every
/// build.
pub(crate) struct Resolver {
    host: HostResolver,
    fixed: HashMap<String, Vec<IpAddr>>,
}

impl Resolver {
    pub(crate) fn new() -> std::io::Result<Resolver> {
        Ok(Resolver {
            host: HostResolver::from_host()?,
            fixed: fixed(test_build(), std::env::var("BB_TEST_HOSTS").ok().as_deref()),
        })
    }

    /// The addresses of an engine host as its client reaches them: `tokio::net::lookup_host`, the lookup of
    /// tokio-postgres and, through `std`, of the HTTP client of ClickHouse. An IP literal is its own answer; any other
    /// text goes to the system resolver (`getaddrinfo`), never to `hickory`: a legacy number form (`2130706433`), a
    /// scope id (`fe80::1%eth0`) or a name of the search domains (a Compose service) has an address only by its rules.
    /// `None`: no address.
    async fn engine(&self, host: &str) -> Option<Vec<IpAddr>> {
        if let Some(ips) = self.fixed.get(host) {
            return Some(ips.clone());
        }
        let ips: Vec<IpAddr> = tokio::net::lookup_host((host, 0))
            .await
            .ok()?
            .map(|a| a.ip())
            .collect();
        (!ips.is_empty()).then_some(ips)
    }
}

/// The table of `BB_TEST_HOSTS`; empty but in a test build.
fn fixed(test_build: bool, list: Option<&str>) -> HashMap<String, Vec<IpAddr>> {
    let mut table: HashMap<String, Vec<IpAddr>> = HashMap::new();
    let pairs = list
        .filter(|_| test_build)
        .into_iter()
        .flat_map(|l| l.split(','))
        .filter_map(|pair| pair.split_once('='))
        .filter_map(|(name, ip)| Some((name, ip.parse::<IpAddr>().ok()?)));
    for (name, ip) in pairs {
        table.entry(name.to_owned()).or_default().push(ip);
    }
    table
}

impl Resolve for Resolver {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        match self.fixed.get(host) {
            Some(ips) => Ok(ips.clone()),
            None => self.host.lookup(host).await,
        }
    }
}

/// SIGTERM and SIGINT of a role, from the start of its runtime on.
pub(crate) struct Signals {
    term: Signal,
    interrupt: Signal,
}

impl Signals {
    pub(crate) fn new() -> std::io::Result<Signals> {
        Ok(Signals {
            term: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
        })
    }

    pub(crate) async fn next(&mut self) -> Stopped {
        tokio::select! {
            _ = self.term.recv() => Stopped::Term,
            _ = self.interrupt.recv() => Stopped::Interrupt,
        }
    }
}

// Test code only: the NIP-77 harness that the tests of `history` and `scheduler` share.
#[cfg(test)]
mod neg_tests;

// Test code only: the tests of `alerts` and `maintain` read the rows that a tick of collect writes.
#[cfg(test)]
pub(crate) use rows::tests::Collecting;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::task::Poll;

    use bigbrotr_core::EventId;
    use bigbrotr_core::url::canonical;
    use bigbrotr_net::dial::{DialError, Why};
    use bigbrotr_store::testkit::TempDb;
    use bigbrotr_store::writer::{Ack, Claim, SampleOutcome, SampleRow};

    use super::*;

    fn resolver(fixed: &str) -> Resolver {
        Resolver {
            host: HostResolver::from_host().unwrap(),
            fixed: super::fixed(true, Some(fixed)),
        }
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    // Property: collect admits with the level that `config check` names for each kind, on rule sets that use every left
    // side and four pairs of `default` and `encrypted`: the file, its explanation and the stored rows agree. Source of
    // truth: the resolver of `config::kinds` (`Kinds::level`), which reaches the group by number rules of its own, and
    // the precedence of docs/spec/config.md#kinds (a range beats `encrypted`, `encrypted` beats a class).
    #[test]
    fn policy_is_the_config_check_level() {
        use bigbrotr_core::Level::{Full, Lean, Meta, Skip};
        use bigbrotr_core::policy::KindClass;

        use crate::config::kinds::Rule;

        let rule = |left, level| Rule {
            left,
            level,
            line: Some(1),
        };
        let sets = [
            vec![],
            vec![
                rule(Left::Kind(4), Full),
                rule(Left::Range(30000, 30099), Lean),
                rule(Left::Range(30020, 30030), Full),
                rule(Left::Class(KindClass::Regular), Meta),
                rule(Left::Class(KindClass::Replaceable), Skip),
                rule(Left::Kind(24133), Full),
            ],
            vec![
                rule(Left::Range(1000, 2000), Skip),
                rule(Left::Class(KindClass::Addressable), Full),
                rule(Left::Range(20000, 20010), Meta),
            ],
        ];
        for (i, rules) in sets.into_iter().enumerate() {
            for (default, encrypted) in [(Full, Lean), (Skip, Meta), (Meta, Full), (Lean, Skip)] {
                let kinds = Kinds::new(
                    rule(Left::Default, default),
                    rule(Left::Encrypted, encrypted),
                    rules.clone(),
                )
                .unwrap();
                let p = policy(&kinds).unwrap();
                for k in 0..=u16::MAX {
                    assert_eq!(p.level(Kind(k)), kinds.level(k), "set {i}, kind {k}");
                }
            }
        }
    }

    // Property: an engine host has the addresses that its client reaches, also in the forms that only getaddrinfo
    // reads. Source of truth, by hand: inet_aton(3) (one number is the whole 32-bit address, 2130706433 = 0x7f000001;
    // `127.1` is 127.0.0.1), RFC 4007 11.2 (the zone of `fe80::1%lo` is no part of the address), and an IP literal is
    // its own answer. No lookup leaves the host: each form is read by the C library itself.
    #[tokio::test]
    async fn engine_host_as_its_client_reads_it() {
        let r = resolver("");
        for (host, want) in [
            ("2130706433", "127.0.0.1"),
            ("127.1", "127.0.0.1"),
            ("fe80::1%lo", "fe80::1"),
            ("::ffff:127.0.0.1", "::ffff:127.0.0.1"),
            ("93.184.215.14", "93.184.215.14"),
            ("2a01:4f8::1", "2a01:4f8::1"),
        ] {
            assert_eq!(r.engine(host).await, Some(vec![ip(want)]), "{host}");
        }
        // An interface that does not exist: no address, and no name lookup of the text.
        assert_eq!(r.engine("fe80::1%bb-no-such-if").await, None);
    }

    // Property: the guard of the binary refuses every address of every engine host, on every port and in its mapped
    // form, with the engine rule, and only those: the engines of an installation on public addresses, reached by a
    // relay URL that names the address directly, by another port, or by the IPv4-mapped form. The default guard of a
    // build with no test switch is `Guard::strict()` plus the engines. Source of truth: docs/spec/census.md#dial-guard,
    // steps 2 and 8; the hosts written in the two URLs.
    #[tokio::test]
    async fn engine_addresses_refused_on_every_port() {
        let r = resolver("");
        let engines = engines(
            "http://default:secret@93.184.215.14:8123/bigbrotr",
            "postgresql://bigbrotr:secret@[2a01:4f8::1]:5432/bigbrotr",
            &r,
        )
        .await
        .unwrap_or_else(|_| panic!("the engine hosts have no address"));
        assert_eq!(engines, [ip("93.184.215.14"), ip("2a01:4f8::1")]);
        let guard = Guard::strict().with_engines(engines);
        for relay in [
            "wss://93.184.215.14",
            "wss://93.184.215.14:8123",
            "wss://93.184.215.14:9000",
            "wss://[::ffff:93.184.215.14]:5432",
            "wss://[2a01:4f8::1]:443",
            "ws://[2a01:4f8::1]:5432",
        ] {
            let url = canonical(relay).unwrap();
            match guard.resolve(&url, &r).await {
                Err(DialError::Blocked {
                    why: Why::Engine, ..
                }) => {}
                other => panic!("{relay}: {other:?}"),
            }
        }
        let other = canonical("wss://93.184.215.15:8123").unwrap();
        assert!(guard.resolve(&other, &r).await.is_ok());
    }

    // Property: an engine host with no address fails the start after `ENGINES_WAIT`, as an engine that does not
    // answer: the guard never runs without it. Source of truth: docs/spec/collect.md#dial-guard (step 8) and
    // docs/spec/cli.md#short-commands (an engine that stays unreachable: exit 1); the paused tokio clock.
    #[tokio::test(start_paused = true)]
    async fn engine_host_without_address_fails_closed() {
        let r = resolver("");
        let first = Instant::now();
        let got = engines(
            "http://default:secret@127.0.0.1:8123",
            "host=fe80::1%bb-no-such-if dbname=bigbrotr",
            &r,
        )
        .await;
        match got {
            Err(Ended::Engine(host)) => assert_eq!(host, "fe80::1%bb-no-such-if"),
            Err(_) => panic!("another failure"),
            Ok(ips) => panic!("{ips:?}"),
        }
        assert!(first.elapsed() >= ENGINES_WAIT);
    }

    /// The chain of collect on a writer of `db` with `provenance`, the sender of its rows, which the stage holds, and
    /// its acknowledgements.
    async fn chain_of(
        db: &TempDb,
        provenance: Provenance,
    ) -> (
        mpsc::Sender<chain::Item>,
        JoinHandle<Result<(), Error>>,
        watch::Receiver<Option<Ack>>,
    ) {
        let store = db.store();
        let lock = store.collect_lock().await.unwrap();
        let writer = store
            .collect_writer(lock)
            .await
            .unwrap()
            .with_provenance(provenance);
        let (items, items_rx) = mpsc::channel(1);
        let (acks, acks_rx) = watch::channel(None);
        let chain = tokio::spawn(chain::run(items_rx, writer, acks));
        (items, chain, acks_rx)
    }

    /// Waits until the chain of `acks` has ended, a fact and no wall-clock bound (#2204): `chain::run` drops the sender
    /// of the acknowledgements as it returns, in the last poll of its task. A test of one thread polls this only after
    /// that poll, so its task has ended then.
    async fn chain_end(mut acks: watch::Receiver<Option<Ack>>) {
        while acks.changed().await.is_ok() {}
    }

    /// The end of `stop_end` with `how` on a chain of `db` that has committed its last epoch and ended while the join
    /// of one actor is held: the first poll must leave the stop waiting for that join. Returns the end, and by SQL the
    /// clean-stop mark and the `batch` rows of collect.
    async fn held_join(
        db: &TempDb,
        how: Result<Stopped, flow::Pause>,
    ) -> (Result<Outcome, Ended>, (bool, i64)) {
        let (items, chain, acks) = chain_of(db, Provenance::All).await;
        // The stage has ended: the chain writes its last epoch and its mark, then ends.
        drop(items);
        chain_end(acks).await;
        assert!(chain.is_finished());
        // The join of one actor, held until the test lets it end.
        let (release, held) = oneshot::channel::<()>();
        let actor = tokio::spawn(async move {
            let _ = held.await;
        });
        let stopped = async move {
            joined(actor).await;
            Vec::new()
        };
        let mut end = std::pin::pin!(stop_end(how, stopped, chain, None, None));
        let first = std::future::poll_fn(|cx| Poll::Ready(end.as_mut().poll(cx))).await;
        assert!(
            first.is_pending(),
            "the stop ended before the join of its actor"
        );
        release.send(()).unwrap();
        let end = end.await;
        let pg = db.postgres();
        let clean: bool = pg
            .query_one("SELECT clean FROM collect_stop WHERE id = 1", &[])
            .await
            .unwrap()
            .get(0);
        let epochs: i64 = pg
            .query_one("SELECT count(*) FROM batch WHERE writer = 'collect'", &[])
            .await
            .unwrap()
            .get(0);
        (end, (clean, epochs))
    }

    /// The end of `stop_end` on a chain of `db` that ended with `ProvenanceOffRow` while the stage still sends, with
    /// joins that never end: the stop ends at its first poll after the end of the chain. One more poll is let pass, as
    /// the task budget of tokio can hold a join handle that is ready for one poll; a stop that waits for the joins
    /// never ends, so the verdict is by polls, not by the wall clock (#2204).
    async fn chain_error(db: &TempDb) -> Result<Outcome, Ended> {
        let (items, chain, acks) = chain_of(db, Provenance::Off).await;
        let sample = SampleRow {
            relay: RelayId(1),
            session: SessionId(1),
            id: EventId([7; 32]),
            created_at: 1_796_860_000,
            kind: Kind(1),
            claim: Claim::Known,
            outcome: SampleOutcome::Served,
            asked_at_ms: 1_796_860_000_000,
        };
        items.send(chain::Item::Sample(sample)).await.unwrap();
        chain_end(acks).await;
        let end = tokio::select! {
            biased;
            end = stop_end(Ok(Stopped::Term), std::future::pending(), chain, None, None) => end,
            () = tokio::task::yield_now() => panic!("the stop waited for the joins after an error of the chain"),
        };
        drop(items);
        end
    }

    // Property: a clean stop and a pause for a prune in which the chain commits its last epoch before the join of
    // one actor ends end as the stop and as the pause, never as `CollectLocked` (#2055); a chain that ends with its
    // own error before the stage ends the stop with that error at once, while the joins never end. Source of truth:
    // the outcome of the stop (the role exits 0 on `Stopped::Term`, and goes to `gone_after_free` on `Paused`), the
    // exit code of the error (`Error::exit_code`), and by SQL the clean-stop mark and the one `batch` row that the
    // chain wrote at its end (docs/spec/statistics.md#clean-stop).
    #[tokio::test]
    async fn chain_before_the_joins_is_no_lost_lock() {
        // The three databases outlive the three runs. A `TempDb` that drops blocks this thread until PostgreSQL has
        // dropped its database, and DROP DATABASE waits until every backend of the server has taken its signal barrier,
        // also a backend that waits in authentication for a connect of another run on this thread: that connect then
        // ended after `authentication_timeout` (60 s) with "connection closed" (#2200).
        let (a, b, c) = tokio::join!(TempDb::new(), TempDb::new(), TempDb::new());
        let (stop, pause, error) = tokio::join!(
            held_join(&a, Ok(Stopped::Term)),
            held_join(&b, Err(flow::Pause::Prune)),
            chain_error(&c)
        );
        for (name, (end, written), want_stop) in [("stop", stop, true), ("pause", pause, false)] {
            match (want_stop, end) {
                (true, Ok(Outcome::Stopped(Stopped::Term))) | (false, Ok(Outcome::Paused)) => {}
                (_, Ok(_)) => panic!("{name}: another outcome"),
                (_, Err(Ended::Store(e))) => panic!("{name}: {e}"),
                (_, Err(_)) => panic!("{name}: another end"),
            }
            assert_eq!(written, (true, 1), "{name}");
        }
        match error {
            Err(Ended::Store(e @ Error::ProvenanceOffRow { .. })) => assert_eq!(e.exit_code(), 1),
            Err(Ended::Store(e)) => panic!("another error: {e}"),
            _ => panic!("another end"),
        }
    }

    /// The `config_log` row of the file `text`.
    fn logged_of(name: &str, text: &str) -> ConfigStart {
        let (config, derived) = checked_of(name, text);
        logged(&config, oldest_asked(derived.since))
    }

    /// The file `text`, checked as valid on the day of the seeds.
    fn checked_of(name: &str, text: &str) -> (Config, config::Derived) {
        let seeds = config::seeds::parse(
            "# date: 2027-01-20\n# network_rate: 3000000\n# relays_per_event: 9.69\nwss://relay.damus.io  # 0.178 1\n",
        )
        .unwrap();
        let path = std::env::temp_dir().join(format!(
            "bigbrotr-logged-{}-{name}.toml",
            std::process::id()
        ));
        std::fs::write(&path, text).unwrap();
        let checked = config::check(
            &path,
            crate::date::Date::parse_day("2027-01-21").unwrap(),
            Some(Ok(seeds)),
        );
        std::fs::remove_file(&path).unwrap();
        let errors: Vec<&str> = checked.errors.iter().map(|f| f.message.as_str()).collect();
        checked.valid.unwrap_or_else(|| panic!("{errors:?}"))
    }

    // Property: each run of the role, the first or one after a pause, starts its tally with none of the state that the
    // run before told of itself: a window that the runner of the run before left open is gone from the stage summary
    // once the run has paused, as no part of this run (no relay, `since = "none"`) opens one. Restricted: a prune takes
    // `prune_pause` once the start holds its locks, so the run pauses at a tick of its governor. Failing input (#2164,
    // the review of #658): a `once` that took `self.tally.clone()` showed the window of the run before as
    // `history.open_from`. Source of truth: docs/spec/cli.md#status (`history.open_from`: the oldest open window of the
    // run), the doc of `stages::Run`; the window by hand.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_after_a_pause_starts_a_new_tally() {
        const LIVE_ONLY: &str = "[collect]\nrelays = [\"wss://relay.damus.io\"]\nsince = \"none\"\n\n[resources]\nmemory = \"8GB\"\n";
        let db = TempDb::new().await;
        let (config, derived) = checked_of("next-run", LIVE_ONLY);
        let (_, handles) = crate::metrics::registry();
        let tally = stages::Tally::new(crate::date::now_ms(), "none", derived.split.collect);
        // What the runner of a run before the pause told: one open window, of November 2026.
        tally.windows(vec![bigbrotr_core::Window {
            t_from: 1_793_491_200,
            t_to: 1_796_083_200,
        }]);
        let before = tally.collect(crate::date::now_ms(), &stages::Reading::default());
        assert_eq!(before.history.open_from.as_deref(), Some("2026-11"));
        let ch = std::env::var("BB_TEST_CLICKHOUSE")
            .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".into());
        let ch = format!("{}/{}", ch.trim_end_matches('/'), db.name());
        let pg = db.postgres_url();
        let kinds = Arc::new(policy(&config.kinds).unwrap());
        let inputs = Inputs {
            ch: &ch,
            pg: &pg,
            urls: Vec::new(),
            identity: &config::Identity::default(),
            admitting: (Limits::start(512 * 1024), Arc::clone(&kinds)),
            pools: (
                (
                    flow::pools(&derived, &handles.core),
                    ListRoom::of_rest(derived.collect.rest),
                ),
                flow::limits(&derived, config.disk_free_min),
                (None, derived.collect_gap),
                (derived.collect.cold_total, derived.collect.cold_per_relay),
            ),
            setup: history::Setup {
                listed: Some(BTreeSet::new()),
                networks: config.networks.clone(),
                seeds: Arc::default(),
                sockets: relays::Sockets::of(&derived.collect),
                since: None,
                provenance: true,
                kinds: bigbrotr_core::policy::Kinds::history(&kinds).asked(),
                every: history::READ_EVERY,
                visit: bigbrotr_net::addr::VISIT,
                slow: history::REQUEST_SLOW,
                clock: Arc::new(SystemTime::now),
                room: history::Room::of(&derived.collect),
                wanted: config::WantedRows::of(derived.split.postgres),
            },
            tally: tally.clone(),
            logged: logged_of("next-run-logged", LIVE_ONLY),
            handles: &handles,
            resolver: Arc::new(Resolver::new().unwrap()),
        };
        // The prune takes `prune_pause` after the start read it free: a start waits while it is held. The fact is the
        // `config_log` row of the start, which only the holder of the collect lock writes; a connection of the schema
        // lock comes before that read too. The poll has no wall-clock bound.
        let prune = async {
            while db
                .clickhouse()
                .query("SELECT count() FROM config_log")
                .fetch_one::<u64>()
                .await
                .unwrap()
                == 0
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            db.postgres()
                .execute(
                    "SELECT pg_advisory_lock(hashtext('prune_pause')::bigint)",
                    &[],
                )
                .await
                .unwrap();
        };
        let mut signals = Signals::new().unwrap();
        let (end, ()) = tokio::join!(Box::pin(inputs.once(&mut signals)), prune);
        match end {
            Ok(Outcome::Paused) => {}
            Ok(_) => panic!("another outcome"),
            Err(Ended::Store(e)) => panic!("{e}"),
            Err(_) => panic!("another end"),
        }
        let after = tally.collect(crate::date::now_ms(), &stages::Reading::default());
        assert_eq!(
            (after.history.open_from, after.history.open_to),
            (None, None)
        );
        assert_eq!(after.since_ms, before.since_ms, "the start of the process");
    }

    // Property: the `config_log` row of a start names the provenance of the file and the level of each kind rule, and
    // its hash is that of the `[collect]` table with every key at its value or default: the same for two files that
    // differ only in order, comments and keys written at their default, another when one value changes. Hostile: one
    // rule as a bare key in one file and a quoted key in the other. `since` is the first second that the window asks:
    // a duration back from the day of the start, 0 for `all`, the largest number for `none`. Source of truth: the JSON
    // text and the sha256 of docs/spec/data.md#small-record, written here by hand from the defaults of
    // docs/spec/config.md#collect.
    #[test]
    fn config_log_row_is_normalized() {
        let short = "[collect]\nrelays = [\"wss://relay.damus.io\", \"wss://nos.lol\"]\nprovenance = \"off\"\n\
                     since = \"3 days\"\n\n[collect.kinds]\n\"30000-30099\" = \"meta\"\n\"7\" = \"full\"\n\
                     regular = \"lean\"\n\n[resources]\nmemory = \"8GB\"\n";
        let long = "# the same file\n[resources]\nmemory = \"8GB\"\n\n[collect]\nsince = \"3 days\"\n\
                    default = \"full\"\nnetworks = [\"clearnet\"]\nmax_event_size = \"512KiB\"\nprovenance = \"off\"\n\
                    relays = [\"wss://relay.damus.io\", \"wss://nos.lol\"]  # two\n\n[collect.kinds]\n\
                    regular = \"lean\"\nencrypted = \"lean\"\n7 = \"full\"\n\"30000-30099\" = \"meta\"\n";
        let text = "{\"default\":\"full\",\"kinds\":{\"30000-30099\":\"meta\",\"7\":\"full\",\"encrypted\":\"lean\",\
                    \"regular\":\"lean\"},\"max_event_size\":524288,\"networks\":[\"clearnet\"],\"provenance\":\"off\",\
                    \"relays\":[\"wss://relay.damus.io\",\"wss://nos.lol\"],\"since\":\"3 days\"}";
        let row = logged_of("short", short);
        assert_eq!(row.config_hash, <[u8; 32]>::from(Sha256::digest(text)));
        assert_eq!(row.provenance, Provenance::Off);
        assert_eq!(
            row.levels.to_string(),
            "{\"30000-30099\":\"meta\",\"7\":\"full\",\"default\":\"full\",\"encrypted\":\"lean\",\"regular\":\"lean\"}"
        );
        assert_eq!(logged_of("long", long), row);
        let all = logged_of("all", &short.replace("\"off\"", "\"all\""));
        assert_eq!(all.provenance, Provenance::All);
        assert_eq!(all.levels, row.levels);
        assert_ne!(all.config_hash, row.config_hash);

        // 2027-01-18, three days before the day of `checked_of`.
        assert_eq!(row.since, 1_800_230_400);
        let since =
            |name: &str, value: &str| logged_of(name, &short.replace("3 days", value)).since;
        assert_eq!(since("from-all", "all"), 0);
        assert_eq!(since("from-day", "1970-01-02"), 86_400);
        assert_eq!(since("from-none", "none"), u64::MAX);
    }

    // Property: `BB_TEST_HOSTS` names hosts only in a test build, a name given twice has both answers, and a pair that
    // cannot be read is skipped. Source of truth: docs/spec/code.md#replay (the release binary has no switch); the
    // text of the variable.
    #[test]
    fn test_hosts_only_in_a_test_build() {
        let list = "engine.test=127.0.0.3,engine.test=::1,bad.test=1.2.3,nothing";
        assert!(fixed(false, Some(list)).is_empty());
        assert!(fixed(true, None).is_empty());
        let table = fixed(true, Some(list));
        assert_eq!(table.len(), 1);
        assert_eq!(table["engine.test"], [ip("127.0.0.3"), ip("::1")]);
    }

    // Property: `BB_TEST_TICK` sets the tick only in a test build, and a text that is no whole number of seconds above
    // 0 sets none. Source of truth: docs/spec/flow.md#governor (every 10 s) and docs/spec/code.md#replay (the release
    // binary has no switch).
    #[test]
    fn test_tick_only_in_a_test_build() {
        let ten = Duration::from_secs(10);
        assert_eq!(tick_of(false, Some("2")), ten);
        assert_eq!(tick_of(true, Some("2")), Duration::from_secs(2));
        for text in [
            None,
            Some(""),
            Some("0"),
            Some("-2"),
            Some("0.5"),
            Some("2 s"),
        ] {
            assert_eq!(tick_of(true, text), ten, "{text:?}");
        }
    }

    // Property: a paused role that freed the collect lock reads the announcement and `prune_pause` first one tick of
    // 10 s later, twice the 5 s that a take waits for a backend of its own, and again at each tick while a read fails.
    // Hostile: an engine that is lost for the whole wait. Source of truth: docs/spec/collect.md#start-stop-crash ("An
    // upgrade") and #prune-pause (step 4); the paused tokio clock.
    #[tokio::test(start_paused = true)]
    async fn first_read_one_tick_after_the_free() {
        let freed = Instant::now();
        let reads = std::sync::Mutex::new(Vec::new());
        let lost = || {
            reads.lock().unwrap().push(freed.elapsed().as_secs());
            async { Err(Error::CollectLocked) }
        };
        let waited = tokio::time::timeout(Duration::from_secs(35), gone_after_free(lost)).await;
        assert!(waited.is_err(), "the wait ended with no read");
        assert_eq!(*reads.lock().unwrap(), [10, 20, 30]);
    }
}
