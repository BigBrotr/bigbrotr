//! The steps of the day job: one table each, in the order of docs/spec/statistics.md#day-job. A new table is an entry
//! of `STEPS` and its SQL files.

use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_core::url::canonical;
use bigbrotr_store::pg::rows::derived::State;
use clickhouse::Row;
use serde::{Deserialize, Serialize};

use super::pass::{EVENTS, FACETS, NEW, PAIRS, RECORD, TAGS};
use crate::Error;
use crate::stats::run::place::Target;
use crate::stats::run::{
    self, FROM_SIGHTINGS, Job, Limits, Params, Session, Slice, Sliced, place, sliced,
};
use crate::stats::sql;

/// How the rows of `<table>_next` go in place (docs/spec/statistics.md#in-place).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::stats) enum Place {
    /// The rows of the day are added. The same rows added again change no answer of the table.
    Attach,
    /// The rows of the day are added to a `sum` table, once (docs/spec/statistics.md#sum-once).
    Once,
    /// A fresh copy replaces the table.
    Whole,
}

/// What writes the rows of a step into `<table>_next`. A name is a file of `crates/jobs/sql/`.
#[derive(Clone, Copy, Debug)]
enum Fill {
    /// One statement for the insert days.
    File(&'static str),
    /// One statement on the record itself, no working table, for the insert days and the `created_at` `{a}` to `{b}`, cut
    /// where it does not fit; and one that reads windows, which have no id to cut by. The rows go into `<table>_part`.
    Range {
        file: &'static str,
        windows: Option<&'static str>,
    },
    /// The statements of a table of facets, with the bound of free text.
    Facets(&'static [&'static str]),
    /// One statement per slice of the working tables, for a step that joins two of them: the join of a whole day does not
    /// fit one statement. The rows go into `<table>_part` (docs/spec/statistics.md#parts).
    Slices(&'static str),
    /// One statement per period: `{period}` is `day`, `week` and `month`.
    Periods(&'static str),
    /// One statement per class of `relay_list_stats`: `{class}`.
    Classes(&'static str),
    /// One statement per first byte `{c}` of the authors with a current version of `kind`.
    Chunks { kind: u16, file: &'static str },
    /// `relay_list`: the chunks of the authors with a current kind 10002, through the URL rules.
    RelayList,
    /// One statement per first byte `{c}` of the authors with a version of `kind`, current or not.
    Versions { kind: u16, file: &'static str },
    /// `write_relay_span`: every kind 10002 version, by the first byte of its author, through the URL rules.
    WriteRelays,
    /// The coverage of the sessions that ended on the insert days, with the `since` of the configuration of the last one.
    Sessions(&'static str),
    /// One statement on `samples`, for the insert days and the `asked_at` months `{m1}` to `{m2}`.
    Samples(&'static str),
    /// `deletion`: the kind 5 by one statement, the kind 62 through the URL rules.
    Deletion,
    /// `relay_reach`: one statement per day of the census (`census_days`), whatever the insert days of the record.
    Reach,
}

/// One table of the day job.
#[derive(Debug)]
pub(in crate::stats) struct Step {
    pub(in crate::stats) table: &'static str,
    /// The working tables that hold what the step reads, with those that they are made from, and `FACETS` for the facets
    /// of `day_new`.
    pub(in crate::stats) pass: &'static [&'static str],
    /// The rows count canonical relays, or compare them, so another relay map gives other rows.
    pub(in crate::stats) relays: bool,
    /// The month of `created_at` that a row is of, or of `asked_at` when it counts `samples`, as a partition value; `None`:
    /// a row has no such time.
    pub(in crate::stats) month: Option<&'static str>,
    /// The tables that the step reads, so their steps of the day come first.
    pub(in crate::stats) after: &'static [&'static str],
    pub(in crate::stats) place: Place,
    fill: Fill,
}

impl Step {
    /// Whether the step reads the working tables.
    pub(super) fn reads_pass(&self) -> bool {
        !self.pass.is_empty()
    }

    /// Whether a rebuild fills the table one month at a time, of `created_at` or `asked_at`: the working tables, the
    /// record itself or `samples` give all of its rows. `active_authors` also reads the working tables, but to find the
    /// periods of a day: it is made from the whole of `author_day`.
    pub(in crate::stats) fn by_month(&self) -> bool {
        self.of_samples()
            || matches!(self.fill, Fill::Range { .. })
            || (self.reads_pass() && !matches!(self.fill, Fill::Periods(_)))
    }

    /// Whether the rows count `samples`, whose months are those of `asked_at`.
    pub(in crate::stats) fn of_samples(&self) -> bool {
        matches!(self.fill, Fill::Samples(_))
    }

    /// What a row of one month needs of events that can lie in another month of the record: once a prune has removed that
    /// month, a rebuild counts the row otherwise, or not at all (docs/spec/statistics.md#relay-lag, #delay-first).
    pub(in crate::stats) fn depends_on(&self) -> Option<&'static str> {
        match self.table {
            "relay_lag" => Some("the relay list of its author"),
            "delay_first" => Some("the other events of its burst"),
            _ => None,
        }
    }

    /// Whether the rows of the table count the sightings of an event, so it loses a month with them; another table of
    /// `created_at` months loses it with the events.
    pub(in crate::stats) fn of_sightings(&self) -> bool {
        matches!(self.fill, Fill::Range { .. }) || self.pass.contains(&PAIRS)
    }

    /// Whether the months of the table wait for a table that is filled by months itself: `relay_removal_month`, whose
    /// causes read the whole of `current` and `deletion`.
    pub(in crate::stats) fn after_months(&self) -> bool {
        let read = |step: &&Step| self.after.contains(&step.table);
        self.by_month() && STEPS.iter().filter(read).any(Step::by_month)
    }

    /// Whether the table is of the days of the census (`census_days`).
    pub(in crate::stats) fn of_census(&self) -> bool {
        matches!(self.fill, Fill::Reach)
    }

    /// What follows the name of `<table>_part` in its `CREATE TABLE`, for a table of which two statements of one fill, for
    /// two slices or for two months of a rebuild, can write the same key (docs/spec/statistics.md#parts).
    pub(in crate::stats) fn part(&self) -> Option<&'static str> {
        match self.table {
            "author_relay" => Some("AS author_relay ENGINE = MergeTree ORDER BY (pk8, relay, ins)"),
            "author_counts" => Some("AS author_counts ENGINE = MergeTree ORDER BY (pubkey, ins)"),
            "delay_first" => Some(
                "(month UInt32, kind UInt16, b Int8, ins UInt16, relay UInt32, minute UInt32, second UInt64, n UInt64) \
                 ENGINE = MergeTree ORDER BY (ins, relay, minute)",
            ),
            "arrival_spread" => {
                Some("AS arrival_spread ENGINE = MergeTree ORDER BY (month, kind, kb, b, ins)")
            }
            "relay_removal_month" => Some(
                "AS relay_removal_month ENGINE = MergeTree ORDER BY (relay, month, w_month, ins)",
            ),
            "relay_lag" => Some("AS relay_lag ENGINE = MergeTree ORDER BY (relay, month, b, ins)"),
            _ => None,
        }
    }

    /// The month of a row, as a partition value, and the condition on a row that counts an event of the months
    /// `{gone}`. `None`: a row has no such time.
    pub(in crate::stats) fn of_months(&self) -> Option<(&'static str, String)> {
        let month = match self.fill {
            Fill::Periods(_) => OF_PERIOD,
            _ => self.month?,
        };
        let of_gone = format!("{month} IN {{gone:Array(UInt32)}}");
        let counts = match self.fill {
            // A week can lie in two months, and then it stays with the days of the other one: each day that it counts
            // has a row of its own.
            Fill::Periods(_) => format!(
                "if(period = 'week', \
                    start IN (SELECT toDate(dateTrunc('week', start)) FROM {} WHERE period = 'day' AND {of_gone}), \
                    {of_gone})",
                self.table
            ),
            _ => of_gone,
        };
        Some((month, counts))
    }
}

/// The rows that one fill of a step writes, and where.
#[derive(Clone, Copy, Debug)]
pub(in crate::stats) struct Rows<'a> {
    /// The insert days. From the day 0 on: every row up to the last day, whatever the days of the working tables.
    pub(in crate::stats) days: (u16, u16),
    /// The `created_at` of the events. The working tables hold no other one.
    pub(in crate::stats) seconds: (u64, u64),
    /// The first and the last `asked_at` month of the samples, `YYYYMM`.
    pub(in crate::stats) asked: (u32, u32),
    /// The table that gets them: `<table>_next`, or the `<table>_part` of a rebuild.
    pub(in crate::stats) into: &'a str,
    /// The removed months, as partition values, whose rows the fill leaves out (`rebuild --drop-removed`).
    pub(in crate::stats) without: &'a [u32],
    pub(in crate::stats) limits: Limits,
    /// The slices of the working tables.
    pub(in crate::stats) slices: &'a [Slice],
}

const OF_DAY: &str = "multiIf(day < '2020-01-01', 0, day >= '2040-01-01', 1, toYYYYMM(day))";
const OF_MONTH: &str = "multiIf(month < 202001, 0, month >= 204001, 1, month)";
/// Of the window that an audit read.
const OF_WINDOW: &str = "multiIf(w_month < 202001, 0, w_month >= 204001, 1, w_month)";
/// Of a `month` that is a `Date`.
pub(in crate::stats) const OF_DATE: &str =
    "multiIf(month < '2020-01-01', 0, month >= '2040-01-01', 1, toYYYYMM(month))";
/// The month of the first day of a period of `active_authors`.
const OF_PERIOD: &str =
    "multiIf(start < '2020-01-01', 0, start >= '2040-01-01', 1, toYYYYMM(start))";

/// Every step, each one below the steps of `after`.
pub(in crate::stats) const STEPS: &[Step] = &[
    Step {
        table: "kind_day",
        pass: &[NEW],
        relays: false,
        month: Some(OF_DAY),
        after: &[],
        place: Place::Attach,
        fill: Fill::File("kind_day"),
    },
    Step {
        table: "relay_day",
        pass: &[PAIRS],
        relays: true,
        month: Some(OF_DAY),
        after: &[],
        place: Place::Attach,
        fill: Fill::File("relay_day"),
    },
    Step {
        table: "relay_kind_month",
        pass: &[PAIRS],
        relays: true,
        month: Some(OF_MONTH),
        after: &[],
        place: Place::Attach,
        fill: Fill::File("relay_kind_month"),
    },
    Step {
        table: "relay_span",
        pass: &[PAIRS],
        relays: true,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::File("relay_span"),
    },
    Step {
        table: "replication",
        pass: &[PAIRS, EVENTS],
        relays: true,
        month: Some(OF_MONTH),
        after: &[],
        place: Place::Attach,
        fill: Fill::File("replication"),
    },
    Step {
        table: "author_kind",
        pass: &[NEW],
        relays: false,
        month: None,
        after: &[],
        place: Place::Once,
        fill: Fill::File("author_kind"),
    },
    Step {
        table: "coverage_span",
        pass: &[],
        relays: true,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::Sessions("coverage_span"),
    },
    Step {
        table: "coverage_month",
        pass: &[],
        relays: true,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::Sessions("coverage_month"),
    },
    Step {
        table: "id_checks",
        pass: &[],
        relays: true,
        month: Some("month"),
        after: &[],
        place: Place::Attach,
        fill: Fill::Samples("id_checks"),
    },
    Step {
        table: "author_day",
        pass: &[NEW],
        relays: false,
        month: Some(OF_DAY),
        after: &[],
        place: Place::Attach,
        fill: Fill::File("author_day"),
    },
    Step {
        table: "active_authors",
        pass: &[NEW],
        relays: false,
        month: None,
        after: &["author_day"],
        place: Place::Attach,
        fill: Fill::Periods("active_authors"),
    },
    Step {
        table: "current",
        pass: &[PAIRS, EVENTS, NEW],
        relays: false,
        month: None,
        after: &[],
        place: Place::Once,
        fill: Fill::File("current"),
    },
    Step {
        table: "deletion",
        pass: &[NEW],
        relays: false,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::Deletion,
    },
    Step {
        table: "follows",
        pass: &[],
        relays: false,
        month: None,
        after: &["current"],
        place: Place::Whole,
        fill: Fill::Chunks {
            kind: 3,
            file: "follows",
        },
    },
    Step {
        table: "relay_list",
        pass: &[],
        relays: false,
        month: None,
        after: &["current"],
        place: Place::Whole,
        fill: Fill::RelayList,
    },
    Step {
        table: "relay_list_stats",
        pass: &[],
        relays: true,
        month: None,
        after: &["author_day", "current", "relay_list"],
        place: Place::Whole,
        fill: Fill::Classes("relay_list_stats"),
    },
    Step {
        table: "write_relay_span",
        pass: &[],
        relays: false,
        month: None,
        after: &["current"],
        place: Place::Whole,
        fill: Fill::WriteRelays,
    },
    Step {
        table: "follow_span",
        pass: &[],
        relays: false,
        month: None,
        after: &["current"],
        place: Place::Whole,
        fill: Fill::Versions {
            kind: 3,
            file: "follow_span",
        },
    },
    Step {
        table: "mutes",
        pass: &[],
        relays: false,
        month: None,
        after: &["current"],
        place: Place::Whole,
        fill: Fill::Chunks {
            kind: 10_000,
            file: "mutes",
        },
    },
    Step {
        table: "author_relay",
        pass: &[PAIRS],
        relays: true,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::File("author_relay"),
    },
    Step {
        table: "relay_declared",
        pass: &[],
        relays: true,
        month: None,
        after: &["relay_list", "author_relay"],
        place: Place::Whole,
        fill: Fill::File("relay_declared"),
    },
    Step {
        table: "arrival_spread",
        pass: &[],
        relays: true,
        month: Some(OF_MONTH),
        after: &[],
        place: Place::Attach,
        fill: Fill::Range {
            file: "arrival_spread",
            windows: None,
        },
    },
    Step {
        table: "relay_removal_month",
        pass: &[],
        relays: true,
        month: Some(OF_WINDOW),
        after: &["current", "deletion"],
        place: Place::Attach,
        fill: Fill::Range {
            file: "relay_removal_month",
            windows: Some("relay_removal_month_windows"),
        },
    },
    Step {
        table: "delay_first",
        pass: &[PAIRS, EVENTS, NEW],
        relays: true,
        month: Some(OF_MONTH),
        after: &[],
        place: Place::Attach,
        fill: Fill::Slices("delay_first"),
    },
    Step {
        table: "relay_lag",
        pass: &[PAIRS, EVENTS],
        relays: true,
        month: Some(OF_MONTH),
        after: &["write_relay_span"],
        place: Place::Attach,
        fill: Fill::Slices("relay_lag"),
    },
    Step {
        table: "seen_day",
        pass: &[PAIRS, NEW],
        relays: true,
        month: Some(OF_DATE),
        after: &[],
        place: Place::Attach,
        fill: Fill::File("seen_day"),
    },
    Step {
        table: "facet_month",
        pass: &[NEW, FACETS, TAGS],
        relays: false,
        month: Some(OF_DATE),
        after: &[],
        place: Place::Attach,
        fill: Fill::Facets(&["facet_month", "facet_month_tags"]),
    },
    Step {
        table: "facet_day",
        pass: &[NEW, FACETS, TAGS],
        relays: false,
        month: Some(OF_DAY),
        after: &[],
        place: Place::Attach,
        fill: Fill::Facets(&["facet_day"]),
    },
    Step {
        table: "author_counts",
        pass: &[NEW, FACETS],
        relays: false,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::File("author_counts"),
    },
    Step {
        table: "relay_reach",
        pass: &[],
        // It keeps the address, as `relay_state_log` does.
        relays: false,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::Reach,
    },
];

/// The day of the first round of the census, and the last day that has ended for it: a round finished after its end, so
/// no row with a time of the day can come (docs/spec/statistics.md#reach-cut). `None`: no day has.
pub(in crate::stats) async fn census_days(job: Job<'_>) -> Result<Option<(u16, u16)>, Error> {
    const FILE: &str = "census_days";
    let days: Vec<(u16, u16)> = run::read(job, sql::load(FILE)?, &[], FILE).await?;
    let ended = days.first().filter(|(first, open)| first < open);
    Ok(ended.map(|&(first, open)| (first, open - 1)))
}

/// Runs `step` for the insert day `day`, whose working tables have `slices`, and writes its checkpoint with `done`, the
/// last insert day that the table then holds. The error of a step leaves `failed` in the checkpoint, but for a `sum`
/// table whose rows never began to go in place: it is whole, and the step runs again (docs/spec/statistics.md#sum-once).
pub(super) async fn run(
    job: Job<'_>,
    session: &Session,
    step: &Step,
    (day, done): (u16, i32),
    slices: &[Slice],
    limits: Limits,
) -> Result<(), Error> {
    let Err(error) = in_place(job, session, step, (day, done), slices, limits).await else {
        return Ok(());
    };
    if step.place != Place::Once {
        // With an engine or the session gone this write fails too, and the first error says what happened: the table
        // keeps its checkpoint, and the step runs again.
        let _ = session
            .change(job, step.table, |row| row.state = State::Failed)
            .await;
    }
    Err(error)
}

async fn in_place(
    job: Job<'_>,
    session: &Session,
    step: &Step,
    (day, done): (u16, i32),
    slices: &[Slice],
    limits: Limits,
) -> Result<(), Error> {
    let next = place::next(job.store, step.table).await?;
    // A whole table reads its rows up to `done`, as far as the tables of `after` go.
    let last = u16::try_from(done).map_err(|_| Error::NoInsertDay { day: done })?;
    let rows = Rows {
        days: (day, last),
        seconds: (0, u64::MAX),
        asked: (0, u32::MAX),
        into: &format!("{}_next", step.table),
        without: &[],
        limits,
        slices,
    };
    match (step.fill, step.part()) {
        (Fill::Slices(_) | Fill::Range { .. }, Some(form)) => {
            place::part(job.store, step.table, form).await?;
            fill(job, session, step, rows).await?;
            sum(job, session, step).await?;
            place::drop_part(job.store, step.table).await?;
        }
        _ => fill(job, session, step, rows).await?,
    }
    // The rows go in place only while the locks are held: another run could fill the same `<table>_next`.
    match step.place {
        Place::Attach => {
            session.prove().await?;
            place::attach(job.store, next).await?;
        }
        Place::Once => {
            session
                .change(job, step.table, |row| row.state = State::Failed)
                .await?;
            place::attach(job.store, next).await?;
        }
        Place::Whole => {
            session.prove().await?;
            place::exchange(job.store, next).await?;
        }
    }
    session
        .change(job, step.table, |row| {
            row.state = State::Ok;
            row.done_ins = done;
        })
        .await
}

/// Writes `rows` of the table of `step`.
pub(in crate::stats) async fn fill(
    job: Job<'_>,
    session: &Session,
    step: &Step,
    rows: Rows<'_>,
) -> Result<(), Error> {
    let (d1, d2) = rows.days;
    let days = [("d1", d1.into()), ("d2", d2.into())];
    match step.fill {
        Fill::File(file) => {
            let params = [&days[..], &[("into", rows.into.into())]].concat();
            send(job, session, file, &params).await
        }
        Fill::Range { file, windows } => {
            let (a, b) = rows.seconds;
            let gone = run::removed(job, FROM_SIGHTINGS).await?;
            let gone: Vec<u32> = gone.iter().map(|r| r.0).collect();
            let every = [("every", (d1 == 0).into()), ("removed_sg", gone.into())];
            let fill = Sliced {
                target: Target::Part(step.table),
                sql: sql::load(file)?,
                params: &[&days[..], &every].concat(),
                tables: RECORD,
                // The day of a row is not the insert day of its event, which can be any day before it.
                days: (0, d2),
            };
            sliced(job, session, fill, Slice::new(a, b)).await?;
            let Some(file) = windows else { return Ok(()) };
            let range = [("a", a.into()), ("b", b.into())];
            send(job, session, file, &[&days[..], &range].concat()).await
        }
        Fill::Facets(files) => {
            let params = [
                ("least_keys", rows.limits.least_keys.into()),
                ("most_values", rows.limits.most_values.into()),
            ];
            for file in files {
                send(job, session, file, &params).await?;
            }
            Ok(())
        }
        Fill::Slices(file) => {
            for &slice in rows.slices {
                let fill = Sliced {
                    target: Target::Part(step.table),
                    sql: sql::load(file)?,
                    params: &days,
                    tables: RECORD,
                    days: rows.days,
                };
                sliced(job, session, fill, slice).await?;
            }
            Ok(())
        }
        Fill::Periods(file) => {
            let every = [
                ("every", (d1 == 0).into()),
                ("without", rows.without.into()),
            ];
            for period in ["day", "week", "month"] {
                let params = [&days[..], &every, &[("period", period.into())]].concat();
                send(job, session, file, &params).await?;
            }
            Ok(())
        }
        Fill::Classes(file) => {
            for class in ["relay", "size", "age", "known", "active"] {
                let params = [&days[..], &[("class", class.into())]].concat();
                send(job, session, file, &params).await?;
            }
            Ok(())
        }
        Fill::Chunks { kind, file } => {
            for c in current_bytes(job, kind).await? {
                send(job, session, file, &[("c", c.into())]).await?;
            }
            Ok(())
        }
        Fill::Versions { kind, file } => {
            for c in version_bytes(job, kind, d2).await? {
                send(job, session, file, &[("c", c.into()), ("d", d2.into())]).await?;
            }
            Ok(())
        }
        Fill::Sessions(file) => {
            let asked = job.store.asked_at(d2).await?;
            let since = asked.map_or(u64::MAX, |asked| asked.since);
            let params = [&days[..], &[("since", since.into())]].concat();
            send(job, session, file, &params).await
        }
        Fill::Samples(file) => {
            let (m1, m2) = rows.asked;
            let params = [&days[..], &[("m1", m1.into()), ("m2", m2.into())]].concat();
            send(job, session, file, &params).await
        }
        Fill::RelayList => relay_list(job, session).await,
        Fill::WriteRelays => write_relays(job, session, d2).await,
        Fill::Deletion => {
            send(job, session, "deletion", &days).await?;
            vanish(job, session).await
        }
        Fill::Reach => {
            let first = census_days(job).await?.map_or(u16::MAX, |days| days.0);
            for day in d1.max(first)..=d2 {
                let day = [("d1", day.into()), ("d2", day.into())];
                send(job, session, "relay_reach", &day).await?;
            }
            Ok(())
        }
    }
}

/// Writes `<table>_next` of `step` from its `<table>_part` (docs/spec/statistics.md#parts). `delay_first` goes one insert
/// day at a time: the class of a late arrival is that of its day.
pub(in crate::stats) async fn sum(
    job: Job<'_>,
    session: &Session,
    step: &Step,
) -> Result<(), Error> {
    let file = format!("{}_sum", step.table);
    let sql = sql::load(&file)?;
    if step.table != "delay_first" {
        return run::statement(job, session, sql, &[], &file).await;
    }
    let days = "SELECT DISTINCT ins FROM delay_first_part ORDER BY ins";
    let days: Vec<u16> = run::rows(job, days, &[], "delay_first.days").await?;
    let restricted = RESTRICTED.map(|kind| kind.0).to_vec();
    for day in days {
        let params = [("d", day.into()), ("restricted", restricted.clone().into())];
        run::statement(job, session, sql, &params, &file).await?;
    }
    Ok(())
}

async fn send(
    job: Job<'_>,
    session: &Session,
    file: &'static str,
    params: Params<'_>,
) -> Result<(), Error> {
    run::statement(job, session, sql::load(file)?, params, file).await
}

/// The first bytes of the authors with a current version of `kind`: the chunks of a whole table, at most 256
/// (docs/spec/statistics.md#follows).
async fn current_bytes(job: Job<'_>, kind: u16) -> Result<Vec<u8>, Error> {
    const FILE: &str = "current_bytes";
    run::rows(job, sql::load(FILE)?, &[("kind", kind.into())], FILE).await
}

/// The first bytes of the authors with a version of `kind` up to the insert day `last`. They come from the versions and
/// not from `current`, which leaves out one that came again after its month was removed: an author with no other version
/// would have no row.
async fn version_bytes(job: Job<'_>, kind: u16, last: u16) -> Result<Vec<u8>, Error> {
    const FILE: &str = "version_bytes";
    let params = [("kind", kind.into()), ("d", last.into())];
    run::rows(job, sql::load(FILE)?, &params, FILE).await
}

/// One URL of a relay list, as `relay_list.sql` reads it and `relay_list_rows.sql` writes it.
#[derive(Row, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct Listed {
    author: String,
    url: String,
    marker: String,
}

/// The rows of `relay_list`: each listed URL in canonical form, without the URLs that the rules reject and without the
/// duplicates (docs/spec/statistics.md#relay-list).
async fn relay_list(job: Job<'_>, session: &Session) -> Result<(), Error> {
    const FILE: &str = "relay_list";
    for c in current_bytes(job, 10_002).await? {
        let listed: Vec<Listed> =
            run::rows(job, sql::load(FILE)?, &[("c", c.into())], FILE).await?;
        let rows = canonical_rows(listed, |row| Some(&mut row.url));
        insert(job, session, "relay_list_rows", &rows).await?;
    }
    Ok(())
}

/// One row of `write_relay_span.sql`: a version, or one of its write relays.
#[derive(Row, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct Written {
    author: String,
    /// `''`: the row of the version itself.
    url: String,
    t_from: u64,
    t_to: u64,
    list: String,
    known: u8,
}

