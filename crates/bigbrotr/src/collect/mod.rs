//! The collect role (docs/spec/collect.md#role): the start path, one actor per collected relay, the admission stage,
//! the chain and the clean stop. The only point where net and store meet (docs/spec/code.md#interfaces).
//!
//! v0.1: the relays of the `[collect] relays` list, live only (docs/spec/collect.md#relays). v0.2: the dedupe map
//! and the admission metrics in the stage; the kind policy of v0.2 and the fingerprints of the
//! map in the actors; the cursor check of the start repair; the net and store counts on the handles of the registry
//! that `/metrics` serves; the byte pools of `Derived` under the governor's credit and live state, and the cold
//! bytes of the writer (`flow`); the history plan, its sessions, the refetches and the registry reads (`history`); the
//! bandwidth budget of history, and the relay status rows with the host pauses they share (`rows`); the stage summary
//! that the governor row carries (`stages`); the ids of the spot checks (`spot`). v0.3: the schema lock in shared mode
//! from start step 2, the pause for a migration announcement and the resume as after a start
//! (docs/spec/collect.md#start-stop-crash, "An upgrade"), the same pause for a prune that removes bodies, whose resume
//! takes the collect lock again, with a new dedupe map (docs/spec/collect.md#prune-pause), and the kind policy of
//! `default` and `[collect.kinds]`; every `active` relay of the registry under the live budget (`relays`), and the
//! connection budget that the roles and the CLI share (`budget`).

mod admit;
mod budget;
mod elsewhere;
mod evidence;
mod flow;
pub(crate) mod history;
mod lists;
mod live_cap;
mod memory;
pub(crate) mod metrics;
mod months;
pub(crate) mod reach;
mod refetch;
mod relays;
mod removals;
mod requests;
mod rows;
mod scheduler;
mod share;
mod spot;
mod stages;
mod sync;

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, SystemTime};

use bigbrotr_core::asks::Asks;
use bigbrotr_core::doc::{CollectRelays, ProblemType, Provenance};
use bigbrotr_core::path::collect_gap;
use bigbrotr_core::permit::Pool;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{KindPolicy, RelayId, SessionId};
use bigbrotr_net::actor::{self, Fingerprints, Ids, Limits, Shared, status as net_status};
use bigbrotr_net::addr::{Clock, Part, Table, TokioClock};
use bigbrotr_net::auth::Identity;
use bigbrotr_net::bandwidth::Bandwidth;
use bigbrotr_net::dial::Guard;
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_net::neg::ListRoom;
use bigbrotr_store::client::Places;
use bigbrotr_store::config_log::{CONTENT_MAX, ConfigStart};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::dedupe::fallback;
use bigbrotr_store::engines::LastLook;
use bigbrotr_store::governor::{self, Governor};
use bigbrotr_store::metrics::StoreMetrics;
use bigbrotr_store::migrations::{self, Mode, SchemaLock};
use bigbrotr_store::ops::prune::Waiting;
use bigbrotr_store::ops::{prune, reconcile};
use bigbrotr_store::pg::{CollectLock, SessionIds, State};
use bigbrotr_store::transfer::Received;
use bigbrotr_store::writer::{Hot, Lane, Lanes, Writer};
use bigbrotr_store::{Error, Store, chain, engine_hosts};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::Instant;

use crate::cli::{Failure, Out};
use crate::config::kinds;
use crate::config::live_cap::LiveTraffic;
use crate::config::{self, Config, Relays, Service, Start, seeds::Seeds};
use crate::host::{
    ENGINES_RETRY, Resolver, Signals, Stopped, engine_addresses, no_address, test_build, tor_proxy,
};
use crate::key::KeyFile;
use crate::login::User;
use crate::metrics::Handles;

use reach::Reach;
pub(crate) use scheduler::samples;

/// The live reports, the history reports and the rows of the chain wait in channels of this many messages; a full
/// channel stops the reads of the sockets that send on it. The byte permits bound the bytes from v0.2
/// (docs/spec/flow.md#permits).
const QUEUE: usize = 512;
/// An engine that does not answer at start: collect tries again for this long, then exits 1
/// (docs/spec/cli.md#short-commands).
const ENGINES_WAIT: Duration = Duration::from_secs(60);
/// A database older than this binary, or a migration announced at start: collect reads again after this wait, until
/// `migrate` ran.
const SCHEMA_WAIT: Duration = Duration::from_secs(5);
/// A session id that PostgreSQL did not give is asked again after this wait; the actor waits for it.
const IDS_RETRY: Duration = Duration::from_secs(1);

/// How one start of the role ended: stopped by a signal, or paused for a migration announcement or a prune with its
/// last epoch acknowledged, the schema lock released and the writer closed (docs/spec/collect.md#start-stop-crash, "An
/// upgrade"; #prune-pause, step 2). `Paused` for a prune holds the sign that the process lives.
enum Outcome {
    Stopped(Stopped),
    Paused(Option<Waiting>),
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
    /// The last epochs of the two lanes were not both acknowledged `GIVE_UP` after the signal: an engine is away.
    NotStored,
    /// They were, and the disk of ClickHouse had not finished the last sync by then: the epochs that it covers are in the
    /// journal of live (docs/spec/flow.md#one-sync).
    NotSynced,
}

/// How long a stop waits for its last epochs, from the signal: under the 30 s that a clean stop may take, with room for
/// the exit (docs/spec/collect.md#start-stop-crash).
const GIVE_UP: Duration = Duration::from_secs(25);

