//! The part of collect in the connection budget that it shares with the census and the CLI (docs/spec/collect.md#limits,
//! "The connection budget is shared through PostgreSQL"): 12 new connections an hour to a relay and 60 to a host, of
//! all roles together.
//!
//! The table of `net::addr` holds collect to that budget and counts its own connections as it lets each through. This
//! task writes each of them into `relay_status` at once, for the other roles, and every 10 s tells the table what the
//! others counted. The others can open more between two reads, so the table is told what they can add in that time
//! too: collect stops that much before the ceiling, and the sum stays under it with no lock across processes.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::canonical;
use bigbrotr_net::addr::{Clock, NewConnection, Table};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::relay_status::Listed;
use tokio::sync::{mpsc, oneshot};

use super::rows::Board;
use crate::date::unix_ms;

const HOUR_MS: i64 = 3_600_000;
/// The counts of the others are read this often.
const READ_EVERY: Duration = Duration::from_secs(10);
/// The connections of the census to one relay in an hour (docs/spec/collect.md#limits): collect leaves them free, also
/// before the census opens them.
const CENSUS_PER_RELAY: usize = 2;
/// What the census opens to one host between two reads, at most: it starts one connection a second to a host
/// (docs/spec/census.md#pace, rule 2).
const CENSUS_PER_READ: usize = 10;

/// The new connections of the others in one hour, by relay URL and by host.
#[derive(Debug, Default, PartialEq, Eq)]
struct Others {
    relays: HashMap<String, usize>,
    hosts: HashMap<String, Host>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Host {
    connections: usize,
    /// The rows of the host: the census opens at most `CENSUS_PER_RELAY` an hour to each.
    relays: usize,
}

impl Others {
    /// From `rows`, for the hour that starts at `hour_ms`, without the connections of this process that it wrote
    /// itself (`written`).
    fn of(rows: &[Listed], hour_ms: i64, written: &Written) -> Others {
        let mut others = Others::default();
        for l in rows {
            let Ok(url) = canonical(&l.url) else {
                continue;
            };
            let host = others.hosts.entry(url.host().to_owned()).or_default();
            host.relays += 1;
            if l.row.hour_start.map(unix_ms) != Some(hour_ms) {
                continue;
            }
            let all = usize::try_from(l.row.conns_hour).unwrap_or(0);
            let of_others = all.saturating_sub(written.of(url.as_str(), hour_ms));
            host.connections += of_others;
            others.relays.insert(url.as_str().to_owned(), of_others);
        }
        others
    }

    /// What the table counts for the others at `url` on `host`: the relay, then the host.
    fn told(&self, url: &str, host: &str) -> (usize, usize) {
        let relay = self.relays.get(url).copied().unwrap_or(0);
        let (connections, relays) = self
            .hosts
            .get(host)
            .map_or((0, 1), |h| (h.connections, h.relays.max(1)));
        let more = relays.saturating_mul(CENSUS_PER_RELAY).min(CENSUS_PER_READ);
        (relay.max(CENSUS_PER_RELAY), connections + more)
    }
}

/// The connections of this process in the rows, by relay URL, in the newest hour of each.
#[derive(Debug, Default)]
struct Written(HashMap<String, (i64, usize)>);

impl Written {
    fn add(&mut self, url: &str, hour_ms: i64) {
        let w = self.0.entry(url.to_owned()).or_insert((hour_ms, 0));
        if w.0 != hour_ms {
            *w = (hour_ms, 0);
        }
        w.1 += 1;
    }

    fn of(&self, url: &str, hour_ms: i64) -> usize {
        self.0
            .get(url)
            .filter(|w| w.0 == hour_ms)
            .map_or(0, |w| w.1)
    }
}

pub(super) struct Budget {
    coordination: Coordination,
    table: Table,
    /// The clock of the table: its UTC hours are those of the budget.
    clock: Arc<dyn Clock>,
    /// The relays that collect dials.
    board: Board,
    opened: mpsc::UnboundedReceiver<NewConnection>,
    written: Written,
    /// Connections whose count was not written: written again at the next read, while their hour runs. A count whose
    /// connection ended can be in the row already; then the relay counts one more than it got, never one less.
    waiting: VecDeque<NewConnection>,
}

impl Budget {
    /// From here on the table reports each new connection, so it is called before any actor dials.
    pub(super) fn new(
        coordination: Coordination,
        table: Table,
        clock: Arc<dyn Clock>,
        board: Board,
    ) -> Budget {
        let opened = table.new_connections();
        Budget {
            coordination,
            table,
            clock,
            board,
            opened,
            written: Written::default(),
            waiting: VecDeque::new(),
        }
    }

    /// Runs until `stop`, which comes once no actor dials any more; then it writes the connections that it has not
    /// counted yet.
    pub(super) async fn run(mut self, mut stop: oneshot::Receiver<()>) {
        let mut tick = tokio::time::interval(READ_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = &mut stop => break,
                Some(new) = self.opened.recv() => self.count(new).await,
                _ = tick.tick() => self.read().await,
            }
        }
        while let Ok(new) = self.opened.try_recv() {
            self.count(new).await;
        }
    }

    /// Writes one connection into the row of its relay, in the hour in which the table counted it.
    async fn count(&mut self, new: NewConnection) {
        let last = new.hour_ms + HOUR_MS - 1;
        let at = time(self.clock.unix_ms().clamp(new.hour_ms, last));
        match self.coordination.count_url(&new.relay, at).await {
            Ok(_) => self.written.add(new.relay.as_str(), new.hour_ms),
            Err(e) => {
                tracing::warn!(error = %e, relay = %new.relay, "a new connection is not counted; the next read counts it");
                self.waiting.push_back(new);
            }
        }
    }

    /// Reads what the others counted and tells the table. While the rows cannot be read the table keeps the counts of
    /// the last read; the others open nothing then, as each reads the same rows before it dials.
    async fn read(&mut self) {
        let hour_ms = self.hour();
        for new in std::mem::take(&mut self.waiting) {
            if new.hour_ms == hour_ms {
                self.count(new).await;
            }
        }
        let rows = match self.coordination.relay_statuses().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "the connection budget is not read; read again at the next tick");
                return;
            }
        };
        let others = Others::of(&rows, hour_ms, &self.written);
        for url in self.board.all() {
            let (relay, host) = others.told(url.as_str(), url.host());
            self.table.others(&url, hour_ms, relay, host);
        }
    }

    fn hour(&self) -> i64 {
        let now = self.clock.unix_ms();
        now - now.rem_euclid(HOUR_MS)
    }
}

fn time(unix_ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(unix_ms).unwrap_or(0))
}

#[cfg(test)]
mod tests;
