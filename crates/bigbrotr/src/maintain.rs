//! The role `maintain` (docs/spec/cli.md#maintain). At its start, before its first tick, it finishes each prune or
//! keep action that stopped in the middle (docs/spec/data.md#prune-restart); then it runs its 10 s tick (`tick`), which
//! starts its jobs (`jobs`).

mod jobs;
pub(crate) mod lag;
mod search;
mod tick;

use std::num::NonZeroUsize;
use std::time::{Duration, SystemTime};

use bigbrotr_core::rank::Stop;
use bigbrotr_core::sign::Nip85Secret;
use bigbrotr_jobs::graph::View;
use bigbrotr_jobs::nip85::Publishing;
use bigbrotr_store::client::Places;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::metrics::StoreMetrics;
use bigbrotr_store::ops::backup::target::Address;
use bigbrotr_store::ops::{Facts, prune, repair};
use bigbrotr_store::pg::rows::role_status::Role;
use bigbrotr_store::{Error, Store};

use crate::alerts::Previous;
use crate::alerts::notify::{self, Courier, Targets};
use crate::cli::{Failure, Global, Out, Role as Served};
use crate::config;
use crate::heartbeat::ANSWER_WAIT;
use crate::host::{Signals, Stopped, starts};
use crate::login::User;
use crate::machine;
use jobs::{Jobs, Settings};
use lag::Lag;
use tick::Maintain;

/// The tick of maintain, as the tick of every role (docs/spec/code.md#roles).
const TICK: Duration = Duration::from_secs(10);

/// The name of the installation in notifications (docs/spec/config.md#identity). `folder` is `BIGBROTR_INSTANCE`:
/// `init` writes the name of the install folder; a hand-made `.env` without it still names the installation.
pub(crate) fn instance(config: &config::Config, folder: Option<String>) -> String {
    let name = config.identity.name.clone();
    name.or_else(|| folder.filter(|f| !f.trim().is_empty()))
        .unwrap_or_else(|| "bigbrotr".to_owned())
}

