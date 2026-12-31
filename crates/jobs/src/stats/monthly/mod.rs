//! The monthly runner (docs/spec/statistics.md#monthly): a table that needs every relay of each event of a month, or
//! every event of each author, is computed one month at a time, after the month ends and again when enough of it is new,
//! and each run replaces the month whole (#month-replace). The tables of one month run together, from one read of its
//! events (#month-events). A month whose source was removed keeps the rows that it has (#month-kept). `whole` has the
//! tables that need every month of each author.

mod absence;
mod author_volume;
pub(super) mod marks;
pub mod whole;

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_core::time::Partition;
use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::pg::rows::derived::{self, Derived, State};
use bigbrotr_store::pg::rows::job::monthly;
use clickhouse::Row;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Error;
use crate::io::keep;
use crate::stats::day::step::{OF_DATE, STEPS};
use crate::stats::failed::{self, Piece};
use crate::stats::rebuild::loaded;
use crate::stats::run::place::{self, Target};
use crate::stats::run::{
    self, Counted, Cut, FROM_EVENTS, FROM_SIGHTINGS, Job, Keys, Params, Session, Slice, Sliced,
    Statement, copied, count, halves, in_parts, pieces, removed, sliced, slices,
};
use crate::stats::sql;
use marks::Marks;

/// A month runs again at the earliest this many days after its last run (start value).
const AGAIN_DAYS: Day = 30;
/// And only with this many new pairs, or events, for each 100 that it had at its last run (start value).
const AGAIN_PERCENT: u128 = 1;

