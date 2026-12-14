//! The admission stage (docs/spec/code.md#interfaces, `admit::stage`): the reports of the actors become the rows of
//! the chain, and the stage sets W, the receive time up to which it has sent every row that the actors read.
//!
//! v0.1 has no dedupe map and keeps every kind at `full`: each copy brings its body, and the engine merges a repeated
//! body by its key (docs/spec/collect.md#verification). The filters and the dedupe map come with v0.2.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::session::Status;
use bigbrotr_core::{Access, Method, RelayId};
use bigbrotr_net::actor::{Report, SessionEnd, SessionOpen};
use bigbrotr_store::chain::Item;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::writer::{SessionMethod, SessionRow};
use tokio::sync::{mpsc, oneshot};
use tokio::time::MissedTickBehavior;

/// How often the stage tries to move W.
const WATERMARK_EVERY: Duration = Duration::from_millis(500);
/// W stays this far behind the instant at which no report waits: an actor stamps a frame, admits it (one parse, one
/// id, one signature check, well under this) and sends the copy. So a copy that is not on the channel yet has a
/// receive time after W.
const GRACE_MS: i64 = 1_000;

/// The chain has ended: only a panic ends it before the rows do.
struct Closed;

/// Runs until every actor has ended. `own` keeps the report channel open until `stopping` fires: the stage reads the
/// channel's room through it. Then the stage drains the channel, sets W to the end of the last session, and closes
/// the rows of the chain, which commits the last epoch.
pub(super) async fn stage(
    mut reports: mpsc::Receiver<Report>,
    own: mpsc::Sender<Report>,
    tls: HashMap<RelayId, bool>,
    items: mpsc::Sender<Item>,
    mut stopping: oneshot::Receiver<()>,
) {
    let mut s = Stage {
        items,
        tls,
        w_ms: 0,
        held: Vec::new(),
        last_end_ms: 0,
    };
    let mut own = Some(own);
    let mut tick = tokio::time::interval(WATERMARK_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        let done = tokio::select! {
            // The reports first: the other branches run only while no report waits.
            biased;
            report = reports.recv() => match report {
                Some(r) => s.report(r).await,
                None => break,
            },
            _ = &mut stopping, if own.is_some() => {
                own = None;
                Ok(())
            }
            _ = tick.tick(), if own.is_some() => match &own {
                // No report waits and no actor holds a place on the channel: every copy read before the grace is sent.
                Some(tx) if tx.capacity() == tx.max_capacity() => s.advance(now_ms() - GRACE_MS).await,
                _ => Ok(()),
            },
        };
        if done.is_err() {
            return;
        }
    }
    // Every actor has ended, and with it every session: each row it read is above, so W is the end of the last
    // session, and every session closes at W or before (docs/spec/collect.md#live, "Clean stop of collect").
    let last = s.last_end_ms;
    let _ = s.advance(last).await;
}

struct Stage {
    items: mpsc::Sender<Item>,
    /// `wss` relays: a session on one ran over a verified chain (the dial refuses any other).
    tls: HashMap<RelayId, bool>,
    w_ms: i64,
    /// Final rows that end after W: a closed session never claims time that W does not cover.
    held: Vec<SessionRow>,
    last_end_ms: i64,
}

impl Stage {
    async fn report(&mut self, r: Report) -> Result<(), Closed> {
        match r {
            // The permit returns its bytes once the chain has the copy.
            Report::Copy { copy, permit } => {
                let sent = self.send(Item::Copy(copy, Seen::New)).await;
                drop(permit);
                sent
            }
            // No actor sends these before history exists.
            Report::Need { .. }
            | Report::Have { .. }
            | Report::Refused { .. }
            | Report::Checkpoint { .. } => Ok(()),
            Report::SessionOpen(o) => match self.open_row(o) {
                Some(row) => self.send(Item::Session(row)).await,
                None => Ok(()),
            },
            Report::SessionEnd(e) => {
                self.last_end_ms = self.last_end_ms.max(e.ended_ms);
                let Some(row) = self.final_row(e) else {
                    return Ok(());
                };
                if row.ended_ms <= self.w_ms {
                    self.send(Item::Session(row)).await
                } else {
                    self.held.push(row);
                    Ok(())
                }
            }
        }
    }

    /// Moves W forward to `w_ms`, then sends the final rows that it now covers. The chain puts W in the epoch it
    /// seals next, so a final row never goes out in an epoch whose W is before its end.
    async fn advance(&mut self, w_ms: i64) -> Result<(), Closed> {
        if w_ms <= self.w_ms {
            return Ok(());
        }
        self.w_ms = w_ms;
        self.send(Item::Watermark(w_ms)).await?;
        let (ready, held): (Vec<_>, Vec<_>) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(|row| row.ended_ms <= w_ms);
        self.held = held;
        for row in ready {
            self.send(Item::Session(row)).await?;
        }
        Ok(())
    }

    async fn send(&self, item: Item) -> Result<(), Closed> {
        self.items.send(item).await.map_err(|_| Closed)
    }