/// The role: the targets of the alerts and the configuration first, so a broken secret file or `bigbrotr.toml`
/// stops it with exit 2 before a statement but the one of `host::starts` (docs/spec/security.md#secrets); then the
/// start, and one tick every 10 s until a signal. A clean stop writes the status row `stopped`: the operator stopped
/// maintain, so `RoleDown` does not judge it (docs/spec/flow.md#alerts).
pub(crate) fn role(global: &Global, out: &Out) -> u8 {
    let since = starts(Role::Maintain);
    let targets = match Targets::load(crate::env) {
        Ok(targets) => targets,
        Err(why) => {
            return Failure::config(
                "maintain does not start: an alert target file breaks a file rule".into(),
                why,
                vec!["bigbrotr config check".into()],
            )
            .print(out);
        }
    };
    let started = config::start(&global.config, config::Service::Maintain, None, out);
    let (start, mut signers) = match started {
        Ok(started) => started,
        Err(code) => return code,
    };
    let config::Start {
        config,
        keys,
        loaded,
        ..
    } = start;
    let secret = signers.nip85();
    // maintain reads `memory`, so the `else` never runs.
    let Some(keys) = keys else {
        return Failure::internal("a valid file gives no shares".into(), String::new()).print(out);
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(User::Admin, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    crate::metrics::serving(Served::Maintain, out, |handles| {
        let instance = instance(&config, crate::env(config::INSTANCE));
        let courier = match Courier::new(
            targets,
            instance,
            config.notify,
            notify::ANSWER_WITHIN,
            handles.alerts,
        ) {
            Ok(c) => c,
            Err(why) => {
                return Failure::internal(
                    "the TLS of the alert targets does not start".into(),
                    why,
                )
                .print(out);
            }
        };
        let given = (secret, courier, handles.lag, handles.store);
        match runtime.block_on(run(&config, keys, (&ch, &pg), given, (since, loaded))) {
            Ok(Stopped::Interrupt) => 130,
            Ok(Stopped::Term) => 0,
            Err(Ended::Store(e)) => Failure::store(&e).print(out),
            Err(Ended::Signals(e)) => {
                Failure::internal("a signal handler does not start".into(), e.to_string())
                    .print(out)
            }
        }
    })
}

/// Why a run ended by itself.
enum Ended {
    Store(Error),
    Signals(std::io::Error),
}

impl From<Error> for Ended {
    fn from(e: Error) -> Ended {
        Ended::Store(e)
    }
}

/// The run that started at `since` with the hash `loaded` (`config::Start`), on the engines at the URLs `ch` and `pg`,
/// to its clean stop.
async fn run(
    config: &config::Config,
    keys: config::FromKeys,
    (ch, pg): (&str, &str),
    (secret, courier, lag, metrics): (Option<Nip85Secret>, Courier, Lag, StoreMetrics),
    (since, loaded): (SystemTime, String),
) -> Result<Stopped, Ended> {
    // Before any step: a signal ends also a start that waits for an engine.
    let mut signals = Signals::new().map_err(Ended::Signals)?;
    let begun = async {
        let of = async |places| {
            let store = Store::connect(ch, pg).await?.with_metrics(&metrics);
            Ok::<_, Error>(store.with_places(places))
        };
        let store = of(Places::MAINTAIN_TICKS).await?;
        let store = store.with_disk(machine::disk_folder().as_deref()).await?;
        let own = of(Places::JOBS).await?.with_disk_of(&store);
        start(&store).await?;
        Ok::<_, Error>((store, own))
    };
    let (store, own) = tokio::select! {
        begun = begun => begun?,
        how = signals.next() => {
            tracing::info!(reason = how.signal(), "maintain stopped before its start ended");
            return Ok(how);
        }
    };
    let listed = match &config.relays {
        config::Relays::Discovered => None,
        config::Relays::Listed(urls) => Some(urls.iter().map(|u| u.as_str().to_owned()).collect()),
    };
    let boot_id = match repair::boot_id() {
        Ok(id) => Some(id),
        Err(e) => {
            tracing::warn!(error = %e, "this host gives no boot id: the repair check does not run");
            None
        }
    };
    let mut facts = Facts::default();
    facts.backup_url = facts.backup_url.filter(|v| !v.trim().is_empty());
    let checked = crate::for_store(config, &keys);
    let rank = ranking(config, &keys, secret, machine::cores());
    let mut m = Maintain {
        store: &store,
        coordination: Coordination::connect(pg).await?,
        keys,
        listed,
        target: facts
            .backup_url
            .as_deref()
            .map(|url| Address::parse(url).map_or("unknown", |a| a.kind())),
        disk_free_min: config.disk_free_min.of_store(),
        boot_id,
        sync: None,
        release: None,
        ends: None,
        since,
        config: loaded,
        clickhouse: None,
        guards: None,
        previous: Previous::default(),
        courier,
        loaded: false,
        stored: Vec::new(),
        undelivered: Vec::new(),
        hour: None,
        lock: None,
        locked_ms: 0,
        lock_wait: tick::LOCK_WAIT,
        answer_wait: ANSWER_WAIT,
        waits: false,
        silent_ms: None,
        chains: Default::default(),
        evaluated_ms: None,
        lag,
        engines: metrics.engines,
        unproven: Some(tick::NOT_READ.to_owned()),
        behind: None,
        jobs: Jobs::new(
            &jobs::TABLE,
            own,
            pg.to_owned(),
            checked,
            facts,
            Settings {
                keep: config.keep.clone(),
                arrivals: config.arrivals,
                quiet_hour: config.quiet_hour,
                rank,
                search: config.search.enabled.then(|| config.search.kinds.runs()),
            },
        ),
    };
    tracing::info!("maintain starts");
    let mut every = tokio::time::interval(TICK);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let how = loop {
        tokio::select! {
            how = signals.next() => break Ok(how),
            _ = every.tick() => {
                m.tick(SystemTime::now()).await;
                if let Some(e) = m.ends.take() {
                    break Err(Ended::Store(e));
                }
            }
        }
    };
    m.stop(SystemTime::now()).await;
    tracing::info!("maintain stopped");
    how
}

/// Whose ranking maintain computes, and with how much: the bound that `memory` gives it (docs/spec/config.md#shares),
/// and a quarter of `cores` on this machine of `machine` cores (docs/spec/config.md#cores). `secret` is there with
/// `[rank.publish]` on. `None`: no seeds.
fn ranking(
    config: &config::Config,
    keys: &config::FromKeys,
    secret: Option<Nip85Secret>,
    machine: u64,
) -> Option<View> {
    let seeds = config.rank.seeds.clone();
    (!seeds.is_empty()).then(|| View {
        seeds,
        publish: secret.map(|secret| Publishing {
            secret,
            relays: config.rank.publish.relays.clone(),
            controller: crate::key::identity_npub(crate::env),
            name: config.identity.name.clone(),
            kinds: config.kinds.policy().clone(),
        }),
        bound: keys.split.rank,
        threads: usize::try_from(config.cores.of(machine) / 4)
            .ok()
            .and_then(NonZeroUsize::new)
            .unwrap_or(NonZeroUsize::MIN),
        stop: Stop::RUN,
    })
}

/// The work before the first job: each `running` action of `prune_log` runs its next steps to `done`. An action that
/// still runs in another process is that process's to end, so maintain goes on.
pub(crate) async fn start(store: &Store) -> Result<(), Error> {
    match prune::finish_running(store).await {
        Ok(_) => Ok(()),
        Err(Error::PruneRunning { .. }) => {
            tracing::info!("a prune runs in another process: maintain leaves it to that process");
            Ok(())
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::seeds::Seeds;
    use crate::date::Date;

    // Property (docs/spec/config.md#cores): the ranking runs on a quarter of the key `cores`, at least one thread, on a
    // machine with many more cores too; with "auto" that is a quarter of the cores but one. Source of truth: the numbers
    // written here.
    #[test]
    fn the_ranking_keeps_to_the_cores() {
        let seed = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
        for (cores, machine, threads) in [
            ("16", 64, 4),
            ("4", 64, 1),
            ("1", 64, 1),
            ("\"auto\"", 29, 7),
            ("\"auto\"", 4, 1),
        ] {
            let text = format!(
                "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"16GB\"\ncores = {cores}\n\
                 [rank]\nseeds = [\"{seed}\"]\n"
            );
            let today = Date::parse_day("2027-05-12").unwrap();
            let checked = config::check_text(text, today, &Seeds::none());
            let (config, derived) = checked
                .valid
                .unwrap_or_else(|| panic!("{:?}", checked.errors));
            let view = ranking(&config, &derived, None, machine).unwrap();
            assert_eq!(view.threads.get(), threads, "{cores} of {machine}");
        }
    }
}
