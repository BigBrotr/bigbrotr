//! `backup_proof`: the last proof of each backed-up table partition (docs/spec/deploy.md#backup-verify). The verify
//! step writes a proof; the next backup of a partition whose chain is bad starts a new base and clears the mark.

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

/// Writes `p` as the one row of its partition. A failed proof sets `chain_bad`; a proof that passes keeps it, since
/// only a new base clears it (`clear_chain_bad`).
pub async fn put(c: &impl GenericClient, p: &Proof) -> Result<(), Error> {
    c.execute(
        "INSERT INTO backup_proof AS b (tbl, partition, backup, piece, cycle, proven_at, result, detail, chain_bad) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $7 = 'fail') \
         ON CONFLICT (tbl, partition) DO UPDATE SET backup = EXCLUDED.backup, piece = EXCLUDED.piece, \
           cycle = EXCLUDED.cycle, proven_at = EXCLUDED.proven_at, result = EXCLUDED.result, \
           detail = EXCLUDED.detail, chain_bad = b.chain_bad OR EXCLUDED.chain_bad",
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

/// A backup started a new base for the partition. Returns whether a mark was cleared.
pub async fn clear_chain_bad(
    c: &impl GenericClient,
    tbl: &str,
    partition: &str,
) -> Result<bool, Error> {
    let changed = c
        .execute(
            "UPDATE backup_proof SET chain_bad = false WHERE tbl = $1 AND partition = $2 AND chain_bad",
            &[&tbl, &partition],
        )
        .await
        .map_err(pg_error("clear a bad backup chain"))?;
    Ok(changed == 1)
}
