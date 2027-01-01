//! The status row of the census and of serve (`role_status`, docs/spec/data.md#postgresql): `running` at the start of a
//! run and at each 10 s tick, `stopped` at a clean stop. It has a task and PostgreSQL connections of its own: a long
//! round, a slow host or a held chain never makes the row stale, and a write that hangs holds up no round and no
//! answer. It goes on while the run pauses for a `migrate`: the role lives. Each tick is also the look of the role at
//! its engines (`LastLook`), whose answer is `/readyz`.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_core::clock;
use bigbrotr_store::applied::LOADED;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::engines::LastLook;
use bigbrotr_store::governor::Clock;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};
use bigbrotr_store::{Error, Store};
use serde_json::{Map, Value};
use tokio::sync::oneshot;

/// The longest wait for the answer of an engine (start value): one that is held and not stopped takes the connection and
/// never answers. A write with none (a lost link, a stalled disk) is given up, and the next tick writes again: one lost
/// tick leaves the row 20 s old, under the 30 s of a stale role. A stop waits at most twice this time: for the tick in
/// flight, then for its own write.
pub(crate) const ANSWER_WAIT: Duration = Duration::from_secs(5);

/// The row has two connections of its own, because PostgreSQL goes on with a write that its client gave up. PostgreSQL
/// ends a tick that waits for a lock (`limited`): no tick waits there beside `stopped`, which could then come before
/// it. `stopped` has no such limit: behind a tick whose commit stalls, it is written when the stall ends, also after
/// this process gave it up.
pub(crate) struct Heartbeat<F> {
    ticks: Coordination,
    last: Coordination,
    /// Its ClickHouse is asked at each tick.
    asked: Arc<Store>,
    role: Role,
    since: SystemTime,
    loaded: String,
    fields: F,
    wait: Duration,
}

impl<F: Fn() -> Map<String, Value>> Heartbeat<F> {
    /// The heartbeat of the run of `role` that started at `since` with the hash `loaded` (`settings::Start`), with the
    /// `fields` of each moment and `wait` as the longest wait for one answer (`ANSWER_WAIT`).
    pub(crate) async fn connect(
        postgres_url: &str,
        asked: Arc<Store>,
        (role, since, loaded): (Role, SystemTime, String),
        fields: F,
        wait: Duration,
    ) -> Result<Heartbeat<F>, Error> {
        Ok(Heartbeat {
            ticks: Coordination::connect(&limited(postgres_url, wait / 5 * 4)).await?,
            last: Coordination::connect(postgres_url).await?,
            asked,
            role,
            since,
            loaded,
            fields,
            wait,
        })
    }

    /// Writes the row and asks ClickHouse at each tick of `ticks` until `stop`. A `stop` that is sent is a clean one: the row says
    /// `stopped` in the last write of the run, which goes out once the tick in flight has ended. A `stop` that is
    /// dropped is a run that failed: nothing more is written, and the row grows stale (`RoleDown`).
    pub(crate) async fn run(
        self,
        mut ticks: impl Clock,
        engines: LastLook,
        mut stop: oneshot::Receiver<()>,
    ) {
        loop {
            tokio::select! {
                biased;
                told = &mut stop => {
                    if told.is_ok() {
                        let _ = self.write(&self.last, clock::now(), State::Stopped).await;
                    }
                    return;
                }
                Some(now) = ticks.tick() => {
                    let written = self.write(&self.ticks, now, State::Running);
                    let (written, answered) = tokio::join!(written, self.ask());
                    engines.looked(answered.and(written));
                }
            }
        }
    }

    async fn ask(&self) -> Result<(), String> {
        match tokio::time::timeout(self.wait, self.asked.clickhouse_answers()).await {
            Ok(answer) => answer.map_err(|e| e.line()),
            Err(_) => Err(silent("ClickHouse", self.wait)),
        }
    }

    /// One write of the row. One that fails is said in the log too: the next tick writes again.
    async fn write(&self, on: &Coordination, at: SystemTime, state: State) -> Result<(), String> {
        let mut fields = (self.fields)();
        fields.insert(LOADED.into(), self.loaded.clone().into());
        let row = RoleStatus {
            role: self.role,
            at,
            state,
            since: self.since,
            fields,
        };
        let why = match tokio::time::timeout(self.wait, on.upsert_role_status(&row)).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(e)) => e.line(),
            Err(_) => silent("PostgreSQL", self.wait),
        };
        tracing::warn!(
            role = self.role.as_str(),
            state = state.as_str(),
            error = %why,
            "the status row was not written"
        );
        Err(why)
    }
}

/// Why a look got nothing from `engine`.
pub(crate) fn silent(engine: &str, wait: Duration) -> String {
    format!("{engine} did not answer in {} s", wait.as_secs_f64())
}

/// `url` with the `statement_timeout` of PostgreSQL at `limit`, in place of the `options` that the URL may have. The
/// user and the password end at the first `@`: a `?` in them starts no parameter.
fn limited(url: &str, limit: Duration) -> String {
    let after = url.split_once('@').map_or(url, |(_, rest)| rest);
    let sep = if after.contains('?') { '&' } else { '?' };
    format!(
        "{url}{sep}options=-c%20statement_timeout%3D{}",
        limit.as_millis()
    )
}

#[cfg(test)]
mod tests;
