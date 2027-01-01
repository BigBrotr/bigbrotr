//! `relay_compared`: what collect saw of the addresses of one host and port, one beside another, and what follows from it
//! for each of them: `counts_as` in `relay_url`, and for a copy the state `alias`. Both are written together.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::same_relay::{self, Address, Compared, CountsAs, Seen};
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{RelayId, unix_ms};
use tokio_postgres::GenericClient;

use super::get;
use super::relay_state::{self, Decided};
use crate::{Error, pg_error};

/// The `alias_method` of a copy that a comparison found.
const METHOD: &str = crate::alias::METHOD;

/// What an address was compared with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Beside {
    AnyPath,
    Tls,
}

impl Beside {
    fn word(self) -> &'static str {
        match self {
            Beside::AnyPath => "any_path",
            Beside::Tls => "tls",
        }
    }
}

/// An address, with what its comparisons say.
#[derive(Clone, Debug)]
pub struct Stored {
    pub relay: RelayId,
    pub host: i32,
    pub url: RelayUrl,
    /// The relay that a person says it is (`Address::by_hand`).
    pub by_hand: Option<RelayId>,
    pub any_path: Option<Compared>,
    /// Of the made-up path that gave the same events.
    pub folder: String,
    pub with_tls: Option<Compared>,
}

impl Stored {
    pub fn port(&self) -> u16 {
        same_relay::port(&self.url)
    }

    fn address(&self) -> Address<'_> {
        Address {
            id: self.relay,
            path: self.url.path(),
            is_wss: self.url.as_str().starts_with("wss:"),
            any_path: self.any_path.and_then(|c| c.seen),
            folder: &self.folder,
            with_tls: self.with_tls.and_then(|c| c.seen),
            by_hand: self.by_hand,
        }
    }
}

fn seen_word(seen: Seen) -> &'static str {
    match seen {
        Seen::Same => "same",
        Seen::Different => "different",
        Seen::Alike => "alike",
    }
}

fn seen_of(word: &str) -> Option<Seen> {
    [Seen::Same, Seen::Different, Seen::Alike]
        .into_iter()
        .find(|s| seen_word(*s) == word)
}

fn time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

/// The addresses of each host that has more than one, or of `host` alone, the first of a host
/// (`same_relay::first`) before its others. Excluded ones are none.
pub async fn read(c: &impl GenericClient, host: Option<i32>) -> Result<Vec<Stored>, Error> {
    let at = "read how the addresses of a host compare";
    let rows = c
        .query(
            "WITH many AS (SELECT host FROM relay_url WHERE state <> 'excluded' AND host IS NOT NULL \
                             AND ($1::integer IS NULL OR host = $1) GROUP BY host HAVING count(*) > 1) \
             SELECT r.id, r.host, r.url, \
                    CASE WHEN r.alias_method = 'operator' THEN coalesce(r.alias_of, r.id) END, \
                    c.beside, c.seen, c.since, c.in_doubt, c.next_at, c.folder \
             FROM relay_url r JOIN many USING (host) LEFT JOIN relay_compared c ON c.relay_url_id = r.id \
             WHERE r.state <> 'excluded' ORDER BY split_part(r.url, '/', 4) <> '', r.url NOT LIKE 'wss:%', r.id",
            &[&host],
        )
        .await
        .map_err(pg_error(at))?;
    let mut out: Vec<Stored> = Vec::new();
    for r in &rows {
        let relay = RelayId(u32::try_from(get::<i32>(r, 0, at)?).unwrap_or(0));
        let Ok(url) = canonical(get::<&str>(r, 2, at)?) else {
            continue;
        };
        if out.last().is_none_or(|last| last.relay != relay) {
            let by_hand: Option<i32> = get(r, 3, at)?;
            out.push(Stored {
                relay,
                host: get(r, 1, at)?,
                url,
                by_hand: by_hand.and_then(|id| u32::try_from(id).ok()).map(RelayId),
                any_path: None,
                folder: String::new(),
                with_tls: None,
            });
        }
        let (Some(of), Some(beside)) = (out.last_mut(), get::<Option<&str>>(r, 4, at)?) else {
            continue;
        };
        let compared = Compared {
            seen: get::<Option<&str>>(r, 5, at)?.and_then(seen_of),
            since_ms: unix_ms(get(r, 6, at)?),
            is_in_doubt: get(r, 7, at)?,
            next_ms: unix_ms(get(r, 8, at)?),
        };
        if beside == Beside::Tls.word() {
            of.with_tls = Some(compared);
        } else {
            of.any_path = Some(compared);
            of.folder = get(r, 9, at)?;
        }
    }
    Ok(out)
}