impl fmt::Display for Ended {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ended::Store(e) => write!(f, "{e}"),
            Ended::Host(what, e) => write!(f, "{what} does not start: {e}"),
            Ended::Engine(host) => write!(f, "the engine host {host} has no address"),
            Ended::SchemaLost(why) => write!(f, "{why}"),
            Ended::NotStored => {
                f.write_str("the newest rows are not stored, the next start asks for them again")
            }
            Ended::NotSynced => f.write_str(
                "every row is stored, the newest ones in PostgreSQL until the next start writes them to ClickHouse again",
            ),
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
    crate::host::collect_starts();
    let seeds = Seeds::load();
    let (start, mut keys) = match config::start(path, Service::Collect, seeds.clone(), out) {
        Ok(started) => started,
        Err(code) => return code,
    };
    let Start {
        config,
        derived,
        loaded,
        ..
    } = start;
    if !config.collects() {
        tracing::info!("collect does not run: every kind is skip in [collect]");
        return 0;
    }
    let tor = match tor_proxy(&config) {
        Ok(tor) => tor,
        Err(failure) => return failure.print(out),
    };
    let policy = config.kinds.policy().clone();
    // collect reads `relays` and `memory`, so the `else` never runs.
    let Some(derived) = derived else {
        return Failure::internal("a valid file gives no shares".into(), String::new()).print(out);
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
    let limits = Limits {
        page_max: config.page_max,
        requests_per_minute: config.requests_per_minute,
        ..Limits::start(u32::try_from(config.max_event_size).unwrap_or(u32::MAX))
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(User::Collect, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let admitting = (limits, policy);
    let since = derived.since.first_s();
    let traffic = seeds.as_ref().and_then(|seeds| seeds.as_ref().ok());
    let traffic = LiveTraffic::of(config.transfer_per_month, traffic);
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
        traffic,
        since,
        keep: config.keep.clone(),
        present: !config.kinds.policy().present().is_empty(),
        logged: logged(&config, since),
        provenance: config.provenance,
        auth: config.auth,
        every: history::READ_EVERY,
        again: Some(history::AGAIN),
        clock: Arc::new(std::time::SystemTime::now),
    };
    let tally = stages::Tally::new(
        crate::date::now_ms(),
        &config.since.to_string(),
        (derived.split.collect, derived.collect_gap),
        loaded,
    );
    let reach = Reach {
        config: &config,
        tor,
        signer: keys
            .take(KeyFile::Identity)
            .filter(|_| config.auth)
            .map(Arc::new),
    };
    let ended = runtime.block_on(run(
        &ch,
        &pg,
        (urls, reach),
        admitting,
        (&derived, config.disk_free_min),
        (setup, tally),
        &handles,
    ));
    // The last line of a role that ends with an error, for the reader of the log: the problem below is for a terminal.
    if let Err(why) = &ended {
        tracing::error!(reason = %why, "collect ends with no clean stop");
    }
    if matches!(ended, Ok(_) | Err(Ended::NotStored | Ended::NotSynced)) {
        crate::host::collect_stopped();
    }
    match ended {
        Ok(Stopped::Term) => 0,
        Ok(Stopped::Interrupt) => 130,
        Err(Ended::Store(e)) => Failure::store(&e).print(out),
        Err(Ended::Host(what, e)) => {
            Failure::internal(format!("{what} does not start"), e.to_string()).print(out)
        }
        Err(Ended::Engine(host)) => no_address(&host, "collect").print(out),
        Err(Ended::SchemaLost(why)) => Failure::unavailable(
            ProblemType::SchemaLost,
            "collect lost its schema lock and ended with no clean stop".into(),
            format!("{why}; its last epoch would be written with no hold of the schema lock"),
            vec!["docker compose ps -a collect migrate".into()],
        )
        .print(out),
        Err(why @ Ended::NotStored) => Failure::unavailable(
            ProblemType::StoreUnavailable,
            "collect stopped while an engine was away".into(),
            why.to_string(),
            vec!["docker compose ps -a clickhouse postgres".into()],
        )
        .print(out),
        Err(why @ Ended::NotSynced) => Failure::unavailable(
            ProblemType::StoreUnavailable,
            "collect stopped before the disk of ClickHouse had finished its sync".into(),
            why.to_string(),
            vec!["bigbrotr status disk".into()],
        )
        .print(out),
    }
}

/// What the start path leaves for the run: the store that holds the lock, the writer, the schema lock in shared mode,
/// the live gaps of the relays, and the bottom of history. The history runner starts the actors, at its first read of the
/// registry.
struct Started {
    store: Store,
    writers: Lanes<Writer>,
    schema: SchemaLock,
    /// The live `pos` of each `active` relay that collect reads, when it has one: the start of the gap that its first
    /// live subscription asks.
    gaps: Vec<(RelayId, Option<i64>)>,
    /// The first second that history asks, as the `config_log` row of this start has it.
    bottom: Option<u64>,
}

/// The byte pools of the actors and the room of their NIP-77 lists, the limits of the governor that sets their credit,
/// `bandwidth` with the key `new_connections_per_second`, and the collect share with what it holds for the relays of the
/// file or of the seed list.
type Pools = (
    (Pool, ListRoom),
    governor::Limits,
    (Option<u64>, u32),
    (config::CollectShare, config::Collect),
);

/// What every start of one process uses again: the engine URLs and the listed relays; `admitting`, what each actor
/// admits its copies with beside the map and what a person removed, the limits and the kind policy; and the `Pools`,
/// which count on the handles of `/metrics`, so one set lives as long as the process; so does `tally`, which every
/// part tells what it sees for the stage summary, and each start takes it as its next run. The runner reads `setup`.
struct Inputs<'a> {
    ch: &'a str,
    pg: &'a str,
    urls: Vec<RelayUrl>,
    reach: Reach<'a>,
    admitting: (Limits, Arc<KindPolicy>),
    pools: Pools,
    setup: history::Setup,
    tally: stages::Tally,
    handles: &'a Handles,
    resolver: Arc<Resolver>,
}

async fn run(
    ch: &str,
    pg: &str,
    (urls, reach): (Vec<RelayUrl>, Reach<'_>),
    (limits, policy): (Limits, KindPolicy),
    (derived, disk_free_min): (&config::Derived, config::DiskFreeMin),
    (setup, tally): (history::Setup, stages::Tally),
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
        (derived.bandwidth, derived.new_connections_per_second),
        (derived.share, derived.collect),
    );
    let inputs = Inputs {
        ch,
        pg,
        urls,
        reach,
        admitting: (limits, Arc::new(policy)),
        pools,
        setup,
        tally,
        handles,
        resolver: Arc::new(resolver),
    };
    let mut waiting = None;
    loop {
        match Box::pin(inputs.once(&mut signals, waiting.take())).await? {
            Outcome::Stopped(how) => return Ok(how),
            // Paused: nothing is written until the announcement and the pause of a prune are gone, then the role
            // resumes as after a start.
            Outcome::Paused(sign) => {
                // No tick sets them until the resume: every live copy is acknowledged, and no relay has an actor.
                handles.collect.live_lag_seconds.set(0.0);
                handles.collect.set_without_live(&CollectRelays::default());
                tokio::select! {
                    sign = gone_after_free(|| look(ch, pg, &handles.store), sign, &handles.store.engines) => {
                        waiting = sign;
                    }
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
    /// One start of the role and its run, to a signal or to the pause of an announcement or a prune. `waiting`: the sign
    /// of life of the pause before it.
    async fn once(
        &self,
        signals: &mut Signals,
        waiting: Option<Waiting>,
    ) -> Result<Outcome, Ended> {
        let (ch, pg, handles) = (self.ch, self.pg, self.handles);
        let (pools, governed, (bandwidth, key), (share, sizes)) = self.pools.clone();
        let share = share::Share::new(share, sizes, pools);
        let provenance = self.setup.provenance;
        // One tally for the process, with none of the state that the run before a pause told of itself.
        let tally = self.tally.next_run();
        let begun = async {
            let started = start(
                ch,
                pg,
                (self.urls.clone(), &self.setup),
                &handles.store,
                waiting,
            )
            .await?;
            // The governor, the relay status rows and the connection budget have connections of their own, so a row
            // never waits behind an epoch transaction, nor a count behind a tick.
            let of_governor = (
                look(ch, pg, &handles.store).await?,
                Coordination::connect(pg).await?,
                Coordination::connect(pg).await?,
            );
            let of_stage = known_reads(ch, pg, &handles.store).await?;
            // After `start`, so only the holder of the collect lock writes the rows of the lists.
            let live_lists = lists::read(&started.store, &self.admitting.1).await?;
            // After `start` too: a prune that removes events pauses collect, so each one that ran since is there.
            let policy = admitting(&started.store, &self.admitting.1).await?;
            // After `start`: the engines answered, so a name of the Compose network has its address now.
            let engines = engines(ch, pg, &self.resolver).await?;
            let identity = self.reach.identity(pg, &tally).await?;
            let beside = (live_lists, policy, identity);
            Ok::<_, Ended>((started, of_governor, of_stage, engines, beside))
        };
        let (started, (of_governor, of_rows, of_budget), of_stage, engines, beside) = tokio::select! {
            begun = begun => begun?,
            how = signals.next() => {
                tracing::info!(reason = how.signal(), "collect stopped before its start ended");
                return Ok(Outcome::Stopped(how));
            }
        };
        let Started {
            store,
            writers,
            schema,
            gaps,
            bottom,
        } = started;
        let store = Arc::new(store);
        let guard = self.reach.config.guard(engines, self.reach.tor.clone());
        let (live_lists, policy, identity) = beside;
        // Ends with this run of the role: a paused role writes no row.
        let mut listing = JoinSet::new();
        let identity = identity.map(|(identity, keep)| {
            listing.spawn(keep);
            identity
        });
        if let Some(says) = self.reach.proxy_down(Arc::clone(&store), &self.setup) {
            listing.spawn(says);
        }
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
                block: Mutex::new(writers.live.session_ids()),
            }),
            ((self.admitting.0, policy), live_lists, identity),
            admit::fingerprints(&share.map),
            (bandwidth, collect_gap(key), provenance, share.lists.clone()),
            (Arc::new(TokioClock::default()), &handles.net),
        );
        shared.table.own_hosts(self.reach.config.own_hosts.clone());
        let verify = shared.verify.clone();

        let (sinks, inbox) = admit::Inbox::new(QUEUE);
        // The stage confirms the ids of each acknowledged epoch in the dedupe map.
        let acks = Lanes::each(|_| watch::Sender::new(None));
        let acks_rx = Lanes::each(|lane| acks.of(lane).subscribe());
        // The inputs of the chains (docs/spec/flow.md#epoch): the hot months, half of the cold quota of the collector
        // share each, and the wall clock.
        // The scheduler counts a session of an acknowledged epoch as the record does.
        let (told, acked) = mpsc::unbounded_channel();
        // With provenance `off` the chain writes no sighting and counts each copy after the first of its id
        // (docs/spec/config.md#provenance).
        let writers = writers.map(|w| {
            w.with_inputs(chain::Inputs {
                hot: Hot::Recent,
                cold_quota: share.cold_quota.clone(),
                clock: Arc::new(chain::Wall),
            })
            .with_provenance(self.setup.logged.provenance)
        });
        let chain_out = flow::ChainOut::of(&writers, share.cold_per_relay.clone());
        let (to_chains, items) = chain::queues(&writers);
        // The credit starts at 0; its rise wakes the history runner (docs/spec/flow.md#history-start).
        let (wake, waked) = watch::channel(());
        let mut chain = tokio::spawn(chain::run(items, writers, acks, told));
        let shares = flow::Shares::default();
        let (refused, refused_rx) = mpsc::unbounded_channel();
        let (hub, toward, checks) = admit::Hub::new();
        let of_stop = tally.clone();
        let hub = hub.with_account(share.account.clone());
        let board = rows::Board::counting(handles.collect.spot_checks.clone());
        let mut evidence = evidence::Evidence::new(shared.table.clone(), Arc::clone(&shared.clock));
        evidence.after_restart(&store).await;
        let (read, listed) = admit::reads_of(of_stage, self.setup.logged.provenance);
        let admission = admit::Admission {
            read,
            listed,
            metrics: handles.admission.clone(),
            queue_max: fallback::BATCH,
            map: Arc::clone(&share.map),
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
        tracing::info!(relays = gaps.len(), "collect starts");
        for (relay, from) in gaps {
            board.gap(relay, from);
        }
        let actors: flow::Actors = Arc::default();
        // Before any actor dials: a host that a refusal paused stays paused across the restart.
        let rows = rows::Rows::start(
            of_rows,
            (shared.table.clone(), shared.asks.clone()),
            board.clone(),
            Arc::clone(&actors),
            shares.clone(),
            chain_out.cold.clone(),
        )
        .await;
        // Before any actor dials too.
        let budget = budget::Budget::start(
            of_budget,
            (shared.table.clone(), key),
            Arc::clone(&shared.clock),
        )
        .await;
        let (budget_stop, budget_stopped) = oneshot::channel();
        let budget = tokio::spawn(budget.run(budget_stopped));
        let (flow_stop, flow_stopped) = oneshot::channel();
        let (ask, mut asked) = oneshot::channel();
        let summary = flow::Summary {
            tally: tally.clone(),
            share: share.clone(),
            table: shared.table.clone(),
            net: handles.net.clone(),
            gauges: handles.collect.clone(),
            verify,
        };
        let flow = tokio::spawn(
            governed_flow(
                (governed, board.clone()),
                Arc::clone(&actors),
                (chain_out, wake),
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
                follow: {
                    let share = share.clone();
                    Box::new(move |relays| share.follow(relays))
                },
                store: Arc::clone(&store),
                bottom,
                hub,
                toward,
                stage: sinks.history.clone(),
                actors: Arc::clone(&actors),
                board,
                spawn: {
                    let (shared, pool) = (shared.clone(), share.pool.clone());
                    Box::new(move |id, url, stored, live| {
                        let (shared, pool, sinks) = (shared.clone(), pool.clone(), sinks.clone());
                        match live {
                            true => flow::Acting::with_live(actor::spawn(
                                id, url, stored, shared, pool, sinks,
                            )),
                            false => flow::Acting::without_live(actor::spawn_probe(
                                id,
                                url,
                                stored,
                                shared,
                                pool,
                                sinks.history,
                            )),
                        }
                    })
                },
                lookup: lookup(guard, Arc::clone(&self.resolver)),
                shares,
                ids: Arc::clone(&shared.ids),
                credit: share.pool.credit(),
                table: shared.table.clone(),
                tally,
                wake: waked,
                acked,
            },
            self.setup.clone(),
        );
        let (runner_stop, runner_stopped) = oneshot::channel();
        let runner = tokio::spawn(runner.run(runner_stopped, checks));
        let (stopping, stopping_rx) = oneshot::channel();
        let stage = tokio::spawn(admit::stage(
            inbox,
            to_chains,
            acks_rx.clone(),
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
        let not_stored = chain.abort_handle();
        let paused = how.is_err();
        // The clean stop (docs/spec/collect.md#start-stop-crash), also for the pause: stop reading, close every
        // session, write the last epoch. The stage ends when the last actor has sent its last row; the chain ends
        // after it commits the last epoch.
        let clean = Box::pin(async {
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
                // The runner next: it starts no actor after this.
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
            let last_acks = || {
                for lane in Lane::ALL {
                    if let Some(ack) = *acks_rx.of(lane).borrow() {
                        let at_ms = crate::date::now_ms();
                        admit::acknowledged(&of_stop, &handles.admission, at_ms, lane, &ack);
                    }
                }
            };
            let schema = schema.map(|s| (s, &store));
            stop_end(how, stopped, chain, last_acks, rows, schema).await
        });
        // The chain sends an epoch again for as long as its engine is away. A pause waits for that; a signal does not,
        // also one that comes during the pause.
        let mut signal = None;
        let late = async {
            if paused {
                signal = Some(signals.next().await);
            }
            tokio::time::sleep(GIVE_UP).await;
        };
        let ended = tokio::select! {
            ended = clean => ended,
            () = late => {
                // A lane that waits for the disk alone has ended its acks, as the abort ends those of every lane.
                let has_all = |lane| acks_rx.of(lane).has_changed().is_err();
                let ended = match Lane::ALL.into_iter().all(has_all) {
                    true => Ended::NotSynced,
                    false => Ended::NotStored,
                };
                not_stored.abort();
                return Err(ended);
            }
        };
        match (ended, signal) {
            (Ok(Outcome::Paused(_)), Some(how)) => Ok(Outcome::Stopped(how)),
            (ended, _) => ended,
        }
    }
}

/// The end of the clean stop, also of the pause (`how`: `Err` with the pause), once each actor was told to stop:
/// `stopped` joins the actors, then the stage, and gives the last status of each actor; the chain commits the last
/// epoch after the stage. The chain ends `Ok` once the stage has dropped its sender of items, which can be before
/// `stopped` has joined each handle: each join takes from the cooperative budget of tokio, so `stopped` yields between
/// them. So only an error of the chain ends the stop before the joins: it wrote no last epoch then
/// (docs/spec/collect.md#role, #collect-fence). So does a hold of the schema lock that cannot be proven again before
/// the chain ends (`schema`: the lock of the role and the store on which a lost hold is taken again): the chain is
/// stopped with no last epoch (docs/spec/collect.md#start-stop-crash, "An upgrade"). `last_acks` counts the last
/// acknowledgement of each lane: the stage had ended before it.
async fn stop_end(
    how: Result<Stopped, flow::Pause>,
    stopped: impl Future<Output = Vec<(RelayId, net_status::Status)>>,
    mut chain: JoinHandle<Result<(), Error>>,
    last_acks: impl FnOnce(),
    rows: Option<rows::Writing>,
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
    if let Some(rows) = rows {
        rows.last(std::time::SystemTime::now(), last).await;
    }
    // The chain has ended, and the writer with it. Its connection held the collect lock, and so did each clone of its
    // session ids: those of the actors and the runner, which have ended. So the lock is free once this returns, and a
    // prune that waits for the writer of collect goes on (docs/spec/collect.md#prune-pause, step 3).
    chain_ended(ended)?;
    last_acks();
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
    // Before the schema lock goes, so that no reader finds this process with neither.
    let waiting = match (&why, &schema) {
        (flow::Pause::Prune, Some((_, store))) => waiting(store).await,
        _ => None,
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
    Ok(Outcome::Paused(waiting))
}

/// The sign that this process lives while it waits for a prune. Without it `status` calls collect down, which costs a
/// false alert and no row, so an error does not end the wait.
async fn waiting(store: &Store) -> Option<Waiting> {
    Waiting::open(store, flow::ROLE)
        .await
        .inspect_err(
            |e| tracing::warn!(error = %e, "the sign of life of a waiting collect was not given"),
        )
        .ok()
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
///
/// Each read that finds no announcement gives the sign of life of this process again on a new session, so its start is
/// at most one tick old when the pause ends, however long that was; the last one is returned, for the start to hold until
/// it has the schema lock. While a migration is announced there is none: `status` says then that the roles wait for it.
///
/// Each read is the look of the role at its engines too, in place of that of its governor: a paused role is ready
/// (docs/spec/deploy.md#ready).
async fn gone<F>(
    store: impl Fn() -> F,
    mut ticks: impl governor::Clock,
    mut sign: Option<Waiting>,
    engines: &LastLook,
) -> Option<Waiting>
where
    F: Future<Output = Result<Store, Error>>,
{
    while ticks.tick().await.is_some() {
        let read = async {
            let store = store().await?;
            if migrations::announcement(&store).await?.is_some() {
                return Ok((false, None));
            }
            let free = !prune::pause_held(&store).await?;
            Ok::<_, Error>((free, waiting(&store).await))
        };
        let read = read.await;
        engines.looked(read.as_ref().map_err(Error::line));
        match read {
            Ok((free, new)) => {
                sign = new;
                if free {
                    return sign;
                }
            }
            Err(e) => tracing::warn!(
                error = %e,
                "the announcement or prune_pause is not read; read again at the next tick"
            ),
        }
    }
    sign
}

/// `gone` after this process let the collect lock go: the first read is one tick later, not at once. The next take
/// of the lock is on a new connection, which knows no backend of this process, so it reads the backend of the lock
/// that went as another collect (`CollectLocked`, exit 1) until that backend has ended. A read at once that finds the
/// announcement or `prune_pause` just gone would let the take come that early. The backend was idle when its
/// connection closed, so it ends at once; the tick (`governor::TICK`, 10 s) is twice the wait of a take for a backend
/// of its own (`LOCK_WAIT_MS` of the store).
async fn gone_after_free<F>(
    store: impl Fn() -> F,
    sign: Option<Waiting>,
    engines: &LastLook,
) -> Option<Waiting>
where
    F: Future<Output = Result<Store, Error>>,
{
    gone(store, ticks(Instant::now() + tick()), sign, engines).await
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

/// `policy` where nothing that a person removed by name is stored (docs/spec/data.md#stays-removed), by the record now.
/// The role reads it here at each start, and the tests too.
pub(super) async fn admitting(
    store: &Store,
    policy: &KindPolicy,
) -> Result<Arc<KindPolicy>, bigbrotr_store::Error> {
    Ok(Arc::new(
        policy.clone().with_removed(store.removed().await?),
    ))
}

/// What the actors of the role share (`net::actor::Shared`), on `clock`. History: the bandwidth budget of `bandwidth`,
/// bytes a second, `None` for no limit (docs/spec/flow.md#governor, "Bandwidth"): one budget per process, empty at the
/// start, on the clock of the table. Every open over all addresses waits for its turn, one each `gap`, never zero in
/// the role (`core::path::collect_gap`; docs/spec/collect.md#limits, "New connections of the host"). With
/// `samples` each NIP-77 session asks the samples of its spot checks, which provenance `off` has not
/// (docs/spec/collect.md#nip77); `lists` has the room for the ids of its reconciliations (docs/spec/flow.md#neg-lists).
/// `live_lists`: the kinds that live lists (docs/spec/collect.md#live-filter); `auth`: who answers a challenge.
/// The role and the tests build it here.
pub(super) fn shared<R>(
    resolver: Arc<R>,
    guard: Guard,
    ids: Arc<dyn Ids>,
    ((limits, policy), live_lists, auth): ((Limits, Arc<KindPolicy>), lists::Now, Option<Identity>),
    fingerprints: Fingerprints,
    (bandwidth, gap, samples, lists): (Option<u64>, Duration, bool, ListRoom),
    (clock, net): (Arc<dyn Clock>, &NetMetrics),
) -> Shared<R> {
    let table = Table::new(Arc::clone(&clock), net);
    table.pace(gap);
    let part = Part::default();
    table.part(Part {
        requests_per_minute: part.requests_per_minute.min(limits.requests_per_minute),
        requests_per_minute_max: limits.requests_per_minute,
        ..part
    });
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
        asks: Asks::default(),
        auth,
    }
}

/// The governor of the role over the credit of the pool of `summary`, with its limits, and its inputs: the cold bytes,
/// the acknowledgements, the chain times and the chain in flight of the writer (`chain`), and the ids that wait for a
/// body in the memory of history, by `board`. Its credit starts at 0 (docs/spec/flow.md#permits); a rise from 0 wakes
/// the history runner on `wake`.
/// `rows` writes the relay status rows of its tick and the pause of each relay that `refused` names, in a task of its
/// own. It builds the `collect` part of the row at each tick from `summary` (docs/spec/flow.md#status). The bytes that
/// the sockets received, as the counters of `summary` give them, go into its monthly transfer before each tick
/// (docs/spec/flow.md#transfer).
fn governed_flow(
    (limits, board): (governor::Limits, rows::Board),
    actors: flow::Actors,
    (chain, wake): (flow::ChainOut, watch::Sender<()>),
    (rows, refused): (rows::Rows, mpsc::UnboundedReceiver<RelayId>),
    metrics: &StoreMetrics,
    summary: flow::Summary,
) -> flow::Flow {
    let wanted = summary.share.wanted.credit();
    // No value before the first tick of collect: the governor writes no `collect` key until then.
    let (collect, collect_rx) = watch::channel(serde_json::Value::Null);
    let received = Received::default();
    let transfer = flow::Transfer::new(received.clone(), &summary.net);
    let governor = Governor::new(
        wanted.clone(),
        limits,
        received,
        chain.times,
        chain.running.bulk.clone(),
        collect_rx,
        metrics.clone(),
    )
    .with_wanted({
        let account = summary.share.account.clone();
        move || {
            let ids = board.all_waiting();
            governor::InMemory {
                ids,
                most: ids + account.ids_free(),
            }
        }
    });
    let account = summary.share.account.clone();
    flow::Flow {
        governor,
        steer: flow::Steer::new(
            summary.share.pool.credit(),
            wanted,
            wake,
            actors,
            chain.cold_per_relay,
        ),
        cold: chain.cold,
        running: chain.running,
        rows: rows.begin(refused, summary.tally.clone()),
        summary,
        transfer,
        dedupe_entries: metrics.dedupe_entries.clone(),
        collect,
        memory: memory::Guard::new(account, crate::machine::cgroup_folder(Path::new("/"))),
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
/// (`collect_lock`), then the schema lock in shared mode (`schema`); step 3 is `repair`; step 4 is an empty dedupe map;
/// the actors dial at 4 opens per second per address in `net::addr` (step 5); for step 6 `stored` gives each relay the
/// live `pos` from which its actor asks its gap, and the flag that keeps its live part closed. A resume after a pause
/// runs the same steps. After step 3 each start, a resume too, writes the
/// `config_log` row of `setup` with its own time and the bottom that history has then (docs/spec/data.md#small-record):
/// only the holder of the collect lock writes one, so each row is the start of a period of the record.
async fn start(
    ch: &str,
    pg: &str,
    (urls, setup): (Vec<RelayUrl>, &history::Setup),
    metrics: &StoreMetrics,
    waiting: Option<Waiting>,
) -> Result<Started, Error> {
    let store = connect(ch, pg).await?.with_metrics(metrics);
    let store = store.with_places(Places::HISTORY_READS);
    migrated(&store).await?;
    // Before the lock: its take clears the mark.
    let clean = store.collect_clean().await?;
    let engines = &metrics.engines;
    let (lock, waiting) = collect_lock(&store, waiting, || look(ch, pg, metrics), engines).await?;
    let schema = schema(&store, flow::ROLE).await?;
    // The session of the schema lock is the sign of life from here on.
    drop(waiting);
    let store = store
        .with_disk(crate::machine::disk_folder().as_deref())
        .await?;
    let mut writers = store
        .collect_writers(lock)
        .await?
        .map(|w| w.with_metrics(metrics.clone()));
    // The repair of both lanes runs on one connection (`Writer::complete_journal`).
    let writer = &mut writers.live;
    let now_ms = crate::date::now_ms();
    // A kill (the memory limit, a crash of the host) lets no process write why it ends, so the next start says it.
    if !clean {
        tracing::warn!("the last run ended without a stop line");
    }
    repair(&store, writer).await?;
    let bottom = setup.bottom(&store, (setup.clock)()).await?;
    setup.log(&store, now_ms, bottom).await?;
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
        writers,
        schema,
        gaps,
        bottom,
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
async fn collect_lock<F>(
    store: &Store,
    mut sign: Option<Waiting>,
    store_of: impl Fn() -> F,
    engines: &LastLook,
) -> Result<(CollectLock, Option<Waiting>), Error>
where
    F: Future<Output = Result<Store, Error>>,
{
    loop {
        let lock = store.collect_lock().await?;
        if !prune::pause_held(store).await? {
            return Ok((lock, sign));
        }
        if sign.is_none() {
            sign = waiting(store).await;
        }
        drop(lock);
        tracing::warn!(
            "collect waits for a prune: the collect lock is free, and nothing is written until prune_pause is free"
        );
        sign = gone_after_free(&store_of, sign, engines).await;
    }
}

/// Step 3: the completion of the epochs that an earlier process cut after their `events` step, the cursor part of
/// `bigbrotr reconcile`, then the close of the sessions that an unclean stop left `open`. The completion goes first, at
/// every start: any stop between the bodies of an epoch and its acknowledgement leaves a journal row, also a stop
/// that leaves no `open` session. Its error ends the start before the rest, so no key is read beside an insert of the
/// earlier process that the engine did not stop (`Error::ChainHeld` names the table, never the id). The cursor check
/// runs at every start; after a clean stop no cursor is above W, so it moves nothing then. The close goes last: an
/// `open` row is the sign of an unclean stop, so a stop during the repair leaves the sign, and the next start runs the
/// whole repair again. Each step is idempotent and deletes no row of the record.
async fn repair(store: &Store, writer: &mut Writer) -> Result<(), Error> {
    for done in writer.complete_journal().await? {
        tracing::warn!(
            epoch = done.epoch,
            sightings = done.sightings,
            not_found = done.not_found,
            "start repair: cut epoch completed, the journaled sightings of its stored bodies written"
        );
    }
    let moved = reconcile::cursors(store).await?.moved_back;
    if moved > 0 {
        tracing::warn!(cursors = moved, "start repair: cursors moved back to W");
    }
    let closed = writer.close_open_sessions().await?;
    if closed > 0 {
        tracing::warn!(
            sessions = closed,
            "start repair: open sessions closed as interrupted at W"
        );
    }
    Ok(())
}

/// Step 8 of the dial guard for collect: the addresses of the hosts of the two engine URLs, each tried again for
/// `ENGINES_WAIT`, as an engine that does not answer.
async fn engines(ch: &str, pg: &str, resolver: &Resolver) -> Result<Vec<IpAddr>, Ended> {
    let hosts = engine_hosts(ch, pg)?;
    engine_addresses(&hosts, resolver, ENGINES_WAIT)
        .await
        .map_err(Ended::Engine)
}

/// The engines, tried again for `ENGINES_WAIT` while they do not answer; a URL that cannot be read, a refused login and
/// a missing grant fail at once, as each later try would.
async fn connect(ch: &str, pg: &str) -> Result<Store, Error> {
    let first = Instant::now();
    loop {
        match Store::connect_once(ch, pg).await {
            Ok(store) => return Ok(store),
            Err(e) if e.exit_code() == 2 || first.elapsed() >= ENGINES_WAIT => return Err(e),
            Err(e) => {
                tracing::warn!(error = %e, "an engine does not answer; collect tries again");
                tokio::time::sleep(ENGINES_RETRY).await;
            }
        }
    }
}

/// `connect` for what collect looks at beside its work: the ticks of the governor, and the wait for a prune.
async fn look(ch: &str, pg: &str, metrics: &StoreMetrics) -> Result<Store, Error> {
    let store = connect(ch, pg).await?.with_metrics(metrics);
    Ok(store.with_places(Places::COLLECT_TICKS))
}

/// `connect` for the known reads, which wait for no read of the history runner (docs/spec/collect.md#nip77).
async fn known_reads(ch: &str, pg: &str, metrics: &StoreMetrics) -> Result<Store, Error> {
    let store = connect(ch, pg).await?.with_metrics(metrics);
    Ok(store.with_places(Places::KNOWN_READS))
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
/// between the read and the run. An announcement or an older database: the lock goes and `role` waits for `migrate`,
/// reading again after `SCHEMA_WAIT`; a newer database or a changed migration is the error (exit 2).
pub(crate) async fn schema(store: &Store, role: &str) -> Result<SchemaLock, Error> {
    let mut said = None;
    loop {
        let why = match SchemaLock::shared(store, role).await? {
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
            tracing::warn!(why, "{role} waits for migrate");
            said = Some(why);
        }
        tokio::time::sleep(SCHEMA_WAIT).await;
    }
}

/// The `config_log` row of `config`, with no time yet: each start writes it with its own
/// (docs/spec/data.md#small-record). `levels` maps each kind rule, its left side as the file writes it without quotes
/// (`default`, `encrypted`, `7`, `30000-30099`, a class), to its level, and `content_max` to its bytes. `config_hash`
/// is the sha256 of the JSON text, with no spaces and with sorted keys, of the `[collect]` table with each key at its
/// value or its default: so two files that say the same give the same hash, whatever their order, comments or spelling.
/// The relays of a list are canonical, a secret path as `/…`: the hash is public, and who knows the rest of the table
/// can try the paths that are made of a public key. `since`: what `Window::first_s` gives.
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
    let mut levels: BTreeMap<String, serde_json::Value> = table
        .clone()
        .into_iter()
        .chain([rule(&config.kinds.default)])
        .map(|(left, level)| (left, level.into()))
        .collect();
    if let Some(most) = config.kinds.content_max {
        levels.insert(CONTENT_MAX.to_owned(), most.into());
    }
    let provenance = if config.provenance {
        Provenance::All
    } else {
        Provenance::Off
    };
    let relays = match &config.relays {
        Relays::Discovered => serde_json::json!("discovered"),
        Relays::Listed(list) => {
            serde_json::json!(list.iter().map(RelayUrl::shown).collect::<Vec<_>>())
        }
    };
    let networks: Vec<&str> = config.networks.iter().map(|n| n.as_str()).collect();
    let collect: BTreeMap<&str, serde_json::Value> = [
        (CONTENT_MAX, config.kinds.content_max.into()),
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
        networks: config.networks.clone(),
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

// Test code only: the NIP-77 harness that the tests of `history` and `scheduler` share.
#[cfg(test)]
mod neg_tests;

// Test code only: the tests of `alerts` and `maintain` read the rows that a tick of collect writes.
#[cfg(test)]
pub(crate) use rows::tests::Collecting;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::collections::BTreeSet;
    use std::task::Poll;

    use bigbrotr_core::EventId;
    use bigbrotr_core::url::canonical;
    use bigbrotr_net::dial::{DialError, Why};
    use bigbrotr_store::coverage::CoverageAt;
    use bigbrotr_store::testkit::{self, Running, TempDb};
    use bigbrotr_store::writer::{Claim, SampleOutcome, SampleRow};

    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    // Property: the guard of the binary refuses every address of every engine host, on every port and in its mapped
    // form, with the engine rule, and only those: the engines of an installation on public addresses, reached by a
    // relay URL that names the address directly, by another port, or by the IPv4-mapped form. The default guard of a
    // build with no test switch is `Guard::strict()` plus the engines. Source of truth: docs/spec/census.md#dial-guard,
    // steps 2 and 8; the hosts written in the two URLs.
    #[tokio::test]
    async fn engine_addresses_refused_on_every_port() {
        let r = Resolver::of_test("").unwrap();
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
        let r = Resolver::of_test("").unwrap();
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

    /// The chains of collect on the writers of `db` with `provenance`, and the sender of its rows, which the stage
    /// holds.
    async fn chain_of(
        db: &TempDb,
        provenance: Provenance,
    ) -> (chain::Rows, JoinHandle<Result<(), Error>>) {
        let store = db.store();
        let lock = store.collect_lock().await.unwrap();
        let writers = store
            .collect_writers(lock)
            .await
            .unwrap()
            .map(|w| w.with_provenance(provenance));
        let chains = testkit::chains(writers);
        (chains.rows, chains.run)
    }

    /// Waits until `chain::run` has ended, a fact and no wall-clock bound: it sets the clean-stop mark after its last
    /// acknowledgement, so the end of those tells nothing of it.
    async fn chain_end(chain: &JoinHandle<Result<(), Error>>) {
        while !chain.is_finished() {
            tokio::task::yield_now().await;
        }
    }

    /// The end of `stop_end` with `how` on a chain of `db` that has committed its last epoch and ended while the join
    /// of one actor is held: the first poll must leave the stop waiting for that join. Returns the end, and by SQL the
    /// clean-stop mark and the `batch` rows of collect.
    async fn held_join(
        db: &TempDb,
        how: Result<Stopped, flow::Pause>,
    ) -> (Result<Outcome, Ended>, (bool, i64)) {
        let (items, chain) = chain_of(db, Provenance::All).await;
        // The stage has ended: the chain writes its last epoch and its mark, then ends.
        drop(items);
        chain_end(&chain).await;
        // The join of one actor, held until the test lets it end.
        let (release, held) = oneshot::channel::<()>();
        let actor = tokio::spawn(async move {
            let _ = held.await;
        });
        let stopped = async move {
            joined(actor).await;
            Vec::new()
        };
        let mut end = std::pin::pin!(stop_end(how, stopped, chain, || {}, None, None));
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
            .query_one("SELECT count(*) FROM batch WHERE writer = 'live'", &[])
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
        let (items, chain) = chain_of(db, Provenance::Off).await;
        let sample = SampleRow {
            relay: RelayId(1),
            session: SessionId(1),
            id: EventId([7; 32]),
            created_at: 1_796_860_000,
            kind: bigbrotr_core::Kind(1),
            claim: Claim::Known,
            outcome: SampleOutcome::Served,
            asked_at_ms: 1_796_860_000_000,
        };
        items.send(chain::Item::Sample(sample)).unwrap();
        chain_end(&chain).await;
        let end = tokio::select! {
            biased;
            end = stop_end(Ok(Stopped::Term), std::future::pending(), chain, || {}, None, None) => end,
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
                (true, Ok(Outcome::Stopped(Stopped::Term))) | (false, Ok(Outcome::Paused(_))) => {}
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
        logged(&config, derived.since.first_s())
    }

    /// The file `text`, checked as valid on the day of the seeds.
    pub(super) fn checked_of(name: &str, text: &str) -> (Config, config::Derived) {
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

    // Property: a known read waits for no read of the history runner, which can take minutes: with every place of the runner
    // taken it answers. Source of truth: docs/spec/collect.md#nip77; the reads that take the places end with the
    // test alone.
    #[tokio::test]
    async fn a_known_read_waits_for_no_read_of_the_runner() {
        let db = TempDb::new().await;
        let runner = db.store_as("collect").await;
        let runner = runner.with_places(Places::HISTORY_READS);
        let mut held = Vec::new();
        for _ in 0..Places::HISTORY_READS.most {
            held.push(Running::on(&runner).await);
        }
        let ch = std::env::var("BB_TEST_CLICKHOUSE")
            .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".into());
        let ch = format!("{ch}/{}", db.name());
        let (pg, metrics) = (db.postgres_url(), StoreMetrics::default());
        let known = known_reads(&ch, &pg, &metrics);
        let known = known.await.unwrap();
        let ids = [bigbrotr_core::EventId([1; 32])];
        let read = bigbrotr_store::dedupe::known::known_ids(
            &known,
            Provenance::All,
            bigbrotr_core::Window::EMPTY,
            &ids,
        );
        assert!(read.await.unwrap().is_empty());
        assert_eq!(held.len(), Places::HISTORY_READS.most);
    }

    /// The setup of a role that reads the relays of the registry.
    fn setup_of(config: &Config, derived: &config::Derived) -> history::Setup {
        history::Setup {
            listed: Some(BTreeSet::new()),
            networks: config.networks.clone(),
            seeds: Arc::default(),
            traffic: LiveTraffic::default(),
            since: derived.since.first_s(),
            keep: config.keep.clone(),
            present: true,
            logged: logged(config, derived.since.first_s()),
            provenance: true,
            auth: config.auth,
            every: history::READ_EVERY,
            again: None,
            clock: Arc::new(SystemTime::now),
        }
    }

    // Property: with `keep` a relay whose history is done down to the first month that is kept is covered whole: the row
    // of the start holds the bottom that history has, not the older `since` of the file. Failing input:
    // `since = "2024-12-27"` and `keep = "4 months"`, where every finished relay lacked the months before. Source
    // of truth: docs/spec/data.md#small-record; the first kept month by the calendar, the running month and the 4 before.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_finished_relay_under_keep_is_covered() {
        const KEEP: &str = "[collect]\nrelays = [\"wss://relay.damus.io\"]\nsince = \"2024-12-27\"\nkeep = \"4 months\"\n\n[resources]\nmemory = \"8GB\"\n";
        let db = TempDb::new().await;
        let (config, derived) = checked_of("under-keep", KEEP);
        let ch = std::env::var("BB_TEST_CLICKHOUSE")
            .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".into());
        let ch = format!("{}/{}", ch.trim_end_matches('/'), db.name());
        let (pg, setup) = (db.postgres_url(), setup_of(&config, &derived));
        let metrics = StoreMetrics::default();
        let begun = start(&ch, &pg, (Vec::new(), &setup), &metrics, None).await;
        drop(begun.unwrap());

        let now = SystemTime::now();
        let first = crate::date::Date::from_days(crate::date::unix_ms(now).div_euclid(86_400_000))
            .month_start()
            .months_ago(4);
        let bottom = u64::try_from(first.days()).unwrap() * 86_400;
        let since: u64 = (db.clickhouse())
            .query("SELECT since FROM config_log")
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(since, bottom, "{first}");
        let now_s = crate::date::unix_s(now);
        // The coverage reads the relay map, which its dictionary loads as this user.
        for sql in [
            "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
            format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
        ] {
            db.clickhouse().query_raw(&sql).execute().await.unwrap();
        }
        db.clickhouse()
            .query(
                "INSERT INTO sessions (id, relay, method, started, ended, filter, t_from, t_to, status, found) \
                 VALUES (1, 7, 'req', now64(3) - 1, now64(3), '{}', ?, ?, 'ok', 1)",
            )
            .bind(bottom)
            .bind(now_s - 2)
            .execute()
            .await
            .unwrap();
        let of = (0, now_s - 3);
        // from the windows of the whole time, as `serve` keeps them
        let all = (0, u64::MAX);
        let windows = CoverageAt::read(db.store(), all, None, now, usize::MAX);
        let windows = windows.await.unwrap().unwrap();
        let covered = windows.covered(of, &[], Some(7)).unwrap();
        assert_eq!(
            (covered.relays_covered, covered.since),
            (1, bottom),
            "{covered:?}"
        );
    }

    // Property: each run of the role, the first or one after a pause, starts its tally with none of the state that the
    // run before told of itself: the months of history that the runner of the run before counted are gone from the
    // stage summary once the run has paused, as no part of this run (no relay, `since = "none"`) counts one.
    // Restricted: a prune takes `prune_pause` once the start holds its locks, so the run pauses at a tick of its
    // governor. Failing input (#2164, the review of #658): a `once` that took `self.tally.clone()` showed the state of
    // the run before. Source of truth: the doc of `stages::Run`; the months by hand.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_after_a_pause_starts_a_new_tally() {
        const LIVE_ONLY: &str = "[collect]\nrelays = [\"wss://relay.damus.io\"]\nsince = \"none\"\n\n[resources]\nmemory = \"8GB\"\n";
        let db = TempDb::new().await;
        let (config, derived) = checked_of("next-run", LIVE_ONLY);
        let (_, handles) = crate::metrics::registry();
        let tally = stages::Tally::new(
            crate::date::now_ms(),
            "none",
            (derived.split.collect, Duration::ZERO),
            String::new(),
        );
        // What the runner of a run before the pause told.
        let months = scheduler::plan::Months { all: 85, done: 3 };
        tally.history(stages::Progress {
            months,
            ..stages::Progress::default()
        });
        let before = tally.collect(crate::date::now_ms(), &stages::Reading::default());
        assert_eq!((before.history.months, before.history.months_done), (85, 3));
        let ch = std::env::var("BB_TEST_CLICKHOUSE")
            .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".into());
        let ch = format!("{}/{}", ch.trim_end_matches('/'), db.name());
        let pg = db.postgres_url();
        let kinds = Arc::new(config.kinds.policy().clone());
        let inputs = Inputs {
            ch: &ch,
            pg: &pg,
            urls: Vec::new(),
            reach: Reach {
                config: &config,
                tor: None,
                signer: None,
            },
            admitting: (Limits::start(512 * 1024), Arc::clone(&kinds)),
            pools: (
                (
                    flow::pools(&derived, &handles.core),
                    ListRoom::of_rest(derived.collect.rest),
                ),
                flow::limits(&derived, config.disk_free_min),
                (None, derived.new_connections_per_second),
                (derived.share, derived.collect),
            ),
            setup: setup_of(&config, &derived),
            tally: tally.clone(),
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
        let (end, ()) = tokio::join!(Box::pin(inputs.once(&mut signals, None)), prune);
        match end {
            Ok(Outcome::Paused(_)) => {}
            Ok(_) => panic!("another outcome"),
            Err(Ended::Store(e)) => panic!("{e}"),
            Err(_) => panic!("another end"),
        }
        let after = tally.collect(crate::date::now_ms(), &stages::Reading::default());
        assert_eq!((after.history.months, after.history.months_done), (0, 0));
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
                     since = \"3 days\"\ncontent_max = \"16KiB\"\n\n[collect.kinds]\n\"30000-30099\" = \"meta\"\n\"7\" = \"full\"\n\
                     regular = \"lean\"\n\n[resources]\nmemory = \"8GB\"\n";
        let long = "# the same file\n[resources]\nmemory = \"8GB\"\n\n[collect]\nsince = \"3 days\"\ncontent_max = \"16384B\"\n\
                    default = \"full\"\nnetworks = [\"clearnet\"]\nmax_event_size = \"512KiB\"\nprovenance = \"off\"\n\
                    relays = [\"wss://relay.damus.io\", \"wss://nos.lol\"]  # two\n\n[collect.kinds]\n\
                    regular = \"lean\"\nencrypted = \"lean\"\n7 = \"full\"\n\"30000-30099\" = \"meta\"\n";
        let text = "{\"content_max\":16384,\"default\":\"full\",\"kinds\":{\"30000-30099\":\"meta\",\"7\":\"full\",\"encrypted\":\"lean\",\
                    \"regular\":\"lean\"},\"max_event_size\":524288,\"networks\":[\"clearnet\"],\"provenance\":\"off\",\
                    \"relays\":[\"wss://relay.damus.io\",\"wss://nos.lol\"],\"since\":\"3 days\"}";
        let row = logged_of("short", short);
        assert_eq!(row.config_hash, <[u8; 32]>::from(Sha256::digest(text)));
        assert_eq!(row.provenance, Provenance::Off);
        assert_eq!(row.networks, [bigbrotr_core::url::Network::Clearnet]);
        assert_eq!(
            row.levels.to_string(),
            "{\"30000-30099\":\"meta\",\"7\":\"full\",\"content_max\":16384,\"default\":\"full\",\"encrypted\":\"lean\",\
             \"regular\":\"lean\"}"
        );
        assert_eq!(logged_of("long", long), row);
        let all = logged_of("all", &short.replace("\"off\"", "\"all\""));
        assert_eq!(all.provenance, Provenance::All);
        assert_eq!(all.levels, row.levels);
        assert_ne!(all.config_hash, row.config_hash);
        // A path made of a public key is in the text as `/…`, so no list of keys finds it back from the hash.
        for key in ["a1", "b2"] {
            let path = format!("wss://nos.lol/{}", key.repeat(32));
            let secret = logged_of("secret", &short.replace("wss://nos.lol", &path));
            let text = text.replace("wss://nos.lol", "wss://nos.lol/…");
            assert_eq!(secret.config_hash, <[u8; 32]>::from(Sha256::digest(text)));
        }

        // 2027-01-18, three days before the day of `checked_of`.
        assert_eq!(row.since, 1_800_230_400);
        let since =
            |name: &str, value: &str| logged_of(name, &short.replace("3 days", value)).since;
        assert_eq!(since("from-all", "all"), 0);
        assert_eq!(since("from-day", "1970-01-02"), 86_400);
        assert_eq!(since("from-none", "none"), u64::MAX);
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
    // 10 s later, twice the 5 s that a take waits for a backend of its own, and again at each tick while a read fails;
    // the role is then not ready, with that error.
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
        let engines = LastLook::default();
        let wait = gone_after_free(lost, None, &engines);
        let waited = tokio::time::timeout(Duration::from_secs(35), wait).await;
        assert!(waited.is_err(), "the wait ended with no read");
        assert_eq!(engines.answer(), Err(Error::CollectLocked.line()));
        assert_eq!(*reads.lock().unwrap(), [10, 20, 30]);
    }
}
