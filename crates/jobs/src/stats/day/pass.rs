//! The day pass (docs/spec/statistics.md#day-job): the working tables that every step of a range of insert days reads.
//! A rebuild runs the same files for one month of `created_at` at a time (docs/spec/statistics.md#rebuild).

use std::collections::BTreeSet;
use std::ops::RangeInclusive;

use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_store::ops::doctor::{Day, last_removal, off_days};
use bigbrotr_store::pg::rows::invariant_day::Invariant;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::LOCK;
use crate::Error;
use crate::stats::rebuild::loaded;
use crate::stats::run::place::{self, Target};
use crate::stats::run::{
    self, Cell, Counted, FROM_EVENTS, FROM_SIGHTINGS, Job, Session, Sliced, copied, count,
    each_sliced, pieces, removed, slices,
};
use crate::stats::sql;

/// The working tables, each one after the tables that its file reads.
pub(in crate::stats) const TABLES: [&str; 6] = [BODIES, PAIRS, EVENTS, NEW, TAGS, FAULTS];
/// The copy of the body rows of the days, with the earlier body rows of the events of the days: every fill makes it.
pub(in crate::stats) const BODIES: &str = "day_bodies";
/// The file that writes the earlier rows into `BODIES`.
const KNOWN: &str = "day_known";
pub(in crate::stats) const PAIRS: &str = "day_pairs";
pub(in crate::stats) const EVENTS: &str = "day_events";
pub(in crate::stats) const NEW: &str = "day_new";
pub(in crate::stats) const TAGS: &str = "day_tags";
/// The events that can break an invariant of the days, which `faults` reads.
pub(super) const FAULTS: &str = "day_faults";
/// The column `facets` of `day_new`, which is empty unless a step wants it: it takes a read of `content`.
pub(in crate::stats) const FACETS: &str = "facets";
/// The column `receipt` of `day_new`, which is empty unless a step wants it: it takes the parse of every zap receipt.
pub(in crate::stats) const RECEIPTS: &str = "receipt";

/// Where the statements of a pass and of its steps read the rows of the record and the relay map.
#[derive(Clone, Copy, Debug)]
pub(in crate::stats) struct Source {
    pub(in crate::stats) sightings: &'static str,
    pub(in crate::stats) events: &'static str,
    /// The dictionary of the map.
    pub(in crate::stats) canon: &'static str,
}

impl Source {
    /// The record itself and the loaded map.
    pub(in crate::stats) const RECORD: Source = Source {
        sightings: "sightings",
        events: "events",
        canon: "canon",
    };

    pub(in crate::stats) fn params(self) -> [(&'static str, Value); 3] {
        [
            ("sightings", self.sightings.into()),
            ("events", self.events.into()),
            ("canon", self.canon.into()),
        ]
    }

    /// The tables whose rows the slices of a pass count.
    pub(in crate::stats) fn counted(self) -> [Counted<'static>; 2] {
        [(self.sightings, 1), (BODIES, 1)]
    }
}

/// What a fill of the working tables makes.
#[derive(Clone, Copy, Debug)]
pub(in crate::stats) struct Wanted<'a> {
    /// The tables, and the columns `FACETS` and `RECEIPTS` of `day_new`.
    pub(in crate::stats) tables: &'a [&'a str],
    /// Only the bodies of these kinds; none: of every kind.
    pub(in crate::stats) kinds: &'a [u16],
    pub(in crate::stats) source: Source,
}

/// The statement of `KNOWN` holds the hour and 8 bytes of the id of each row in sets, and a slice about 400 B for each
/// row (docs/spec/statistics.md#slices): so it takes this many slices at once.
pub(in crate::stats) const KNOWN_SLICES: u64 = 8;