/// The rows of `write_relay_span` from the versions up to the insert day `last`, the last one that `current` holds
/// (docs/spec/statistics.md#write-relay-span).
async fn write_relays(job: Job<'_>, session: &Session, last: u16) -> Result<(), Error> {
    const FILE: &str = "write_relay_span";
    for c in version_bytes(job, 10_002, last).await? {
        let params = [("c", c.into()), ("d", last.into())];
        let written: Vec<Written> = run::rows(job, sql::load(FILE)?, &params, FILE).await?;
        let rows = canonical_rows(written, |row| (!row.url.is_empty()).then_some(&mut row.url));
        insert(job, session, "write_relay_span_rows", &rows).await?;
    }
    Ok(())
}

/// `rows` with the URL of each one, where `url` gives one, in canonical form, without the rows whose URL the rules reject
/// and without the duplicates that the forms of one URL make.
fn canonical_rows<T: Ord>(rows: Vec<T>, url: impl Fn(&mut T) -> Option<&mut String>) -> Vec<T> {
    let mut rows: Vec<T> = rows
        .into_iter()
        .filter_map(|mut row| {
            if let Some(url) = url(&mut row) {
                *url = canonical(url).ok()?.as_str().to_owned();
            }
            Some(row)
        })
        .collect();
    rows.sort_unstable();
    rows.dedup();
    rows
}