/// The relays of a month in `overlap`: those with the most events (start value).
const TOP_RELAYS: u32 = 1_000;
/// Two relays are in one content group when each holds this share of the events of the other one, and they share this
/// many (start values; docs/spec/statistics.md#overlap).
const GROUP_CONTAINMENT: f64 = 0.99;
const GROUP_MIN_SHARED: u64 = 10_000;
const OVERLAP: &str = "overlap";
/// The events of the month of a run, which every table but `author_volume_month` reads.
const EVENTS: &str = "month_events";
/// The bodies of that month, which `month_events` is made from.
const BODIES: &str = "month_bodies";
/// What a slice of the fill of `month_events` counts: an event with the facts that are joined to it holds as much as four of
/// its copies, and K of these rows stay under the half of the memory where the engine writes to the disk
/// (docs/spec/statistics.md#month-events, measured).
const FILLED_BY: &[Counted<'_>] = &[(BODIES, 8), ("sightings", 2)];
/// The same for a table that joins other rows to `month_events`: a copy that stands there already holds less.
const JOINED_BY: &[Counted<'_>] = &[(BODIES, 8), ("sightings", 1)];
/// A table that lives only during the run: `<name>_part`, which the file of that name fills.
struct OfRun {
    name: &'static str,
    /// What follows the name in its `CREATE TABLE`.
    form: &'static str,
    /// The files that say between which of its keys a part is cut and, for one key, between which requests. None: its
    /// statement holds a bounded part of what one key has, and the keys look random, so a part is cut in the middle.
    ends: Option<[&'static str; 2]>,
}
/// The rows of one statement that fills a table of the run: those of `keys`, by the requests `ids`.
#[derive(Clone, Copy)]
struct OfKeys {
    keys: Keys,
    ids: Keys,
}
/// The lists and the requests to vanish of the authors of that month, each once and not beside each event of its author.
const OF_AUTHORS: [OfRun; 2] = [
    OfRun {
        name: "month_lists",
        form: "(pubkey FixedString(32), t_from UInt64, t_to UInt64, known UInt8, relay UInt32) \
         ENGINE = MergeTree ORDER BY (pubkey, t_from, relay)",
        ends: None,
    },
    OfRun {
        name: "month_vanished",
        form: "(author FixedString(32), relay UInt32, until_ca UInt64) ENGINE = MergeTree ORDER BY (author, relay)",
        ends: None,
    },
];
/// What the deletion requests name of the events of that month, when each relay gave them, and the checks of these events:
/// found once for the month, for a slice that looks for them itself reads most of `deletion` and `samples`
/// (docs/spec/statistics.md#deletion-compliance). `deletion_asked` reads the one above it.
const OF_REQUESTS: [OfRun; 4] = [
    OfRun {
        name: "deletion_hits",
        form: "(created_at UInt64, id FixedString(32), author FixedString(32), tk LowCardinality(String), \
         target FixedString(16), until_ca UInt64) ENGINE = MergeTree ORDER BY (created_at, id)",
        ends: None,
    },
    OfRun {
        name: "deletion_asked",
        form: "(author FixedString(32), until_ca UInt64, tk LowCardinality(String), target FixedString(16), relay UInt32, \
         at DateTime64(3, 'UTC')) ENGINE = MergeTree ORDER BY (author, until_ca, tk, target, relay)",
        ends: Some(["deletion_asked_ends", "deletion_request_ends"]),
    },
    OfRun {
        name: "deletion_vanished",
        form: "(author FixedString(32), relay UInt32, until_ca UInt64, at DateTime64(3, 'UTC')) \
         ENGINE = MergeTree ORDER BY (author, relay, until_ca)",
        ends: None,
    },
    OfRun {
        name: "deletion_checked",
        form: "(created_at UInt64, id FixedString(32), relay UInt32, session UInt64, at DateTime64(3, 'UTC'), \
         is_served UInt8, is_known UInt8) ENGINE = MergeTree ORDER BY (created_at, id)",
        ends: None,
    },
];
/// The job lock of `month_events`.
pub(super) const LOCK: &str = "month_events";
/// Two tables of one run: the counts of one set of pairs, per kind and per author.
const ABSENCE: [&str; 2] = ["selective_absence", "selective_absence_author"];

/// The monthly tables, each one below the monthly tables that its file reads: a caller that takes their due months in
/// this order runs `overlap` of a month before its `replication_month`.
pub fn tables() -> Result<[Table; 9], Error> {
    let table = |name, reads| -> Result<Table, Error> {
        Ok(Table {
            name,
            sql: sql::load(name)?,
            sliced: matches!(reads, Reads::Requests | Reads::Expected),
            reads: Some(reads),
        })
    };
    // One file makes both, so either name runs the same step.
    let absence = |name| -> Result<Table, Error> {
        Ok(Table {
            name,
            ..table(ABSENCE[0], Reads::Expected)?
        })
    };
    Ok([
        table(OVERLAP, Reads::StoredSet)?,
        table("seen_only_here", Reads::Lists)?,
        table("replication_month", Reads::Groups)?,
        table("holder_month", Reads::Ranks)?,
        table("author_volume_month", Reads::Authors)?,
        table("deletion_compliance", Reads::Requests)?,
        table("no_holder_left", Reads::Holders)?,
        absence(ABSENCE[0])?,
        absence(ABSENCE[1])?,
    ])
}

/// One monthly table: a `MergeTree` with `PARTITION BY month`.
#[derive(Clone, Copy, Debug)]
pub struct Table {
    pub name: &'static str,
    /// The `INSERT INTO <name>_next … SELECT` of the month `{m}` from `month_events`: every row that it writes has the
    /// month `{m}` (`Table::partition`: a `{m:Date}` reads `YYYYMMDD`) and `as_of` = `{d}`. With `Reads::Authors` it
    /// reads the working table of `author_volume`, and its `{m}` is `YYYYMM`.
    pub sql: &'static str,
    /// The file joins rows of other tables to the events, so it goes slice by slice, as `INSERT INTO <name>_slice …
    /// SELECT` (`Sliced::sql`). The rows of one key from two slices stay apart, and the read sums them.
    pub sliced: bool,
    pub reads: Option<Reads>,
}

impl Table {
    /// The tables that a run writes, in the same order whichever of them it is for. Each one is locked, replaced, failed
    /// and kept with the others, so all of them hold the same runs.
    pub(super) fn step(self) -> Vec<&'static str> {
        match self.reads {
            Some(Reads::Expected) => ABSENCE.to_vec(),
            _ => vec![self.name],
        }
    }

    /// The derived tables whose rows a run reads.
    pub(super) fn after(self) -> &'static [&'static str] {
        match self.reads {
            Some(Reads::Authors) => &["kind_day"],
            // `current` and `deletion` give the causes of the removals in `month_events`, `write_relay_span` the lists.
            Some(Reads::Groups) => &[
                "relay_day",
                "current",
                "deletion",
                "write_relay_span",
                OVERLAP,
            ],
            _ => &["relay_day", "current", "deletion", "write_relay_span"],
        }
    }

    /// Whether the rows count the relays of each event, so that another relay map gives other rows, and are made from
    /// `month_events`. Else they count the events alone, and the table is kept with provenance `off` too.
    pub(super) fn relays(self) -> bool {
        self.reads != Some(Reads::Authors)
    }

    /// The file that reads how much a month got (`Growth`).
    fn growth(self) -> &'static str {
        match self.reads {
            Some(Reads::Authors) => "month_volume",
            // It counts the relays that still hold an event, so a removal moves its numbers too.
            Some(Reads::Groups) => "month_pairs_held",
            Some(Reads::Requests | Reads::Holders | Reads::Expected) => "month_audited",
            _ => "month_pairs",
        }
    }

    /// The prune actions that remove a month whole from what a run reads.
    pub(super) fn removals(self) -> &'static [&'static str] {
        if self.relays() {
            FROM_SIGHTINGS
        } else {
            FROM_EVENTS
        }
    }

    /// Whether the column `month` is a `Date`, the first day of the month, and not the partition value of `created_at`.
    /// Such a table has no row of the time before 2020 or from 2040.
    fn dated(self) -> bool {
        matches!(self.reads, Some(Reads::Ranks | Reads::Authors))
    }

    /// The id of the partition of `month`: the value of the column `month` as text, `YYYYMM` or `YYYYMMDD`
    /// (docs/spec/statistics.md#month-replace). `None`: the table has no row of that month.
    pub(super) fn partition(self, month: u32) -> Option<u32> {
        match month {
            _ if !self.dated() => Some(month),
            0 | 1 => None,
            _ => Some(month * 100 + 1),
        }
    }

    /// The month of a row as a partition value of `created_at`, in SQL.
    pub(super) fn month(self) -> &'static str {
        if self.dated() { OF_DATE } else { "month" }
    }
}

