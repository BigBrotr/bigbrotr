//! The file `views.sql`: all of ClickHouse that keeps no row, which are the views, the dictionary, the users with their
//! rights and row policies, the limits and the workloads (docs/spec/data.md#views-file). `migrate` runs it whole after the
//! tables, on a database that does not have it with the bytes of this binary, so another view costs no row.
//!
//! And the views of it that take parameters, as text for a statement of the core. The engine learns the columns of such a
//! view by a plan of its whole body, and then plans the statement that holds it: a read of a view plans the body twice, a
//! view inside a view more often still, and for one event the plan is most of the time. With the body in the statement the
//! engine plans it once. The rule stays in one place, the file.

use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

use sha2::{Digest, Sha256};

use super::users::USERS;
use super::{Target, code, run_statement, statements};
use crate::client::Client;
use crate::{Error, Store, ch_error};

/// The file. Each of its statements is safe to run again (docs/spec/data.md#global-objects).
pub const VIEWS: &str = include_str!("../../../../migrations/clickhouse/views.sql");

/// The runs of the file on this database, the newest last: `sha256` is that of its bytes, empty for a run that has not
/// ended, and `names` are the views that it made, as the file writes them.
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

fn sha256(file: &str) -> String {
    hex::encode(Sha256::digest(file.as_bytes()))
}

/// The newest run; none also for a user from whom a run that stopped took the right to see the table.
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

/// Runs `file` whole. What an earlier run made and the file does not name goes away: the rights of the users and the row
/// policies before the first statement, the views after the last one. Between the two a reader is refused and sees no
/// row that the new file would hide. The row of the run is open before the first change, so after a stop every build, the
/// earlier one too, finds a file that is not its own and says `migrate`.
pub(super) async fn apply(store: &Store, file: &str, target: &Target) -> Result<(), Error> {
    let ch = store.clickhouse();
    ch.query_raw(LEDGER)
        .execute()
        .await
        .map_err(ch_error("create the ledger of the views"))?;
    let names = names(file);
    let mut gone = BTreeSet::new();
    if let Some(ran) = last(ch).await? {
        gone.extend(ran.names);
        write(ch, "", names.union(&gone)).await?;
        gone.retain(|name| !names.contains(name));
        take_rights(ch, target).await?;
    }
    for (i, statement) in statements(file).into_iter().enumerate() {
        let at = || format!("migrations/clickhouse/views.sql statement {}", i + 1);
        run_statement(store, &target.statement(statement))
            .await
            .map_err(ch_error(at()))?;
    }
    for name in &gone {
        ch.query_raw(&target.statement(&format!("DROP VIEW IF EXISTS {name}")))
            .execute()
            .await
            .map_err(ch_error(format!("drop the view {name}")))?;
    }
    write(ch, &sha256(file), &names).await
}

async fn write(
    ch: &Client,
    sha256: &str,
    names: impl IntoIterator<Item = &String>,
) -> Result<(), Error> {
    let names: Vec<&String> = names.into_iter().collect();
    ch.query("INSERT INTO schema_views SELECT now64(6), ?, ?")
        .bind(sha256)
        .bind(names)
        .execute()
        .await
        .map_err(ch_error("write the ledger of the views"))
}

/// Takes the rights of the `USERS` on the databases of `target` and its row policies. A database that is not `bigbrotr`
/// can be one of many on a server whose users they share, so there the rights on the tables of the system stay.
async fn take_rights(ch: &Client, target: &Target) -> Result<(), Error> {
    let at = "take the rights that an earlier views.sql gave";
    let (views, _) = target.views();
    let mut databases = BTreeSet::from([target.database.as_str(), views]);
    let policies: Vec<(String, String, String)> = ch
        .query("SELECT short_name, assumeNotNull(database), assumeNotNull(table) FROM system.row_policies WHERE database IN ?")
        .bind(databases.iter().collect::<Vec<_>>())
        .fetch_all()
        .await
        .map_err(ch_error(at))?;
    if target.database == "bigbrotr" {
        databases.insert("system");
    }
    let users: Vec<String> = ch
        .query("SELECT name FROM system.users WHERE name IN ?")
        .bind(USERS)
        .fetch_all()
        .await
        .map_err(ch_error(at))?;
    let mut sqls = Vec::new();
    if !users.is_empty() {
        let users = users.join(", ");
        sqls.extend((databases.iter()).map(|db| format!("REVOKE ALL ON `{db}`.* FROM {users}")));
    }
    // After the rights, so that no user reads a row that a policy hid.
    sqls.extend((policies.iter()).map(|(name, db, table)| {
        format!("DROP ROW POLICY IF EXISTS `{name}` ON `{db}`.`{table}`")
    }));
    for sql in sqls {
        ch.query_raw(&sql).execute().await.map_err(ch_error(at))?;
    }
    Ok(())
}

