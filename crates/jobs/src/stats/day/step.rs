//! The steps of the day job: one table each, in the order of docs/spec/statistics.md#day-job. A new table is an entry
//! of `STEPS` and its SQL files.

use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::pg::rows::derived::{self, State};
use serde::Serialize;
use serde_json::Value;

use super::lists;
use super::pass::{BODIES, EVENTS, FACETS, NEW, PAIRS, RECEIPTS, Source, TAGS};
use super::urls;
use crate::Error;
use crate::stats::failed::{self, Piece};
use crate::stats::health;
use crate::stats::rebuild::loaded;
use crate::stats::run::place::{Next, Target};
use crate::stats::run::{
    self, Cell, Cut, FROM_SIGHTINGS, Job, Keys, Limits, Params, Session, Slice, Sliced, Statement,
    count, each_sliced, in_parts, place, sliced, slices,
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
    /// One statement per slice on the record itself, no working table; and one that reads windows, which have no id to
    /// cut by. The slices count the rows of the insert days that the step starts from: those of the table `of`, from
    /// `back.0` days before the first day to `back.1` before the last one. The rows go into `<table>_part`.
    Range {
        file: &'static str,
        of: &'static str,
        back: (u16, u16),
        windows: Option<&'static str>,
    },
    /// The statements of a table of facets, with the bound of free text.
    Facets(&'static [&'static str]),
    /// One statement per slice of the working tables, for a step that joins two of them or holds the authors of the day:
    /// a whole day does not fit one statement (docs/spec/statistics.md#parts).
    Slices(&'static str),
    /// One statement on `day_new` for a step whose rows are few beside those that a slice counts; it is cut in two where
    /// it does not fit, in the same way.
    Cut(&'static str),
    /// One statement per period: `{period}` is `day`, `week` and `month`.
    Periods(&'static str),
    /// `relay_list_stats`: one statement per class, `{class}`, but the class of the relays in parts of the relays.
    Classes(&'static str),
    /// `list_span`: the lists of the kinds of the step, for the authors with a new version (`lists`).
    Lists,
    /// `write_relay_span`: the same through the URL rules.
    WriteRelays,
    /// `relay_declared`: the rows that the table has, and what the authors of the insert days since then change in them.
    Declared,
    /// The coverage of the sessions of the insert days, with the `since` of the configuration of the last one: one
    /// statement for each range of days with the sessions of a slice, each from the rows that the ones before it left, and
    /// in parts by relay where one does not fit.
    Sessions(&'static str),
    /// One statement on `samples`, for the insert days and the `asked_at` months `{m1}` to `{m2}`.
    Samples(&'static str),
    /// `deletion`: the kind 5 by one statement, cut in two where it does not fit, the kind 62 through the URL rules.
    Deletion,
    /// One statement per day of the census (`census_days`), whatever the insert days of the record.
    Census(&'static str),
}

/// The kinds of the events whose tags or content a step reads. A richer row of one brings what its level left out, and the
/// table is counted again (docs/spec/statistics.md#richer-rows).
#[derive(Clone, Copy, Debug)]
pub(in crate::stats) enum Tags {
    None,
    /// It reads these events and no other one.
    Only(&'static [u16]),
    /// It reads the other events too.
    Of(&'static [u16]),
    Every,
}

impl Tags {
    pub(in crate::stats) fn reads(self, kind: u16) -> bool {
        match self {
            Tags::None => false,
            Tags::Only(kinds) | Tags::Of(kinds) => kinds.contains(&kind),
            Tags::Every => true,
        }
    }
}

/// One table of the day job.
#[derive(Debug)]
pub(in crate::stats) struct Step {
    pub(in crate::stats) table: &'static str,
    /// The working tables that hold what the step reads, with those that they are made from, and `FACETS` or `RECEIPTS`
    /// for that column of `day_new`.
    pub(in crate::stats) pass: &'static [&'static str],
    pub(in crate::stats) tags: Tags,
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
    /// record itself or `samples` give all of its rows. Two more read the working tables only to find what a day
    /// touched, the periods of `active_authors` and the authors of a list: a rebuild makes them from every row, by
    /// their step.
    pub(in crate::stats) fn by_month(&self) -> bool {
        self.of_samples()
            || matches!(self.fill, Fill::Range { .. })
            || (self.reads_pass()
                && !matches!(
                    self.fill,
                    Fill::Periods(_) | Fill::Lists | Fill::WriteRelays
                ))
    }

    /// The kinds of the lists that the table holds; `None`: it is no table of lists.
    pub(in crate::stats) fn lists(&self) -> Option<&'static [u16]> {
        matches!(self.fill, Fill::Lists | Fill::WriteRelays).then(|| self.kinds())
    }

    /// Whether the rows count `samples`, whose months are those of `asked_at`.
    pub(in crate::stats) fn of_samples(&self) -> bool {
        matches!(self.fill, Fill::Samples(_))
    }

    /// What a row of one month needs of events that can lie in another month of the record: once a prune has removed that
    /// month, a rebuild counts the row otherwise (docs/spec/statistics.md#delay-first).
    pub(in crate::stats) fn depends_on(&self) -> Option<&'static str> {
        match self.table {
            "delay_first" => Some("the other events of its burst"),
            _ => None,
        }
    }

    /// The kinds of the events that the step reads in the working tables, so a rebuild of such tables alone reads no other
    /// body; none: every kind.
    pub(in crate::stats) fn kinds(&self) -> &'static [u16] {
        match self.tags {
            Tags::Only(kinds) => kinds,
            _ => &[],
        }
    }

    /// Whether the rows of the table count the sightings of an event, so it loses a month with them; another table of
    /// `created_at` months loses it with the events.
    pub(in crate::stats) fn of_sightings(&self) -> bool {
        matches!(self.fill, Fill::Range { .. }) || self.pass.contains(&PAIRS)
    }

    /// Whether the rows count what the audits say, also of a month of which the record holds no event.
    pub(in crate::stats) fn of_audits(&self) -> bool {
        matches!(
            self.fill,
            Fill::Range {
                windows: Some(_),
                ..
            }
        )
    }

    /// Whether the months of the table wait for a table that is filled by months itself: `relay_removal_month`, whose
    /// causes read the whole of `current` and `deletion`, and the counts of zap receipts, whose invoice can have its
    /// first receipt in any month.
    pub(in crate::stats) fn after_months(&self) -> bool {
        let read = |step: &&Step| self.after.contains(&step.table);
        self.by_month() && STEPS.iter().filter(read).any(Step::by_month)
    }

    /// Whether the rows of a day rest on rows of `after` of earlier days, which a rebuild of these tables can change: then
    /// a difference to the rows that stand takes out what they never had, and the table is counted whole (`sources`).
    pub(in crate::stats) fn rests_on_sources(&self) -> bool {
        ["relay_lag", "relay_first", "relay_declared"].contains(&self.table)
    }

    /// Whether the table is of the days of the census (`census_days`).
    pub(in crate::stats) fn of_census(&self) -> bool {
        matches!(self.fill, Fill::Census(_))
    }

    /// Whether the step reads `relay_health_day`, which has a job of its own.
    pub(in crate::stats) fn reads_health(&self) -> bool {
        self.table == "relay_census_day"
    }

    /// What follows the name of `<table>_part` in its `CREATE TABLE`, for a table of which two statements of one fill, for
    /// two slices or for two months of a rebuild, can write the same key (docs/spec/statistics.md#parts). `None`: the
    /// table makes one row of the two itself.
    pub(in crate::stats) fn part(&self) -> Option<&'static str> {
        match self.table {
            "author_relay" => {
                Some("AS author_relay ENGINE = MergeTree ORDER BY (pk8, relay, ins, restricted)")
            }
            "author_counts" => Some("AS author_counts ENGINE = MergeTree ORDER BY (pubkey, ins)"),
            "cited_day" => Some(
                "(ins UInt16, target FixedString(32), pk8 FixedString(8), refs UInt8) \
                 ENGINE = MergeTree ORDER BY (ins, target, pk8)",
            ),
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
            "relay_first" => {
                Some("AS relay_first ENGINE = MergeTree ORDER BY (relay, month, declared, ins)")
            }
            "zap_month" => {
                Some("AS zap_month ENGINE = MergeTree ORDER BY (month, target_type, target, ins)")
            }
            "zap_signer_month" => {
                Some("AS zap_signer_month ENGINE = MergeTree ORDER BY (month, signer, ins)")
            }
            _ => None,
        }
    }

    /// The table that the statements of a fill in slices write.
    fn target(&self) -> Target {
        if self.part().is_some() {
            Target::Part(self.table)
        } else {
            Target::Next(self.table)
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

/// The tables of the zap receipts. The counts are right only beside the invoices of the same record, so a rebuild makes
/// the three together (docs/spec/statistics.md#zap-month).
pub(in crate::stats) const ZAPS: [&str; 3] = ["zap_invoice", "zap_month", "zap_signer_month"];

/// The rows that one fill of a step writes, and where.
#[derive(Clone, Copy, Debug)]
pub(in crate::stats) struct Rows<'a> {
    /// The insert days. From the day 0 on: every row up to the last day, whatever the days of the working tables.
    pub(in crate::stats) days: (u16, u16),
    /// The `created_at` of the events. The working tables hold no other one.
    pub(in crate::stats) seconds: (u64, u64),
    /// The first and the last `asked_at` month of the samples, `YYYYMM`.
    pub(in crate::stats) asked: (u32, u32),
    /// The removed months, as partition values, whose rows the fill leaves out (`rebuild --drop-removed`).
    pub(in crate::stats) without: &'a [u32],
    pub(in crate::stats) limits: Limits,
    /// The counted rows of the working tables.
    pub(in crate::stats) cells: &'a [Cell],
    pub(in crate::stats) source: Source,
}

const OF_DAY: &str = "multiIf(day < '2020-01-01', 0, day >= '2040-01-01', 1, toYYYYMM(day))";
const OF_MONTH: &str = "multiIf(month < 202001, 0, month >= 204001, 1, month)";
/// Of the window that an audit read.
const OF_WINDOW: &str = "multiIf(w_month < 202001, 0, w_month >= 204001, 1, w_month)";
/// Of a `month` that is a `Date`.
pub(in crate::stats) const OF_DATE: &str =
    "multiIf(month < '2020-01-01', 0, month >= '2040-01-01', 1, toYYYYMM(month))";
/// Of the receipt that counts for an invoice: a rebuild keeps the invoices that counted in a removed month, so another
/// receipt of one of them stays a repeat.
const OF_RECEIPT: &str =
    "multiIf(first.2 < 1577836800, 0, first.2 >= 2208988800, 1, toYYYYMM(toDateTime(first.2)))";
/// Of the `created_at` of a list.
const OF_LIST: &str = "multiIf(t_from < 1577836800, 0, t_from >= 2208988800, 1, toYYYYMM(toDateTime(least(t_from, 4294967295))))";
/// The month of the first day of a period of `active_authors`.
const OF_PERIOD: &str =
    "multiIf(start < '2020-01-01', 0, start >= '2040-01-01', 1, toYYYYMM(start))";

/// Every step, each one below the steps of `after`: those that a headline waits for first (docs/spec/statistics.md#headline-log),
/// the whole tables last.
pub(in crate::stats) const STEPS: &[Step] = &[
    Step {
        table: "kind_day",
        pass: &[NEW],
        tags: Tags::None,
        relays: false,
        month: Some(OF_DAY),
        after: &[],
        place: Place::Attach,
        fill: Fill::File("kind_day"),
    },
    Step {
        table: "relay_day",
        pass: &[PAIRS],
        tags: Tags::None,
        relays: true,
        month: Some(OF_DAY),
        after: &[],
        place: Place::Attach,
        fill: Fill::File("relay_day"),
    },
    Step {
        table: "relay_kind_month",
        pass: &[PAIRS],
        tags: Tags::None,
        relays: true,
        month: Some(OF_MONTH),
        after: &[],
        place: Place::Attach,
        fill: Fill::File("relay_kind_month"),
    },
    // Before `relay_span`, so that the count of `sightings` and the times of its relays are of one day.
    Step {
        table: "seen_day",
        pass: &[PAIRS, NEW],
        tags: Tags::None,
        relays: true,
        month: Some(OF_DATE),
        after: &[],
        place: Place::Attach,
        fill: Fill::File("seen_day"),
    },
    Step {
        table: "replication",
        pass: &[PAIRS, EVENTS],
        tags: Tags::None,
        relays: true,
        month: Some(OF_MONTH),
        after: &[],
        place: Place::Attach,
        fill: Fill::File("replication"),
    },
    Step {
        table: "coverage_month",
        pass: &[],
        tags: Tags::None,
        relays: true,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::Sessions("coverage_month"),
    },
    Step {
        table: "author_day",
        pass: &[NEW],
        tags: Tags::None,
        relays: false,
        month: Some(OF_DAY),
        after: &[],
        place: Place::Attach,
        fill: Fill::Slices("author_day"),
    },
    Step {
        table: "active_authors",
        pass: &[NEW],
        tags: Tags::None,
        relays: false,
        month: None,
        after: &["author_day"],
        place: Place::Attach,
        fill: Fill::Periods("active_authors"),
    },
    Step {
        table: "relay_census_day",
        pass: &[],
        tags: Tags::None,
        relays: true,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::Census("relay_census_day"),
    },
    Step {
        table: "relay_span",
        pass: &[PAIRS],
        tags: Tags::None,
        relays: true,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::File("relay_span"),
    },
    Step {
        table: "author_kind",
        pass: &[NEW],
        tags: Tags::None,
        relays: false,
        month: None,
        after: &[],
        place: Place::Once,
        fill: Fill::Slices("author_kind"),
    },
    Step {
        table: "coverage_span",
        pass: &[],
        tags: Tags::None,
        relays: true,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::Sessions("coverage_span"),
    },
    Step {
        table: "id_checks",
        pass: &[],
        tags: Tags::None,
        relays: true,
        month: Some("month"),
        after: &[],
        place: Place::Attach,
        fill: Fill::Samples("id_checks"),
    },
    Step {
        table: "current",
        pass: &[PAIRS, EVENTS, NEW],
        tags: Tags::None,
        relays: false,
        month: None,
        after: &[],
        place: Place::Once,
        fill: Fill::Slices("current"),
    },
    Step {
        table: "deletion",
        pass: &[NEW],
        tags: Tags::Only(&[5, 62]),
        relays: false,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::Deletion,
    },
    Step {
        table: "list_span",
        pass: &[PAIRS, EVENTS, NEW],
        tags: Tags::Only(&[3, 10_000]),
        relays: false,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::Lists,
    },
    Step {
        table: "write_relay_span",
        pass: &[PAIRS, EVENTS, NEW],
        tags: Tags::Only(&[10_002]),
        relays: false,
        month: Some(OF_LIST),
        after: &[],
        place: Place::Attach,
        fill: Fill::WriteRelays,
    },
    Step {
        table: "author_relay",
        pass: &[PAIRS],
        tags: Tags::None,
        relays: true,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::Slices("author_relay"),
    },
    Step {
        table: "arrival_spread",
        pass: &[],
        tags: Tags::None,
        relays: true,
        month: Some(OF_MONTH),
        after: &[],
        place: Place::Attach,
        fill: Fill::Range {
            file: "arrival_spread",
            // The arrivals of 8 days before, and those written just after midnight.
            of: "sightings",
            back: (8, 7),
            windows: None,
        },
    },
    Step {
        table: "relay_removal_month",
        pass: &[],
        tags: Tags::None,
        relays: true,
        month: Some(OF_WINDOW),
        after: &["current", "deletion"],
        place: Place::Attach,
        fill: Fill::Range {
            file: "relay_removal_month",
            of: "transitions",
            back: (0, 0),
            windows: Some("relay_removal_month_windows"),
        },
    },
    Step {
        table: "delay_first",
        pass: &[PAIRS, EVENTS, NEW],
        tags: Tags::None,
        // A burst and a session are of an address, not of a canonical relay.
        relays: false,
        month: Some(OF_MONTH),
        after: &[],
        place: Place::Attach,
        fill: Fill::Slices("delay_first"),
    },
    Step {
        table: "relay_lag",
        pass: &[PAIRS, EVENTS],
        tags: Tags::None,
        relays: true,
        month: Some(OF_MONTH),
        after: &["write_relay_span"],
        place: Place::Attach,
        fill: Fill::Slices("relay_lag"),
    },
    Step {
        table: "relay_first",
        pass: &[PAIRS, EVENTS],
        tags: Tags::None,
        relays: true,
        month: Some(OF_DATE),
        after: &["write_relay_span"],
        place: Place::Attach,
        fill: Fill::Slices("relay_first"),
    },
    Step {
        table: "restricted_served",
        pass: &[PAIRS],
        tags: Tags::None,
        relays: true,
        month: Some(OF_DATE),
        after: &[],
        place: Place::Attach,
        fill: Fill::File("restricted_served"),
    },
    Step {
        table: "facet_month",
        pass: &[NEW, FACETS, TAGS],
        tags: Tags::Every,
        relays: false,
        month: Some(OF_DATE),
        after: &[],
        place: Place::Attach,
        fill: Fill::Facets(&["facet_month", "facet_month_tags"]),
    },
    Step {
        table: "facet_day",
        pass: &[NEW, FACETS, TAGS],
        tags: Tags::Every,
        relays: false,
        month: Some(OF_DAY),
        after: &[],
        place: Place::Attach,
        fill: Fill::Facets(&["facet_day"]),
    },
    Step {
        table: "cited_day",
        pass: &[NEW, FACETS],
        tags: Tags::Only(&[1, 6, 7, 16, 1111, 9735]),
        relays: false,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::Slices("cited_day"),
    },
    Step {
        table: "author_counts",
        pass: &[NEW, FACETS],
        tags: Tags::Of(&[1, 7, 1984]),
        relays: false,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::Slices("author_counts"),
    },
    Step {
        table: "zap_invoice",
        pass: &[NEW, RECEIPTS],
        tags: Tags::Only(&[9735]),
        relays: false,
        month: Some(OF_RECEIPT),
        after: &[],
        place: Place::Attach,
        fill: Fill::File("zap_invoice"),
    },
    Step {
        table: "zap_month",
        pass: &[NEW, RECEIPTS],
        tags: Tags::Only(&[9735]),
        relays: false,
        month: Some(OF_MONTH),
        after: &["zap_invoice"],
        place: Place::Attach,
        fill: Fill::Cut("zap_month"),
    },
    Step {
        table: "zap_signer_month",
        pass: &[NEW, RECEIPTS],
        tags: Tags::Only(&[9735]),
        relays: false,
        month: Some(OF_MONTH),
        after: &["zap_invoice"],
        place: Place::Attach,
        fill: Fill::Cut("zap_signer_month"),
    },
    Step {
        table: "relay_reach",
        pass: &[],
        tags: Tags::None,
        // It keeps the address, as `relay_state_log` does.
        relays: false,
        month: None,
        after: &[],
        place: Place::Attach,
        fill: Fill::Census("relay_reach"),
    },
    Step {
        table: "relay_list_stats",
        pass: &[],
        tags: Tags::None,
        relays: true,
        month: None,
        after: &["author_day", "current", "write_relay_span"],
        place: Place::Whole,
        fill: Fill::Classes("relay_list_stats"),
    },
    Step {
        table: "relay_declared",
        pass: &[],
        tags: Tags::None,
        relays: true,
        month: None,
        after: &["write_relay_span", "author_relay"],
        place: Place::Whole,
        fill: Fill::Declared,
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

/// The last day that `step`, of the days of the census, can hold when `ended` is the last one that has ended.
pub(in crate::stats) async fn last_census_day(
    session: &Session,
    step: &Step,
    ended: Option<Day>,
) -> Result<Option<Day>, Error> {
    if !step.reads_health() {
        return Ok(ended);
    }
    let health = derived::get(&session.pg, health::TABLE).await?;
    let written = health.map_or(0, |row| row.done_ins);
    Ok(ended.map(|day| day.min(written)).filter(|&day| day > 0))
}

/// Runs `step` for the insert days `days`, whose working tables have the rows of `cells`, and writes its checkpoint with the last
/// one. The error of a step leaves `failed` in the checkpoint, but for a `sum` table whose rows never began to go in
/// place: it is whole, and the step runs again (docs/spec/statistics.md#sum-once). A step that ended at the history
/// guard, in a rebuild, is no failure.
pub(super) async fn run(
    job: Job<'_>,
    session: &Session,
    step: &Step,
    days: (u16, u16),
    cells: &[Cell],
    limits: Limits,
) -> Result<(), Error> {
    let Err(error) = in_place(job, session, step, days, cells, limits).await else {
        return Ok(());
    };
    // A `sum` table that stopped with its rows going in place is failed already, and only a rebuild makes it again.
    let row = derived::get(&session.pg, step.table).await;
    let is_cut = step.place == Place::Once
        && row.is_ok_and(|row| row.is_some_and(|row| row.state == State::Failed));
    let piece = if is_cut { Piece::Rebuild } else { Piece::Day };
    failed::note(session, step.table, piece, &error).await;
    if step.place != Place::Once && !matches!(error, Error::HistoryGuard) {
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
    days: (u16, u16),
    cells: &[Cell],
    limits: Limits,
) -> Result<(), Error> {
    let removals = removals(job, step).await?;
    let next = made(job, session, step, days, cells, limits, Source::RECORD).await?;
    let next = run::settled(job, session, next).await?;
    if step.relays {
        // Another map loaded meanwhile: some of these rows can count by it.
        let row = derived::get(&session.pg, step.table).await?;
        if row.map(|row| row.canon) != Some(loaded(job).await?) {
            return Err(Error::MapMoved {
                table: step.table.to_owned(),
            });
        }
    }
    // The rows go in place only while the locks are held: another run could fill the same `<table>_next`.
    match step.place {
        Place::Attach => {
            session.prove().await?;
            place::attach(job.store, next, days.1.into()).await?;
        }
        Place::Once => {
            session
                .change(job, step.table, |row| row.state = State::Failed)
                .await?;
            place::attach(job.store, next, days.1.into()).await?;
        }
        Place::Whole => {
            session.prove().await?;
            if matches!(step.fill, Fill::Declared) {
                // The next day adds to these rows, so a run that stops before the checkpoint leaves a table that is
                // counted whole again.
                session
                    .change(job, step.table, |row| row.state = State::Failed)
                    .await?;
                keep_sources(session, step, removals).await?;
            }
            place::exchange(job.store, next, days.1.into()).await?;
        }
    }
    failed::settle_all(session, step.table).await?;
    session
        .change(job, step.table, |row| {
            row.state = State::Ok;
            row.done_ins = days.1.into();
        })
        .await
}

/// Makes `<table>_next` of `step` new, with its rows for the insert days `days`, whose working tables have the rows of `cells`.
pub(in crate::stats) async fn made(
    job: Job<'_>,
    session: &Session,
    step: &Step,
    days: (u16, u16),
    cells: &[Cell],
    limits: Limits,
    source: Source,
) -> Result<Next, Error> {
    let next = place::next(job.store, step.table).await?;
    let rows = Rows {
        days,
        seconds: (0, u64::MAX),
        asked: (0, u32::MAX),
        without: &[],
        limits,
        cells,
        source,
    };
    match (step.fill, step.part()) {
        (Fill::Slices(_) | Fill::Cut(_) | Fill::Range { .. }, Some(form)) => {
            place::part(job.store, step.table, form).await?;
            fill(job, session, step, rows).await?;
            sum(job, session, step, limits).await?;
            place::drop_part(job.store, step.table).await?;
        }
        _ => fill(job, session, step, rows).await?,
    }
    Ok(next)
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
    let kinds = RESTRICTED.map(|kind| kind.0).to_vec();
    let restricted = [("restricted", kinds.into())];
    match step.fill {
        Fill::File(file) => send(job, session, file, &[&days[..], &restricted].concat()).await,
        Fill::Range {
            file,
            of,
            back,
            windows,
        } => {
            let source = rows.source.params();
            let (a, b) = rows.seconds;
            let gone = run::removed(job, FROM_SIGHTINGS).await?;
            let gone: Vec<u32> = gone.iter().map(|r| r.0).collect();
            let every = [("every", (d1 == 0).into()), ("removed_sg", gone.into())];
            let fill = Sliced {
                target: step.target(),
                sql: sql::load(file)?,
                params: &[&days[..], &every, &source].concat(),
                tables: &[if of == Source::RECORD.sightings {
                    rows.source.sightings
                } else {
                    of
                }],
                days: (d1.saturating_sub(back.0), d2.saturating_sub(back.1)),
            };
            let k = rows.limits.k;
            let counts = count(job, fill.tables, fill.days, a..=b, k).await?;
            for mut slice in slices(&counts.cells(k), k) {
                // A cell at an end of the seconds can begin before it or end after it.
                (slice.a, slice.b) = (slice.a.max(a), slice.b.min(b));
                sliced(job, session, fill, slice).await?;
            }
            let Some(file) = windows else { return Ok(()) };
            let range = [("a", a.into()), ("b", b.into())];
            send(job, session, file, &[&days[..], &range].concat()).await
        }
        Fill::Facets(files) => {
            let params = [("most_values", rows.limits.most_values.into())];
            for file in files {
                send(job, session, file, &params).await?;
            }
            Ok(())
        }
        Fill::Slices(file) => {
            let fill = Sliced {
                target: step.target(),
                sql: sql::load(file)?,
                params: &[&days[..], &rows.source.params(), &restricted].concat(),
                tables: &rows.source.counted(),
                days: rows.days,
            };
            let k = rows.limits.k;
            each_sliced(job, session, fill, rows.cells, (k, k)).await
        }
        Fill::Cut(file) => {
            let fill = Sliced {
                target: step.target(),
                sql: sql::load(file)?,
                params: &days,
                tables: &[BODIES],
                days: rows.days,
            };
            let (a, b) = rows.seconds;
            sliced(job, session, fill, Slice::new(a, b)).await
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
            for class in ["size", "age", "known", "active"] {
                let params = [&days[..], &[("class", class.into())]].concat();
                send(job, session, file, &params).await?;
            }
            const LAST: &str = "last_relay";
            let last: Vec<u32> = run::rows(job, sql::load(LAST)?, &[], LAST).await?;
            let statement = Statement {
                target: Target::Next(step.table),
                sql: sql::load("relay_list_relays")?,
                params: &[],
            };
            let whole = Relays {
                days: rows.days,
                lo: 0,
                hi: last.first().copied().unwrap_or(0),
            };
            let cut =
                |part: Relays| -> Cut<'_, Relays> { Box::pin(async move { Ok(part.halves()) }) };
            in_parts(job, session, statement, whole, Relays::bounds, cut).await?;
            Ok(())
        }
        Fill::Declared => declared(job, session, step, rows).await,
        Fill::Lists => lists::spans(job, session, step.kinds(), rows.days, rows.limits.k).await,
        Fill::WriteRelays => lists::relays(job, session, rows.days, rows.limits.k).await,
        Fill::Sessions(file) => {
            let asked = job.store.asked_at(d2).await?;
            let since = asked.map_or(u64::MAX, |asked| asked.since);
            let statement = Statement {
                target: Target::Next(step.table),
                sql: sql::load(file)?,
                params: &[("every", (d1 == 0).into()), ("since", since.into())],
            };
            for days in session_days(job, (d1, d2), rows.limits.k).await? {
                let whole = Relays {
                    days,
                    lo: 0,
                    hi: u32::MAX,
                };
                let cut = |part| -> Cut<'_, Relays> { Box::pin(cut_relays(job, part)) };
                in_parts(job, session, statement, whole, Relays::bounds, cut).await?;
            }
            Ok(())
        }
        Fill::Samples(file) => {
            let (m1, m2) = rows.asked;
            let params = [&days[..], &[("m1", m1.into()), ("m2", m2.into())]].concat();
            send(job, session, file, &params).await
        }
        Fill::Deletion => {
            // Two parts can have rows of one key: the table keeps the largest of each.
            let fill = Sliced {
                target: step.target(),
                sql: sql::load(step.table)?,
                params: &[],
                tables: &[BODIES],
                days: rows.days,
            };
            let slice = Slice::new(rows.seconds.0, rows.seconds.1);
            sliced(job, session, fill, slice).await?;
            vanish(job, session, fill, slice).await
        }
        Fill::Census(file) => {
            let first = census_days(job).await?.map_or(u16::MAX, |days| days.0);
            for day in d1.max(first)..=d2 {
                let day = [("d1", day.into()), ("d2", day.into())];
                send(job, session, file, &day).await?;
            }
            Ok(())
        }
    }
}

/// How many removals of an author have ended. One takes the rows of the author out of both tables that `relay_declared`
/// reads, with no rebuild, and what they gave stays in it. The rows of another table rest on no row of an author who went:
/// 0.
pub(in crate::stats) async fn removals(job: Job<'_>, step: &Step) -> Result<i64, Error> {
    if !matches!(step.fill, Fill::Declared) {
        return Ok(0);
    }
    let sql =
        "SELECT toInt64(count()) FROM prune_log FINAL WHERE what = 'author' AND state = 'done'";
    let ended = run::read(job, sql, &[], "relay_declared.removals").await?;
    Ok(ended.first().copied().unwrap_or(0))
}

/// The rebuilds of the tables that `step` reads, one number for each, and `removals`. `None`: one of them waits for its
/// rebuild or is rebuilt now. It has the number of that rebuild already, and still the rows from before it, or not all of
/// them.
async fn sources(session: &Session, step: &Step, removals: i64) -> Result<Option<Value>, Error> {
    let mut epochs = vec![removals];
    for table in step.after {
        let row = derived::get(&session.pg, table).await?;
        if row
            .as_ref()
            .is_some_and(|row| row.state == State::Rebuilding)
        {
            return Ok(None);
        }
        epochs.push(row.map_or(0, |row| row.epoch.into()));
    }
    Ok(Some(epochs.into()))
}

fn sources_of(step: &Step) -> String {
    format!("sources:{}", step.table)
}

/// Keeps the rebuilds of the tables that the rows of `step`, all of them counted now, rest on, and the `removals` from
/// before the count: one that ended during it can have left rows of its author in it.
pub(in crate::stats) async fn keep_sources(
    session: &Session,
    step: &Step,
    removals: i64,
) -> Result<(), Error> {
    let sources = sources(session, step, removals).await?;
    let sources = sources.unwrap_or(Value::Null);
    session.set_position(&sources_of(step), &sources).await
}

/// Whether no table that `step` reads was built again, or lost an author, since the table of `step` was counted whole.
pub(in crate::stats) async fn stands_on_sources(
    job: Job<'_>,
    session: &Session,
    step: &Step,
) -> Result<bool, Error> {
    let sources = sources(session, step, removals(job, step).await?).await?;
    Ok(sources.is_some() && session.position(&sources_of(step)).await? == sources)
}

/// Fills `relay_declared_next`: the rows that the table has, and what the authors with a new pair or a new list since its
/// last day give now, less what they gave then. In a rebuild, and when a table that it reads was built again or lost an
/// author, what every author gives.
async fn declared(
    job: Job<'_>,
    session: &Session,
    step: &Step,
    rows: Rows<'_>,
) -> Result<(), Error> {
    /// A part of the authors has this many times more pairs than a slice has rows (start value): the engine adds up the
    /// pairs of an author in their order and holds only the relays that the authors of the part list.
    const OF_A_ROW: u64 = 8;
    let (d1, d2) = rows.days;
    let row = derived::get(&session.pg, step.table).await?;
    let stands = d1 > 0 && stands_on_sources(job, session, step).await?;
    let counted = row.filter(|row| stands && row.state == State::Ok);
    let days = [
        ("d0", counted.as_ref().map_or(0, |row| row.done_ins).into()),
        ("d2", d2.into()),
    ];
    let parts = if counted.is_some() {
        vec![Keys::ALL]
    } else {
        let pairs = "SELECT count() FROM author_relay";
        let pairs: Vec<u64> = run::read(job, pairs, &[], "relay_declared.pairs").await?;
        Keys::even(pairs.iter().sum(), rows.limits.k.saturating_mul(OF_A_ROW))
    };
    let form = "(relay UInt32, events Int64, declared Int64, authors_seen Int64, declared_authors Int64) \
                ENGINE = MergeTree ORDER BY relay";
    place::part(job.store, step.table, form).await?;
    let statement = Statement {
        target: Target::Part(step.table),
        sql: sql::load(step.table)?,
        params: &days,
    };
    // `author_relay` names an author by 8 bytes, so a cut between two keys that share them would count both twice.
    let cut = |part: Keys| -> Cut<'_, Keys> {
        Box::pin(async move {
            let is_one = part.p[..8] == part.q[..8];
            Ok(if is_one { Vec::new() } else { part.halves() })
        })
    };
    for part in parts {
        in_parts(job, session, statement, part, Keys::bounds, cut).await?;
    }
    send(job, session, "relay_declared_sum", &days).await?;
    place::drop_part(job.store, step.table).await
}

/// Writes `<table>_next` of `step` from its `<table>_part` (docs/spec/statistics.md#parts). Two tables go one insert day
/// at a time: the class of a late arrival of `delay_first` and the place of an event of `cited_day` are those of its day.
pub(in crate::stats) async fn sum(
    job: Job<'_>,
    session: &Session,
    step: &Step,
    limits: Limits,
) -> Result<(), Error> {
    let file = format!("{}_sum", step.table);
    let sql = sql::load(&file)?;
    if !["delay_first", "cited_day"].contains(&step.table) {
        return run::statement(job, session, sql, &[], &file).await;
    }
    let days = format!("SELECT DISTINCT ins FROM {}_part ORDER BY ins", step.table);
    let days: Vec<u16> = run::rows(job, &days, &[], &format!("{}.days", step.table)).await?;
    for day in days {
        let day = ("d", day.into());
        if step.table == "cited_day" {
            cited(
                job,
                session,
                sql,
                &[
                    day,
                    ("places", limits.most_cited.into()),
                    ("run", newest_ranking(job).await?.into()),
                ],
            )
            .await?;
        } else {
            let restricted = RESTRICTED.map(|kind| kind.0).to_vec().into();
            let params = [day, ("restricted", restricted)];
            run::statement(job, session, sql, &params, &file).await?;
        }
    }
    Ok(())
}

/// The most cited events of one insert day, by the statement `sql` for all of its targets, or for ranges of them where one
/// does not fit. Each part gives its own places, among which are those of the day, and the rows beyond these go.
async fn cited(
    job: Job<'_>,
    session: &Session,
    sql: &str,
    params: Params<'_>,
) -> Result<(), Error> {
    let statement = Statement {
        target: Target::Next("cited_day"),
        sql,
        params,
    };
    let cut = |part: Keys| -> Cut<'_, Keys> { Box::pin(async move { Ok(part.halves()) }) };
    let went = in_parts(job, session, statement, Keys::ALL, Keys::bounds, cut).await?;
    if went.cuts > 0 {
        send(job, session, "cited_day_places", params).await?;
    }
    Ok(())
}

/// The newest run of the ranking that converged and has its keys, which a day of `cited_day` counts apart; 0: there is none,
/// as after a restore. A run ends at any moment, so the parts of a day take one number.
async fn newest_ranking(job: Job<'_>) -> Result<u32, Error> {
    let sql = "SELECT max(run) FROM rank \
               WHERE below = 0 AND run IN (SELECT run FROM rank_runs FINAL WHERE converged = 1)";
    let run: Vec<u32> = run::rows(job, sql, &[], "cited_day.run").await?;
    Ok(run.first().copied().unwrap_or(0))
}

/// A part of a statement: the canonical relays `lo` to `hi`, for the coverage in the sessions of these insert days.
#[derive(Clone, Copy, Debug)]
struct Relays {
    days: (u16, u16),
    lo: u32,
    hi: u32,
}

impl Relays {
    fn bounds(self) -> Vec<(&'static str, Value)> {
        vec![
            ("d1", self.days.0.into()),
            ("d2", self.days.1.into()),
            ("lo", self.lo.into()),
            ("hi", self.hi.into()),
        ]
    }

    /// The part in two, between its lowest relay and its highest; none: it is one relay.
    fn halves(self) -> Vec<Relays> {
        if self.lo == self.hi {
            return Vec::new();
        }
        let middle = self.lo.midpoint(self.hi);
        let of = |lo, hi| Relays { lo, hi, ..self };
        vec![of(self.lo, middle), of(middle + 1, self.hi)]
    }
}

/// The two halves of `part` where it does not fit: its relays, and for one relay its insert days, the earlier ones first,
/// because the rows of the later ones are made from theirs. None: one relay on one day cannot be cut.
async fn cut_relays(job: Job<'_>, part: Relays) -> Result<Vec<Relays>, Error> {
    const FILE: &str = "coverage_relays";
    let found: Vec<(u32, u32)> = run::rows(job, sql::load(FILE)?, &part.bounds(), FILE).await?;
    if let Some(&(middle, _)) = found.first().filter(|(middle, last)| middle < last) {
        let (first, second) = (
            Relays { hi: middle, ..part },
            Relays {
                lo: middle + 1,
                ..part
            },
        );
        return Ok(vec![first, second]);
    }
    let (d1, d2) = part.days;
    if d1 == d2 {
        return Ok(Vec::new());
    }
    let middle = d1.midpoint(d2);
    let of = |days| Relays { days, ..part };
    Ok(vec![of((d1, middle)), of((middle + 1, d2))])
}

/// The ranges of the insert days `d1` to `d2`, each with at most `k` history sessions or of one day; one range when
/// there is no session.
async fn session_days(
    job: Job<'_>,
    (d1, d2): (u16, u16),
    k: u64,
) -> Result<Vec<(u16, u16)>, Error> {
    const FILE: &str = "session_days";
    let params = [("d1", d1.into()), ("d2", d2.into())];
    let days: Vec<(u16, u64)> = run::rows(job, sql::load(FILE)?, &params, FILE).await?;
    let mut ranges = Vec::new();
    let (mut first, mut sum) = (d1, 0);
    for (day, n) in days {
        if sum > 0 && sum + n > k {
            ranges.push((first, day - 1));
            (first, sum) = (day, 0);
        }
        sum += n;
    }
    ranges.push((first, d2));
    Ok(ranges)
}

async fn send(
    job: Job<'_>,
    session: &Session,
    file: &'static str,
    params: Params<'_>,
) -> Result<(), Error> {
    run::statement(job, session, sql::load(file)?, params, file).await
}

/// The vanish rows of `deletion`, which `fill` writes for the events of `slice` too: the relays of each request in
/// canonical form (docs/spec/statistics.md#deletion).
async fn vanish(
    job: Job<'_>,
    session: &Session,
    fill: Sliced<'_>,
    slice: Slice,
) -> Result<(), Error> {
    urls::renew(job, session).await?;
    let found = Sliced {
        target: urls::URLS,
        sql: sql::load("deletion_vanish_urls")?,
        ..fill
    };
    sliced(job, session, found, slice).await?;
    urls::forms(job, session).await?;
    let fill = Sliced {
        sql: sql::load("deletion_vanish")?,
        ..fill
    };
    sliced(job, session, fill, slice).await?;
    urls::drop_urls(job).await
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

    use super::super::pass::{EVENTS, FACETS, NEW, PAIRS, RECEIPTS, TABLES, TAGS};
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
            ("relay_list_stats", "write_relay_span"),
            ("relay_declared", "write_relay_span"),
            ("relay_declared", "author_relay"),
            ("relay_removal_month", "current"),
            ("relay_removal_month", "deletion"),
            ("relay_lag", "write_relay_span"),
            ("relay_first", "write_relay_span"),
            ("zap_month", "zap_invoice"),
            ("zap_signer_month", "zap_invoice"),
        ] {
            let step = STEPS.iter().find(|s| s.table == table);
            assert!(step.is_some_and(|s| s.after.contains(&after)), "{table}");
        }
    }

    // Property: no table comes before one that a headline waits for, but one that such a table reads, so the slowest
    // tables hold no headline back. Source of truth: docs/spec/statistics.md#headline-log, the tables written here.
    #[test]
    fn the_tables_of_the_headlines_come_first() {
        let first = [
            "kind_day",
            "relay_day",
            "relay_kind_month",
            "seen_day",
            "replication",
            "coverage_month",
            "author_day",
            "active_authors",
            "relay_census_day",
        ];
        let steps: Vec<&str> = STEPS.iter().map(|step| step.table).collect();
        assert_eq!(steps[..first.len()], first);
        for source in crate::stats::headline::sources() {
            assert!(
                first.contains(&source) || !steps.contains(&source),
                "{source}"
            );
        }
    }

    // Property: a step names in `pass` each working table that a file of it reads, so a rebuild never runs a file on a
    // working table that it left empty, and it fills no table for nothing; a file that reads `day_events` also needs the
    // table that it is made from, `current` and the lists those that give an event its arrival, and the tables of the facets what
    // `day_tags` is made from. Source of truth: the files of `sql/`, and docs/spec/statistics.md#rebuild.
    #[test]
    fn a_step_names_the_working_tables_of_its_files() {
        for step in STEPS {
            let names = match (step.fill, step.table) {
                (Fill::Facets(files), _) => files,
                (_, "deletion") => &["deletion", "deletion_vanish"],
                (Fill::Lists | Fill::WriteRelays, _) => &["list_weights", "list_versions"],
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
                "current" | "list_span" | "write_relay_span" => &[PAIRS, EVENTS, NEW],
                "replication" | "relay_first" => &[PAIRS, EVENTS],
                "facet_month" | "facet_day" => &[NEW, FACETS, TAGS],
                "author_counts" | "cited_day" => &[NEW, FACETS],
                "delay_first" => &[PAIRS, EVENTS, NEW],
                "zap_invoice" | "zap_month" | "zap_signer_month" => &[NEW, RECEIPTS],
                _ => &read,
            };
            assert_eq!(step.pass, expected, "{}", step.table);
            assert!(read.iter().all(|t| step.pass.contains(t)), "{}", step.table);
            let facets = code.iter().any(|line| line.contains("facets")) || read.contains(&TAGS);
            assert_eq!(step.pass.contains(&FACETS), facets, "{}", step.table);
            let receipts = code.iter().any(|line| line.contains("receipt"));
            assert_eq!(step.pass.contains(&RECEIPTS), receipts, "{}", step.table);
        }
    }
}