/// What the file of a table reads beside the record. A run reads it once, so every slice of a month has the same, and
/// gives it to the file as parameters or, a list of any length, as rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reads {
    /// `{top}`: the stored set of `overlap`.
    StoredSet,
    /// `{relays}` and `{groups}`: the content groups of the rows of the month in `overlap`.
    Groups,
    /// No parameter: what the author of an event declared at its time.
    Lists,
    /// The relays of the month in the order of their events: the `rank` rows in `holder_month_next`.
    Ranks,
    /// No parameter: the working table of `author_volume`, which has the events of each author of the month.
    Authors,
    /// No parameter: the targets of the deletion requests, from the tables of `OF_REQUESTS`, and what a check or an audit
    /// found of them later.
    Requests,
    /// No parameter: the removals of the month with their causes, and the audits that could find one.
    Holders,
    /// No parameter. As `Holders`, and what each relay states: `absence` fills its working table with the file, and
    /// counts two tables from that.
    Expected,
}

impl Reads {
    /// The parameters of a run of `month` that has made its `<table>_next`; `of`: its partition `{m}` and its last insert day
    /// `{d}`.
    async fn params(
        self,
        job: Job<'_>,
        session: &Session,
        month: u32,
        of: Params<'_>,
    ) -> Result<Vec<(&'static str, Value)>, Error> {
        match self {
            Reads::StoredSet => {
                const FILE: &str = "overlap_top";
                let params = [of, &[("top_relays", TOP_RELAYS.into())]].concat();
                let top: Vec<u32> = run::rows(job, sql::load(FILE)?, &params, FILE).await?;
                Ok(vec![("top", top.into())])
            }
            Reads::Groups => {
                const FILE: &str = "content_groups";
                let groups = [
                    ("group_containment", GROUP_CONTAINMENT.into()),
                    ("group_min_shared", GROUP_MIN_SHARED.into()),
                ];
                let params = [of, &groups].concat();
                let groups: Vec<(u32, u32)> =
                    run::rows(job, sql::load(FILE)?, &params, FILE).await?;
                let (relays, groups): (Vec<u32>, Vec<u32>) = groups
                    .into_iter()
                    .filter(|(relay, group)| relay != group)
                    .unzip();
                Ok(vec![("relays", relays.into()), ("groups", groups.into())])
            }
            Reads::Ranks => {
                const FILE: &str = "holder_month_rank";
                const GROUPS: &str = "holder_groups";
                run::statement(job, session, sql::load(FILE)?, of, FILE).await?;
                place::renew(job.store, GROUPS).await?;
                run::statement(job, session, sql::load(GROUPS)?, of, GROUPS).await?;
                Ok(Vec::new())
            }
            Reads::Requests => {
                let of_month = seconds(month)?;
                let ends = [
                    ("first", (*of_month.start()).into()),
                    ("last", (*of_month.end()).into()),
                ];
                of_run(job, session, &OF_REQUESTS, &[of, &ends].concat()).await?;
                Ok(Vec::new())
            }
            Reads::Lists | Reads::Authors | Reads::Holders | Reads::Expected => Ok(Vec::new()),
        }
    }
}

fn restricted() -> (&'static str, Value) {
    ("restricted", RESTRICTED.map(|k| k.0).to_vec().into())
}

