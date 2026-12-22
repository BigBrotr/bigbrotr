//! The census role, `census status` and `health census` (docs/spec/census.md#life-cycle, docs/spec/cli.md#census):
//! the file of `-c`, the engines of the environment, the census lock, the dialer of the role, the seed list, the
//! metrics port of the role and the exit codes. The loop is `bigbrotr_census::cycle`; the status row beside it is
//! `heartbeat`; the document and the readiness rule are `bigbrotr_census::status`.

mod heartbeat;

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_census::canary::{Canary, Pools};
use bigbrotr_census::checks::Net;
use bigbrotr_census::installation::Installation;
use bigbrotr_census::{CensusCmd, cycle, status};
use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::addr::{Clock, Table, TokioClock};
use bigbrotr_net::dial::{Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_store::chain::Wall;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::{Error, Store, engine_hosts};
use tokio::sync::oneshot;

use crate::cli::{Failure, Global, Out, Role};
use crate::collect::{Resolver, Signals, Stopped, engine_addresses, no_address};
use crate::config::Relays;
use crate::config::seeds::Seeds;
use crate::date::now_ms;
use heartbeat::{Heartbeat, WRITE_WAIT};

/// `bigbrotr census` or `bigbrotr census status`.
pub(crate) fn command(cmd: &CensusCmd, global: &Global, out: &Out) -> u8 {
    if cmd.is_role() {
        role(global, out)
    } else {
        status_command(global, out)
    }
}

/// `bigbrotr census`: exit 0 after SIGTERM once the last closed round is committed, 130 after SIGINT; 2 with a file
/// that `config check` refuses, before any engine or relay is reached; 1 when another census holds the database (one
/// line on stderr), when the lock is lost while it runs, or when an engine does not answer. The lock is taken before
/// the metrics port is bound: a second census binds nothing and prints nothing else. The role paces its opens at the
/// census gap of the file, which its start line logs, enters the seed list of this release, and with `relays =
/// "discovered"` validates the candidates; with a list it enters the listed URLs (docs/spec/census.md#scope). Its
/// `role_status` row is written beside the rounds (`Heartbeat`): exit 0 and exit 130 leave it `stopped`.
fn role(global: &Global, out: &Out) -> u8 {
    let seeds = Seeds::load();
    let list = urls(seeds.as_ref());
    let (config, derived) =
        match crate::checked_file(global, seeds, out, "the census does not start") {
            Ok(file) => file,
            Err(code) => return code,
        };
    let validate = matches!(config.relays, Relays::Discovered);
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let hosts = match engine_hosts(&ch, &pg) {
        Ok(hosts) => hosts,
        Err(e) => return out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
    };
    let started = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        let of = Installation::read(&store).await?;
        let held = cycle::start(&store, &Wall, of).await?;
        let coordination = Coordination::connect(&pg).await?;
        let heartbeat =
            Heartbeat::connect(&pg, SystemTime::now(), held.fields(), WRITE_WAIT).await?;
        Ok::<_, Error>((store, held, coordination, heartbeat))
    });
    let (store, held, coordination, heartbeat) = match started {
        Ok(started) => started,
        Err(e @ Error::CensusLocked) => {
            out.line(&format!("error: {e}"));
            return e.exit_code();
        }
        Err(e) => return out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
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
            let net = net(
                engines,
                resolver,
                clock,
                &handles.net,
                coordination,
                derived.census_gap,
            );
            let (clean, stopped) = oneshot::channel();
            let heartbeat =
                tokio::spawn(heartbeat.run(bigbrotr_store::governor::Every::new(), stopped));
            match held.seed(&list, env!("CARGO_PKG_VERSION"), now_ms()).await {
                Ok(entered) => tracing::info!(entered, "the seed list is read"),
                Err(e) => return ended_with(&e, out),
            }
            tracing::info!(
                round = held.first(),
                gap_ms = u64::try_from(derived.census_gap.as_millis()).unwrap_or(u64::MAX),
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
                Canary::new(&config.canary, &list, Box::new(Resolver::new)),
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

/// The dialer of the role: the dial guard that refuses the addresses `engines` of the engines on every port (step 8 of
/// docs/spec/census.md#dial-guard), and the one table of the process, paced at the census gap `gap`.
pub(crate) fn net<R: Resolve>(
    engines: Vec<IpAddr>,
    resolver: R,
    clock: Arc<dyn Clock>,
    metrics: &NetMetrics,
    coordination: Coordination,
    gap: Duration,
) -> Net<R> {
    let table = Table::new(Arc::clone(&clock), metrics);
    Net::new(
        Guard::default().with_engines(engines),
        resolver,
        table,
        clock,
        coordination,
        gap,
    )
}

/// The exit of a census run that ended by itself.
fn ended_with(e: &bigbrotr_census::Error, out: &Out) -> u8 {
    use bigbrotr_census::Error as E;
    match e {
        E::Store(e) => out.problem(&crate::store_problem(e), crate::store_exit(e)),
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

/// `bigbrotr census status`: the document `bigbrotr.census.status/1`, or its text. The file gives the canary pool: its
/// `[census] canary`, or else the seed list. Exit 2 with a file that `config check` refuses.
fn status_command(global: &Global, out: &Out) -> u8 {
    let seeds = Seeds::load();
    let list = urls(seeds.as_ref());
    let config = match crate::checked_file(global, seeds, out, "census status does not run") {
        Ok((config, _)) => config,
        Err(code) => return code,
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let read = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        let s = store.census_status().await?;
        let (mut pools, as_of) = (Pools::new(&config.canary, &list), now_ms());
        let beside = status::beside(&store, &s, &mut pools, as_of).await?;
        Ok::<_, LookupError>(status::document(&s, &beside, as_of))
    });
    match read {
        Ok(doc) => out.document(&doc, |style| crate::render::census::status(&doc, style)),
        Err(LookupError::Store(e)) => out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
        Err(e) => {
            Failure::internal("census status has no document".into(), e.to_string()).print(out)
        }
    }
}

/// `bigbrotr health census`: exit 0 when ready, else 1 with one line on stderr. One try: Compose runs it again.
pub(crate) fn health(out: &Out) -> u8 {
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    match runtime.block_on(readiness(&ch, &pg)) {
        Ok(()) => 0,
        Err(line) => {
            out.line(&line);
            1
        }
    }
}

/// The check of `health census` and of `/readyz` of the role: `Err` is the line that says why the census is not
/// ready. Each check connects anew.
pub(crate) async fn readiness(ch: &str, pg: &str) -> Result<(), String> {
    let store = Store::connect(ch, pg).await.map_err(|e| {
        format!(
            "census is not reachable: {}: {}",
            crate::store_problem(&e).title,
            crate::collect::cause(&e)
        )
    })?;
    let read = store
        .census_status()
        .await
        .map_err(|e| format!("census is not ready: {}", crate::collect::cause(&e)))?;
    status::ready(&read).map_err(|why| format!("census is not ready: {why}"))
}

#[cfg(test)]
mod tests;
