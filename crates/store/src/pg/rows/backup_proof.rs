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
    /// The failed step: file, restore, count, checksum, id, signature.
    pub detail: Option<String>,
    /// The same partition of the record is damaged on the data disk of this host: a new copy of it is damaged again.
    pub record_bad: bool,
    /// The backup is older than the one on which a proof passed last: a person proves an old one, and the newer one stays the
    /// last proven.
    pub of_an_older: bool,
    /// Which files a restore brought back by which engine (`verify::Way`); `None` for a proof that restored nothing.
    pub restored: Option<String>,
}

/// Writes `p` as the one row of its partition. A failed proof sets `chain_bad`, or `record_bad` in its place. A proof of a
/// partition that passes keeps `chain_bad`, since only the next backup ends it (`end_marks`); a PostgreSQL file has no
/// chain, so a good copy ends its mark.
/// `ok_backup` is the newest backup on which a proof passed: a proof of an older one leaves it (`Proof::of_an_older`), and
/// so does a failed proof of another piece. When the piece that passed fails, no backup is proven any more. A
/// proof that passed with no restore keeps what the last one restored.
pub async fn put(c: &impl GenericClient, p: &Proof) -> Result<(), Error> {
    c.execute(
        "INSERT INTO backup_proof AS b (tbl, partition, backup, piece, cycle, proven_at, result, detail, chain_bad, \
           record_bad, ok_backup, restored, restored_at) \
         VALUES ($1, $2, $3, $4, $5, $6::timestamptz, $7, $8, $7 = 'fail' AND NOT $9, $9, CASE WHEN $7 = 'ok' THEN $3 END, \
           CASE WHEN $7 = 'ok' THEN $10 END, CASE WHEN $7 = 'ok' AND $10 IS NOT NULL THEN $6 END) \
         ON CONFLICT (tbl, partition) DO UPDATE SET backup = EXCLUDED.backup, piece = EXCLUDED.piece, \
           cycle = EXCLUDED.cycle, proven_at = EXCLUDED.proven_at, result = EXCLUDED.result, \
           detail = EXCLUDED.detail, record_bad = EXCLUDED.record_bad, \
           chain_bad = EXCLUDED.chain_bad OR (b.chain_bad AND b.tbl NOT LIKE 'pg:%'), \
           ok_backup = CASE \
             WHEN EXCLUDED.result = 'ok' AND NOT $11 THEN EXCLUDED.backup \
             WHEN EXCLUDED.result = 'ok' THEN b.ok_backup \
             WHEN b.ok_backup = EXCLUDED.backup OR (b.result = 'ok' AND b.piece = EXCLUDED.piece) THEN NULL \
             ELSE b.ok_backup END, \
           restored = CASE WHEN EXCLUDED.result = 'ok' THEN coalesce(EXCLUDED.restored, b.restored) END, \
           restored_at = CASE WHEN EXCLUDED.result = 'ok' THEN coalesce(EXCLUDED.restored_at, b.restored_at) END",
        &[
            &p.tbl,
            &p.partition,
            &p.backup,
            &p.piece,
            &p.cycle,
            &p.proven_at,
            &p.result.as_str(),
            &p.detail,
            &p.record_bad,
            &p.restored,
            &p.of_an_older,
        ],
    )
    .await
    .map_err(pg_error("put a backup proof"))?;
    Ok(())
}

/// The manifest of a new backup is complete, and its caller still holds the job lock `backup`, under which every mark is
/// made: each marked partition has a new base in it, each PostgreSQL file is new, and a marked partition that it does
/// not name has left the record. The next backup chains only on this manifest, so no bad chain grows. `named`: the tables
/// and partitions of the manifest, one list each. A partition that is not among them has no damage in the record any more
/// (`record_bad`); that of the others stays until a proof of it says otherwise.
pub async fn end_marks(
    c: &impl GenericClient,
    (tables, partitions): (&[&str], &[&str]),
) -> Result<(), Error> {
    c.execute(
        "UPDATE backup_proof SET chain_bad = false, \
           record_bad = record_bad AND (tbl, partition) IN (SELECT * FROM unnest($1::text[], $2::text[])) \
         WHERE chain_bad OR record_bad",
        &[&tables, &partitions],
    )
    .await
    .map_err(pg_error("end the marks of the bad backup chains"))?;
    Ok(())
}
