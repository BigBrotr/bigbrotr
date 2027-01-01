//! `named_url`: the addresses that somebody named and that never answered as a relay, and `door`: their hosts and ports
//! that did not open. An answer makes a relay of an address (`registry`), and its row here goes. The writer of collect and
//! an import write the names, collect alone the rest.
//!
//! Names cost nothing and anybody can invent them. So the table has room for `ROOM` of them, a read gives a part of it, and
//! for both, domains take turns (`core::relay_turns`): the first of each domain, the second of each, and so on. Whoever
//! invents names gains a better place in their own domain alone.
//!
//! Each transaction here writes `named_url` first and `door` after it: in one order, so none waits for another that waits
//! for it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::time::SystemTime;

use bigbrotr_core::named::NamedIn;
use bigbrotr_core::relay_turns::domain;
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use tokio_postgres::{GenericClient, Row};

use super::get;
use crate::{Error, pg_error};

/// The names that the table keeps, on every installation: about 70 MB. A read that puts all of them in order takes 0.4 s
/// (measured with half of them in one domain, and each other one in a domain of its own).
pub const ROOM: u32 = 200_000;
/// The names that one epoch adds at most: as many as one making of room frees, so no epoch makes room twice.
pub const AT_ONCE: usize = 20_000;
/// The first key of the lock of a statement that writes many names, "bbnm".
const MANY_LOCK: i32 = 0x6262_6e6d;

/// An address that somebody named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct New {
    pub url: RelayUrl,
    pub named_in: NamedIn,
    /// The event; `None`: a person or a list.
    pub named_by: Option<[u8; 32]>,
}

/// The first `AT_ONCE` of many names, by turns of their domains, in the memory of those alone: whoever names a hundred
/// thousand addresses of one domain takes no place of another domain.
#[derive(Default)]
pub struct First {
    /// By turn, then by the order in which they came.
    names: BTreeMap<(u32, u64), New>,
    urls: HashSet<RelayUrl>,
    /// The turns that each domain had. A name that is refused had none, so this does not grow with the flood.
    turns: HashMap<String, u32>,
    /// The hashes of the names that are left out.
    left: HashSet<u64>,
    hasher: RandomState,
    came: u64,
}

impl First {
    pub fn push(&mut self, name: New) {
        if self.urls.contains(&name.url) {
            return;
        }
        let turn = self.turns.get(domain(&name.url)).copied().unwrap_or(0);
        let is_full = self.names.len() >= AT_ONCE;
        // The last turn only comes down, so what is left out once stays out.
        if is_full
            && self
                .names
                .last_key_value()
                .is_some_and(|(last, _)| last.0 <= turn)
        {
            self.left.insert(self.hasher.hash_one(&name.url));
            return;
        }
        self.turns.insert(domain(&name.url).to_owned(), turn + 1);
        self.urls.insert(name.url.clone());
        self.names.insert((turn, self.came), name);
        self.came += 1;
        if is_full && let Some((_, last)) = self.names.pop_last() {
            self.urls.remove(&last.url);
            self.left.insert(self.hasher.hash_one(&last.url));
        }
    }

    /// The names, and how many are left out.
    pub fn into_names(self) -> (Vec<New>, usize) {
        (self.names.into_values().collect(), self.left.len())
    }
}

/// An address whose turn can come: its own wait and that of its door are over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub url: RelayUrl,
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
/// nothing. Makes room when there are more than `ROOM` then. Returns how many were new.
pub async fn add(c: &mut impl GenericClient, new: &[New], at: SystemTime) -> Result<u64, Error> {
    if new.is_empty() {
        return Ok(0);
    }
    let text = |of: fn(&New) -> String| -> Vec<String> { new.iter().map(of).collect() };
    let ports: Vec<i32> = new.iter().map(|n| i32::from(n.url.port())).collect();
    let by: Vec<Option<&[u8]>> = new
        .iter()
        .map(|n| n.named_by.as_ref().map(|id| &id[..]))
        .collect();
    let added = c.execute(
        "INSERT INTO named_url (url, host, port, network, named_at, named_in, named_by, next_at, domain) \
         SELECT n.url, n.host, n.port, n.network, $7, n.named_in, n.named_by, $7, n.domain \
         FROM unnest($1::text[], $2::text[], $3::integer[], $4::text[], $5::text[], $6::bytea[], $8::text[]) \
           AS n(url, host, port, network, named_in, named_by, domain) \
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
            &text(|n| domain(&n.url).to_owned()),
        ],
    )
    .await
    .map_err(pg_error("add the addresses that somebody named"))?;
    if added > 0 {
        make_room(c, ROOM).await?;
    }
    Ok(added)
}