/// The statements of the pairs, of the events and of the new events read their tables in the order of the keys, and hold
/// 8 bytes of an id at most (docs/spec/statistics.md#streams): so they take this many slices at once (start value).
const STREAMED_SLICES: u64 = 4;
/// The rows of their first slice: they write most of the bytes of a pass, so one of all their rows can take minutes
/// (docs/spec/statistics.md#slice-time, start value).
pub(in crate::stats) const FIRST: u64 = 500_000;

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
    /// The version of the relay map.
    canon: i32,
    /// The last removal; `None`: one runs.
    removal: Option<u64>,
    /// The hash of the statements and of the kinds that the program gives them.
    statements: String,
}

impl Made {
    async fn now(job: Job<'_>) -> Result<Made, Error> {
        let mut statements = Sha256::new();
        for file in TABLES.into_iter().chain([KNOWN]) {
            statements.update(sql::load(file)?);
        }
        statements.update(format!("{RESTRICTED:?}"));
        Ok(Made {
            canon: loaded(job).await?,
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
    let counted = Source::RECORD.counted();
    let counts = count(job, of_pass(&counted, wanted), days, 0..=u64::MAX, k).await?;
    Ok(Some(counts.cells(k)))
}

/// Those of the tables `counted` whose rows the cells of a pass that fills `wanted` count.
fn of_pass<'a>(counted: &'a [Counted<'a>; 2], wanted: &[&str]) -> &'a [Counted<'a>] {
    if wanted.contains(&PAIRS) || wanted.contains(&FAULTS) {
        counted
    } else {
        &counted[1..]
    }
}

/// Makes the working tables new and fills those of `wanted` (`Step::pass`) with the insert days `d1` to `d2`, one slice
/// of those days at a time, and returns the cells that the slices are made of. `session` holds the job lock `day_pass`.
pub async fn pass(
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
        source: Source::RECORD,
    };
    let cells = fill(job, session, tables, days, 0..=u64::MAX, k).await?;
    // With a removal or another map meanwhile the rows are of two states of the record.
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
/// of its insert day. With `FACETS` wanted the copy of the bodies takes two sends: the kinds whose content gives a facet,
/// then every other kind, whose content it does not read. Returns the cells, which hold every row: one with more than `k`
/// is one second.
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
    let facets = wants(FACETS);
    let counted = wanted.source.counted();
    let tables = of_pass(&counted, wanted.tables);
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
        ("removed_sg", months(FROM_SIGHTINGS).await?.into()),
        ("bodies", wants(NEW).into()),
        ("facets", facets.into()),
        ("receipts", wants(RECEIPTS).into()),
        ("kinds", wanted.kinds.into()),
        ("pairs", (tables.len() > 1).into()),
        ("off", off.into()),
        ("unseen", unseen.into()),
        ("restricted", RESTRICTED.map(|kind| kind.0).to_vec().into()),
    ];
    let source = wanted.source.params();
    let params = [&params[..], &source].concat();
    let pieces = pieces(job, wanted.source.events, days, range.clone(), k).await?;
    let copy = |content: bool| [&params[..], &[("content", content.into())]].concat();
    for params in facets.then(|| copy(true)).into_iter().chain([copy(false)]) {
        let fill = Sliced {
            target: Target::Working(BODIES),
            sql: sql::load(BODIES)?,
            params: &params,
            tables: &[(wanted.source.events, 1)],
            days,
        };
        copied(job, session, fill, &pieces).await?;
    }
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
    for (table, sizes) in [
        (PAIRS, streamed),
        (EVENTS, streamed),
        (NEW, streamed),
        (TAGS, (k, k)),
        (FAULTS, (k, k)),
    ] {
        if wants(table) {
            let fill = into(table, table)?;
            each_sliced(job, session, fill, &cells, sizes).await?;
        }
    }
    Ok(cells)
}

/// How many events break an invariant on an insert day `d1` to `d2` of the pass that filled `day_faults`, whose rows are in `cells`,
/// in slices of at most `k`
/// (docs/spec/data.md#write-chain); more than one row can count one day, and a day with no row has none. The record is
/// read again only for the events of `day_faults`, and most days leave none there.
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
                Invariant::EventsWithoutSighting
            } else {
                Invariant::SightingsWithoutEvent
            };
            (day.into(), invariant, n)
        }));
    }
    Ok(faults)
}
