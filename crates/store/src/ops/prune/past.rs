//! What the actions of `prune` and `keep` took from the record so far, as an export folder states it
//! (docs/spec/data.md#export-removed).

use bigbrotr_core::Level;
use bigbrotr_core::time::Partition;
use serde::Deserialize;

use super::{Form, Month, Select};
use crate::{Error, Store, ch_error};

/// The rows that one action names. No author and no id: who asked to go is not named again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Took {
    /// The events of whole months of `created_at`, with their sightings.
    Months(Vec<Partition>),
    /// The sightings of whole months; the events stay.
    Provenance(Vec<Partition>),
    /// The events of a kind; `before`: only those of the months before this one.
    Kind {
        kind: u16,
        before: Option<Partition>,
    },
    /// The events of one author.
    Author,
    /// One event.
    Id,
    /// What only an import had brought.
    Import,
    /// What the level `to` does not keep, of the events of a kind above it.
    Level {
        kind: u16,
        to: Level,
        before: Option<Partition>,
    },
    /// What the level `to` does not keep, of the events that were deleted, expired or vanished.
    Marked { to: Level },
}

/// One action that began, the oldest first; one that found no row is none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Past {
    pub took: Took,
    /// Its start.
    pub at_ms: i64,
}

/// The actions of `prune_log`.
pub async fn past(store: &Store) -> Result<Vec<Past>, Error> {
    #[derive(clickhouse::Row, Deserialize)]
    struct Logged {
        id: u64,
        what: String,
        arg: String,
        at_ms: i64,
    }
    let rows: Vec<Logged> = store
        .clickhouse()
        .query(
            "SELECT id, toString(what) AS what, arg, toUnixTimestamp64Milli(at) AS at_ms FROM prune_log FINAL \
             WHERE rows > 0 OR state = 'running' OR what IN ('months', 'keep', 'provenance') ORDER BY id",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the prune actions"))?;
    rows.into_iter()
        .map(|row| {
            let form =
                Form::parse(&row.what, &row.arg).ok_or_else(|| super::unread(row.id, &row.what))?;
            Ok(Past {
                took: took(&form),
                at_ms: row.at_ms,
            })
        })
        .collect()
}

fn took(form: &Form) -> Took {
    let months = |values: &[u32]| values.iter().filter_map(|v| Partition::new(*v)).collect();
    let before = |month: Option<Month>| month.and_then(|m| Partition::new(m.value()));
    match form {
        Form::Months(_) | Form::Keep(_) => Took::Months(months(form.months())),
        Form::Provenance(_) => Took::Provenance(months(form.months())),
        Form::Keys(Select::Kind { kind, before: of }) => Took::Kind {
            kind: *kind,
            before: before(*of),
        },
        Form::Keys(Select::Author(_)) => Took::Author,
        Form::Keys(Select::Id(_)) => Took::Id,
        Form::Import(_) => Took::Import,
        Form::Level(rewrite) => Took::Level {
            kind: rewrite.kind,
            to: rewrite.to.level(),
            before: before(rewrite.before),
        },
        Form::Marked(to) => Took::Marked { to: to.level() },
    }
}
