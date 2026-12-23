//! `level_raise`: a derived table to rebuild after a level raise of a kind. docs/spec/statistics.md#level-raise says
//! which raise marks which table. The day job decides the rebuild; this keeps its state.

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::text_enum;
use crate::{Error, pg_error};

text_enum! {
    Table {
        AuthorCounts = "author_counts",
        Deletion = "deletion",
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

/// One row. Meanings: docs/spec/data.md#postgresql.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LevelRaise {
    pub tbl: Table,
    pub kind: i32,
    /// The `config_log` time of the raise.
    pub raised: SystemTime,
    pub state: State,
    /// Richer rows of the kind written after the last rebuild.
    pub late: i64,
    pub rebuilt_at: Option<SystemTime>,
}

/// Writes `l` as the row of its table and kind: a new row, or every column of the row that has it.
pub async fn put(c: &impl GenericClient, l: &LevelRaise) -> Result<(), Error> {
    c.execute(
        "INSERT INTO level_raise (tbl, kind, raised, state, late, rebuilt_at) VALUES ($1, $2, $3, $4, $5, $6) \
         ON CONFLICT (tbl, kind) DO UPDATE SET raised = EXCLUDED.raised, state = EXCLUDED.state, \
           late = EXCLUDED.late, rebuilt_at = EXCLUDED.rebuilt_at",
        &[
            &l.tbl.as_str(),
            &l.kind,
            &l.raised,
            &l.state.as_str(),
            &l.late,
            &l.rebuilt_at,
        ],
    )
    .await
    .map_err(pg_error("put a level raise"))?;
    Ok(())
}
