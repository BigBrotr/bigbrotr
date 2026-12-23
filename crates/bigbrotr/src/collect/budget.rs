//! The part of collect in the connection budget that it shares with the census and the CLI
//! (docs/spec/collect.md#limits, "The connection budget is shared through PostgreSQL"): 12 new connections an hour to a
//! relay and 60 to a host, of all roles together.
//!
//! The table of `net::addr` holds collect to that budget and counts its own connections as it lets each through. This
//! task writes each of them into `relay_status` at once, for the other roles, and every 10 s tells the table what the
//! others counted. The others can open more between two reads, so the table is told what they can add in that time
//! too: collect stops that much before the ceiling, and the sum stays under it with no lock across processes.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::addr::{Clock, NewConnection, Table};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::relay_status::Listed;
use tokio::sync::{mpsc, oneshot};

use super::rows::Board;
use crate::date::unix_ms;

const HOUR_MS: i64 = 3_600_000;
/// The counts of the others are read this often.
const READ_EVERY: Duration = Duration::from_secs(10);
/// The connections of the census to one relay in an hour, two checks and one NIP-11 `GET`
/// (docs/spec/collect.md#limits): collect leaves them free, also before the census opens them.
const CENSUS_PER_RELAY: usize = 3;
/// What the census opens to one relay between two reads, at most: a `GET`, or a redirect to the relay, comes 20 s after
/// the connection before it, and an open 1 s after that (docs/spec/census.md#pace, rule 2). A canary relay can get the
/// two opens of a probe there (docs/spec/collect.md#limits).
const CENSUS_PER_RELAY_READ: usize = 2;
/// What the census opens to one host between two reads, at most: it starts one connection a second to a host
/// (docs/spec/census.md#pace, rule 2). Only a host with more than 4 relays has a host ceiling below those of its
/// relays.
const CENSUS_PER_READ: usize = 10;

/// The new connections of the others in one hour, by relay URL and by host.
#[derive(Debug, Default, PartialEq, Eq)]
struct Others {
    relays: HashMap<String, usize>,
    hosts: HashMap<String, usize>,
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
            if l.row.hour_start.map(unix_ms) != Some(hour_ms) {
                continue;
            }
            let all = usize::try_from(l.row.conns_hour).unwrap_or(0);
            let of_others = all.saturating_sub(written.of(url.as_str(), hour_ms));
            *others.hosts.entry(url.host().to_owned()).or_default() += of_others;
            others.relays.insert(url.as_str().to_owned(), of_others);
        }
        others
    }

    /// What the table counts for the others at `url` on `host`: the relay, then the host.
    fn told(&self, url: &str, host: &str) -> (usize, usize) {
        let of = |m: &HashMap<String, usize>, name| m.get(name).copied().unwrap_or(0);
        (
            (of(&self.relays, url) + CENSUS_PER_RELAY_READ).max(CENSUS_PER_RELAY),
            of(&self.hosts, host) + CENSUS_PER_READ,
        )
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

/// What the others opened, as the last read left it, for the table: a relay is told before its first dial.
#[derive(Clone)]
pub(super) struct Told {
    table: Table,
    /// The clock of the table: its UTC hours are those of the budget.
    clock: Arc<dyn Clock>,
    /// With the hour in which it counts.
    others: Arc<Mutex<(i64, Others)>>,
}

impl Told {
    /// The start of the current UTC hour.
    fn hour(&self) -> i64 {
        let now = self.clock.unix_ms();
        now - now.rem_euclid(HOUR_MS)
    }

    /// Tells the table of the others at each of `urls`. The table drops their counts when an hour ends; before the
    /// first read of an hour it is told what they can open until then.
    pub(super) fn tell<'a>(&self, urls: impl IntoIterator<Item = &'a RelayUrl>) {
        let hour_ms = self.hour();
        let mut others = self.others.lock().unwrap_or_else(PoisonError::into_inner);
        if others.0 != hour_ms {
            *others = (hour_ms, Others::default());
        }
        for url in urls {
            let (relay, host) = others.1.told(url.as_str(), url.host());
            self.table.others(url, hour_ms, relay, host);
        }
    }
}

pub(super) struct Budget {
    coordination: Coordination,
    told: Told,
    /// The relays that collect dials.
    board: Board,
    opened: mpsc::UnboundedReceiver<NewConnection>,
    written: Written,
    /// Connections whose count was not written: written again at the next read, while their hour runs. A count whose
    /// connection ended can be in the row already; then the relay counts one more than it got, never one less.
    waiting: VecDeque<NewConnection>,
}

impl Budget {
    /// From here on the table reports each new connection, so it is called before any actor dials; it has read the
    /// counts of the others, those of a collect before this one with them.
    pub(super) async fn start(
        coordination: Coordination,
        table: Table,
        clock: Arc<dyn Clock>,
        board: Board,
    ) -> Budget {
        let opened = table.new_connections();
        let mut budget = Budget {
            coordination,
            told: Told {
                table,
                clock,
                others: Arc::default(),
            },
            board,
            opened,
            written: Written::default(),
            waiting: VecDeque::new(),
        };
        budget.read().await;
        budget
    }

    pub(super) fn told(&self) -> Told {
        self.told.clone()
    }

    /// Runs until `stop`, which comes once no actor dials any more; then it writes the connections that it has not
    /// counted yet. Each hour is read at its start.
    pub(super) async fn run(mut self, mut stop: oneshot::Receiver<()>) {
        let mut tick = tokio::time::interval(READ_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let clock = Arc::clone(&self.told.clock);
        let mut hour = clock.sleep(self.hour_left());
        loop {
            tokio::select! {
                _ = &mut stop => break,
                () = &mut hour => {
                    self.read().await;
                    hour = clock.sleep(self.hour_left());
                }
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
        let at = at(self.told.clock.unix_ms().clamp(new.hour_ms, last));
        match self.coordination.count_url(&new.relay, at).await {
            Ok(_) => self.written.add(new.relay.as_str(), new.hour_ms),
            Err(e) => {
                tracing::warn!(error = %e, "a new connection is not counted; the next read counts it");
                self.waiting.push_back(new);
            }
        }
    }

    /// Reads what the others counted and tells the table. While the rows cannot be read the table keeps the counts of
    /// the last read; the others open nothing then, as each reads the same rows before it dials.
    async fn read(&mut self) {
        self.told.tell(&self.board.all());
        let hour_ms = self.told.hour();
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
        *self
            .told
            .others
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = (hour_ms, others);
        self.told.tell(&self.board.all());
    }

    fn hour_left(&self) -> Duration {
        let left = self.told.hour() + HOUR_MS - self.told.clock.unix_ms();
        Duration::from_millis(u64::try_from(left).unwrap_or(0).max(1))
    }
}

fn at(unix_ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(unix_ms).unwrap_or(0))
}

#[cfg(test)]
mod tests;
