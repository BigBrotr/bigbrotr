//! The day pass (docs/spec/statistics.md#day-job): the working tables that every step of a range of insert days reads.
//! A rebuild runs the same files for one month of `created_at` at a time (docs/spec/statistics.md#rebuild).

use std::collections::BTreeSet;
use std::ops::RangeInclusive;

use bigbrotr_store::ops::doctor::{Day, last_removal, off_days};
use bigbrotr_store::pg::rows::invariant_day::Invariant;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::LOCK;
use crate::Error;
use crate::stats::run::place::{self, Target};
use crate::stats::run::{
    self, Cell, Counted, FROM_EVENTS, Job, Session, Sliced, copied, count, each_sliced, pieces,
    removed, slices,
};
use crate::stats::sql;

/// The working tables, each one after the tables that its file reads.
pub(in crate::stats) const TABLES: [&str; 4] = [BODIES, EVENTS, NEW, FAULTS];
/// The copy of the body rows of the days, with the earlier body rows of the events of the days: every fill makes it.
pub(super) const BODIES: &str = "day_bodies";
/// The file that writes the earlier rows into `BODIES`.
const KNOWN: &str = "day_known";
/// When the events that a relay gave on the days first came.
pub(super) const EVENTS: &str = "day_events";
pub(super) const NEW: &str = "day_new";
/// The events that can break an invariant of the days, which `faults` reads.
pub(super) const FAULTS: &str = "day_faults";
/// The column `facets` of `day_new`, which is empty unless a step wants it: it takes a read of the tags.
pub(super) const FACETS: &str = "facets";

/// The tables whose rows the slices of a pass count.
pub(super) const TABLES_COUNTED: &[Counted<'static>] = &[("presence_changes", 1), (BODIES, 1)];

/// What a fill of the working tables makes.
#[derive(Clone, Copy, Debug)]
pub(in crate::stats) struct Wanted<'a> {
    /// The tables, and the column `FACETS` of `day_new`.
    pub(in crate::stats) tables: &'a [&'a str],
    /// Only the bodies of these kinds; none: of every kind.
    pub(in crate::stats) kinds: &'a [u16],
}

/// The statement of `KNOWN` holds the hour and 8 bytes of the id of each row in sets, and a slice about 400 B for each
/// row (docs/spec/statistics.md#slices): so it takes this many slices at once.
const KNOWN_SLICES: u64 = 8;

/// The statements of the events and of the new events read their tables in the order of the keys, and hold 8 bytes of an id
/// at most (docs/spec/statistics.md#streams): so they take this many slices at once (start value).
const STREAMED_SLICES: u64 = 4;
/// The rows of their first slice: they write most of the bytes of a pass, so one of all their rows can take minutes
/// (docs/spec/statistics.md#slice-time, start value).
const FIRST: u64 = 500_000;

/// What the working tables hold since the pass of the days that filled them last (docs/spec/statistics.md#pass-kept). It
/// is the position of the job `day_pass`.
#[derive(Serialize, Deserialize)]
struct Held {
    days: (u16, u16),
    /// As `Wanted::tables`.
    tables: BTreeSet<String>,
    by: Made,
    /// The rows of each working table that has some.
    rows: Vec<(String, u64)>,
}

/// What the rows of the working tables depend on beside the closed insert days.
#[derive(PartialEq, Serialize, Deserialize)]
struct Made {
    /// The last removal; `None`: one runs.
    removal: Option<u64>,
    /// The hash of the statements.
    statements: String,
}

impl Made {
    async fn now(job: Job<'_>) -> Result<Made, Error> {
        let mut statements = Sha256::new();
        for file in TABLES.into_iter().chain([KNOWN]) {
            statements.update(sql::load(file)?);
        }
        Ok(Made {
            removal: last_removal(job.store).await?,
            statements: hex::encode(statements.finalize()),
        })
    }
}

/// The rows of each working table that has some.
async fn rows_held(job: Job<'_>) -> Result<Vec<(String, u64)>, Error> {
    const FILE: &str = "day_held";
    run::read(
        job,
        sql::load(FILE)?,
        &[("tables", TABLES.to_vec().into())],
        FILE,
    )
    .await
}

/// The cells of a pass that ended for `days` and filled all of `wanted`, when the working tables still hold it: a step
/// that failed there, or that a stop kept from its turn, needs no second one.
pub(super) async fn kept(
    job: Job<'_>,
    session: &Session,
    wanted: &[&str],
    days: (u16, u16),
    k: u64,
) -> Result<Option<Vec<Cell>>, Error> {
    let held = session.position(LOCK).await?;
    // The position of another version of the program says nothing.
    let held = held.and_then(|held| serde_json::from_value::<Held>(held).ok());
    let Some(held) = held.filter(|held| held.days == days) else {
        return Ok(None);
    };
    let has_all = wanted.iter().all(|&want| held.tables.contains(want));
    if !has_all || held.by != Made::now(job).await? || held.rows != rows_held(job).await? {
        return Ok(None);
    }
    let counts = count(job, of_pass(wanted), days, 0..=u64::MAX, k).await?;
    Ok(Some(counts.cells(k)))
}

/// Those of `TABLES_COUNTED` whose rows the cells of a pass that fills `wanted` count.
fn of_pass(wanted: &[&str]) -> &'static [Counted<'static>] {
    if wanted.contains(&EVENTS) || wanted.contains(&FAULTS) {
        TABLES_COUNTED
    } else {
        &TABLES_COUNTED[1..]
    }
}