/// With more than `most` names, takes out those over 9/10 of it, so that the next ones find room for a while. A name that a
/// person gave stays. Each time the last one of the domain that has most of them goes: in a domain the trusted ones stay
/// longest, then those that nobody asked yet, then the first ones named.
pub async fn make_room(c: &mut impl GenericClient, most: u32) -> Result<(), Error> {
    let what = "make room for new addresses";
    let count = "SELECT count(*) FROM named_url";
    let is_full = |n: i64| n > i64::from(most);
    let row = c.query_one(count, &[]).await.map_err(pg_error(what))?;
    if !is_full(get(&row, 0, what)?) {
        return Ok(());
    }
    let tx = c.transaction().await.map_err(pg_error(what))?;
    alone(&tx).await?;
    // An import beside collect can have made room while this one waited.
    let row = tx.query_one(count, &[]).await.map_err(pg_error(what))?;
    let names: i64 = get(&row, 0, what)?;
    if is_full(names) {
        let over = names - i64::from(most - most / 10);
        let gone = tx
            .execute(
                "DELETE FROM named_url WHERE url IN ( \
                   SELECT url FROM (SELECT *, row_number() OVER \
                       (PARTITION BY domain ORDER BY trust DESC, asked, named_at, url) AS turn \
                     FROM (SELECT n.*, coalesce(n.failing_since, d.since) IS NOT NULL AS asked \
                       FROM named_url n LEFT JOIN door d USING (host, port) WHERE n.named_in <> 'person') n) n \
                   ORDER BY turn DESC, trust, asked DESC, named_at DESC, url DESC LIMIT $1)",
                &[&over],
            )
            .await
            .map_err(pg_error(what))?;
        tx.execute(
            "DELETE FROM door d WHERE NOT EXISTS \
               (SELECT FROM named_url n WHERE (n.host, n.port) = (d.host, d.port))",
            &[],
        )
        .await
        .map_err(pg_error(what))?;
        tracing::info!(
            names = gone,
            "more addresses wait for a first answer than there is room: some leave"
        );
    }
    tx.commit().await.map_err(pg_error(what))
}

/// A person names `url` and asks it at once, so its next turn is at `next_at`: what is known of it until now.
pub async fn by_hand(
    c: &impl GenericClient,
    url: &RelayUrl,
    at: SystemTime,
    next_at: SystemTime,
) -> Result<Option<Due>, Error> {
    let what = "add an address that a person named";
    c.execute(
        "INSERT INTO named_url (url, host, port, domain, network, named_at, named_in, next_at) \
         VALUES ($1, $2, $3, $8, $4, $5, $6, $7) \
         ON CONFLICT (url) DO UPDATE SET named_in = EXCLUDED.named_in, next_at = EXCLUDED.next_at",
        &[
            &url.as_str(),
            &url.host(),
            &i32::from(url.port()),
            &url.network().as_str(),
            &at,
            &NamedIn::Person.word(),
            &next_at,
            &domain(url),
        ],
    )
    .await
    .map_err(pg_error(what))?;
    let rows = c
        .query(
            "SELECT n.url, n.failing_since, d.since \
             FROM named_url n LEFT JOIN door d USING (host, port) WHERE n.url = $1",
            &[&url.as_str()],
        )
        .await;
    Ok(names_of(&rows.map_err(pg_error(what))?)?.pop())
}

/// Two statements that write many names take the rows in an order of their own, so one waits for the other.
async fn alone(tx: &impl GenericClient) -> Result<(), Error> {
    tx.execute("SELECT pg_advisory_xact_lock($1, 0)", &[&MANY_LOCK])
        .await
        .map_err(pg_error("wait for another writer of the addresses"))?;
    Ok(())
}