/// One vanish request, as `deletion_vanish.sql` reads it and `deletion_vanish_rows.sql` writes it.
#[derive(Row, Serialize, Deserialize)]
struct Vanish {
    author: String,
    urls: Vec<String>,
    /// 1: the request names `ALL_RELAYS`.
    every: u8,
    created_at: u64,
    /// The id of the request, in hex.
    request: String,
}

/// The vanish rows of `deletion`: the relays of each request in canonical form, sorted, each once
/// (docs/spec/statistics.md#deletion).
async fn vanish(job: Job<'_>, session: &Session) -> Result<(), Error> {
    const FILE: &str = "deletion_vanish";
    let mut rows: Vec<Vanish> = run::rows(job, sql::load(FILE)?, &[], FILE).await?;
    for row in &mut rows {
        row.urls = row
            .urls
            .iter()
            .filter_map(|url| Some(canonical(url).ok()?.as_str().to_owned()))
            .collect();
        row.urls.sort_unstable();
        row.urls.dedup();
    }
    insert(job, session, "deletion_vanish_rows", &rows).await
}

/// Sends `rows` inline to `file`, an `INSERT … SELECT … FROM input(…)`. Such a statement takes no parameter: with one,
/// the client sends the text as a form field, which the engine cuts at 128 KiB (`http_max_field_value_size`).
pub(in crate::stats) async fn insert<T: Serialize>(
    job: Job<'_>,
    session: &Session,
    file: &'static str,
    rows: &[T],
) -> Result<(), Error> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut text = format!("{} FORMAT JSONEachRow\n", sql::load(file)?);
    for row in rows {
        text += &serde_json::to_string(row).map_err(Error::Json)?;
        text.push('\n');
    }
    run::statement(job, session, &text, &[], file).await
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::super::pass::{EVENTS, FACETS, NEW, PAIRS, TABLES, TAGS};
    use super::{Fill, STEPS};
    use crate::stats::sql;

    // Property: a table is in the order once, and below every table that its step reads, so one walk of the list runs
    // each step after its predecessors. Source of truth: the order of docs/spec/statistics.md#day-job, written here.
    #[test]
    fn each_step_is_below_its_predecessors() {
        for (i, step) in STEPS.iter().enumerate() {
            let above: Vec<&str> = STEPS[..i].iter().map(|s| s.table).collect();
            assert!(!above.contains(&step.table), "{} twice", step.table);
            for table in step.after {
                assert!(above.contains(table), "{} before {table}", step.table);
            }
        }
        for (table, after) in [
            ("active_authors", "author_day"),
            ("follows", "current"),
            ("relay_list", "current"),
            ("relay_list_stats", "relay_list"),
            ("write_relay_span", "current"),
            ("follow_span", "current"),
            ("mutes", "current"),
            ("relay_declared", "relay_list"),
            ("relay_declared", "author_relay"),
            ("relay_removal_month", "current"),
            ("relay_removal_month", "deletion"),
            ("relay_lag", "write_relay_span"),
        ] {
            let step = STEPS.iter().find(|s| s.table == table);
            assert!(step.is_some_and(|s| s.after.contains(&after)), "{table}");
        }
    }

    // Property: a step names in `pass` each working table that a file of it reads, so a rebuild never runs a file on a
    // working table that it left empty, and it fills no table for nothing; a file that reads `day_events` also needs the
    // table that it is made from, `current` those that give an event its arrival, and the tables of the facets what
    // `day_tags` is made from. Source of truth: the files of `sql/`, and docs/spec/statistics.md#rebuild.
    #[test]
    fn a_step_names_the_working_tables_of_its_files() {
        for step in STEPS {
            let names = match (step.fill, step.table) {
                (Fill::Facets(files), _) => files,
                (_, "deletion") => &["deletion", "deletion_vanish"],
                (_, table) => &[table][..],
            };
            let files: Vec<&str> = names.iter().map(|n| sql::load(n).unwrap()).collect();
            let code: Vec<&str> = files
                .iter()
                .flat_map(|file| file.lines())
                .filter(|line| !line.starts_with("--"))
                .collect();
            let reads = |table: &&str| {
                code.iter()
                    .any(|line| line.contains(&format!("FROM {table}")))
            };
            let read: Vec<&str> = TABLES.into_iter().filter(reads).collect();
            let expected: &[&str] = match step.table {
                "current" => &[PAIRS, EVENTS, NEW],
                "replication" => &[PAIRS, EVENTS],
                "facet_month" | "facet_day" => &[NEW, FACETS, TAGS],
                "author_counts" => &[NEW, FACETS],
                "delay_first" => &[PAIRS, EVENTS, NEW],
                _ => &read,
            };
            assert_eq!(step.pass, expected, "{}", step.table);
            assert!(read.iter().all(|t| step.pass.contains(t)), "{}", step.table);
            let facets = code.iter().any(|line| line.contains("facets")) || read.contains(&TAGS);
            assert_eq!(step.pass.contains(&FACETS), facets, "{}", step.table);
        }
    }
}