/// What a run did with its tables.
#[derive(Debug, Default)]
pub struct Ran {
    pub done: Vec<(&'static str, Run)>,
    /// A rebuild or another run holds them, and nothing changed.
    pub busy: Vec<&'static str>,
    pub failed: Vec<(&'static str, Error)>,
}

/// What a run did with the month of a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Run {
    /// The rows of the month are those of this run, up to this insert day.
    Done { as_of: Day },
    /// The month keeps its rows: the prune action with this id removed its source.
    Kept { prune: u64 },
}

/// The last run of each month: its `as_of`, the checkpoint of the job row `monthly:<table>`. A month that wrote no row
/// is in it too.
type Runs = BTreeMap<u32, u16>;

/// `Growth::names` of each month at its last run, the checkpoint of the job row `names:<table>`.
type Names = BTreeMap<u32, u64>;

/// One month of `Table::growth`.
#[derive(Row, Deserialize)]
struct Growth {
    month: u32,
    /// What the table reads of the month, each with its size up to the last insert day and at the last run, 0 with no
    /// run: the pairs, or the events.
    inputs: Vec<(u64, u64)>,
    /// A number over the NIP and the family of each kind that the month had at its last run; 0 where the rows of a table
    /// name none.
    names: u64,
}

/// The months with a due table, the one with the oldest run of a table first and those that failed last, each with these
/// tables, in the order in which they read each other: what `run` takes at once.
pub async fn waiting(job: Job<'_>, session: &Session) -> Result<Vec<(u32, Vec<Table>)>, Error> {
    /// Whether the month failed, and the oldest last run of its tables.
    type Turn = (bool, Option<u16>);
    let mut months: BTreeMap<u32, (Turn, Vec<Table>)> = BTreeMap::new();
    for table in tables()? {
        let due = due_since(job, session, table).await?;
        let failed = forget(job, session, table, &due).await?;
        for (last, month) in due {
            let last = (failed.contains(&month), last);
            let (turn, tables) = months.entry(month).or_insert((last, Vec::new()));
            *turn = (turn.0 || last.0, turn.1.min(last.1));
            tables.push(table);
        }
    }
    let ran = last_runs(session, OVERLAP).await?;
    let mut waiting = Vec::new();
    for (month, (turn, mut tables)) in months {
        // The groups of a month come from the last run of `overlap` for it, which can be this one.
        if !ran.contains_key(&month) && !tables.iter().any(|table| table.name == OVERLAP) {
            tables.retain(|table| table.reads != Some(Reads::Groups));
        }
        if !tables.is_empty() {
            waiting.push((turn, month, tables));
        }
    }
    waiting.sort_by_key(|&(turn, month, _)| (turn, month));
    Ok(waiting
        .into_iter()
        .map(|(_, month, tables)| (month, tables))
        .collect())
}

/// The months of `table` that are due, the oldest run first and before it the months that never ran: a month that has
/// ended runs, and runs again 30 days after its last run when it got 1% more pairs or events since, or for a table that
/// counts them after the removals when the relays removed 1% of its pairs, or for a table of what audits and checks found
/// when the rows of one of them grew by 1%, and at once when a release moved one of its kinds to another NIP or family, and
/// for a relay map by the rule of its marks (`marks`). The month that `keep` has announced waits no 30 days and
/// for no other month: it goes a day after that, so this run is its last. A month that is kept is never due, nor is one of which the table has
/// no row, nor is any while the table is rebuilt or has no `derived` row, which a rebuild makes.
pub async fn due(job: Job<'_>, session: &Session, table: Table) -> Result<Vec<u32>, Error> {
    let due = due_since(job, session, table).await?;
    Ok(due.into_iter().map(|(_, month)| month).collect())
}

/// `due`, each month with its last run; none for the one that `keep` has announced, so that it goes first.
async fn due_since(
    job: Job<'_>,
    session: &Session,
    table: Table,
) -> Result<Vec<(Option<u16>, u32)>, Error> {
    let Some(row) = derived::get(&session.pg, table.name).await? else {
        return Ok(Vec::new());
    };
    let Some(day) = as_of(session, table).await? else {
        return Ok(Vec::new());
    };
    if row.state == State::Rebuilding {
        return Ok(Vec::new());
    }
    let runs = last_runs(session, table.name).await?;
    let names: Names = position(session, &names_of(table.name)).await?;
    let marks = Marks::of(session, &row).await?;
    let goes = keep::goes_next(session).await?;
    let mut due = Vec::new();
    for got in growth(job, table, &runs, day).await? {
        let month = got.month;
        let kept = i32::try_from(month).is_ok_and(|m| row.kept_months.contains(&m));
        if kept || table.partition(month).is_none() || !ended(month, day)? {
            continue;
        }
        let last = runs.get(&month).copied();
        let moved = names.get(&month).copied().unwrap_or(0) != got.names;
        let grew = |last| {
            let days = if goes == Some(month) {
                AGAIN_DAYS
            } else {
                day - Day::from(last)
            };
            let mut inputs = got.inputs.iter();
            inputs.any(|&(now, at_run)| again(days, now, at_run))
                || marks.is_due(month, days, got.inputs.first().map_or(0, |input| input.0))
        };
        if last.is_none_or(|last| moved || grew(last)) {
            due.push((last.filter(|_| goes != Some(month)), month));
        }
    }
    due.sort_unstable();
    Ok(due)
}

/// Whether `table` holds the two last ended months at the insert day `day` as their newest runs that are due at it count
/// them: a month that waits for a run would give the value of an earlier cut.
pub(in crate::stats) async fn stands(
    job: Job<'_>,
    session: &Session,
    table: Table,
    day: Day,
) -> Result<bool, Error> {
    let row = derived::get(&session.pg, table.name).await?;
    let built = row.is_some_and(|row| row.state != State::Rebuilding);
    if !built || as_of(session, table).await? != Some(day) {
        return Ok(false);
    }
    let last = whole::last_ended(day)?;
    let before = if last % 100 == 1 { last - 89 } else { last - 1 };
    let due = due(job, session, table).await?;
    Ok(!due.iter().any(|month| [last, before].contains(month)))
}

/// The events of the month of a run, in `month_events`, for the statements that go slice by slice.
struct Pass {
    /// The last insert day that they are read up to: the `as_of` of every table of the run.
    d: u16,
    by: &'static [Counted<'static>],
    /// The parts of at most K rows of `by`.
    slices: Vec<Slice>,
}

impl Pass {
    async fn cut(
        job: Job<'_>,
        by: &'static [Counted<'static>],
        d: u16,
        of_month: RangeInclusive<u64>,
        k: u64,
    ) -> Result<Pass, Error> {
        let counts = count(job, by, (0, d), of_month, k).await?;
        let slices = slices(&counts.cells(k), k);
        Ok(Pass { d, by, slices })
    }
}