/// The views that `file` makes, as it writes them.
pub(super) fn names(file: &str) -> BTreeSet<String> {
    let name = |statement| {
        let code = code(statement);
        let view = code.strip_prefix("CREATE OR REPLACE VIEW ")?;
        let end = view.find(|c: char| c.is_whitespace() || c == '(')?;
        Some(view[..end].to_owned())
    };
    statements(file).into_iter().filter_map(name).collect()
}

/// The body of each view, by the name that the file gives it.
static BODIES: LazyLock<HashMap<&'static str, &'static str>> =
    LazyLock::new(|| statements(VIEWS).into_iter().filter_map(body).collect());

/// The name and the body of the statement of a view, without its columns and its comment.
fn body(statement: &'static str) -> Option<(&'static str, &'static str)> {
    let (_, view) = statement.split_once("CREATE OR REPLACE VIEW ")?;
    let (name, _) = view.split_once(|c: char| c.is_whitespace())?;
    let (_, body) = view.split_once(" AS\n")?;
    Some((name, body.split("\nCOMMENT '").next().unwrap_or(body)))
}

/// The view `name` of the schema file in brackets, as a table of a statement: `values` has the SQL of each of its
/// parameters. The file writes the body, so a `?` in it is no place for a bound value.
pub fn view(name: &str, values: &[(&str, &str)]) -> String {
    let mut sql = format!("({})", BODIES.get(name).unwrap_or(&name)).replace('?', "??");
    for (parameter, value) in values {
        let place = format!("{{{parameter}:");
        while let Some((before, after)) = sql.split_once(&place) {
            let (kind, after) = after.split_once('}').unwrap_or((after, ""));
            sql = format!("{before}CAST({value}, '{kind}'){after}");
        }
    }
    sql
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the text of a view is its body with each parameter as its value in the type that the view names, and
    // with none of its columns, its comment and the statements beside it. Source of truth: the statement written here.
    #[test]
    fn a_view_is_its_body() {
        let (name, body) = body(
            "-- Its {id}.\nCREATE OR REPLACE VIEW bb.x (\n  id String COMMENT 'It''s.'\n) AS\n\
             SELECT {id:String} AS id, {of:Array(UInt16)} AS a -- why?\nCOMMENT 'The x of {id}.'",
        )
        .unwrap();
        assert_eq!(name, "bb.x");
        assert_eq!(
            body,
            "SELECT {id:String} AS id, {of:Array(UInt16)} AS a -- why?"
        );
    }

    // Property: every view that takes parameters has a body here, and the values of its parameters leave no place open.
    // Source of truth: the schema file, whose places are `{name:Type}`.
    #[test]
    fn every_place_gets_its_value() {
        let mut views = 0;
        for (name, body) in BODIES.iter() {
            let places = body.match_indices('{').map(|(i, _)| &body[i + 1..]);
            let names: Vec<&str> = places
                .filter_map(|p| p.split_once(':'))
                .map(|(name, _)| name)
                .filter(|n| n.bytes().all(|b| b.is_ascii_lowercase()))
                .collect();
            if names.is_empty() {
                continue;
            }
            views += 1;
            let values: Vec<(&str, &str)> = names.iter().map(|n| (*n, "1")).collect();
            let sql = view(name, &values);
            assert!(sql.contains("CAST(1, '"), "{name}");
            for parameter in names {
                assert!(
                    !sql.contains(&format!("{{{parameter}:")),
                    "{name}: {parameter}"
                );
            }
        }
        assert!(views > 10, "{views}");
    }
}
