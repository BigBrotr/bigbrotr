//! The role `maintain` (docs/spec/cli.md#maintain). At its start, before its first tick, it finishes each prune or
//! keep action that stopped in the middle (docs/spec/data.md#prune-restart); then it runs its 10 s tick (`tick`).

mod tick;

use std::time::{Duration, SystemTime};

use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::{prune, repair};
use bigbrotr_store::pg::rows::role_status::State;
use bigbrotr_store::{Error, Store};

use crate::alerts::Previous;
use crate::alerts::notify::{self, Courier, Targets};
use crate::cli::{Failure, Global, Out};
use crate::collect::{Signals, Stopped};
use crate::{config, date};
use tick::Maintain;

/// The tick of maintain, as the tick of every role (docs/spec/code.md#roles).
const TICK: Duration = Duration::from_secs(10);

/// The role: the targets of the alerts and the configuration first, so a broken secret file or `bigbrotr.toml`
/// stops it with exit 2 before any engine is asked (docs/spec/security.md#secrets); then the start, and one tick
/// every 10 s until a signal. A clean stop writes the status row `stopped`: the operator stopped maintain, so
/// `RoleDown` does not judge it (docs/spec/flow.md#alerts).
pub(crate) fn role(global: &Global, out: &Out) -> u8 {
    let env = |name: &str| std::env::var(name).ok();
    if let Err(why) = Targets::load(env) {
        return Failure::config(
            "maintain does not start: an alert target file breaks a file rule".into(),
            why,
            vec!["bigbrotr config check".into()],
        )
        .print(out);
    }
    let checked = config::check(
        &global.config,
        date::Date::today(),
        config::seeds::Seeds::load(),
    );
    let Some((config, derived)) = checked.valid.or(checked.unbuilt) else {
        return Failure::config(
            format!(
                "{} has an error, so maintain does not start",
                global.config.display()
            ),
            checked
                .errors
                .first()
                .map_or_else(String::new, |f| f.message.clone()),
            vec![format!(
                "bigbrotr config check -c {}",
                global.config.display()
            )],
        )
        .print(out);
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    // `init` writes the name of the install folder; a hand-made `.env` without it still names the installation.
    let instance = config
        .identity
        .name
        .clone()
        .or_else(|| env("BIGBROTR_INSTANCE").filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "bigbrotr".to_owned());
    // The switch of the posts: maintain reads both target files under the file rules above, so a broken file stops it
    // with exit 2, but it posts nothing to them until it keeps the alert state in `alert_state` (#2042). With the
    // state in memory only, a restart loses a `resolved` post, posts a `firing` again with a new `since`, and a
    // maintain in a crash loop would feed the heartbeat. The tests drive the courier with targets.
    let courier = match Courier::new(Targets::default(), instance, notify::ANSWER_WITHIN) {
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
        Ok::<_, Error>((store, coordination))
    });
    let (store, coordination) = match started {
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
    let mut m = Maintain {
        store: &store,
        coordination,
        derived,
        listed,
        target: env("BIGBROTR_BACKUP_URL").is_some_and(|v| !v.trim().is_empty()),
        disk_free_min: config.disk_free_min.of_store(),
        boot_id,
        since: SystemTime::now(),
        previous: Previous::default(),
        courier,
        lock: None,
        lock_wait: tick::LOCK_WAIT,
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
        m.status(SystemTime::now(), State::Stopped).await;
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
