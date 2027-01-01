//! The role `maintain`: a tick of 10 s that watches (`tick`), and beside it one worker with the list of all that can wait
//! (`worker`).

pub(crate) mod lag;
mod line;
mod search;
mod status_1;
mod tick;
mod worker;

use std::num::NonZeroUsize;
use std::time::SystemTime;

use bigbrotr_core::clock;
use bigbrotr_core::rank::Stop;
use bigbrotr_core::service::Service;
use bigbrotr_core::sign::Nip85Secret;
use bigbrotr_jobs::graph::View;
use bigbrotr_jobs::nip85::Publishing;
use bigbrotr_store::client::Places;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::metrics::StoreMetrics;
use bigbrotr_store::ops::repair;
use bigbrotr_store::pg::rows::role_status::Role;
use bigbrotr_store::save::{self, Address};
use bigbrotr_store::{Error, Store};

use crate::alerts::Previous;
use crate::alerts::notify::{self, Courier, Targets};
use crate::cli::{Failure, Global, Out, Role as Served};
use crate::heartbeat::ANSWER_WAIT;
use crate::host::{Signals, Stopped, starts, tick};
use crate::login::User;
use crate::machine;
use crate::settings::fit::Fit;
use crate::settings::value::Relays;
use crate::settings::{self, Settings as Values};
use lag::Lag;
use tick::Maintain;
use worker::{LIST, Settings, Work};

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
                vec!["bigbrotr doctor".into()],
            )
            .print(out);
        }
    };
    let started = settings::start(&global.running(), Service::Maintain, out);
    let (start, mut signers) = match started {
        Ok(started) => started,
        Err(code) => return code,
    };
    let settings::Start {
        settings: config,
        fit,
        loaded,
    } = start;
    let secret = signers.nip85();
    let ((ch, pg), runtime) = match crate::engines_and_runtime(User::Admin, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    crate::metrics::serving(Served::Maintain, out, |handles| {
        let courier = match Courier::new(
            targets,
            config.instance(),
            config.alerts.notify,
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
        match runtime.block_on(run(&config, &fit, (&ch, &pg), given, (since, loaded))) {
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

/// The run that started at `since` with the hash `loaded` (`settings::Start`), on the engines at the URLs `ch` and `pg`,
/// to its clean stop.
async fn run(
    config: &Values,
    fit: &Fit,
    (ch, pg): (&str, &str),
    (secret, courier, lag, metrics): (Option<Nip85Secret>, Courier, Lag, StoreMetrics),
    (since, loaded): (SystemTime, String),
) -> Result<Stopped, Ended> {
    // Before any step: a signal ends also a start that waits for an engine.
    let mut signals = Signals::new().map_err(Ended::Signals)?;
    let begun = async {
        let of = async |places| {
            let store = Store::connect(ch, pg).await?.with_clickhouse().await?;
            let store = store.with_metrics(&metrics);
            Ok::<_, Error>(store.with_places(places))
        };
        let store = of(Places::MAINTAIN_TICKS).await?;
        let store = store.with_disk(machine::disk_folder().as_deref()).await?;
        let own = of(Places::JOBS).await?.with_disk_of(&store);
        Ok::<_, Error>((store, own))
    };
    let (store, own) = tokio::select! {
        begun = begun => begun?,
        how = signals.next() => {
            tracing::info!(reason = how.signal(), "maintain stopped before its start ended");
            return Ok(how);
        }
    };
    let listed = match &config.collect.relays {
        Relays::Discovered => None,
        Relays::Listed(urls) => Some(urls.iter().map(|u| u.as_str().to_owned()).collect()),
    };
    let boot_id = match repair::boot_id() {
        Ok(id) => Some(id),
        Err(e) => {
            tracing::warn!(error = %e, "this host gives no boot id: the repair check does not run");
            None
        }
    };
    let url = save::url();
    let target = match save::target(machine::disk_folder().as_deref()) {
        Ok(target) => target,
        Err(e) => {
            // A target that cannot be used stops no role: `BackupLate` says that nothing is saved.
            tracing::error!(error = %e, "nothing is saved: the target of the backups cannot be used");
            None
        }
    };
    let checked = crate::for_store(config, fit);
    let rank = ranking(config, fit, secret, machine::cores());
    let mut m = Maintain {
        store: &store,
        coordination: Coordination::connect(pg).await?,
        limits: config.limits(fit),
        listed,
        target: url.map(|url| Address::parse(&url).map_or("unknown", |a| a.kind())),
        disk_free_min: config.machine.disk_free,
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
        work: Work::new(
            &LIST,
            own,
            pg.to_owned(),
            checked,
            Settings {
                keep: config.keep.rule(),
                target,
                arrivals: config.serve.arrivals.0,
                quiet_hour: config.machine.quiet_hour,
                rank,
                search: config.search.kinds.runs(),
            },
        ),
    };
    tracing::info!("maintain starts");
    let mut every = tokio::time::interval(tick());
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let how = loop {
        tokio::select! {
            how = signals.next() => break Ok(how),
            _ = every.tick() => {
                m.tick(clock::now()).await;
                if let Some(e) = m.ends.take() {
                    break Err(Ended::Store(e));
                }
            }
        }
    };
    m.stop(clock::now()).await;
    tracing::info!("maintain stopped");
    how
}

/// Whose ranking maintain computes, and with how much: the bound that `memory` gives it,
/// and a quarter of `cores` on this machine of `machine` cores. `secret` is there with
/// `publish` in `[rank]` on. `None`: no seeds.
fn ranking(config: &Values, fit: &Fit, secret: Option<Nip85Secret>, machine: u64) -> Option<View> {
    let seeds = config.rank.seeds.clone();
    (!seeds.is_empty()).then(|| View {
        seeds,
        publish: secret.map(|secret| Publishing {
            secret,
            relays: config.rank.publish_to.clone(),
            controller: crate::key::identity_npub(crate::env),
            name: config.identity.name.0.clone(),
            kinds: config.policy(),
        }),
        bound: fit.split.rank,
        threads: usize::try_from(settings::fit::cores(config, machine) / 4)
            .ok()
            .and_then(NonZeroUsize::new)
            .unwrap_or(NonZeroUsize::MIN),
        stop: Stop::RUN,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::File;

    /// The ranking runs on a quarter of `cores`, and on one thread at least.
    #[test]
    fn the_ranking_keeps_to_the_cores() {
        let seed = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
        for (cores, machine, threads) in [
            ("16", 64, 4),
            ("1", 64, 1),
            ("\"auto\"", 29, 7),
            ("\"auto\"", 4, 1),
        ] {
            let text = format!(
                "[machine]\nmemory = \"16GB\"\ncores = {cores}\n[rank]\nseeds = [\"{seed}\"]\n"
            );
            let config = File::parse(std::path::Path::new("x"), text)
                .sound()
                .unwrap();
            let fit = config.fit().unwrap();
            let view = ranking(&config, &fit, None, machine).unwrap();
            assert_eq!(view.threads.get(), threads, "{cores} of {machine}");
        }
    }
}
