//! `kind_lists` (docs/spec/data.md#small-record): the lists of kinds that live subscriptions name. A session row holds
//! the name of its list, and this table its kinds, so a reader tells "not asked" from "not there"
//! (docs/spec/collect.md#sessions). collect writes the rows of a list before a subscription names it.

use bigbrotr_core::Kind;
use bigbrotr_core::policy::KindList;
use serde::Serialize;

use crate::{Error, Store, ch_error};

#[derive(clickhouse::Row, Serialize)]
struct Row<'a> {
    name: &'a str,
    kinds: Vec<u16>,
}

impl Store {
    /// The kinds with an event in the record, the one with the most rows first.
    pub async fn record_kinds(&self) -> Result<Vec<Kind>, Error> {
        let kinds: Vec<u16> = self
            .clickhouse()
            .query("SELECT kind FROM events GROUP BY kind ORDER BY count() DESC, kind")
            .fetch_all()
            .await
            .map_err(ch_error("read the kinds of the record"))?;
        Ok(kinds.into_iter().map(Kind).collect())
    }

    /// Inserts one row per list as the ClickHouse user of this store: `collect` for collect, which has `INSERT` on the
    /// record. A list written again is the same row.
    pub async fn log_kind_lists(&self, lists: &[&KindList]) -> Result<(), Error> {
        let at = "insert the kind_lists rows";
        let mut insert = self
            .clickhouse()
            .insert::<Row<'_>>("kind_lists")
            .await
            .map_err(ch_error(at))?;
        for list in lists {
            let row = Row {
                name: list.name(),
                kinds: list.kinds().iter().map(|k| k.0).collect(),
            };
            insert.write(&row).await.map_err(ch_error(at))?;
        }
        insert.end().await.map_err(ch_error(at))
    }
}
