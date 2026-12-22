//! The table `kinds`: the rows of `config/kinds.tsv`, one per kind (docs/spec/data.md#kind-registry). The build holds
//! the file, not the schema, so `migrate` compares the two at every run and not only when a migration is pending.

use bigbrotr_core::kinds::{Line, rows};
use serde::{Deserialize, Serialize};

use crate::{Error, Store, ch_error};

#[derive(Clone, Debug, PartialEq, Eq, clickhouse::Row, Serialize, Deserialize)]
struct Row {
    kind: u16,
    name: String,
    nip: String,
    family: String,
    marks: Vec<String>,
}

/// Makes the table hold exactly the kinds of `lines`; writes nothing when it does. The new rows go into a table of
/// their own and take the place of the old ones in one statement, so a reader never finds a part of the list.
pub(super) async fn set(store: &Store, lines: &[Line]) -> Result<(), Error> {
    let want: Vec<Row> = rows(lines)
        .into_iter()
        .map(|(kind, line)| Row {
            kind: kind.0,
            name: line.name.to_owned(),
            nip: line.nip.to_owned(),
            family: line.family.as_str().to_owned(),
            marks: line.marks.iter().map(|m| m.as_str().to_owned()).collect(),
        })
        .collect();
    let ch = store.clickhouse();
    let run = async |sql: &str| {
        ch.query(sql)
            .execute()
            .await
            .map_err(ch_error("write the kinds of this build"))
    };
    // A run that stopped below can have left its table, before the exchange or after it.
    run("DROP TABLE IF EXISTS kinds_next").await?;
    let stored: Vec<Row> = ch
        .query("SELECT kind, name, nip, family, marks FROM kinds ORDER BY kind")
        .fetch_all()
        .await
        .map_err(ch_error("read the kinds"))?;
    if stored == want {
        return Ok(());
    }
    run("CREATE TABLE kinds_next AS kinds").await?;
    let at = "write the kinds of this build";
    let mut insert = ch.insert::<Row>("kinds_next").await.map_err(ch_error(at))?;
    for row in &want {
        insert.write(row).await.map_err(ch_error(at))?;
    }
    insert.end().await.map_err(ch_error(at))?;
    run("EXCHANGE TABLES kinds_next AND kinds").await?;
    run("DROP TABLE kinds_next").await
}