    /// The row at open: `status = open`, `ended = 0`, no window yet (docs/spec/collect.md#sessions).
    fn open_row(&self, o: SessionOpen) -> Option<SessionRow> {
        Some(SessionRow {
            id: o.session,
            relay: o.relay,
            access: Access::Anon,
            method: session_method(o.method)?,
            filter: o.filter,
            t_from: 0,
            t_to: 0,
            started_ms: o.started_ms,
            ended_ms: 0,
            found: 0,
            missing: 0,
            remote_ids: 0,
            bytes: 0,
            messages: 0,
            pages: 0,
            rejected: Vec::new(),
            unserved: Vec::new(),
            tls: self.tls(o.relay),
            status: Status::Open,
        })
    }

    fn final_row(&self, e: SessionEnd) -> Option<SessionRow> {
        Some(SessionRow {
            id: e.session,
            relay: e.relay,
            access: Access::Anon,
            method: session_method(e.method)?,
            filter: e.filter,
            t_from: e.window.t_from,
            t_to: e.window.t_to,
            started_ms: e.started_ms,
            ended_ms: e.ended_ms,
            found: e.found,
            // Ids announced and never served, the size of the relay's set and the pages come with history (v0.2).
            missing: 0,
            remote_ids: 0,
            bytes: e.bytes,
            messages: e.messages,
            pages: 0,
            rejected: e.rejected.into_iter().collect(),
            unserved: Vec::new(),
            tls: self.tls(e.relay),
            status: e.status,
        })
    }

    fn tls(&self, relay: RelayId) -> bool {
        self.tls.get(&relay).copied().unwrap_or(false)
    }
}

/// An actor reports `live`, `req` and `neg` sessions; an import writes none.
fn session_method(m: Method) -> Option<SessionMethod> {
    match m {
        Method::Live => Some(SessionMethod::Live),
        Method::Req => Some(SessionMethod::Req),
        Method::Neg => Some(SessionMethod::Neg),
        Method::Import => None,
    }
}

/// The clock of collect, in Unix milliseconds: W is a time of it.
pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::collections::BTreeMap;

    use bigbrotr_core::{SessionId, Window};

    use super::*;

    fn open(id: u64, at: i64) -> Report {
        Report::SessionOpen(SessionOpen {
            session: SessionId(id),
            relay: RelayId(1),
            access: Access::Anon,
            method: Method::Live,
            filter: "{}".into(),
            started_ms: at,
        })
    }

    fn end(id: u64, started: i64, ended: i64) -> Report {
        Report::SessionEnd(SessionEnd {
            session: SessionId(id),
            relay: RelayId(1),
            access: Access::Anon,
            method: Method::Live,
            filter: "{}".into(),
            window: Window { t_from: 0, t_to: 0 },
            started_ms: started,
            ended_ms: ended,
            found: 0,
            missing: 0,
            remote_ids: 0,
            bytes: 0,
            messages: 0,
            pages: 0,
            rejected: BTreeMap::new(),
            unserved: Vec::new(),
            status: Status::Ok,
        })
    }

    /// The highest W sent before each final row, with the end of that row.
    fn finals(items: &[Item]) -> Vec<(i64, i64)> {
        let mut w = 0;
        let mut out = Vec::new();
        for item in items {
            match item {
                Item::Watermark(ms) => w = w.max(*ms),
                Item::Session(row) if row.status != Status::Open => out.push((w, row.ended_ms)),
                _ => {}
            }
        }
        out
    }

    // Property: a final row goes to the chain only after a W at or past its end, so no acknowledged epoch holds a
    // session that ends after its W; after the last actor ends, W is the end of the last session.
    // Source of truth: the invariant `sessions_beyond_data` of docs/spec/cli.md#doctor (no closed session ends after
    // W) and the clean stop of docs/spec/collect.md#live ("each session closes at the last confirmed instant W").
    #[tokio::test]
    async fn final_rows_wait_for_w() {
        let (actor, reports) = mpsc::channel(8);
        let (items, mut chain) = mpsc::channel(64);
        let (stopping, stopping_rx) = oneshot::channel();
        let stage = tokio::spawn(stage(
            reports,
            actor.clone(),
            HashMap::new(),
            items,
            stopping_rx,
        ));
        let now = now_ms();
        actor.send(open(1, now - 5_000)).await.unwrap();
        // Ended now: W, a grace behind the clock, passes it only at a later tick.
        actor.send(end(1, now - 5_000, now)).await.unwrap();
        let mut seen = Vec::new();
        while finals(&seen).is_empty() {
            seen.push(chain.recv().await.unwrap());
        }
        // A session that ends after every W of the run: only the end of the run covers it.
        let later = now + 60_000;
        actor.send(open(2, now)).await.unwrap();
        actor.send(end(2, now, later)).await.unwrap();
        stopping.send(()).unwrap();
        drop(actor);
        while let Some(item) = chain.recv().await {
            seen.push(item);
        }
        stage.await.unwrap();

        let f = finals(&seen);
        assert_eq!(f.len(), 2, "{seen:?}");
        assert!(f.iter().all(|(w, ended)| w >= ended), "{f:?}");
        assert!(matches!(seen.last(), Some(Item::Session(row)) if row.ended_ms == later));
        assert!(matches!(seen[seen.len() - 2], Item::Watermark(w) if w == later));
    }
}
