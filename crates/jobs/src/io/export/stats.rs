//! The statistics files of a folder: the views of the tables per period at the cut, of the whole installation whatever
//! the filter (docs/spec/data.md#export).

use bigbrotr_store::coverage::{self, Denominators};
use bigbrotr_store::lookup::LookupError;
use serde_json::Value;

use super::rows::{Key, Select, Source};
use crate::io::folder::STATS;
use crate::io::{Error, Stop};
use crate::stats::run::{self, Job};

/// The sources, in the order of `STATS`.
pub(super) const SOURCES: [Source; 9] = {
    use Key::Number;
    let [
        delay_first,
        kind_day,
        relay_day,
        relay_first,
        relay_kind_month,
        relay_lag,
        relay_removal_month,
        replication,
        restricted_served,
    ] = &STATS;
    [
        Source {
            table: delay_first,
            rows: include_str!("sql/delay_first.sql"),
            key: &[
                Number("UInt32"),
                Number("UInt16"),
                Number("Int8"),
                Number("Int8"),
            ],
            cut: None,
            twice: false,
        },
        Source {
            table: kind_day,
            rows: include_str!("sql/kind_day.sql"),
            key: &[Number("UInt16"), Number("UInt16")],
            cut: None,
            twice: false,
        },
        Source {
            table: relay_day,
            rows: include_str!("sql/relay_day.sql"),
            key: &[Number("UInt32"), Number("UInt16")],
            cut: None,
            twice: false,
        },
        Source {
            table: relay_first,
            rows: include_str!("sql/relay_first.sql"),
            key: &[Number("UInt32"), Number("UInt16"), Number("Int8")],
            cut: None,
            twice: false,
        },
        Source {
            table: relay_kind_month,
            rows: include_str!("sql/relay_kind_month.sql"),
            key: &[Number("UInt32"), Number("UInt32"), Number("UInt16")],
            cut: None,
            twice: false,
        },
        Source {
            table: relay_lag,
            rows: include_str!("sql/relay_lag.sql"),
            key: &[Number("UInt32"), Number("UInt32"), Number("Int8")],
            cut: None,
            twice: false,
        },
        Source {
            table: relay_removal_month,
            rows: include_str!("sql/relay_removal_month.sql"),
            key: &[Number("UInt32"), Number("UInt32")],
            cut: None,
            twice: false,
        },
        Source {
            table: replication,
            rows: include_str!("sql/replication.sql"),
            key: &[Number("UInt32"), Number("UInt16"), Number("UInt32")],
            cut: None,
            twice: false,
        },
        Source {
            table: restricted_served,
            rows: include_str!("sql/restricted_served.sql"),
            key: &[Number("UInt32"), Number("UInt16"), Number("UInt16")],
            cut: None,
            twice: false,
        },
    ]
};

/// The statistics tables that these files are made from, the denominators included.
pub(super) const READ: [&str; 11] = [
    "delay_first",
    "kind_day",
    "relay_day",
    "relay_first",
    "relay_kind_month",
    "relay_lag",
    "relay_removal_month",
    "replication",
    "restricted_served",
    "coverage_month",
    "relay_span",
];

/// The counts of one read of the denominators: one parameter holds them.
const COUNTS: usize = 5_000;

/// The rebuilds of the tables of `READ` so far, by table. A rebuild counts itself before it puts a table in place, so the
/// same counts before the first file and after the last one mean that every file is of one table. No export starts while
/// one of them runs.
pub(super) async fn epochs(job: Job<'_>) -> Result<Vec<(String, u32)>, Error> {
    let found: Vec<(String, u32)> = run::rows(
        job,
        "SELECT toString(tbl), epoch FROM derived_state FINAL \
         WHERE tbl IN {tables:Array(String)} AND state != 'rebuilding' ORDER BY tbl",
        &[("tables", READ.to_vec().into())],
        "export.epochs",
    )
    .await?;
    match READ
        .iter()
        .find(|t| !found.iter().any(|(name, _)| name == *t))
    {
        None => Ok(found),
        Some(table) => Err(Error::Failed {
            reason: format!(
                "the statistics table {table} is built again now, so its files could hold a part of two versions"
            ),
            fix: "let maintain end the rebuild (bigbrotr status shows it), then run export again"
                .to_owned(),
        }),
    }
}

/// What the statistics files hold: every row up to `as_of`, with the denominators of `shares`.
pub(super) fn select(as_of: u16, public: bool, shares: &[Share]) -> Select {
    let own = |value: fn(&Share) -> Value| Value::from_iter(shares.iter().map(value));
    Select {
        kinds: Vec::new(),
        from: 0,
        to: u64::MAX,
        relay: 0,
        first_ins: 0,
        as_of,
        public,
        session: None,
        own: vec![
            ("month", own(|s| s.month.into())),
            ("kind", own(|s| s.kind.into())),
            ("collected", own(|s| s.of.relays_collected.into())),
            ("covered", own(|s| s.of.relays_covered.into())),
            // As its bits, because the engine reads the text of a float with an error in the last digit; all of them, which
            // no share is, for none, because a list in a parameter holds no null.
            (
                "share",
                own(|s| s.of.weighted_share.map_or(u64::MAX, f64::to_bits).into()),
            ),
            ("low", own(|s| u8::from(s.of.low_coverage).into())),
        ],
    }
}

/// The denominators of a month of `created_at` from a kind on, up to the kind of the next one of that month.
pub(super) struct Share {
    month: u32,
    kind: u16,
    of: Denominators,
}

/// The denominators of `bb.replication` at the cut. The view reads them at the last day of the job, which can be after
/// the cut, so these come from the lookup of the store, which takes a cut.
pub(super) async fn shares(job: Job<'_>, as_of: u16) -> Result<Vec<Share>, Stop> {
    let counts: Vec<(u32, u16)> = run::rows(
        job,
        "SELECT DISTINCT month, kind FROM replication WHERE ins <= {as_of:UInt16} ORDER BY month, kind",
        &[("as_of", as_of.into())],
        "export.replication.counts",
    )
    .await?;
    let mut shares: Vec<Share> = Vec::new();
    for counts in counts.chunks(COUNTS) {
        let counts: Vec<_> = counts.iter().map(|&(m, k)| (m, Some(k))).collect();
        run::may_start(job).await?;
        let found = coverage::denominators(job.store, &counts, as_of)
            .await
            .map_err(|e| match e {
                LookupError::Store(e) => e.into(),
                e => Stop::Text(e.to_string()),
            })?;
        for ((month, kind), of) in found {
            // The kinds differ only by what the sessions skipped, so a month has few values.
            if !matches!(shares.last(), Some(s) if s.month == month && s.of == of) {
                shares.push(Share {
                    month,
                    kind: kind.unwrap_or_default(),
                    of,
                });
            }
        }
    }
    Ok(shares)
}
