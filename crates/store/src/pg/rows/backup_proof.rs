//! `backup_proof`: the last proof of each backed-up table partition (docs/spec/deploy.md#backup-verify). The verify
//! step writes a proof; the next backup starts a new base for each partition whose chain is bad, and ends every mark.

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::text_enum;
use crate::{Error, pg_error};

text_enum! {
    Outcome {
        Ok = "ok",
        Fail = "fail",
    }
}

/// One proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proof {
    /// A ClickHouse table, or `pg:<table>`.
    pub tbl: String,
    /// The partition id; `""` for a table without partitions.
    pub partition: String,
    /// The backup whose manifest named the proven piece.
    pub backup: String,
    /// The newest piece of the chain that was restored.
    pub piece: String,
    pub cycle: i32,
    pub proven_at: SystemTime,
    pub result: Outcome,
    /// The failed step: restore, count, id, signature.
    pub detail: Option<String>,
}

/// Writes `p` as the one row of its partition. A failed proof sets `chain_bad`. A proof of a partition that passes keeps
/// it, since only the next backup ends it (`end_marks`); a PostgreSQL file has no chain, so a good copy ends its mark.
pub async fn put(c: &impl GenericClient, p: &Proof) -> Result<(), Error> {
    c.execute(
        "INSERT INTO backup_proof AS b (tbl, partition, backup, piece, cycle, proven_at, result, detail, chain_bad) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $7 = 'fail') \
         ON CONFLICT (tbl, partition) DO UPDATE SET backup = EXCLUDED.backup, piece = EXCLUDED.piece, \
           cycle = EXCLUDED.cycle, proven_at = EXCLUDED.proven_at, result = EXCLUDED.result, \
           detail = EXCLUDED.detail, \
           chain_bad = EXCLUDED.chain_bad OR (b.chain_bad AND b.tbl NOT LIKE 'pg:%')",
        &[
            &p.tbl,
            &p.partition,
            &p.backup,
            &p.piece,
            &p.cycle,
            &p.proven_at,
            &p.result.as_str(),
            &p.detail,
        ],
    )
    .await
    .map_err(pg_error("put a backup proof"))?;
    Ok(())
}

/// The manifest of a new backup is complete, and its caller still holds the job lock `backup`, under which every mark is
/// made: each marked partition has a new base in it, each PostgreSQL file is new, and a marked partition that it does
/// not name has left the record. The next backup chains only on this manifest, so no bad chain grows.
pub async fn end_marks(c: &impl GenericClient) -> Result<(), Error> {
    c.execute(
        "UPDATE backup_proof SET chain_bad = false WHERE chain_bad",
        &[],
    )
    .await
    .map_err(pg_error("end the marks of the bad backup chains"))?;
    Ok(())
}
