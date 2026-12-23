//! The columns `tbl` and `state` of `level_raise`: a derived table to rebuild after a level raise of a kind. The jobs
//! write the rows and decide the rebuild, and an import adds its rows to `late`; docs/spec/statistics.md#level-raise says
//! which raise marks which table.

use std::collections::BTreeMap;

use tokio_postgres::GenericClient;

use super::text_enum;
use crate::{Error, pg_error};

text_enum! {
    Table {
        AuthorCounts = "author_counts",
        Deletion = "deletion",
        FacetDay = "facet_day",
        FacetMonth = "facet_month",
        ZapInvoice = "zap_invoice",
        ZapMonth = "zap_month",
        ZapSignerMonth = "zap_signer_month",
    }
}

text_enum! {
    State {
        Waiting = "waiting",
        Rebuilding = "rebuilding",
        Done = "done",
    }
}

/// Adds the richer rows of each kind of `rows` to `late` of the marks of that kind whose rebuild is `done`, in the
/// caller's transaction. A mark that waits takes none: of a kind that was raised before, a `late` above 0 would start
/// the rebuild at once, and not a day after the raise.
pub(crate) async fn add_late(
    c: &impl GenericClient,
    rows: &BTreeMap<u16, u64>,
) -> Result<(), Error> {
    if rows.is_empty() {
        return Ok(());
    }
    let kinds: Vec<i32> = rows.keys().map(|k| i32::from(*k)).collect();
    let late: Vec<i64> = rows
        .values()
        .map(|n| i64::try_from(*n).unwrap_or(i64::MAX))
        .collect();
    c.execute(
        "UPDATE level_raise AS l SET late = l.late + r.late \
         FROM unnest($1::integer[], $2::bigint[]) AS r (kind, late) WHERE l.kind = r.kind AND l.state = 'done'",
        &[&kinds, &late],
    )
    .await
    .map_err(pg_error("add the late rows of a level raise"))?;
    Ok(())
}
