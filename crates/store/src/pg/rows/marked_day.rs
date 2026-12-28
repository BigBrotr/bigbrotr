//! `marked_day`: an insert day whose locator rows were skipped (a locator insert past its deadline, collect) or may
//! be lost (the repair after an unclean stop, maintain; a block of an import that stopped, `open_epoch::release`).
//! maintain rebuilds the day; a read that misses while a mark is open answers "index incomplete"
//! (docs/spec/flow.md#epoch).

use std::time::SystemTime;

use tokio_postgres::GenericClient;
use tokio_postgres::types::{FromSql, Type};

use super::{BoxError, get, text_enum};
use crate::{Error, pg_error};

text_enum! {
    /// The locators. `by_arrival` is never marked: it is written with the bodies.
    Locator {
        IdIndex = "id_index",
        Tags = "tags",
        ByTime = "by_time",
        ByAuthor = "by_author",
        ByArrival = "by_arrival",
    }
}

/// The locators that a mark can name (docs/spec/data.md#locators): the chain skips them under load, and a stop can
/// come before their rows. `by_arrival` is written with the bodies and never skipped, so it is not one of them.
pub const LOCATORS: [Locator; 4] = [
    Locator::IdIndex,
    Locator::Tags,
    Locator::ByTime,
    Locator::ByAuthor,
];

/// The locator of a mark: a read of one of `by_arrival` fails, as the rebuild of one day would give a body a second
/// number there.
struct Marked(Locator);

impl<'a> FromSql<'a> for Marked {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Marked, BoxError> {
        match Locator::from_sql(ty, raw)? {
            Locator::ByArrival => Err("by_arrival is never marked".into()),
            tbl => Ok(Marked(tbl)),
        }
    }

    fn accepts(ty: &Type) -> bool {
        Locator::accepts(ty)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub tbl: Locator,
    /// The insert day, days since 1970-01-01 UTC.
    pub ins: i32,
    pub since: SystemTime,
}

/// Marks the insert day `ins` of `tbl` at `since`. A day already marked keeps its first `since`: the rows are
/// missing from that time on. Returns whether the mark is new.
pub async fn mark(
    c: &impl GenericClient,
    tbl: Locator,
    ins: i32,
    since: SystemTime,
) -> Result<bool, Error> {
    let added = c
        .execute(
            "INSERT INTO marked_day (tbl, ins, since) VALUES ($1, $2, $3) ON CONFLICT (tbl, ins) DO NOTHING",
            &[&tbl.as_str(), &ins, &since],
        )
        .await
        .map_err(pg_error("mark an insert day"))?;
    Ok(added == 1)
}

/// The open marks, by table and day.
pub async fn list(c: &impl GenericClient) -> Result<Vec<Mark>, Error> {
    let at = "read the marked days";
    let rows = c
        .query(
            "SELECT tbl, ins, since FROM marked_day ORDER BY tbl, ins",
            &[],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter()
        .map(|r| {
            Ok(Mark {
                tbl: get::<Marked>(r, 0, at)?.0,
                ins: get(r, 1, at)?,
                since: get(r, 2, at)?,
            })
        })
        .collect()
}
