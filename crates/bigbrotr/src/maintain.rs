//! The role `maintain` (docs/spec/cli.md#maintain). At its start, before its first tick, it finishes each prune or
//! keep action that stopped in the middle (docs/spec/data.md#prune-restart); then it runs its 10 s tick (`tick`), which
//! starts its jobs (`jobs`).

mod jobs;
mod tick;

use std::time::{Duration, SystemTime};

use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::backup::target::Address;
use bigbrotr_store::ops::{Checked, Facts, prune, repair};
use bigbrotr_store::{Error, Store};

use crate::alerts::Previous;
use crate::alerts::notify::{self, Courier, Targets};
use crate::cli::{Failure, Global, Out};
use crate::collect::{Signals, Stopped};
use crate::config;
use jobs::Jobs;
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
/// stops it with exit 2 before any engine is asked (docs/spec/security.md#secrets); then the start, and one tick
/// every 10 s until a signal. A clean stop writes the status row `stopped`: the operator stopped maintain, so
/// `RoleDown` does not judge it (docs/spec/flow.md#alerts).
pub(crate) fn role(global: &Global, out: &Out) -> u8 {
    let env = |name: &str| std::env::var(name).ok();
    let targets = match Targets::load(env) {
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
    let seeds = config::seeds::Seeds::load();
    let config::Start { config, derived } =
        match config::start(&global.config, config::Service::Maintain, seeds, out) {
            Ok(start) => start,
            Err(code) => return code,
        };
    // maintain reads `relays` and `memory`, so the `else` never runs.
    let Some(derived) = derived else {
        return Failure::internal("a valid file gives no shares".into(), String::new()).print(out);
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let instance = instance(&config, env("BIGBROTR_INSTANCE"));
    let courier = match Courier::new(targets, instance, notify::ANSWER_WITHIN) {
        Ok(c) => c,
        Err(why) => {
            return Failure::internal("the TLS of the alert targets does not start".into(), why)
                .print(out);
        }
    };
    let started = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        let coordination = Coordination::connect(&pg).await?;
        start(&store).await?;
        Ok::<_, Error>((store, coordination, Store::connect(&ch, &pg).await?))
    });
    let (store, coordination, own) = match started {
        Ok(s) => s,
        Err(e) => return out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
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
    let checked = Checked {
        path: global.config.clone(),
        disk_free_min: config.disk_free_min.of_store(),
        clickhouse_share: derived.split.clickhouse,
    };
    let mut m = Maintain {
        store: &store,
        coordination,
        derived,
        listed,
        target: facts
            .backup_url
            .as_deref()
            .map(|url| Address::parse(url).map_or("unknown", |a| a.kind())),
        disk_free_min: config.disk_free_min.of_store(),
        boot_id,
        since: SystemTime::now(),
        previous: Previous::default(),
        courier,
        loaded: false,
        undelivered: Vec::new(),
        disk_day: None,
        lock: None,
        locked_ms: 0,
        lock_wait: tick::LOCK_WAIT,
        jobs: Jobs::new(&jobs::TABLE, own, pg.clone(), checked, facts),
    };
    runtime.block_on(async {
        let mut signals = match Signals::new() {
            Ok(s) => s,
            Err(e) => {
                return Failure::internal("a signal handler does not start".into(), e.to_string())
                    .print(out);
            }
        };
        tracing::info!("maintain starts");
        let mut every = tokio::time::interval(TICK);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let how = loop {
            tokio::select! {
                how = signals.next() => break how,
                _ = every.tick() => {
                    m.tick(SystemTime::now()).await;
                }
            }
        };
        m.stop(SystemTime::now()).await;
        tracing::info!("maintain stopped");
        match how {
            Stopped::Interrupt => 130,
            Stopped::Term => 0,
        }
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
