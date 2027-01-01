//! The sample of the open insert days (docs/spec/cli.md#doctor-bound): what `doctor` reads in place of every row when the
//! whole check of these days goes over its bound. A look at the health of an installation must not take the engine from
//! the writer, so its cost is the same at any size of the day.

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout_at};

use super::day::{Day, Limits, ROWS, over, read_before, unread_folder};
use super::{Cut, Key};
use crate::ops::must_have_copy;
use crate::ops::prune::kept;
use crate::pg::rows::epoch_journal::{self, Journal};
use crate::pg::rows::open_epoch::BodyWriter;
use crate::writer::live_journals;
use crate::{Error, Store, ch_error, pg_error};

/// The epochs of a sample, and the bodies that it checks of each (start values).
const EPOCHS: i64 = 16;
const BODIES: usize = 32;
/// The rows of `by_arrival` that the bodies of an epoch are chosen from: the first in the order of its key, so the
/// read ends there at any size of the epoch.
const NEAR: usize = 4_096;
/// The time of the whole sample. An epoch that is not read by then is not checked.
pub(super) const TIME: Duration = Duration::from_secs(5);

/// The part of the open insert days that this run checked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InvariantsPart {
    /// The acknowledged epochs of the open insert days.
    pub epochs: u64,
    /// Those of them that were checked.
    pub epochs_checked: u64,
    /// The events of these epochs whose body and copies were looked up.
    pub events_checked: u64,
}

/// What a sample found.
#[derive(Default)]
pub(super) struct Sample {
    pub(super) part: InvariantsPart,
    /// `copies_without_event` and `events_without_copy` of the events checked.
    pub(super) counts: [u64; 2],
    pub(super) cuts: Vec<Cut>,
    /// `unread_folder`, whose events are in no count.
    pub(super) unread: Option<(BodyWriter, Day)>,
}

/// The key of a body as a table other than `events` has it: `pubkey` and `id` are the whole ones or their first bytes,
/// in hex.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Body {
    created_at: u64,
    id: String,
    kind: u16,
    pubkey: String,
}

/// What the record has under the keys of some bodies.
struct Stored {
    /// Per body, whether it must have a copy: it is of an open day, with provenance `all`, and no prune took its
    /// copies.
    bodies: HashMap<Key, bool>,
    /// Per event with a copy, whether its first one is of an open day.
    copies: HashMap<Key, bool>,
}

impl Stored {
    fn without_copy(&self) -> usize {
        let bare = |(key, must): &(&Key, &bool)| **must && !self.copies.contains_key(*key);
        self.bodies.iter().filter(bare).count()
    }

    fn without_body(&self) -> usize {
        let bare = |(key, open): &(&Key, &bool)| **open && !self.bodies.contains_key(*key);
        self.copies.iter().filter(bare).count()
    }
}

/// Reads the sample of the insert days after `after`. An acknowledged epoch has every row of
/// its bodies and copies, so the sample waits for no epoch in flight. It starts at `by_arrival`, whose rows are
/// on the disk before the epoch is acknowledged, so a body that was lost since is found by its copy. A copy whose
/// body was never written has no row there: the check of the closed day and `--full` find it.
pub(super) async fn sample(
    store: &Store,
    after: Day,
    memory: u64,
    time: Duration,
) -> Result<Sample, Error> {
    let end = Instant::now() + time;
    let limits = Limits::bounded(memory, ROWS, time.as_secs());
    let (epochs, chosen) = epochs(store, after).await?;
    // After the epochs: an import whose block is one of them has its row.
    let unread = unread_folder(store).await?;
    let days = (after, unread.map(|(_, day)| day));
    let mut sample = Sample {
        unread,
        ..Sample::default()
    };
    sample.part.epochs = epochs;
    for epoch in chosen {
        let read = async {
            let bodies = middle(arrived(store, epoch, limits).await?);
            let stored = stored(store, &bodies, days, limits).await?;
            Ok((bodies.len(), stored))
        };
        let (n, stored) = match timeout_at(end, read).await {
            Err(_) => break,
            Ok(Err(e)) if over(&e) => continue,
            Ok(read) => read?,
        };
        sample.part.epochs_checked += 1;
        sample.part.events_checked += crate::count(n);
        sample.counts[0] += crate::count(stored.without_body());
        sample.counts[1] += crate::count(stored.without_copy());
    }
    // Per epoch of the journal, bodies of its first row and the copies of all of them, one row in memory at a time:
    // an epoch holds a copy once.
    let mut cut: Vec<(u64, Vec<Body>, u64)> = Vec::new();
    if stopped_in_an_epoch(store).await? {
        let mut see = |row: Journal| {
            let copies = crate::count(super::copies(&row, |_| true));
            match cut.last_mut() {
                Some((epoch, _, all)) if *epoch == row.epoch => *all += copies,
                _ => {
                    let bodies = middle(row.entries.iter().map(journaled).collect());
                    cut.push((row.epoch, bodies, copies));
                }
            }
        };
        epoch_journal::each(store.postgres(), &mut see).await?;
        live_journals(store.postgres(), &mut see).await?;
    }
    for (epoch, bodies, copies) in cut {
        let stored = match timeout_at(end, stored(store, &bodies, days, limits)).await {
            Err(_) => break,
            Ok(Err(e)) if over(&e) => continue,
            Ok(read) => read?,
        };
        if stored.without_copy() > 0 {
            sample.cuts.push(Cut {
                epoch,
                copies,
                whole: false,
            });
        }
    }
    Ok(sample)
}

