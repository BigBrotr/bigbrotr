//! The file `views.sql`: all of ClickHouse that keeps no row, which are the views and the dictionary
//! (docs/spec/data.md#views-file). `migrate` runs it whole after the tables, on a database that does not have it with the
//! bytes of this binary, so another view costs no row.

use std::collections::BTreeSet;

use bigbrotr_core::clock;
use sha2::{Digest, Sha256};

use super::{Target, code, statements};
use crate::client::Client;
use crate::{Error, Store, ch_error};

/// The file. Each of its statements is safe to run again.
pub const VIEWS: &str = include_str!("../../../../migrations/clickhouse/views.sql");

/// The runs of the file on this database, the newest last: `sha256` is that of the file (`sha256`), empty for a run that
/// has not ended, and `names` are what `names` finds.
const LEDGER: &str = "CREATE TABLE IF NOT EXISTS schema_views (
  applied DateTime64(6) CODEC(LZ4),
  sha256  String CODEC(LZ4),
  names   Array(String) CODEC(LZ4)
) ENGINE = MergeTree ORDER BY applied
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1";

/// A row of the ledger.
#[derive(clickhouse::Row, serde::Deserialize)]
struct Ran {
    sha256: String,
    names: Vec<String>,
}

/// The hash of the bytes of `file` with the hidden kinds of this build in it, so another list of them runs it again.
pub(super) fn sha256(file: &str) -> String {
    hex::encode(Sha256::digest(file))
}

/// The newest run.
async fn last(ch: &Client) -> Result<Option<Ran>, Error> {
    let at = "read the ledger of the views";
    let exists: u64 = ch
        .query("SELECT count() FROM system.tables WHERE database = currentDatabase() AND name = 'schema_views'")
        .fetch_one()
        .await
        .map_err(ch_error(at))?;
    if exists == 0 {
        return Ok(None);
    }
    ch.query("SELECT sha256, names FROM schema_views ORDER BY applied DESC LIMIT 1")
        .fetch_optional()
        .await
        .map_err(ch_error(at))
}

/// Whether the database waits for a run of `file`.
pub(super) async fn wait(ch: &Client, file: &str) -> Result<bool, Error> {
    let last = last(ch).await?;
    Ok(last.is_none_or(|ran| ran.sha256 != sha256(file)))
}

/// Runs `file` whole. A view that an earlier run made and the file does not name goes away before the first statement. The
/// row of the run is open before the first change, so after a stop every build, the earlier one too, finds a file that is
/// not its own and says `migrate`.
pub(super) async fn apply(store: &Store, file: &str, target: &Target) -> Result<(), Error> {
    let ch = store.clickhouse();
    ch.query_raw(LEDGER)
        .execute()
        .await
        .map_err(ch_error("create the ledger of the views"))?;
    let names = names(file);
    let before = last(ch).await?.map_or_else(Vec::new, |ran| ran.names);
    let before = BTreeSet::from_iter(before);
    write(ch, "", names.union(&before)).await?;
    for name in before.difference(&names) {
        let view = target.statement(name).replace('.', "`.`");
        ch.query_raw(&format!("DROP VIEW IF EXISTS `{view}`"))
            .execute()
            .await
            .map_err(ch_error(format!("drop {name}")))?;
    }
    for (i, statement) in statements(file).into_iter().enumerate() {
        ch.query_raw(&target.statement(statement))
            .execute()
            .await
            .map_err(ch_error(format!(
                "migrations/clickhouse/views.sql statement {}",
                i + 1
            )))?;
    }
    write(ch, &sha256(file), &names).await
}

async fn write(
    ch: &Client,
    sha256: &str,
    names: impl IntoIterator<Item = &String>,
) -> Result<(), Error> {
    let names: Vec<&String> = names.into_iter().collect();
    // Behind the newest row also when the clock was set back since: the newest one counts.
    let sql = "INSERT INTO schema_views \
               SELECT greatest(fromUnixTimestamp64Milli(toInt64(?), 'UTC'), max(applied) + INTERVAL 1 MICROSECOND), ?, ? FROM schema_views";
    ch.query(sql)
        .bind(clock::now_ms())
        .bind(sha256)
        .bind(names)
        .execute()
        .await
        .map_err(ch_error("write the ledger of the views"))
}

/// The views that `file` makes, with the names as it writes them.
pub(super) fn names(file: &str) -> BTreeSet<String> {
    let of = |statement| {
        let code = code(statement);
        let view = code.strip_prefix("CREATE OR REPLACE VIEW ")?;
        let end = view.find(|c: char| c.is_whitespace() || c == '(')?;
        Some(view[..end].to_owned())
    };
    statements(file).into_iter().filter_map(of).collect()
}