/// Makes the working tables new and fills those of `wanted` (`Step::pass`) with the insert days `d1` to `d2`, one slice
/// of those days at a time, and returns the cells that the slices are made of. `session` holds the job lock `day_pass`.
pub(super) async fn pass(
    job: Job<'_>,
    session: &Session,
    wanted: &[&str],
    days: (u16, u16),
    k: u64,
) -> Result<Vec<Cell>, Error> {
    let by = Made::now(job).await?;
    let tables = Wanted {
        tables: wanted,
        kinds: &[],
    };
    let cells = fill(job, session, tables, days, 0..=u64::MAX, k).await?;
    // With a removal meanwhile the rows are of two states of the record.
    if by.removal.is_some() && by == Made::now(job).await? {
        let held = Held {
            days,
            tables: wanted.iter().map(|&table| table.to_owned()).collect(),
            by,
            rows: rows_held(job).await?,
        };
        let held = serde_json::to_value(held).map_err(Error::Json)?;
        session.set_position(LOCK, &held).await?;
    }
    Ok(cells)
}

/// Makes the working tables new and fills those of `wanted`, with the ones that they are made from, with the events
/// whose `created_at` is in `range`. From the insert day 0 on every row is wanted, so no statement looks for the keys that
/// the days touched, and no event was known before. With no `day_events` the arrival of an event in `day_new` is the end
/// of its insert day. Returns the cells, which hold every row: one with more than `k` is one second.
pub(in crate::stats) async fn fill(
    job: Job<'_>,
    session: &Session,
    wanted: Wanted<'_>,
    days: (u16, u16),
    range: RangeInclusive<u64>,
    k: u64,
) -> Result<Vec<Cell>, Error> {
    session.set_position(LOCK, &Value::Null).await?;
    for table in TABLES {
        session.prove().await?;
        place::renew(job.store, table).await?;
    }
    let months = async |what| -> Result<Vec<u32>, Error> {
        Ok(removed(job, what).await?.iter().map(|r| r.0).collect())
    };
    let wants = |table| wanted.tables.contains(&table);
    let tables = of_pass(wanted.tables);
    let (off, unseen) = if wants(FAULTS) {
        (
            off_days(job.store, days).await?,
            months(&["provenance"]).await?,
        )
    } else {
        Default::default()
    };
    let params = [
        ("d1", days.0.into()),
        ("d2", days.1.into()),
        ("every", (days.0 == 0).into()),
        ("removed_ev", months(FROM_EVENTS).await?.into()),
        ("bodies", wants(NEW).into()),
        ("facets", wants(FACETS).into()),
        ("kinds", wanted.kinds.into()),
        ("changes", wants(FAULTS).into()),
        ("off", off.into()),
        ("unseen", unseen.into()),
    ];
    let pieces = pieces(job, "events", days, range.clone(), k).await?;
    let fill = Sliced {
        target: Target::Working(BODIES),
        sql: sql::load(BODIES)?,
        params: &params,
        tables: &[("events", 1)],
        days,
    };
    copied(job, session, fill, &pieces).await?;
    let cells = count(job, tables, days, range, k).await?.cells(k);
    let into = |file, table| {
        Ok::<_, Error>(Sliced {
            target: Target::Working(table),
            sql: sql::load(file)?,
            params: &params,
            tables,
            days,
        })
    };
    if days.0 > 0 {
        // It reads the whole month whatever its slice, so it begins with all the rows that fit.
        let known = k.saturating_mul(KNOWN_SLICES);
        let fill = into(KNOWN, BODIES)?;
        each_sliced(job, session, fill, &cells, (known, known)).await?;
    }
    let streamed = (k.saturating_mul(STREAMED_SLICES), FIRST);
    for (table, sizes) in [(EVENTS, streamed), (NEW, streamed), (FAULTS, (k, k))] {
        if wants(table) {
            let fill = into(table, table)?;
            each_sliced(job, session, fill, &cells, sizes).await?;
        }
    }
    Ok(cells)
}

/// How many events break an invariant on an insert day of `days`, those of the pass that filled `day_faults` with the rows
/// of `cells`, in slices of at most `k` (docs/spec/data.md#write-chain); more than one row can count one day, and a day
/// with no row has none. The record is read again only for the events of `day_faults`, and most days leave none there.
pub(super) async fn faults(
    job: Job<'_>,
    days: (u16, u16),
    cells: &[Cell],
    k: u64,
) -> Result<Vec<(Day, Invariant, u64)>, Error> {
    const FILE: &str = "day_faults_left";
    let mut faults = Vec::new();
    let left: Vec<u64> = run::read(job, "SELECT count() FROM day_faults", &[], FAULTS).await?;
    if left == [0] {
        return Ok(faults);
    }
    for slice in slices(cells, k) {
        let params = [
            ("d1", days.0.into()),
            ("d2", days.1.into()),
            ("a", slice.a.into()),
            ("b", slice.b.into()),
            ("i", hex::encode(slice.i).into()),
            ("j", hex::encode(slice.j).into()),
        ];
        let found: Vec<(u8, u16, u64)> = run::rows(job, sql::load(FILE)?, &params, FILE).await?;
        faults.extend(found.into_iter().map(|(has_body, day, n)| {
            let invariant = if has_body == 1 {
                Invariant::EventsWithoutCopy
            } else {
                Invariant::CopiesWithoutEvent
            };
            (day.into(), invariant, n)
        }));
    }
    Ok(faults)
}
