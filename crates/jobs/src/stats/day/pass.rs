//! The day pass (docs/spec/statistics.md#day-job): the working tables that every step of a range of insert days reads.
//! A rebuild runs the same files for one month of `created_at` at a time (docs/spec/statistics.md#rebuild).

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
    self, FROM_EVENTS, FROM_SIGHTINGS, Job, Session, Slice, Sliced, copied, count, pieces, removed,
    sliced, slices,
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
    pub(in crate::stats) fn counted(self) -> [&'static str; 2] {
        [self.sightings, BODIES]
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

/// What the working tables hold since the pass of the days that filled them last (docs/spec/statistics.md#pass-kept). It
/// is the position of the job `day_pass`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Held {
    days: (u16, u16),
    /// As `Wanted::tables`.
    tables: Vec<String>,
    by: Made,
    /// The rows of each working table that has some.
    rows: Vec<(String, u64)>,
}

/// What the rows of the working tables depend on beside the closed insert days.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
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

/// The rows of each working table that has some. No table of them merges two rows into one.
async fn rows_held(job: Job<'_>) -> Result<Vec<(String, u64)>, Error> {
    let sql = "SELECT table, sum(rows) FROM system.parts \
               WHERE database = currentDatabase() AND active AND table IN {tables:Array(String)} \
               GROUP BY table ORDER BY table";
    run::read(job, sql, &[("tables", TABLES.to_vec().into())], "day_held").await
}

/// The slices of a pass that ended for `days` and filled all of `wanted`, when the working tables still hold it: a step
/// that failed there, or that a stop kept from its turn, needs no second one.
pub(super) async fn kept(
    job: Job<'_>,
    session: &Session,
    wanted: &[&str],
    days: (u16, u16),
    k: u64,
) -> Result<Option<Vec<Slice>>, Error> {
    let held = session.position(LOCK).await?;
    // The position of another version of the program says nothing.
    let held = held.and_then(|held| serde_json::from_value::<Held>(held).ok());
    let Some(held) = held.filter(|held| held.days == days) else {
        return Ok(None);
    };
    let has_all = (wanted.iter()).all(|want| held.tables.iter().any(|table| table == want));
    if !has_all || held.by != Made::now(job).await? || held.rows != rows_held(job).await? {
        return Ok(None);
    }
    let counted = Source::RECORD.counted();
    let counts = count(job, of_pass(&counted, wanted), days, 0..=u64::MAX, k).await?;
    Ok(Some(slices(&counts, k)))
}

/// Those of the tables `counted` whose rows the slices of a pass that fills `wanted` count.
fn of_pass<'a>(counted: &'a [&'a str; 2], wanted: &[&str]) -> &'a [&'a str] {
    if wanted.contains(&PAIRS) || wanted.contains(&FAULTS) {
        counted
    } else {
        &counted[1..]
    }
}

/// Makes the working tables new and fills those of `wanted` (`Step::pass`) with the insert days `d1` to `d2`, one slice
/// of at most `k` rows of those days at a time, and returns the slices. `session` holds the job lock `day_pass`.
pub async fn pass(
    job: Job<'_>,
    session: &Session,
    wanted: &[&str],
    days: (u16, u16),
    k: u64,
) -> Result<Vec<Slice>, Error> {
    let by = Made::now(job).await?;
    let tables = Wanted {
        tables: wanted,
        kinds: &[],
        source: Source::RECORD,
    };
    let slices = fill(job, session, tables, days, 0..=u64::MAX, k).await?;
    // With a removal or another map meanwhile the rows are of two states of the record.
    if by.removal.is_some() && by == Made::now(job).await? {
        let tables = wanted.iter().map(|&table| table.to_owned()).collect();
        let held = Held {
            days,
            tables,
            by,
            rows: rows_held(job).await?,
        };
        let held = serde_json::to_value(held).map_err(Error::Json)?;
        session.set_position(LOCK, &held).await?;
    }
    Ok(slices)
}

/// Makes the working tables new and fills those of `wanted`, with the ones that they are made from, with the events
/// whose `created_at` is in `range`. From the insert day 0 on every row is wanted, so no statement looks for the keys that
/// the days touched, and no event was known before. With no `day_events` the arrival of an event in `day_new` is the end
/// of its insert day. With `FACETS` wanted the copy of the bodies takes two sends: the kinds whose content gives a facet,
/// then every other kind, whose content it does not read. Returns the slices of at most `k` rows, which hold every row.
pub(in crate::stats) async fn fill(
    job: Job<'_>,
    session: &Session,
    wanted: Wanted<'_>,
    days: (u16, u16),
    range: RangeInclusive<u64>,
    k: u64,
) -> Result<Vec<Slice>, Error> {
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
            tables: &[wanted.source.events],
            days,
        };
        copied(job, session, fill, &pieces).await?;
    }
    let counts = count(job, tables, days, range, k).await?;
    let send = async |file, table, slice| {
        let fill = Sliced {
            target: Target::Working(table),
            sql: sql::load(file)?,
            params: &params,
            tables,
            days,
        };
        sliced(job, session, fill, slice).await
    };
    if days.0 > 0 {
        for slice in slices(&counts, k.saturating_mul(KNOWN_SLICES)) {
            send(KNOWN, BODIES, slice).await?;
        }
    }
    let narrow = slices(&counts, k);
    let wide = slices(&counts, k.saturating_mul(STREAMED_SLICES));
    for (tables, slices) in [
        (&[PAIRS, EVENTS, NEW][..], &wide),
        (&[TAGS, FAULTS], &narrow),
    ] {
        for &slice in slices {
            for &table in tables {
                if wants(table) {
                    send(table, table, slice).await?;
                }
            }
        }
    }
    Ok(narrow)
}

/// How many events break an invariant on an insert day `d1` to `d2` of the pass that filled `day_faults` in `slices`
/// (docs/spec/data.md#write-chain); more than one row can count one day, and a day with no row has none. The record is
/// read again only for the events of `day_faults`, and most days leave none there.
pub(super) async fn faults(
    job: Job<'_>,
    days: (u16, u16),
    slices: &[Slice],
) -> Result<Vec<(Day, Invariant, u64)>, Error> {
    const FILE: &str = "day_faults_left";
    let mut faults = Vec::new();
    let left: Vec<u64> = run::read(job, "SELECT count() FROM day_faults", &[], FAULTS).await?;
    if left == [0] {
        return Ok(faults);
    }
    for slice in slices {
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
