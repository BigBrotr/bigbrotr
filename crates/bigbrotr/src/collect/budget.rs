//! The part of collect in the budgets of new connections that it shares with the census and the CLI
//! (docs/spec/collect.md#limits, "The connection budget is shared through PostgreSQL"): 12 of a relay and 60 of a host,
//! of all roles together, which refill.
//!
//! The table of `net::addr` holds collect to those budgets and counts its own connections as it lets each through. This
//! task writes each of them into PostgreSQL at once, for the other roles, and every 10 s tells the table what all of
//! them took. Two roles can take the last connection between two reads: the next one is 5 min or 1 min away all the
//! same (`Conns::taken`). It also keeps in PostgreSQL the pace that the table finds of each host, so a restart does not
//! find it again.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::pace::RELAY_CONNS;
use bigbrotr_net::addr::{Clock, NewConnection, Table};
use bigbrotr_store::coordination::Coordination;
use tokio::sync::{mpsc, oneshot};

use super::rows::Board;
use crate::date::unix_ms;

/// The budgets are read this often.
const READ_EVERY: Duration = Duration::from_secs(10);

pub(super) struct Budget {
    coordination: Coordination,
    table: Table,
    /// The clock of the table.
    clock: Arc<dyn Clock>,
    /// The relays that collect dials.
    board: Board,
    changes: mpsc::UnboundedReceiver<NewConnection>,
    /// The changes whose write failed: written again at the next read, until the connection is back by itself for sure.
    /// A count whose PostgreSQL connection ended can be in the row already; then the relay counts one more than it got,
    /// never one less.
    waiting: VecDeque<NewConnection>,
}

impl Budget {
    /// From here on the table reports each new connection, so it is called before any actor dials; it has read the
    /// budgets, with what a collect before this one took.
    pub(super) async fn start(
        coordination: Coordination,
        table: Table,
        clock: Arc<dyn Clock>,
        board: Board,
    ) -> Budget {
        let mut budget = Budget {
            coordination,
            changes: table.new_connections(),
            table,
            clock,
            board,
            waiting: VecDeque::new(),
        };
        budget.read().await;
        budget
    }

    /// Runs until `stop`, which comes once no actor dials any more; then it writes the changes that it has not written
    /// yet.
    pub(super) async fn run(mut self, mut stop: oneshot::Receiver<()>) {
        let mut tick = tokio::time::interval(READ_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = &mut stop => break,
                Some(new) = self.changes.recv() => self.write(new).await,
                _ = tick.tick() => {
                    self.read().await;
                    self.write_paces().await;
                }
            }
        }
        self.write_paces().await;
        while let Ok(new) = self.changes.try_recv() {
            self.write(new).await;
        }
    }

    /// Writes one change into the budgets of its relay and its host.
    async fn write(&mut self, new: NewConnection) {
        let taken = |w: &NewConnection| !w.back && w.relay == new.relay;
        if new.back
            && let Some(taken) = self.waiting.iter().position(taken)
            && let Some(taken) = self.waiting.remove(taken)
        {
            self.table.written(&taken);
            self.table.written(&new);
            return;
        }
        let written = match new.back {
            true => self.coordination.give_back(&new.relay).await,
            false => {
                let at = at(self.clock.unix_ms());
                self.coordination
                    .count_url(&new.relay, at)
                    .await
                    .map(|_| ())
            }
        };
        match written {
            Ok(()) => self.table.written(&new),
            Err(e) => {
                tracing::warn!(error = %e, "a new connection is not counted; the next read counts it");
                self.waiting.push_back(new);
            }
        }
    }

    /// Writes the paces that the table found since the last call. A write that fails leaves them to the next change of
    /// each: a restart then starts from an older one.
    async fn write_paces(&self) {
        let paces = self.table.paces();
        if !paces.is_empty()
            && let Err(e) = self.coordination.write_paces(&paces).await
        {
            tracing::warn!(error = %e, "the pace of a host is not written; its next change writes it");
        }
    }

    /// Reads the budgets and tells the table. While they cannot be read the table goes on from the last read; the others
    /// open nothing then, as each reads the same rows before it dials.
    async fn read(&mut self) {
        let old = self.clock.unix_ms().saturating_sub(RELAY_CONNS.whole_ms());
        for new in std::mem::take(&mut self.waiting) {
            if new.at_ms > old {
                self.write(new).await;
            } else {
                self.table.written(&new);
            }
        }
        let rows = match self.coordination.relay_statuses().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "the connection budget is not read; read again at the next tick");
                return;
            }
        };
        let full = |t: Option<SystemTime>| t.map_or(0, unix_ms);
        let rows: HashMap<&str, _> = rows.iter().map(|l| (l.url.as_str(), l)).collect();
        for url in self.board.all() {
            if let Some(l) = rows.get(url.as_str()) {
                let (relay, host) = (full(l.row.conns_full), full(l.host_conns_full));
                self.table.told(&url, relay, host);
                if let Some(pace) = l.host_pace {
                    self.table.told_pace(&url, pace);
                }
            }
        }
    }
}

fn at(unix_ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(unix_ms).unwrap_or(0))
}

#[cfg(test)]
mod tests;
