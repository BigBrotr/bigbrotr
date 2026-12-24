//! The census role and `health census` (docs/spec/census.md#life-cycle, docs/spec/cli.md#short-commands):
//! the file of `-c`, the engines of the environment, the census lock, the dialer of the role, the seed list, the
//! metrics port of the role and the exit codes. The loop is `bigbrotr_census::cycle`; the status row beside it is
//! `heartbeat`; the document and the readiness rule are `bigbrotr_census::status`.

mod heartbeat;

use std::path::PathBuf;
use std::sync::Arc;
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
use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::addr::{Clock, Table, TokioClock};
use bigbrotr_net::dial::{Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_store::chain::Wall;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::pg::rows::role_status;
use bigbrotr_store::{Error, Store, engine_hosts};
use tokio::sync::oneshot;

use crate::cli::{Failure, Global, Out, Role};
use crate::config::seeds::Seeds;
use crate::config::{self, Config, Directory, Relays, Service};
use crate::date::now_ms;
use crate::host::{
    Resolver, Signals, Stopped, cause, engine_addresses, no_address, starts, tor_proxy,
};
use crate::key::{KeyFile, Keys};
use crate::login::User;
use heartbeat::{Heartbeat, WRITE_WAIT};

/// `bigbrotr census`: exit 0 after SIGTERM once the last closed round is committed, 130 after SIGINT; 2 with a file
/// that `config check` refuses, before ClickHouse or a relay is reached; 1 when another census holds the database (one
/// line on stderr), when the lock is lost while it runs, or when an engine does not answer. The lock is taken before
/// the metrics port is bound: a second census binds nothing and prints nothing else. The role paces its opens at the
/// census gap of the file, which its start line logs, enters the seed list of this release, and with `relays =
/// "discovered"` validates the candidates; with a list it enters the listed URLs (docs/spec/census.md#scope). It finds
/// new candidates in both cases, and asks relays itself when the file stores no kind that names relays. Its
/// `role_status` row is written beside the rounds (`Heartbeat`): exit 0 and exit 130 leave it `stopped`, and a start
/// ends that word first of all (`host::starts`).
pub(crate) fn role(global: &Global, out: &Out) -> u8 {
    let since = starts(role_status::Role::Census);
    let seeds = Seeds::load();
    let list = urls(seeds.as_ref());
    let (config, mut keys) = match config::start(&global.config, Service::Census, seeds, out) {
        Ok((start, keys)) => (start.config, keys),
        Err(code) => return code,
    };
    let probe = keys.take(KeyFile::Probe);
    let monitor = monitor(&config, &mut keys);
    let ranks = ranks(&config);
    let gap = config::census_gap(config.new_connections_per_second);
    let validate = matches!(config.relays, Relays::Discovered);
    let places = places(&config);
    let directories = config.census.directories.iter();
    let discovery = Options {
        directories: directories.filter_map(Directory::source).collect(),
        // The two kinds that name relays: with neither stored with its tags, the census reads them itself.
        subscribe: [10_002, 30_166]
            .iter()
            .all(|k| matches!(config.kinds.level(*k), Level::Meta | Level::Skip)),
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
    let started = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        let of = Installation::read(&store).await?;
        let held = cycle::start(&store, &Wall, of).await?;
        let coordination = Coordination::connect(&pg).await?;
        let heartbeat = Heartbeat::connect(&pg, since, held.fields(), WRITE_WAIT).await?;
        Ok::<_, Error>((store, held, coordination, heartbeat))
    });
    let (store, held, coordination, heartbeat) = match started {
        Ok(started) => started,
        Err(e @ Error::CensusLocked) => {
            out.line(&format!("error: {e}"));
            return e.exit_code();
        }
        Err(e) => return Failure::store(&e).print(out),
    };
    crate::metrics::serving(Role::Census, out, |handles| {
        runtime.block_on(async {
            let (mut signals, resolver) = match (Signals::new(), Resolver::new()) {
                (Ok(s), Ok(r)) => (s, r),
                (Err(e), _) | (_, Err(e)) => {
                    return Failure::internal(
                        "the signal handlers or the DNS resolver do not start".into(),
                        e.to_string(),
                    )
                    .print(out);
                }
            };
            // The engines answered: each name of their URLs has its address now (step 8 of the dial guard).
            let engines = match engine_addresses(&hosts, &resolver, Duration::ZERO).await {
                Ok(engines) => engines,
                Err(host) => return no_address(&host, "the census").print(out),
            };
            let clock: Arc<dyn Clock> = Arc::new(TokioClock::default());
            let guard = config.guard(engines, tor);
            let net = net(guard, resolver, clock, &handles.net, coordination, gap)
                .with_probe(probe)
                .with_publication(monitor)
                .with_ranks(ranks);
            let (clean, stopped) = oneshot::channel();
            let heartbeat =
                tokio::spawn(heartbeat.run(bigbrotr_store::governor::Every::new(), stopped));
            match held.seed(&list, env!("CARGO_PKG_VERSION"), now_ms()).await {
                Ok(entered) => tracing::info!(entered, "the seed list is read"),
                Err(e) => return ended_with(&e, out),
            }
            tracing::info!(
                round = held.first(),
                gap_ms = u64::try_from(gap.as_millis()).unwrap_or(u64::MAX),
                validate,
                "census starts"
            );
            let mut how = None;
            let stop = async { how = Some(signals.next().await) };
            let ended = cycle::run(
                &store,
                held,
                &net,
                match &config.relays {
                    Relays::Discovered => None,
                    Relays::Listed(list) => Some(list.as_slice()),
                },
                places,
                discovery,
                Canary::new(&config.census.canary, &list, Box::new(Resolver::new)),
                &Wall,
                &handles.census,
                bigbrotr_store::governor::Every::new(),
                stop,
            )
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
                (Err(e), _) => ended_with(&e, out),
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
        extended: publish.extended,
        geohash_precision: census.geohash_precision.into(),
        write_probe: census.write_probe,
        name: identity.name.clone(),
        nip05: identity.nip05.clone(),
        contact: identity.contact.clone(),
        ..Publish::default()
    }
}

/// The address databases of the file and the place that the rounds are measured from.
fn places(config: &Config) -> Places {
    let path = |file: &Option<String>| file.as_ref().map(PathBuf::from);
    Places::new(
        path(&config.census.geo_database),
        path(&config.census.asn_database),
        config.publish.vantage.of_rounds(),
    )
}

/// The URLs of the seed list. `config check` refuses a file with no seed list, and its lines are canonical: with a file
/// that passed, they are all of them.
fn urls(seeds: Option<&Result<Seeds, String>>) -> Vec<RelayUrl> {
    match seeds {
        Some(Ok(list)) => list
            .lines
            .iter()
            .filter_map(|l| canonical(&l.url).ok())
            .collect(),
        _ => Vec::new(),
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

/// The exit of a census run that ended by itself.
fn ended_with(e: &bigbrotr_census::Error, out: &Out) -> u8 {
    use bigbrotr_census::Error as E;
    match e {
        E::Store(e) => Failure::store(e).print(out),
        E::LockLost => Failure::unavailable(
            ProblemType::CensusLockLost,
            "the census lost its lock".into(),
            e.to_string(),
            vec!["docker compose ps census".into()],
        )
        .print(out),
        E::SchemaLost => Failure::unavailable(
            ProblemType::SchemaLost,
            "the census lost its schema lock and ended with no clean stop".into(),
            e.to_string(),
            vec!["docker compose ps census migrate".into()],
        )
        .print(out),
        E::ChainEnded => {
            Failure::internal("the census chain ended".into(), e.to_string()).print(out)
        }
    }
}

/// What gives the canary pool of the census: the `[census] canary` of the file, or else the seed list.
pub(crate) fn pools(config: &config::Config) -> Pools {
    Pools::new(&config.census.canary, &urls(Seeds::load().as_ref()))
}

/// What the file turns on: the write probe and publication.
pub(crate) fn outward(config: &config::Config) -> status::Outward {
    status::Outward {
        probe: config.census.write_probe,
        publish: config.publish.enabled,
    }
}

/// `bigbrotr.status.census/1` as of now (`status census`), with the canary pool that `pools` gives.
pub(crate) async fn document(
    ch: &str,
    pg: &str,
    pools: &mut Pools,
    outward: status::Outward,
) -> Result<status::CensusStatusDoc, LookupError> {
    let store = Store::connect(ch, pg).await?;
    let read = store.census_status().await?;
    let as_of = now_ms();
    let beside = status::beside(&store, &read, pools, outward, as_of).await?;
    Ok(status::document(&read, &beside, as_of))
}

/// The check of `health census` and of `/readyz` of the role: `Err` is the line that says why the census is not
/// ready. Each check connects anew.
pub(crate) async fn readiness(ch: &str, pg: &str) -> Result<(), String> {
    let store = Store::connect(ch, pg).await.map_err(|e| {
        format!(
            "census is not reachable: {}: {}",
            crate::store_problem(&e).title,
            cause(&e)
        )
    })?;
    let read = store
        .census_status()
        .await
        .map_err(|e| format!("census is not ready: {}", cause(&e)))?;
    status::ready(&read).map_err(|why| format!("census is not ready: {why}"))
}

#[cfg(test)]
pub(crate) mod tests;
