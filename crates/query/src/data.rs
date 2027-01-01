//! What a reader can take from here beside the pages: the last day that is counted, and the tables of SQL.

use bigbrotr_core::doc::Sought;
use bigbrotr_core::time::Date;
use bigbrotr_pages::data::DataTable;

use crate::reader::Reader;
use crate::{Budget, Query, ReadError};

impl Query {
    /// The last day that the nights counted, and the tables. Each is `None` when it is not read.
    pub async fn what_to_take(&self, budget: Budget) -> (Option<Date>, Option<Vec<DataTable>>) {
        let db = Reader::new(self, Sought::Event, budget);
        let night = db.part(Reader::night).await.flatten();
        (
            night.map(|night| night.day()),
            db.part(Reader::tables).await,
        )
    }
}

impl Reader<'_> {
    /// The views that `reader` may ask, as the list of them says.
    async fn tables(self) -> Result<Vec<DataTable>, ReadError> {
        let sql = "SELECT view, answers, cost FROM bb.help ORDER BY view";
        let all: Vec<(String, String, String)> = self.rows("the list of the tables", sql).await?;
        let table = |(name, answers, cost)| DataTable {
            name,
            answers,
            cost,
        };
        Ok(all.into_iter().map(table).collect())
    }
}