/// Writes how much the pubkeys are trusted that list each address (`Store::relay_trust`); an address that is not in `trust`
/// has none.
pub async fn trust(c: &mut impl GenericClient, trust: &[(String, f64)]) -> Result<(), Error> {
    let what = "write who lists the addresses that wait";
    let urls: Vec<&str> = trust.iter().map(|(url, _)| url.as_str()).collect();
    let sums: Vec<f64> = trust.iter().map(|(_, sum)| *sum).collect();
    let tx = c.transaction().await.map_err(pg_error(what))?;
    alone(&tx).await?;
    tx.execute(
        "UPDATE named_url n SET trust = of.trust FROM ( \
           SELECT m.url, coalesce(t.trust, 0) AS trust FROM named_url m \
           LEFT JOIN unnest($1::text[], $2::double precision[]) AS t(url, trust) USING (url)) of \
         WHERE n.url = of.url AND n.trust <> of.trust",
        &[&urls, &sums],
    )
    .await
    .map_err(pg_error(what))?;
    tx.commit().await.map_err(pg_error(what))
}

/// The next `most` addresses to ask at `now`, the first one first, of `networks`. Each door gives one: while it is shut that
/// asks for all of them. Within a domain: what a person gave, then the most trusted, then the first one named. A domain
/// begins after the turns that it `had`, else one with many names would come first each time. What became a relay by another
/// way, or was excluded, is asked as one or not at all.
pub async fn next(
    c: &impl GenericClient,
    now: SystemTime,
    networks: &[Network],
    had: &HashMap<String, i64>,
    most: u32,
) -> Result<Vec<Due>, Error> {
    let networks: Vec<&str> = networks.iter().map(|n| n.as_str()).collect();
    let (domains, turns): (Vec<&str>, Vec<i64>) = had.iter().map(|(d, n)| (d.as_str(), *n)).unzip();
    let rows = c
        .query(
            "WITH one_of_door AS ( \
               SELECT DISTINCT ON (n.host, n.port) n.*, n.named_in = 'person' AS by_hand, d.since AS door_since \
               FROM named_url n LEFT JOIN door d USING (host, port) \
               WHERE n.network = ANY($2) AND n.next_at <= $1 AND (d.next_at IS NULL OR d.next_at <= $1) \
                 AND NOT EXISTS (SELECT FROM relay_url r WHERE r.url = n.url) \
               ORDER BY n.host, n.port, by_hand DESC, n.trust DESC, n.named_at, n.url) \
             SELECT url, failing_since, door_since, coalesce(h.turns, 0) + row_number() OVER \
                 (PARTITION BY domain ORDER BY by_hand DESC, trust DESC, named_at, url) AS turn \
             FROM one_of_door LEFT JOIN unnest($3::text[], $4::bigint[]) AS h(domain, turns) USING (domain) \
             ORDER BY turn, by_hand DESC, trust DESC, named_at, url LIMIT $5",
            &[&now, &networks, &domains, &turns, &i64::from(most)],
        )
        .await;
    names_of(&rows.map_err(pg_error("read the addresses that wait for a first answer"))?)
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
            failing_since: get(r, 1, at)?,
            door_since: get(r, 2, at)?,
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
    tx.execute(
        "UPDATE named_url SET failing_since = $2, next_at = $3, reason = $4 WHERE url = $1",
        &[&url.as_str(), &w.since, &w.next_at, &w.reason],
    )
    .await
    .map_err(pg_error(at))?;
    opened(&tx, url).await?;
    tx.commit().await.map_err(pg_error(at))
}

/// The address answered: it is a relay now, in the transaction of `c`. Where it was named, by the word of `NamedIn`; `None`:
/// it had no row.
pub async fn answered(c: &impl GenericClient, url: &RelayUrl) -> Result<Option<String>, Error> {
    let what = "take out an address that answered";
    let sql = "DELETE FROM named_url WHERE url = $1 RETURNING named_in";
    let row = c.query_opt(sql, &[&url.as_str()]).await;
    let named_in = row
        .map_err(pg_error(what))?
        .map(|r| get(&r, 0, what))
        .transpose()?;
    opened(c, url).await?;
    Ok(named_in)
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