/// Computes `month` of `tables`, and of the other tables of their steps, from the record rows up to their last insert day
/// (`as_of`), and puts it in place of the month before. It reads the events of the month once for
/// all of them, one part of at most `k` rows at a time. A table that fails holds back no other one; an error of the
/// events themselves is the error of the call.
pub async fn run(
    job: Job<'_>,
    session: &Session,
    tables: &[Table],
    month: u32,
    k: u64,
) -> Result<Ran, Error> {
    let mut ran = Ran::default();
    let mut held = Vec::new();
    let mut steps: Vec<Table> = Vec::new();
    for &table in tables {
        if steps.iter().any(|step| step.step() == table.step()) {
            continue;
        }
        let locks: Vec<String> = (table.step().iter())
            .map(|name| format!("rebuild:{name}"))
            .chain(table.relays().then(|| LOCK.to_owned()))
            .collect();
        if try_locks(session, &locks).await? {
            held.extend(locks);
            steps.push(table);
        } else {
            ran.busy.extend(table.step());
        }
    }
    let done = months_of(job, session, &steps, month, k, &mut ran).await;
    unlock(session, &held).await?;
    done.map(|()| ran)
}

/// Takes every one of `locks`, or none.
async fn try_locks(session: &Session, locks: &[String]) -> Result<bool, Error> {
    for (i, lock) in locks.iter().enumerate() {
        if !session.try_lock(lock).await? {
            unlock(session, &locks[..i]).await?;
            return Ok(false);
        }
    }
    Ok(true)
}

/// The work of `run`, under the locks of the tables of `steps`.
async fn months_of(
    job: Job<'_>,
    session: &Session,
    steps: &[Table],
    month: u32,
    k: u64,
    ran: &mut Ran,
) -> Result<(), Error> {
    let mut of_pass: Vec<Table> = Vec::new();
    for &table in steps {
        // A month that is kept needs no events.
        let removed = match table.relays() {
            true => source_removed(job, table, month).await.map(Some),
            false => Ok(None),
        };
        match removed {
            Ok(Some(None)) => of_pass.push(table),
            Ok(_) => took(job, session, table, month, None, k, ran).await,
            Err(error) => {
                failed(job, session, table, month, &error).await;
                ran.failed.push((table.name, error));
            }
        }
    }
    let Some(&first) = of_pass.first() else {
        return Ok(());
    };
    let pass = match pass(job, session, first, month, k).await {
        Ok(pass) => pass,
        Err(error) => {
            for table in of_pass {
                failed(job, session, table, month, &error).await;
            }
            return Err(error);
        }
    };
    for table in of_pass {
        took(job, session, table, month, Some(&pass), k, ran).await;
    }
    session.prove().await?;
    for table in [BODIES, EVENTS] {
        place::renew(job.store, table).await?;
    }
    for of in OF_AUTHORS.iter().chain(&OF_REQUESTS) {
        place::drop_part(job.store, of.name).await?;
        // The rows of its last statement, which can be all.
        place::drop_slice(job.store, session, of.name).await?;
    }
    Ok(())
}

/// Fills `month_events` with `month`, from one copy of its bodies, for `table` and the others that read it: all of them
/// have one last insert day.
async fn pass(
    job: Job<'_>,
    session: &Session,
    table: Table,
    month: u32,
    k: u64,
) -> Result<Pass, Error> {
    let day = as_of(session, table).await?;
    let day = day.ok_or_else(|| waits(table))?;
    let d = u16::try_from(day).map_err(|_| Error::NoInsertDay { day })?;
    session.prove().await?;
    for table in [BODIES, EVENTS] {
        place::renew(job.store, table).await?;
    }
    let copy = Sliced {
        target: Target::Working(BODIES),
        sql: sql::load(BODIES)?,
        params: &[("d", d.into())],
        tables: &[("events", 1)],
        days: (0, d),
    };
    let of_month = seconds(month)?;
    let pieces = pieces(job, "events", (0, d), of_month.clone(), k).await?;
    copied(job, session, copy, &pieces).await?;
    let params = [
        ("d", d.into()),
        ("first", (*of_month.start()).into()),
        ("last", (*of_month.end()).into()),
    ];
    of_run(job, session, &OF_AUTHORS, &params).await?;
    let filled = Pass::cut(job, FILLED_BY, d, of_month.clone(), k).await?;
    let params = [("d", d.into()), restricted()];
    let target = Target::Working(EVENTS);
    in_slices(job, session, sql::load(EVENTS)?, target, &params, &filled).await?;
    Pass::cut(job, JOINED_BY, d, of_month, k).await
}

impl OfKeys {
    fn bounds(self) -> Vec<(&'static str, Value)> {
        let mut bounds = self.keys.bounds();
        bounds.extend([
            ("i", hex::encode(self.ids.p).into()),
            ("j", hex::encode(self.ids.q).into()),
        ]);
        bounds
    }
}