/// Writes one comparison of `relay`, in the transaction of `c`.
pub async fn write(
    c: &impl GenericClient,
    relay: RelayId,
    beside: Beside,
    compared: &Compared,
    folder: &str,
) -> Result<(), Error> {
    c.execute(
        "INSERT INTO relay_compared (relay_url_id, beside, seen, since, in_doubt, next_at, folder) \
         SELECT id, $2, $3, $4, $5, $6, $7 FROM relay_url WHERE id = $1 \
         ON CONFLICT (relay_url_id, beside) DO UPDATE SET seen = EXCLUDED.seen, since = EXCLUDED.since, \
           in_doubt = EXCLUDED.in_doubt, next_at = EXCLUDED.next_at, folder = EXCLUDED.folder",
        &[
            &i32::try_from(relay.0).unwrap_or(0),
            &beside.word(),
            &compared.seen.map(seen_word),
            &time(compared.since_ms),
            &compared.is_in_doubt,
            &time(compared.next_ms),
            &folder,
        ],
    )
    .await
    .map_err(pg_error("write how an address compares"))?;
    Ok(())
}

/// Writes what each address of `host` counts as now, in the transaction of `c`: only the rows that change. A copy is an
/// alias of its relay, and one that is none any more is active again; the word of a person stays. One that is beside others
/// and was not compared yet waits for that.
pub async fn settle(c: &impl GenericClient, host: i32, at: SystemTime) -> Result<(), Error> {
    let what = "write what the addresses of a host count as";
    c.execute(
        "SELECT FROM relay_url WHERE host = $1 ORDER BY id FOR UPDATE",
        &[&host],
    )
    .await
    .map_err(pg_error(what))?;
    let all = read(c, Some(host)).await?;
    // A look that told nothing is one too.
    let looked: BTreeSet<RelayId> = all
        .iter()
        .filter(|a| a.any_path.is_some() || a.with_tls.is_some() || a.by_hand.is_some())
        .map(|a| a.relay)
        .collect();
    let mut ports: BTreeMap<u16, Vec<Address<'_>>> = BTreeMap::new();
    for a in &all {
        ports.entry(a.port()).or_default().push(a.address());
    }
    // Before the look at the first one a copy of it would stand as a relay.
    let waits = |of: &[Address<'_>], relay: RelayId| {
        let first = same_relay::first(of).unwrap_or(relay);
        let by_hand = of.iter().any(|a| a.id == relay && a.by_hand.is_some());
        of.len() > 1 && !by_hand && !(looked.contains(&relay) && looked.contains(&first))
    };
    for (relay, counts_as) in ports.values().flat_map(|of| {
        let counted = same_relay::counts_as(of).into_iter();
        counted.filter(|(relay, _)| !waits(of, *relay))
    }) {
        let (word, of) = match counts_as {
            CountsAs::Relay => ("relay", None),
            CountsAs::Copy(of) => ("copy", Some(of)),
            CountsAs::NotKnown(of) => ("not_known", Some(of)),
        };
        let id = |r: RelayId| i32::try_from(r.0).unwrap_or(0);
        let of = of.map(id);
        let changed = c
            .query_opt(
                "UPDATE relay_url SET counts_as = $2, counts_as_id = $3 \
                 WHERE id = $1 AND (counts_as, counts_as_id) IS DISTINCT FROM ($2, $3) \
                 RETURNING state, coalesce(alias_method = 'operator', false)",
                &[&id(relay), &word, &of],
            )
            .await
            .map_err(pg_error(what))?;
        let Some(row) = changed else { continue };
        let (state, is_by_hand): (&str, bool) = (get(&row, 0, what)?, get(&row, 1, what)?);
        let alias_of = of.filter(|_| word == "copy");
        if is_by_hand || (alias_of.is_none() && state != "alias") {
            continue;
        }
        let decided = Decided {
            relay: id(relay),
            alias_of,
            method: METHOD,
            at,
            recheck_at: None,
            reason: "compared",
        };
        relay_state::decide(c, &decided).await?;
    }
    Ok(())
}

/// An address `r` that is no relay before its first comparison: another one of its host counts already.
pub(crate) const WAITS: &str = "(r.counts_as IS NULL AND r.state IN ('active', 'dormant') AND EXISTS ( \
     SELECT FROM relay_url o WHERE o.host = r.host AND o.counts_as IS NOT NULL AND o.state <> 'excluded'))";

/// One address of each host and port is a relay with no comparison, so that no host is without one: the first by
/// `same_relay::first`, unless one counts already.
pub async fn first(c: &impl GenericClient) -> Result<u64, Error> {
    c.execute(
        "WITH of AS ( \
           SELECT id, row_number() OVER ( \
             PARTITION BY host, coalesce(nullif(substring(split_part(url, '/', 3) FROM ':([0-9]+)$')::integer, 80), 443) \
             ORDER BY counts_as IS NULL, split_part(url, '/', 4) <> '', url NOT LIKE 'wss:%', id) AS n \
           FROM relay_url WHERE state IN ('active', 'dormant') AND host IN ( \
             SELECT host FROM relay_url WHERE counts_as IS NULL AND state IN ('active', 'dormant'))) \
         UPDATE relay_url r SET counts_as = 'relay' FROM of WHERE of.id = r.id AND of.n = 1 AND r.counts_as IS NULL",
        &[],
    )
    .await
    .map_err(pg_error("write which address of a host is a relay"))
}
