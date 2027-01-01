//! The addresses that somebody named and that never answered as a relay (`named_url`), and what the last try gave: an address
//! whose host and port did not open waits with all others of them (`door`), and has their reason.

use bigbrotr_core::doc::Network;
use bigbrotr_core::named::NamedIn;
use bigbrotr_core::unix_ms;
use tokio_postgres::Row as PgRow;

use crate::census_reads::{Word, get};
use crate::pg::Again;
use crate::{Error, Store, pg_error};

/// What the last try gave; `NULL`: the first one is to come.
const REASON: &str = "coalesce(d.reason, n.reason)";
const FROM: &str = "FROM named_url n LEFT JOIN door d USING (host, port)";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeverAnswered {
    pub url: String,
    pub network: Network,
    /// `None`: a word that this program does not write.
    pub named_in: Option<NamedIn>,
    pub named_ms: i64,
    pub reason: Option<String>,
}

/// `None`: nobody named it, or it is a relay.
pub async fn never_answered(store: &Store, url: &str) -> Result<Option<NeverAnswered>, Error> {
    let at = "read an address that never answered";
    let sql = format!(
        "SELECT n.url, n.network, n.named_in, n.named_at, {REASON} {FROM} WHERE n.url = $1"
    );
    let sql = sql.as_str();
    let row = store
        .postgres_run(Again::Always, |c| async move {
            c.query_opt(sql, &[&url]).await.map_err(pg_error(at))
        })
        .await?;
    let of = |r: PgRow| {
        Ok(NeverAnswered {
            url: get(&r, 0, at)?,
            network: get::<Word<Network>>(&r, 1, at)?.0,
            named_in: NamedIn::of_word(&get::<String>(&r, 2, at)?),
            named_ms: unix_ms(get(&r, 3, at)?),
            reason: get(&r, 4, at)?,
        })
    };
    row.map(of).transpose()
}

/// How many of them have each reason.
pub async fn last_tries(store: &Store) -> Result<Vec<(Option<String>, u64)>, Error> {
    let at = "count the addresses that never answered";
    let sql = format!("SELECT {REASON} AS reason, count(*) {FROM} GROUP BY 1");
    let sql = sql.as_str();
    let rows = store
        .postgres_run(Again::Always, |c| async move {
            c.query(sql, &[]).await.map_err(pg_error(at))
        })
        .await?;
    let of = |r: &PgRow| Ok((get(r, 0, at)?, get::<i64>(r, 1, at)?.unsigned_abs()));
    rows.iter().map(of).collect()
}
