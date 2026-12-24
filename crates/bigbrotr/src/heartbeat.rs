//! The status row of the census and of serve (`role_status`, docs/spec/data.md#postgresql): `running` at the start of a
//! run and at each 10 s tick, `stopped` at a clean stop. It has a task and PostgreSQL connections of its own: a long
//! round, a slow host or a held chain never makes the row stale, and a write that hangs holds up no round and no
//! answer. It goes on while the run pauses for a `migrate`: the role lives.

use std::time::{Duration, SystemTime};

use bigbrotr_store::Error;
use bigbrotr_store::applied::LOADED;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::governor::Clock;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};
use serde_json::{Map, Value};
use tokio::sync::oneshot;

/// The longest wait for one write. A write with no answer (a lost link, a stalled disk) is given up, and the next tick
/// writes again: one lost tick leaves the row 20 s old, under the 30 s of a stale role. A stop waits at most twice this
/// time: for the tick in flight, then for its own write.
pub(crate) const WRITE_WAIT: Duration = Duration::from_secs(5);

/// The row has two connections of its own, because PostgreSQL goes on with a write that its client gave up. PostgreSQL
/// ends a tick that waits for a lock (`limited`): no tick waits there beside `stopped`, which could then come before
/// it. `stopped` has no such limit: behind a tick whose commit stalls, it is written when the stall ends, also after
/// this process gave it up.
pub(crate) struct Heartbeat<F> {
    ticks: Coordination,
    last: Coordination,
    role: Role,
    since: SystemTime,
    loaded: String,
    fields: F,
    wait: Duration,
}

impl<F: Fn() -> Map<String, Value>> Heartbeat<F> {
    /// The heartbeat of the run of `role` that started at `since` with the hash `loaded` (`config::Start`), with the
    /// `fields` of each moment and `wait` as the longest wait for one write (`WRITE_WAIT`).
    pub(crate) async fn connect(
        postgres_url: &str,
        role: Role,
        since: SystemTime,
        loaded: String,
        fields: F,
        wait: Duration,
    ) -> Result<Heartbeat<F>, Error> {
        Ok(Heartbeat {
            ticks: Coordination::connect(&limited(postgres_url, wait / 5 * 4)).await?,
            last: Coordination::connect(postgres_url).await?,
            role,
            since,
            loaded,
            fields,
            wait,
        })
    }

    /// Writes the row at each tick of `ticks` until `stop`. A `stop` that is sent is a clean one: the row says
    /// `stopped` in the last write of the run, which goes out once the tick in flight has ended. A `stop` that is
    /// dropped is a run that failed: nothing more is written, and the row grows stale (`RoleDown`).
    pub(crate) async fn run(self, mut ticks: impl Clock, mut stop: oneshot::Receiver<()>) {
        loop {
            tokio::select! {
                biased;
                told = &mut stop => {
                    if told.is_ok() {
                        self.write(&self.last, SystemTime::now(), State::Stopped).await;
                    }
                    return;
                }
                Some(now) = ticks.tick() => self.write(&self.ticks, now, State::Running).await,
            }
        }
    }

    /// One write of the row. One that fails is said in the log: the next tick writes again.
    async fn write(&self, on: &Coordination, at: SystemTime, state: State) {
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
            Ok(Ok(())) => return,
            Ok(Err(e)) => e.to_string(),
            Err(_) => format!("no answer in {} s", self.wait.as_secs_f64()),
        };
        tracing::warn!(
            role = self.role.as_str(),
            state = state.as_str(),
            error = why,
            "the status row was not written"
        );
    }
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
