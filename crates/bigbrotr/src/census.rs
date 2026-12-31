//! The census role and `health census` (docs/spec/census.md#life-cycle, docs/spec/cli.md#short-commands):
//! the file of `-c`, the engines of the environment, the census lock, the dialer of the role, the seed list, the
//! metrics port of the role and the exit codes. The loop is `bigbrotr_census::cycle`; the status row beside it is
//! `heartbeat`; the document is `bigbrotr_census::status`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bigbrotr_census::canary::{Canary, Pools};
use bigbrotr_census::checks::Net;
use bigbrotr_census::discover::Options;
use bigbrotr_census::installation::Installation;
use bigbrotr_census::nip66::{Limits, Publish};
use bigbrotr_census::own::Monitor;
use bigbrotr_census::places::Places;
use bigbrotr_census::{cycle, status};
use bigbrotr_core::Level;
use bigbrotr_core::clock;
use bigbrotr_core::doc::Verdict;
use bigbrotr_core::path::census_gap;
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_net::addr::{Clock, Table, TokioClock};
use bigbrotr_net::dial::{Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_store::chain::Wall;
use bigbrotr_store::client;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::governor::Every;
use bigbrotr_store::lookup::{self, LookupError};
use bigbrotr_store::pg::rows::role_status;
use bigbrotr_store::transfer::MonthCount;
use bigbrotr_store::{Error, Store, engine_hosts};
use serde_json::{Map, Value};
use tokio::sync::{oneshot, watch};

use crate::cli::{Failure, Global, Out, Role};
use crate::config::seeds::Seeds;
use crate::config::{self, Config, Directory, Relays, Service};
use crate::heartbeat::{ANSWER_WAIT, Heartbeat};
use crate::host::{Resolver, Signals, Stopped, engine_addresses, no_address, starts, tor_proxy};
use crate::key::{KeyFile, Keys};
use crate::login::User;
use crate::machine;

/// The `fields` of the row of the census with `transfer`: what its connections `received` in this month, on top of `month`,
/// which the run before left there (docs/spec/flow.md#transfer).
fn with_transfer(
    fields: watch::Receiver<Map<String, Value>>,
    month: MonthCount,
    received: Arc<AtomicU64>,
) -> impl Fn() -> Map<String, Value> {
    let month = Mutex::new(month);
    move || {
        let mut month = month.lock().unwrap_or_else(PoisonError::into_inner);
        let bytes = received.swap(0, Ordering::Relaxed);
        *month = month.at(clock::now()).add(0, bytes);
        let mut fields = fields.borrow().clone();
        fields.insert("transfer".into(), serde_json::json!(*month));
        fields
    }
}

/// `bigbrotr census`: exit 0 after SIGTERM once the last closed round is committed, 130 after SIGINT; 2 with a file
/// that `config check` refuses, before ClickHouse or a relay is reached; 1 when another census holds the database (one
/// line on stderr), when the lock is lost while it runs, or when an engine does not answer. The lock is taken before
/// the metrics port is bound: a second census binds nothing and prints nothing else. The role paces its opens at the
/// census gap of the file, which its start line logs, or of what the path carried (docs/spec/collect.md#learned-pace),
/// enters the seed list of this release, and with `relays = "discovered"` validates the candidates; with a list it
/// enters the listed URLs (docs/spec/census.md#scope). It finds new candidates in both cases, and asks relays itself
/// when the file stores no kind that names relays. Its `role_status` row is written beside the rounds (`Heartbeat`):
/// exit 0 and exit 130 leave it `stopped`, and a start ends that word first of all (`host::starts`).
pub(crate) fn role(global: &Global, out: &Out) -> u8 {
    let since = starts(role_status::Role::Census);
    let seeds = Seeds::load();
    let (config, loaded, mut keys) =
        match config::start(&global.config, Service::Census, seeds.clone(), out) {
            Ok((start, keys)) => (start.config, start.loaded, keys),
            Err(code) => return code,
        };
    if !config.runs_census() {
        tracing::info!(
            "census does not run: [collect] relays names none, and no ranking is sent to a relay"
        );
        return 0;
    }
    let list = first_relays(seeds.as_ref(), &config.relays);
    let probe = keys.take(KeyFile::Probe);
    let monitor = monitor(&config, &mut keys);
    let ranks = ranks(&config);
    let key = config.new_connections_per_second;
    let gap = census_gap(key);
    let validate = matches!(config.relays, Relays::Discovered);
    let places = places(&config);
    let directories = config.census.directories.iter();
    let discovery = Options {
        directories: directories.filter_map(Directory::source).collect(),
        // The two kinds that name relays: with neither stored with its tags, the census reads them itself.
        subscribe: [10_002, 30_166]
            .iter()
            .all(|k| matches!(config.kinds.level(*k), Level::Meta | Level::Skip)),
        own: config.serve.url.clone(),
    };
    let tor = match tor_proxy(&config) {
        Ok(tor) => tor,
        Err(failure) => return failure.print(out),
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(User::Census, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let hosts = match engine_hosts(&ch, &pg) {
        Ok(hosts) => hosts,
        Err(e) => return Failure::store(&e).print(out),
    };
    crate::metrics::with_port(Role::Census, out, |handles, port| {
        runtime.block_on(async {
            let mut signals = match Signals::new() {
                Ok(signals) => signals,
                Err(e) => {
                    let what = "the signal handlers do not start".into();
                    return Failure::internal(what, e.to_string()).print(out);
                }
            };
            let received = Arc::<AtomicU64>::default();
            let begun = async {
                let store = Store::connect(&ch, &pg).await?.with_metrics(&handles.store);
                let store = store.with_places(client::Places::CENSUS);
                let of = Installation::read(&store).await?;
                let held = cycle::start(&store, &Wall, of).await?;
                // After the schema: `migrate` says how the rows get onto the disk.
                let store = store.with_disk(machine::disk_folder().as_deref()).await?;
                held.on_disk(&store).await?;
                let store = Arc::new(store);
                let coordination = Coordination::connect(&pg).await?;
                let rows = coordination.role_statuses().await?;
                let row = rows.iter().find(|r| r.role == role_status::Role::Census);
                let month = MonthCount::kept(row.and_then(|r| r.fields.get("transfer")), since);
                let fields = with_transfer(held.fields(), month, Arc::clone(&received));
                let (asked, of_run) = (
                    Arc::clone(&store),
                    (role_status::Role::Census, since, loaded),
                );
                let heartbeat = Heartbeat::connect(&pg, asked, of_run, fields, ANSWER_WAIT).await?;
                Ok::<_, Error>((store, held, coordination, heartbeat))
            };
            let begun = tokio::select! {
                begun = begun => begun,
                // A start that waits for an engine ends with the signal.
                how = signals.next() => {
                    tracing::info!(reason = how.signal(), "census stopped before its start ended");
                    return match how {
                        Stopped::Interrupt => 130,
                        Stopped::Term => 0,
                    };
                }
            };
            let (store, held, coordination, heartbeat) = match begun {
                Ok(begun) => begun,
                Err(e @ Error::CensusLocked) => {
                    out.line(&format!("error: {e}"));
                    return e.exit_code();
                }
                Err(e) => return Failure::store(&e).print(out),
            };
            if let Err(code) = port.open(out) {
                return code;
            }
            // After the lock: the resolver warns of each line of the hosts file that it cannot read, and a census that is
            // refused says that alone.
            let resolver = match Resolver::new() {
                Ok(resolver) => resolver,
                Err(e) => {
                    let what = "the DNS resolver does not start".into();
                    return Failure::internal(what, e.to_string()).print(out);
                }
            };
            // The engines answered: each name of their URLs has its address now (step 8 of the dial guard).
            let engines = match engine_addresses(&hosts, &resolver, Duration::ZERO).await {
                Ok(engines) => engines,
                Err(host) => return no_address(&host, "the census").print(out),
            };
            let clock: Arc<dyn Clock> = Arc::new(TokioClock::default());
            let guard = config.guard(engines, tor).counts(received);
            let net = net(guard, resolver, clock, &handles.net, coordination, gap)
                .in_role(config.collects())
                .with_own_hosts(config.own_hosts.clone())
                .with_learned_pace(key)
                .with_probe(probe)
                .with_publication(monitor)
                .with_ranks(ranks);
            let (clean, stopped) = oneshot::channel();
            let (every, engines) = (Every::new(), handles.store.engines.clone());
            let heartbeat = tokio::spawn(heartbeat.run(every, engines, stopped));
            match held
                .seed(&list, env!("CARGO_PKG_VERSION"), clock::now_ms())
                .await
            {
                Ok(entered) => tracing::info!(entered, "the seed list is read"),
                Err(e) => return Failure::exit(e.problem(), e.exit_code()).print(out),
            }
            tracing::info!(
                round = held.first(),
                gap_ms = u64::try_from(gap.as_millis()).unwrap_or(u64::MAX),
                validate,
                "census starts"
            );
            let mut how = None;
            let stop = async { how = Some(signals.next().await) };
            let ended = Box::pin(cycle::run(
                &store,
                held,
                &net,
                match &config.relays {
                    Relays::Discovered => None,
                    Relays::Listed(list) => Some(list.as_slice()),
                },
                places,
                discovery,
                Canary::new(&config.census.canary, &list, Box::new(Resolver::new))
                    .off(!config.names_relays()),
                &Wall,
                &handles.census,
                Every::new(),
                stop,
            ))
            .await;
            if ended.is_ok() {
                // `stopped` is the last write of the run. A run that failed drops `clean`: it writes none.
                let _ = clean.send(());
                let _ = heartbeat.await;
            }
            match (ended, how) {
                (Ok(()), Some(Stopped::Interrupt)) => 130,
                (Ok(()), _) => {
                    tracing::info!("census stopped: the last closed round is committed");
                    0
                }
                (Err(e), _) => Failure::exit(e.problem(), e.exit_code()).print(out),
            }
        })
    })
}

/// The NIP-66 publication of the file: `None` without `[census.publish] enabled = true`, also with a key in place. Its
/// key is that of `key_file`, or else the identity key; `config::start` refuses a file whose key it cannot read.
fn monitor(config: &Config, keys: &mut Keys) -> Option<Monitor> {
    let on = config.publish.enabled.then_some(&config.publish)?;
    let file = match on.key_file {
        Some(_) => KeyFile::Publish,
        None => KeyFile::Identity,
    };
    keys.take(file)
        .map(|signer| Monitor::new(signer, publish(config)))
}

/// The relays of the NIP-85 publication; `None`: it is off. maintain signs it, and its key is not here.
fn ranks(config: &Config) -> Option<Vec<RelayUrl>> {
    let publish = &config.rank.publish;
    publish.enabled.then(|| publish.relays.clone())
}

/// What the file gives the events. The limits of each relay, the editions and the vantage come with the rounds.
pub(crate) fn publish(config: &Config) -> Publish {
    let (publish, identity, census) = (&config.publish, &config.identity, &config.census);
    Publish {
        relays: publish
            .relays
            .iter()
            .map(|url| (url.clone(), Limits::default()))
            .collect(),
        served_at: config.serve.relay().cloned(),
        extended: publish.extended,
        write_probe: census.write_probe,
        name: identity.name.clone(),
        nip05: identity.nip05.clone(),
        contact: identity.contact.clone(),
        ..Publish::default()
    }
}

/// The address databases of the file and the place that the rounds are measured from.
pub(crate) fn places(config: &Config) -> Places {
    let path = |file: &Option<String>| file.as_ref().map(PathBuf::from);
    Places::new(
        path(&config.census.geo_database),
        path(&config.census.asn_database),
        config.publish.vantage.of_rounds(),
    )
}

/// The relays that a new census starts from and proves its own network with: the seed list, whose lines are canonical in
/// a file that passed `config check`, else the relays that the file names, which it does in a build with no list.
pub(crate) fn first_relays(
    seeds: Option<&Result<Seeds, String>>,
    relays: &Relays,
) -> Vec<RelayUrl> {
    match seeds {
        Some(Ok(list)) => list
            .lines
            .iter()
            .filter_map(|l| canonical(&l.url).ok())
            .collect(),
        _ => match relays {
            Relays::Listed(own) => own.clone(),
            Relays::Discovered => Vec::new(),
        },
    }
}

/// The dialer of the role: the dial `guard` of the installation (`Identity::guard`), and the one table of the process,
/// paced at the census gap `gap`.
pub(crate) fn net<R: Resolve>(
    guard: Guard,
    resolver: R,
    clock: Arc<dyn Clock>,
    metrics: &NetMetrics,
    coordination: Coordination,
    gap: Duration,
) -> Net<R> {
    let table = Table::new(Arc::clone(&clock), metrics);
    Net::new(guard, resolver, table, clock, coordination, gap)
}

/// What gives the canary pool of the census: the `[census] canary` of the file, or else the seed list.
pub(crate) fn pools(config: &config::Config) -> Pools {
    let first = first_relays(Seeds::load().as_ref(), &config.relays);
    Pools::new(&config.census.canary, &first)
}

/// What the file turns on: the write probe and publication.
pub(crate) fn outward(config: &config::Config) -> status::Outward {
    status::Outward {
        probe: config.census.write_probe,
        publish: config.publish.enabled,
        collects: config.collects(),
        own_hosts: config.own_hosts.clone(),
    }
}

/// `bigbrotr.status.census/1` as of now (`status census`), with the canary pool that `pools` gives: the document waits
/// for the verdict of the installation, which is read beside it.
pub(crate) async fn document(
    ch: &str,
    pg: &str,
    pools: &mut Pools,
    outward: status::Outward,
    (measured, networks): (&lookup::Relays, &[Network]),
) -> Result<impl FnOnce(Option<Verdict>) -> status::CensusStatusDoc, LookupError> {
    let store = Store::connect_now(ch, pg).await?;
    let read = store
        .census_status(measured, networks, clock::now(), false)
        .await?;
    let as_of = clock::now_ms();
    let beside = status::beside(&store, &read, pools, (&outward, measured), as_of).await?;
    let measures = !matches!(measured, lookup::Relays::List(list) if list.is_empty());
    Ok(move |verdict| status::document(&read, &beside, measures, verdict, as_of))
}

#[cfg(test)]
pub(crate) mod tests;
