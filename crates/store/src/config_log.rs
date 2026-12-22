//! `config_log` (docs/spec/data.md#small-record): one row per collect start, so every surface tells "provenance was
//! off" or "this kind was `skip`" from "nothing was there" (docs/spec/config.md#provenance, docs/spec/data.md,
//! "Provenance `off`"). collect writes it; the coverage of the statistics reads the row at its cut. No reader is here.

use bigbrotr_core::doc::Provenance;
use serde::Serialize;

use crate::{Error, Store, ch_error};

/// What `config_log` keeps of the configuration of one collect start.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigStart {
    /// The start, Unix ms.
    pub at_ms: i64,
    /// The sha256 of the normalized `[collect]` table.
    pub config_hash: [u8; 32],
    pub provenance: Provenance,
    /// The effective level per kind rule, kept as its JSON text.
    pub levels: serde_json::Value,
    /// The oldest `created_at` that history asks for; 0: all, `u64::MAX`: none.
    pub since: u64,
}

#[derive(clickhouse::Row, Serialize)]
struct Row {
    at: i64,
    config_hash: [u8; 32],
    /// The value of the `Enum8`: `all` = 1, `off` = 2.
    provenance: i8,
    levels: String,
    since: u64,
}

impl Store {
    /// Inserts the one `config_log` row of `start` as the ClickHouse user of this store: `collect` for collect, which
    /// has `INSERT` on the record. Each call writes a row, also for a start equal to an earlier one: the table keeps
    /// every period.
    pub async fn log_config(&self, start: &ConfigStart) -> Result<(), Error> {
        let at = "insert the config_log row";
        let row = Row {
            at: start.at_ms,
            config_hash: start.config_hash,
            provenance: match start.provenance {
                Provenance::All => 1,
                Provenance::Off => 2,
            },
            levels: start.levels.to_string(),
            since: start.since,
        };
        let mut insert = self
            .clickhouse()
            .insert::<Row>("config_log")
            .await
            .map_err(ch_error(at))?;
        insert.write(&row).await.map_err(ch_error(at))?;
        insert.end().await.map_err(ch_error(at))
    }
}
