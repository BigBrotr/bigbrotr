//! The 10 s tick of maintain (docs/spec/code.md#roles): the schema lock and a `migrate` that announces itself, the
//! repair check after an unclean stop (docs/spec/data.md#unclean-stop, steps 1 and 2), the release of the epoch numbers
//! of the writers that have stopped (docs/spec/flow.md#epoch-number, rule 3), the alert rules and where they go
//! (docs/spec/flow.md#alerts), the engine refusal of `disk_free_min` (docs/spec/flow.md#disk), and the status row of
//! maintain. Each step that fails is logged and tried again at the next tick: one failed read never stops the
//! others. The clock is the caller's, so a test drives the tick over any span of time.

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::disk::{self, DiskFreeMin};
use bigbrotr_store::migrations::{self, SchemaLock};
use bigbrotr_store::ops::repair;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};

use crate::alerts::notify::{Courier, Sent};
use crate::alerts::{self, Backup, Beside, Evaluation, Previous};
use crate::config::Derived;
use crate::date::unix_ms;

/// The name of maintain on the connection of its schema lock.
const ROLE: &str = "maintain";
/// The longest wait for the schema lock in a tick: a `migrate` that applies holds it, and the tick never waits for it.
pub(crate) const LOCK_WAIT: Duration = Duration::from_secs(1);

/// What maintain keeps from one tick to the next.
pub(crate) struct Maintain<'a> {
    pub(crate) store: &'a Store,
    pub(crate) coordination: Coordination,
    pub(crate) derived: Derived,
    /// The canonical URLs of an explicit `[collect] relays` list; `None` without one.
    pub(crate) listed: Option<BTreeSet<String>>,
    /// A backup target is set: the backup rules exist.
    pub(crate) target: bool,
    pub(crate) disk_free_min: DiskFreeMin,
    /// The boot id of the host; `None` when this host gives none, so the repair check does not run.
    pub(crate) boot_id: Option<String>,
    pub(crate) since: SystemTime,
    pub(crate) previous: Previous,
    pub(crate) courier: Courier,
    /// The shared schema lock; `None` while a `migrate` is announced, or before the first tick took it.
    pub(crate) lock: Option<SchemaLock>,
    /// The longest wait for the lock in one tick (`LOCK_WAIT`).
    pub(crate) lock_wait: Duration,
}