impl OfRun {
    /// `part` in two, which hold its rows; none: it cannot be cut. The parts of one key by its requests can each have a row for
    /// one relay: who reads the table takes the first of them.
    async fn cut(
        &self,
        job: Job<'_>,
        params: Params<'_>,
        part: OfKeys,
    ) -> Result<Vec<OfKeys>, Error> {
        let of_keys = |keys| OfKeys { keys, ..part };
        let Some([keys, ids]) = self.ends else {
            return Ok(part.keys.halves().into_iter().map(of_keys).collect());
        };
        let params = [params, &part.bounds()].concat();
        if let Some(at) = halves(job, keys, &params).await? {
            return Ok(part.keys.cut(at).map(of_keys).into());
        }
        let at = halves(job, ids, &params).await?;
        let of_ids = |ids| OfKeys { ids, ..part };
        Ok(at.map_or_else(Vec::new, |at| part.ids.cut(at).map(of_ids).into()))
    }
}

/// Makes these tables, each whole or, when it does not fit, in parts of its keys: a file reads the month from its `first` to
/// its `last` second in each part, so no part ends inside a second.
async fn of_run(
    job: Job<'_>,
    session: &Session,
    tables: &[OfRun],
    params: Params<'_>,
) -> Result<(), Error> {
    for of in tables {
        session.prove().await?;
        place::part(job.store, of.name, of.form).await?;
        let statement = Statement {
            target: Target::Part(of.name),
            sql: sql::load(of.name)?,
            params,
        };
        let whole = OfKeys {
            keys: Keys::ALL,
            ids: Keys::ALL,
        };
        let cut = |part| -> Cut<'_, OfKeys> { Box::pin(of.cut(job, params, part)) };
        in_parts(job, session, statement, whole, OfKeys::bounds, cut).await?;
    }
    Ok(())
}

/// Runs one table and writes into `ran` how.
async fn took(
    job: Job<'_>,
    session: &Session,
    table: Table,
    month: u32,
    pass: Option<&Pass>,
    k: u64,
    ran: &mut Ran,
) {
    match locked(job, session, table, month, pass, k).await {
        Ok(run) => ran.done.extend(table.step().into_iter().map(|t| (t, run))),
        Err(error) => {
            failed(job, session, table, month, &error).await;
            ran.failed.push((table.name, error));
        }
    }
}

/// With an engine or the session gone this write fails too, and the first error says what happened. A run that ended at
/// the history guard is no failure.
async fn failed(job: Job<'_>, session: &Session, table: Table, month: u32, error: &Error) {
    if matches!(error, Error::HistoryGuard) {
        return;
    }
    for name in table.step() {
        failed::note(session, name, Piece::Month(month), error).await;
        let _ = session
            .change(job, name, |row| row.state = State::Failed)
            .await;
    }
}

async fn unlock(session: &Session, locks: &[String]) -> Result<(), Error> {
    for lock in locks {
        session.unlock(lock).await?;
    }
    Ok(())
}

/// The months of `table` that a rebuild runs, the oldest first: each one that has ended
/// (docs/spec/statistics.md#rebuild). A month that ran before and has nothing any more is one of them: its run leaves it
/// empty.
pub async fn months(job: Job<'_>, session: &Session, table: Table) -> Result<Vec<u32>, Error> {
    let day = as_of(session, table).await?;
    let day = day.ok_or_else(|| waits(table))?;
    let runs = last_runs(session, table.name).await?;
    let growth = growth(job, table, &runs, day).await?;
    let mut months: Vec<u32> = growth.iter().map(|got| got.month).collect();
    months.extend(runs.keys());
    months.sort_unstable();
    months.dedup();
    let mut done = Vec::new();
    for month in months {
        if table.partition(month).is_some() && ended(month, day)? {
            done.push(month);
        }
    }
    Ok(done)
}

/// Computes `month` of one table, under its lock.
async fn locked(
    job: Job<'_>,
    session: &Session,
    table: Table,
    month: u32,
    pass: Option<&Pass>,
    k: u64,
) -> Result<Run, Error> {
    let partition = table.partition(month).ok_or(Error::NoMonth { month })?;
    if let Some(prune) = source_removed(job, table, month).await? {
        return keep(job, session, table, month, prune).await;
    }
    let day = match pass {
        Some(pass) => pass.d.into(),
        None => as_of(session, table).await?.ok_or_else(|| waits(table))?,
    };
    let d = u16::try_from(day).map_err(|_| Error::NoInsertDay { day })?;
    if table.reads == Some(Reads::Groups)
        && !last_runs(session, OVERLAP).await?.contains_key(&month)
    {
        return Err(Error::NoOverlap { month });
    }
    // Read before the first statement: a map that is loaded later moves the month again, and so does one that a table
    // that this one reads does not have yet.
    let mut canon = loaded(job).await?;
    for step in (STEPS.iter()).filter(|step| step.relays && table.after().contains(&step.table)) {
        let row = derived::get(&session.pg, step.table).await?;
        canon = canon.min(row.map_or(0, |row| row.canon));
    }
    let mut nexts = Vec::new();
    for name in table.step() {
        nexts.push(place::next(job.store, name).await?);
    }
    let mut params = vec![("m", partition.into()), ("d", d.into())];
    if let Some(reads) = table.reads {
        params.extend(reads.params(job, session, month, &params).await?);
    }
    let mut names = 0;
    match (table.reads, pass) {
        (Some(Reads::Expected), Some(pass)) => {
            absence::fill(job, session, table, &params, month, pass).await?;
        }
        (_, Some(pass)) if table.sliced => {
            let target = Target::Next(table.name);
            in_slices(job, session, table.sql, target, &params, pass).await?;
        }
        (_, Some(_)) => run::statement(job, session, table.sql, &params, table.name).await?,
        (_, None) => {
            // Read before the kinds of the statement: a release that moves one between the two makes the month due.
            let growth = growth(job, table, &Runs::from([(month, d)]), day).await?;
            let got = growth.iter().find(|got| got.month == month);
            names = got.map_or(0, |got| got.names);
            author_volume::fill(job, session, table, (month, d), k).await?;
        }
    }
    // A prune writes its row before it removes the first one. So with no row here, no statement missed a removed row.
    if let Some(prune) = source_removed(job, table, month).await? {
        return keep(job, session, table, month, prune).await;
    }
    let mut on_disk = Vec::new();
    for next in nexts {
        on_disk.push(run::settled(job, session, next).await?);
    }
    // The rows go in place only while the lock is held: a rebuild could fill the same `<table>_next`.
    session.prove().await?;
    for next in on_disk {
        place::replace_partition(job.store, next, partition, day).await?;
    }
    for name in table.step() {
        let is_whole = failed::settle(session, name, Piece::Month(month)).await?;
        session
            .change(job, name, |row| {
                row.done_ins = row.done_ins.max(day);
                end_failure(row, is_whole);
            })
            .await?;
    }
    if table.reads == Some(Reads::Authors) {
        put(session, &names_of(table.name), month, names).await?;
    }
    for name in table.step() {
        put(session, &monthly(name), month, d).await?;
    }
    marks::end(job, session, table, month, canon).await?;
    Ok(Run::Done { as_of: day })
}

