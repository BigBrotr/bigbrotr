//! `named_url`: the addresses that somebody named and that never answered as a relay, and `door`: their hosts and ports
//! that did not open. An answer makes a relay of an address (`registry`), and its row here goes. The writer of collect and
//! an import write the names, collect alone the rest.

use std::time::SystemTime;

use bigbrotr_core::named::NamedIn;
use bigbrotr_core::url::{RelayUrl, canonical};
use tokio_postgres::{GenericClient, Row};

use super::get;
use crate::{Error, pg_error};

/// An address that somebody named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct New {
    pub url: RelayUrl,
    pub named_in: NamedIn,
    /// The event; `None`: a person or a list.
    pub named_by: Option<[u8; 32]>,
}

/// An address whose turn can come: its own wait and that of its door are over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub url: RelayUrl,
    pub named_at: SystemTime,
    pub is_by_hand: bool,
    /// Its failures in a row; `None`: it was not asked yet.
    pub failing_since: Option<SystemTime>,
    pub door_since: Option<SystemTime>,
}

/// Why an address gave no answer, and when it is asked again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waits<'a> {
    pub since: SystemTime,
    pub next_at: SystemTime,
    pub reason: &'a str,
}

/// Adds the addresses that are neither here nor relays. One that is here stays as it is: a flood of mentions moves
/// nothing. Returns how many are new.
pub async fn add(c: &impl GenericClient, new: &[New], at: SystemTime) -> Result<u64, Error> {
    if new.is_empty() {
        return Ok(0);
    }
    let text = |of: fn(&New) -> String| -> Vec<String> { new.iter().map(of).collect() };
    let ports: Vec<i32> = new.iter().map(|n| i32::from(n.url.port())).collect();
    let by: Vec<Option<&[u8]>> = new
        .iter()
        .map(|n| n.named_by.as_ref().map(|id| &id[..]))
        .collect();
    c.execute(
        "INSERT INTO named_url (url, host, port, network, named_at, named_in, named_by, next_at) \
         SELECT n.url, n.host, n.port, n.network, $7, n.named_in, n.named_by, $7 \
         FROM unnest($1::text[], $2::text[], $3::integer[], $4::text[], $5::text[], $6::bytea[]) \
           AS n(url, host, port, network, named_in, named_by) \
         WHERE NOT EXISTS (SELECT FROM relay_url r WHERE r.url = n.url) \
         ORDER BY n.url ON CONFLICT (url) DO NOTHING",
        &[
            &text(|n| n.url.as_str().to_owned()),
            &text(|n| n.url.host().to_owned()),
            &ports,
            &text(|n| n.url.network().as_str().to_owned()),
            &text(|n| n.named_in.word().to_owned()),
            &by,
            &at,
        ],
    )
    .await
    .map_err(pg_error("add the addresses that somebody named"))
}

const ROW: &str = "SELECT n.url, n.named_at, n.named_in = 'person', n.failing_since, d.since \
                   FROM named_url n LEFT JOIN door d USING (host, port)";

/// The addresses that can be asked at `now`. What became a relay by another way, or was excluded, is asked as one or not
/// at all.
pub async fn due(c: &impl GenericClient, now: SystemTime) -> Result<Vec<Due>, Error> {
    let sql = format!(
        "{ROW} WHERE n.next_at <= $1 AND (d.next_at IS NULL OR d.next_at <= $1) \
         AND NOT EXISTS (SELECT FROM relay_url r WHERE r.url = n.url)"
    );
    let rows = c.query(&sql, &[&now]).await;
    names_of(&rows.map_err(pg_error("read the addresses that wait for a first answer"))?)
}

/// Every address, when there are more than `most`; else none.
pub async fn over(c: &impl GenericClient, most: usize) -> Result<Vec<Due>, Error> {
    let most = i64::try_from(most).unwrap_or(i64::MAX);
    let sql = format!("{ROW} WHERE (SELECT count(*) FROM named_url) > $1");
    let rows = c.query(&sql, &[&most]).await;
    names_of(&rows.map_err(pg_error("read all addresses that wait"))?)
}

fn names_of(rows: &[Row]) -> Result<Vec<Due>, Error> {
    let at = "read the addresses that wait for a first answer";
    let mut names = Vec::with_capacity(rows.len());
    for r in rows {
        // A URL that the rules of now do not give back unchanged is none.
        let Ok(url) = canonical(get(r, 0, at)?) else {
            continue;
        };
        names.push(Due {
            url,
            named_at: get(r, 1, at)?,
            is_by_hand: get(r, 2, at)?,
            failing_since: get(r, 3, at)?,
            door_since: get(r, 4, at)?,
        });
    }
    Ok(names)
}

/// The door of `url` did not open: all of its addresses wait together.
pub async fn shut(c: &impl GenericClient, url: &RelayUrl, w: Waits<'_>) -> Result<(), Error> {
    c.execute(
        "INSERT INTO door (host, port, since, next_at, reason) VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (host, port) DO UPDATE SET since = EXCLUDED.since, next_at = EXCLUDED.next_at, \
           reason = EXCLUDED.reason",
        &[
            &url.host(),
            &i32::from(url.port()),
            &w.since,
            &w.next_at,
            &w.reason,
        ],
    )
    .await
    .map_err(pg_error("write that a host did not open"))?;
    Ok(())
}

/// The door of `url` opened, and the address itself gave no answer of a relay.
pub async fn waits(c: &mut impl GenericClient, url: &RelayUrl, w: Waits<'_>) -> Result<(), Error> {
    let at = "write that an address gave no answer";
    let tx = c.transaction().await.map_err(pg_error(at))?;
    opened(&tx, url).await?;
    tx.execute(
        "UPDATE named_url SET failing_since = $2, next_at = $3, reason = $4 WHERE url = $1",
        &[&url.as_str(), &w.since, &w.next_at, &w.reason],
    )
    .await
    .map_err(pg_error(at))?;
    tx.commit().await.map_err(pg_error(at))
}

/// The address answered: it is a relay now, in the transaction of `c`.
pub async fn answered(c: &impl GenericClient, url: &RelayUrl) -> Result<(), Error> {
    opened(c, url).await?;
    remove(c, &[url.as_str()]).await
}

async fn opened(c: &impl GenericClient, url: &RelayUrl) -> Result<(), Error> {
    c.execute(
        "DELETE FROM door WHERE host = $1 AND port = $2",
        &[&url.host(), &i32::from(url.port())],
    )
    .await
    .map_err(pg_error("write that a host opened"))?;
    Ok(())
}

/// Takes out `urls`: relays now, or there is no room (`core::relay_turns::leave`). A door that no address needs goes too.
pub async fn remove(c: &impl GenericClient, urls: &[&str]) -> Result<(), Error> {
    c.execute(
        "WITH gone AS (DELETE FROM named_url WHERE url = ANY($1) RETURNING url, host, port) \
         DELETE FROM door d USING gone g WHERE (d.host, d.port) = (g.host, g.port) AND NOT EXISTS ( \
           SELECT FROM named_url n WHERE (n.host, n.port) = (g.host, g.port) AND n.url <> ALL($1))",
        &[&urls],
    )
    .await
    .map_err(pg_error("take out addresses"))?;
    Ok(())
}
