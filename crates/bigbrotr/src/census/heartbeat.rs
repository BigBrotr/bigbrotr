//! The status row of the census (`role_status`, docs/spec/data.md#postgresql): `running` at the start of a run and at
//! each 10 s tick, `stopped` at a clean stop. It has a task and a PostgreSQL connection of its own: a long round, a
//! slow host or a held chain never makes the row stale, and a write that hangs holds up no round. It goes on while the
//! run pauses for a `migrate`: the role lives.

use std::time::{Duration, SystemTime};

use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::governor::Clock;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};
use serde_json::{Map, Value};
use tokio::sync::{oneshot, watch};

/// The longest wait for one write. A write with no answer (a lost link, a lock on the table) is given up, and the next
/// tick writes on a new connection: one lost tick leaves the row 20 s old, under the 30 s of a stale role. PostgreSQL
/// can still take the write that was given up, as an older tick. A stop waits at most twice this time: for the tick in
/// flight, then for its own write.
pub(super) const WRITE_WAIT: Duration = Duration::from_secs(5);

pub(super) struct Heartbeat {
    /// For this row alone: the dialer waits on another one.
    pub(super) coordination: Coordination,
    /// The start of the run.
    pub(super) since: SystemTime,
    /// The counts that the run read last (`cycle::Held::fields`).
    pub(super) fields: watch::Receiver<Map<String, Value>>,
    /// The longest wait for one write (`WRITE_WAIT`).
    pub(super) wait: Duration,
}

impl Heartbeat {
    /// Writes the row at each tick of `ticks` until `stop`. A `stop` that is sent is a clean one: the row says
    /// `stopped` in the last write of the run, which goes out once the tick in flight has ended. A `stop` that is
    /// dropped is a run that failed: nothing more is written, and the row grows stale (`RoleDown`).
    pub(super) async fn run(self, mut ticks: impl Clock, mut stop: oneshot::Receiver<()>) {
        loop {
            tokio::select! {
                biased;
                told = &mut stop => {
                    if told.is_ok() {
                        self.write(SystemTime::now(), State::Stopped).await;
                    }
                    return;
                }
                Some(now) = ticks.tick() => self.write(now, State::Running).await,
            }
        }
    }

    /// One write of the row. One that fails is said in the log: the next tick writes again.
    async fn write(&self, at: SystemTime, state: State) {
        let row = RoleStatus {
            role: Role::Census,
            at,
            state,
            since: self.since,
            fields: self.fields.borrow().clone(),
        };
        let why = match tokio::time::timeout(self.wait, self.coordination.upsert_role_status(&row))
            .await
        {
            Ok(Ok(())) => return,
            Ok(Err(e)) => e.to_string(),
            Err(_) => format!("no answer in {} s", self.wait.as_secs_f64()),
        };
        tracing::warn!(
            state = state.as_str(),
            error = why,
            "the status row of the census was not written"
        );
    }
}

#[cfg(test)]
mod tests;