/// Fills `target` with the file `sql`, one slice of the month at a time.
async fn in_slices(
    job: Job<'_>,
    session: &Session,
    sql: &str,
    target: Target,
    params: Params<'_>,
    pass: &Pass,
) -> Result<(), Error> {
    let fill = Sliced {
        target,
        sql,
        params,
        tables: pass.by,
        days: (0, pass.d),
    };
    for &slice in &pass.slices {
        sliced(job, session, fill, slice).await?;
    }
    Ok(())
}

/// Leaves the rows of `month` as they are and names it in `kept_months`.
async fn keep(
    job: Job<'_>,
    session: &Session,
    table: Table,
    month: u32,
    prune: u64,
) -> Result<Run, Error> {
    let kept = i32::try_from(month).map_err(|_| Error::NoMonth { month })?;
    for name in table.step() {
        let is_whole = failed::settle(session, name, Piece::Month(month)).await?;
        session
            .change(job, name, |row| {
                if !row.kept_months.contains(&kept) {
                    row.kept_months.push(kept);
                    row.kept_months.sort_unstable();
                }
                end_failure(row, is_whole);
            })
            .await?;
    }
    marks::end(job, session, table, month, i32::MAX).await?;
    Ok(Run::Kept { prune })
}

/// A table is `ok` again only when none of its months is failed. A rebuild ends its state itself, after its last month.
fn end_failure(row: &mut Derived, is_whole: bool) {
    if row.state == State::Failed && is_whole {
        row.state = State::Ok;
    }
}

/// A failed month of `table` that is not one of the months `due` runs no more, as one whose source grew less than 1% since
/// a removal: its failure ends. A rebuild makes every month again, and ends them itself. Returns the failed months.
async fn forget(
    job: Job<'_>,
    session: &Session,
    table: Table,
    due: &[(Option<u16>, u32)],
) -> Result<Vec<u32>, Error> {
    let is_due = |month: &u32| due.iter().any(|(_, due)| due == month);
    let failed = failed::months(session, table.name).await?;
    let (failed, over): (Vec<u32>, Vec<u32>) = failed.into_iter().partition(is_due);
    let lock = [format!("rebuild:{}", table.name)];
    if over.is_empty() || !try_locks(session, &lock).await? {
        return Ok(failed);
    }
    let row = derived::get(&session.pg, table.name).await?;
    if row.is_some_and(|row| row.state != State::Rebuilding) {
        let mut is_whole = false;
        for month in over {
            is_whole = failed::settle(session, table.name, Piece::Month(month)).await?;
        }
        session
            .change(job, table.name, |row| end_failure(row, is_whole))
            .await?;
    }
    unlock(session, &lock).await?;
    Ok(failed)
}

/// The last insert day of a run: the last one that every table of the day job that it reads holds, so an event that a
/// relay dropped has its cause, and a month is compared with its last run by the same days. `None`: one of these tables is
/// not built yet, or is built again now.
async fn as_of(session: &Session, table: Table) -> Result<Option<Day>, Error> {
    let mut last: Option<Day> = None;
    // `overlap` is no table of the day job, and a run asks for its month (`Error::NoOverlap`).
    for read in table.after().iter().filter(|read| **read != OVERLAP) {
        match derived::get(&session.pg, read).await? {
            Some(row) if row.state != State::Rebuilding => {
                last = Some(last.map_or(row.done_ins, |last| last.min(row.done_ins)));
            }
            _ => return Ok(None),
        }
    }
    Ok(last)
}