impl Maintain<'_> {
    /// The tick at `now`. The status row of maintain goes first: the rules then read its heartbeat of this tick, never
    /// the row of a run before a restart.
    pub(crate) async fn tick(&mut self, now: SystemTime) {
        let now_ms = unix_ms(now);
        self.status(now, State::Running).await;
        self.schema().await;
        if let Some(boot_id) = &self.boot_id {
            match repair::run(self.store, boot_id, now).await {
                Ok(c) if c.marked > 0 || !c.queued.is_empty() => {
                    tracing::info!(marked = c.marked, queued = ?c.queued, "repair after an unclean stop");
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "the repair check did not run; the next tick runs it")
                }
            }
        }
        match self.store.free_stopped_writers(now).await {
            Ok(writers) => {
                for (writer, freed) in writers {
                    match freed {
                        Ok(numbers) => {
                            tracing::info!(%writer, numbers, "open epoch numbers of a stopped writer released");
                        }
                        Err(e) => {
                            tracing::warn!(%writer, error = %e, "the open epoch numbers of a writer were not released; the next tick tries again");
                        }
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "the writers of the open epoch numbers were not read; the next tick reads them")
            }
        }
        let evaluation = match self.evaluate(now_ms).await {
            Ok(e) => Some(e),
            Err(why) => {
                tracing::warn!(error = %why, "the alert rules were not evaluated; the next tick evaluates them");
                None
            }
        };
        let answers = match &evaluation {
            Some(e) => {
                for c in &e.changes {
                    let state = if c.row.resolved_at.is_some() {
                        "resolved"
                    } else {
                        "firing"
                    };
                    // No value names a relay but by its id (`alerts::RULES`), so the line holds no relay byte
                    // (docs/spec/security.md#logs).
                    tracing::warn!(
                        alert = c.rule.name,
                        state,
                        value = c.row.value.as_deref().unwrap_or_default(),
                        "alert"
                    );
                }
                self.previous = e.next.clone();
                self.courier.tick(Some((&e.changes, &e.verdict)), now_ms)
            }
            None => self.courier.tick(None, now_ms),
        };
        for a in &answers {
            if let Sent::Notify { doc, change_ms, .. } = &a.sent {
                self.previous
                    .delivered(&doc.alert, *change_ms, a.at_ms, a.error.clone());
            }
        }
        match disk::apply_engine_setting(self.store, self.disk_free_min).await {
            Ok(tables) if !tables.is_empty() => {
                tracing::info!(?tables, "engine refusal of disk_free_min written")
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(error = %e, "the engine refusal was not written; the next tick writes it")
            }
        }
    }

    /// Holds the shared schema lock while no `migrate` is announced: on an announcement it lets go at once, and
    /// takes the lock again only once the row is gone (docs/spec/deploy.md#upgrade).
    async fn schema(&mut self) {
        if let Some(lock) = &self.lock {
            match lock.announced().await {
                Ok(None) => return,
                Ok(Some(_)) => {
                    tracing::info!("a migrate is announced: maintain lets go of the schema lock")
                }
                Err(e) => {
                    tracing::warn!(error = %e, "the schema lock may be lost; the next tick takes it")
                }
            }
            if let Some(lock) = self.lock.take()
                && let Err(e) = lock.release().await
            {
                tracing::warn!(error = %e, "the schema lock ended with its connection");
            }
            return;
        }
        match migrations::announcement(self.store).await {
            Ok(None) => {}
            Ok(Some(_)) => return,
            Err(e) => {
                tracing::warn!(error = %e, "the announcement of migrate was not read");
                return;
            }
        }
        match tokio::time::timeout(self.lock_wait, SchemaLock::shared(self.store, ROLE)).await {
            Ok(Ok(lock)) => self.lock = lock,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "the schema lock was not taken; the next tick takes it")
            }
            // A migrate applies: the next tick tries again.
            Err(_) => {}
        }
    }

    /// The rules on the rows at `now_ms`.
    async fn evaluate(&mut self, now_ms: i64) -> Result<Evaluation, String> {
        let rows = crate::status::read(&mut self.coordination)
            .await
            .map_err(|e| e.to_string())?;
        let relays = self
            .coordination
            .relay_statuses()
            .await
            .map_err(|e| e.to_string())?;
        let listed = match &self.listed {
            None => Vec::new(),
            Some(urls) => self
                .store
                .census_relays()
                .await
                .map_err(|e| e.to_string())?
                .relays
                .into_iter()
                .filter(|r| urls.contains(r.url.as_str()))
                .map(|r| (r.id.0, r.health))
                .collect(),
        };
        // The backup facts and the growth wait for the doors of #2042; the broken parts and the scrub result are read
        // with the rest of #558 and #625 (their doors are in `ops`). Until then no rule holds on them.
        let beside = Beside {
            backup: self.target.then(Backup::default),
            listed,
            ..Beside::default()
        };
        let inputs = alerts::inputs(&rows, &relays, &self.derived, &beside, now_ms)
            .map_err(|u| format!("{u:?}"))?;
        Ok(alerts::evaluate(&inputs, &self.previous, now_ms))
    }

    /// The status row of maintain at `now`: its heartbeat. A write that fails is written at the next tick.
    pub(crate) async fn status(&self, now: SystemTime, state: State) {
        let mut fields = serde_json::Map::new();
        fields.insert("next".into(), serde_json::Value::Array(Vec::new()));
        let row = RoleStatus {
            role: Role::Maintain,
            at: now,
            state,
            since: self.since,
            fields,
        };
        if let Err(e) = self.coordination.upsert_role_status(&row).await {
            tracing::warn!(error = %e, "the status row of maintain was not written; the next tick writes it");
        }
    }
}

#[cfg(test)]
mod tests;