/// The number of the acknowledged epochs with rows of the insert days after `after`, and at most `EPOCHS` of them, in
/// even steps from the newest one, but those of `live_journal`: until a sync covers one, a power cut can take rows of it,
/// and the next start of collect writes them again. The number of an epoch is the millisecond of its seal or later
/// (docs/spec/flow.md#epoch-number), so the primary key limits the read to these days.
async fn epochs(store: &Store, after: Day) -> Result<(u64, Vec<i64>), Error> {
    let rows = store
        .postgres()
        .query(
            "SELECT n, epoch FROM ( \
               SELECT epoch, row_number() OVER (ORDER BY epoch DESC) - 1 AS i, count(*) OVER () AS n FROM batch \
               WHERE epoch >= ($1::bigint + 1) * 86400000 AND insert_day > $1 AND rows > 0 \
                 AND epoch NOT IN (SELECT epoch FROM live_journal)) AS open \
             WHERE i % ((n + $2 - 1) / $2) = 0 ORDER BY epoch DESC",
            &[&i64::from(after), &EPOCHS],
        )
        .await
        .map_err(pg_error("read the epochs of the open days"))?;
    let n: i64 = rows.first().map_or(0, |r| r.get(0));
    let chosen = rows.iter().map(|r| r.get(1)).collect();
    Ok((u64::try_from(n).unwrap_or(0), chosen))
}

/// The first `NEAR` bodies of an epoch.
async fn arrived(store: &Store, epoch: i64, limits: Limits) -> Result<BTreeSet<Body>, Error> {
    let rows: Vec<(u64, String, u16, String)> = store
        .clickhouse()
        .query(&limits.on(&format!(
            "SELECT created_at, lower(hex(id8)), kind, lower(hex(pk4)) FROM by_arrival WHERE epoch = {epoch} \
             ORDER BY epoch, id8 LIMIT {NEAR}"
        )))
        .fetch_all()
        .await
        .map_err(ch_error("read the arrivals of an epoch"))?;
    Ok(rows
        .into_iter()
        .map(|(created_at, id, kind, pubkey)| Body {
            created_at,
            id,
            kind,
            pubkey,
        })
        .collect())
}

fn journaled(entry: &epoch_journal::Entry) -> Body {
    Body {
        created_at: entry.created_at,
        id: hex::encode(entry.id),
        kind: entry.kind,
        pubkey: hex::encode(entry.pubkey),
    }
}

/// `BODIES` neighbours by `created_at` from the middle of `bodies`: their copies are in few granules.
fn middle(bodies: BTreeSet<Body>) -> Vec<Body> {
    let from = bodies.len().saturating_sub(BODIES) / 2;
    bodies.into_iter().skip(from).take(BODIES).collect()
}

/// Reads the bodies and the copies under the keys of `bodies`, each on the key of its table. The bodies come first:
/// a copy is never written before its body. `after` and `unread`: as in `Days`.
async fn stored(
    store: &Store,
    bodies: &[Body],
    (after, unread): (Day, Option<Day>),
    limits: Limits,
) -> Result<Stored, Error> {
    if bodies.is_empty() {
        return Ok(Stored {
            bodies: HashMap::new(),
            copies: HashMap::new(),
        });
    }
    let any = |one: &dyn Fn(&Body) -> String| {
        let all: Vec<String> = bodies.iter().map(one).collect();
        all.join(" OR ")
    };
    let key = |b: &Body| {
        format!(
            "created_at = {} AND startsWith(id, unhex('{}'))",
            b.created_at, b.id
        )
    };
    let times: BTreeSet<String> = bodies.iter().map(|b| b.created_at.to_string()).collect();
    let times = times.into_iter().collect::<Vec<_>>().join(", ");
    let ch = store.clickhouse();
    let stored: Vec<(Key, u8)> = ch
        .query(&limits.on(&format!(
            "SELECT created_at, id, insert_day > {after}{} AND {} AND {} FROM events WHERE {}",
            read_before(unread),
            must_have_copy(),
            kept::unnamed(&format!("created_at IN ({times})")),
            any(&|b| format!(
                "(kind = {} AND pk4 = unhex('{}') AND startsWith(pubkey, unhex('{}')) AND {})",
                b.kind,
                &b.pubkey[..8],
                b.pubkey,
                key(b)
            )),
        )))
        .fetch_all()
        .await
        .map_err(ch_error("read the bodies of a sample"))?;
    let seen: Vec<(Key, u8)> = ch
        .query(&limits.on(&format!(
            "SELECT created_at, id, min(insert_day) > {after} FROM copy_changes WHERE {} GROUP BY created_at, id",
            any(&|b| format!("({})", key(b))),
        )))
        .fetch_all()
        .await
        .map_err(ch_error("read the copies of a sample"))?;
    let map = |rows: Vec<(Key, u8)>| rows.into_iter().map(|(key, is)| (key, is == 1)).collect();
    Ok(Stored {
        bodies: map(stored),
        copies: map(seen),
    })
}

/// Whether the journal has rows of a collect that has stopped (docs/spec/data.md#writer-stopped). Beside a live one they
/// are the epochs in flight.
async fn stopped_in_an_epoch(store: &Store) -> Result<bool, Error> {
    let pg = store.postgres();
    let any: bool = pg
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM epoch_journal) OR EXISTS (SELECT 1 FROM live_journal)",
            &[],
        )
        .await
        .map_err(pg_error("look for a row of the epoch journal"))?
        .get(0);
    Ok(any && !store.collect_locked().await? && store.chain_inserts_running().await? == 0)
}