fn waits(table: Table) -> Error {
    Error::Waits {
        table: table.name.to_owned(),
    }
}

/// The months of `table` that ran before.
pub(super) async fn ran(session: &Session, table: Table) -> Result<Vec<u32>, Error> {
    let runs = last_runs(session, table.name).await?;
    Ok(runs.into_keys().collect())
}

fn names_of(table: &str) -> String {
    format!("names:{table}")
}

async fn last_runs(session: &Session, table: &str) -> Result<Runs, Error> {
    position(session, &monthly(table)).await
}

/// The position of the job `name`, by month; none yet: no month.
async fn position<T: DeserializeOwned>(
    session: &Session,
    name: &str,
) -> Result<BTreeMap<u32, T>, Error> {
    match session.position(name).await? {
        Some(months) => serde_json::from_value(months).map_err(Error::Json),
        None => Ok(BTreeMap::new()),
    }
}

/// Sets `month` in the position of the job `name` to `value`.
async fn put<T: DeserializeOwned + Serialize>(
    session: &Session,
    name: &str,
    month: u32,
    value: T,
) -> Result<(), Error> {
    let mut months: BTreeMap<u32, T> = position(session, name).await?;
    months.insert(month, value);
    let months = serde_json::to_value(&months).map_err(Error::Json)?;
    session.set_position(name, &months).await
}

/// What each month got up to `day`, and up to its last run.
async fn growth(job: Job<'_>, table: Table, runs: &Runs, day: Day) -> Result<Vec<Growth>, Error> {
    let file = table.growth();
    let months: Vec<u32> = runs.keys().copied().collect();
    let days: Vec<u16> = runs.values().copied().collect();
    let params = [
        ("d", day.into()),
        ("months", months.into()),
        ("runs", days.into()),
    ];
    run::rows(job, sql::load(file)?, &params, file).await
}

/// The first prune action that removed `month` whole from a table that a run of `table` reads. A `running` one counts: it
/// removes rows already.
async fn source_removed(job: Job<'_>, table: Table, month: u32) -> Result<Option<u64>, Error> {
    let removed = removed(job, table.removals()).await?;
    Ok(removed
        .iter()
        .find(|(m, _)| *m == month)
        .map(|&(_, prune)| prune))
}

/// Whether a month runs again `days` after its last run, with an input of the size `now`, and `at_run` then.
fn again(days: Day, now: u64, at_run: u64) -> bool {
    let new = u128::from(now.saturating_sub(at_run));
    days >= AGAIN_DAYS && new > 0 && new * 100 >= u128::from(at_run) * AGAIN_PERCENT
}

/// Whether `month` ended before the insert day `day` began. The months from 2040 are one partition with no end.
fn ended(month: u32, day: Day) -> Result<bool, Error> {
    let day = u64::try_from(day).unwrap_or(0);
    Ok(*seconds(month)?.end() < day.saturating_mul(86_400))
}

/// The seconds of `created_at` in the partition `month`.
pub(super) fn seconds(month: u32) -> Result<RangeInclusive<u64>, Error> {
    let partition = Partition::new(month).ok_or(Error::NoMonth { month })?;
    Ok(partition.seconds())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{again, ended, tables};

    // Property: a month has ended on the first day after it, never on its last one, and the months from 2040 never; a
    // number that is no month is an error. Source of truth: the day numbers of `date -u`, and
    // docs/spec/data.md#conventions.
    #[test]
    fn end_of_a_month() {
        // 2026-12-31 and 2027-01-01.
        assert!(!ended(202_612, 20_818).unwrap());
        assert!(ended(202_612, 20_819).unwrap());
        assert!(ended(0, 20_819).unwrap());
        assert!(!ended(1, 65_535).unwrap());
        assert!(ended(202_613, 20_819).is_err());
    }

    // Property: the partition of a month is named by the value of the column `month`: the partition value of `created_at`,
    // or the first day of the month as a `Date`, which has no partition for the time before 2020 and from 2040. Source of
    // truth: docs/spec/statistics.md#month-replace.
    #[test]
    fn partition_of_a_month() {
        for table in tables().unwrap() {
            let of = [0, 1, 202_001, 203_912].map(|month| table.partition(month));
            let expected = if ["holder_month", "author_volume_month"].contains(&table.name) {
                [None, None, Some(20_200_101), Some(20_391_201)]
            } else {
                [Some(0), Some(1), Some(202_001), Some(203_912)]
            };
            assert_eq!(of, expected, "{}", table.name);
        }
    }

    // Property: a month runs again at 30 days and 1% more pairs, both at their limit, and not below one of them; with
    // no pair at its last run the first pair is enough, and with no new pair it never runs. Source of truth:
    // docs/spec/statistics.md#monthly-hold.
    #[test]
    fn again_at_both_limits() {
        assert!(again(30, 1_010, 1_000));
        assert!(!again(29, 1_010, 1_000));
        assert!(!again(30, 1_009, 1_000));
        assert!(again(400, 1, 0));
        assert!(!again(400, 0, 0));
        assert!(!again(400, 990, 1_000));
        assert!(again(30, u64::MAX, u64::MAX / 2));
    }
}
