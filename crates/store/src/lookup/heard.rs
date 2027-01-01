//! Since when collect hears a relay now, and whether with a login. The start of the newest live reading alone does not say
//! it: one that ended has a start too, and one that a kill cut stays `open` for good. So it counts only while the socket is
//! connected, the reading is open, and the collect that runs now began it.

use serde_json::Value;

use crate::applied::STALE_MS;
use crate::pg::Again;
use crate::pg::rows::governor;
use crate::pg::rows::relay_status::Socket;
use crate::{Error, Store};

/// The run of collect that wrote the `governor` row.
#[derive(Clone, Copy, Debug)]
struct Run {
    /// Its last tick.
    at_ms: i64,
    since_ms: i64,
    is_stopped: bool,
}

impl Run {
    /// From the part of collect in `stages`. A start writes `started_ms` there before its first tick.
    fn of(stages: &Value) -> Option<Run> {
        let part = &stages["collect"];
        let (at_ms, since_ms) = (part["at_ms"].as_i64()?, part["since_ms"].as_i64()?);
        let started_ms = part["started_ms"].as_i64();
        Some(Run {
            at_ms: started_ms.unwrap_or(at_ms),
            since_ms: started_ms.unwrap_or(since_ms),
            is_stopped: part["stopped"] == true,
        })
    }

    fn ticks(self, now_ms: i64) -> bool {
        !self.is_stopped && now_ms - self.at_ms <= STALE_MS
    }
}

/// The newest live reading of a relay, or of its addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveReading {
    pub started_ms: i64,
    /// No end of it was seen.
    pub is_open: bool,
    pub with_auth: bool,
}

impl LiveReading {
    /// The newest one among rows of `readings`, as a column: a tuple for `LiveReading::of`.
    pub const NEWEST: &str = "(toUnixTimestamp64Milli(maxIf(started_at, looks_at = 'live')), \
        toBool(argMaxIf(outcome, started_at, looks_at = 'live') = 'open'), \
        argMaxIf(with_auth, started_at, looks_at = 'live'))";

    /// `None`: no row was of a live reading.
    pub fn of((started_ms, is_open, with_auth): (i64, bool, bool)) -> Option<LiveReading> {
        (started_ms > 0).then_some(LiveReading {
            started_ms,
            is_open,
            with_auth,
        })
    }
}

/// The live reading by which collect hears a relay at `now_ms`: `newest` or none. `None`: nothing says that it hears it.
pub async fn heard(
    store: &Store,
    socket: Option<Socket>,
    newest: Option<LiveReading>,
    now_ms: i64,
) -> Result<Option<LiveReading>, Error> {
    // On the heap: a page waits for it beside its other reads.
    let governor = Box::pin(store.postgres_run(Again::Always, governor::read)).await?;
    let run = governor.and_then(|governor| Run::of(&governor.stages));
    Ok(goes_on(socket, newest, run, now_ms))
}

fn goes_on(
    socket: Option<Socket>,
    newest: Option<LiveReading>,
    run: Option<Run>,
    now_ms: i64,
) -> Option<LiveReading> {
    let run = run.filter(|run| run.ticks(now_ms))?;
    newest.filter(|live| {
        socket == Some(Socket::Connected) && live.is_open && live.started_ms >= run.since_ms
    })
}

#[cfg(test)]
mod tests;
