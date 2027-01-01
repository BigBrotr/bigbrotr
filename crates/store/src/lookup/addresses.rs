//! The addresses beside each relay count (docs/spec/census.md#reading, docs/spec/api.md#res-relays): the distinct
//! addresses that the newest `open` check of each relay of a set used, the addresses in the CDN ranges counted apart.
//! `relay_latest` holds no address, so the read is of `checks`.

use std::collections::{HashMap, HashSet};

use bigbrotr_core::RelayId;
use serde::Deserialize;

use crate::writer::COLLECT_METHOD;
use crate::{Error, Store, ch_error, count};

/// The distinct addresses of one set of relays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AddressCount {
    /// The addresses outside the CDN ranges; an overlay relay counts its host name here.
    pub addresses: u64,
    /// The addresses in the CDN ranges: their newest row names a provider in `cdn`.
    pub cdn: u64,
}

/// The newest census `open` row of one relay that ran (`ok` or `fail`), with the host of the relay.
#[derive(Debug, clickhouse::Row, Deserialize)]
pub(super) struct Newest {
    pub(super) relay_url_id: u32,
    pub(super) at_ms: i64,
    /// IPv6, an IPv4 address mapped; `None` when the check reached no address.
    pub(super) ip: Option<[u8; 16]>,
    pub(super) cdn: String,
    /// The host is a name of an overlay network.
    pub(super) overlay: bool,
    pub(super) name: String,
}

/// What a relay counts: the address its newest row used, or the host name of an overlay relay.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Address {
    Ip([u8; 16]),
    Host(String),
}

/// For each set of `sets`, in order, the distinct addresses that the newest census `open` row of its relays used
/// (`method` below 128: collect rows are life-cycle evidence only, docs/spec/census.md#check-result), from one read of
/// `checks` as the ClickHouse user of `store` (`reader` or `census`). Only a row with status `ok` or `fail` counts: a
/// `skip` did not run and an `unknown` is never relay evidence. The address is that of the newest such row, also
/// when it has none (a failed DNS lookup): an older row never stands in for it. An overlay relay counts its host name.
/// An address is in the CDN ranges by its newest row of all relays, so one address counts once, in one class, in
/// every set. A relay with no such row, a relay id twice in a set, and an id that no row names add nothing. `None`: no relay
/// of the set has such a row yet, so nobody knows its addresses.
pub async fn address_counts<S: AsRef<[RelayId]>>(
    store: &Store,
    sets: &[S],
) -> Result<Vec<Option<AddressCount>>, Error> {
    // `argMax` of a tuple: `argMax(ip, at)` alone skips a NULL `ip` and would give an older address.
    let rows: Vec<Newest> = store
        .clickhouse()
        .query(&format!(
            "SELECT n.relay_url_id AS relay_url_id, toUnixTimestamp64Milli(n.last) AS at_ms, n.newest.1 AS ip, n.newest.2 AS cdn, \
               toBool(h.network != 'clearnet') AS overlay, h.name AS name \
             FROM (SELECT relay_url_id, max(at) AS last, argMax(tuple(ip, cdn, host), at) AS newest FROM checks \
                   WHERE type = 'open' AND written_by < {COLLECT_METHOD} AND status IN ('ok', 'fail') \
                   GROUP BY relay_url_id) AS n \
             INNER JOIN (SELECT id, any(name) AS name, any(network) AS network FROM hosts GROUP BY id) AS h \
                     ON h.id = n.newest.3"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the newest open check of each relay"))?;
    Ok(counts(&rows, sets))
}

/// The addresses of `sets` by the rule of `address_counts`, of the newest row of each relay in `rows`.
pub(super) fn counts<S: AsRef<[RelayId]>>(
    rows: &[Newest],
    sets: &[S],
) -> Vec<Option<AddressCount>> {
    let checked: HashSet<u32> = rows.iter().map(|r| r.relay_url_id).collect();
    let mut of_relay: HashMap<u32, Address> = HashMap::new();
    // The newest row of each address: its time and its provider; of two rows at one time, the one with a provider.
    let mut newest: HashMap<Address, (i64, &str)> = HashMap::new();
    for r in rows {
        let (address, cdn) = match (r.overlay, r.ip) {
            (false, Some(ip)) => (Address::Ip(ip), r.cdn.as_str()),
            (false, None) => continue,
            (true, _) => (Address::Host(r.name.clone()), ""),
        };
        let row = (r.at_ms, cdn);
        newest
            .entry(address.clone())
            .and_modify(|n| *n = (*n).max(row))
            .or_insert(row);
        of_relay.insert(r.relay_url_id, address);
    }
    sets.iter()
        .map(|set| {
            let set = set.as_ref();
            let is_known = set.is_empty() || set.iter().any(|r| checked.contains(&r.0));
            let distinct: HashSet<&Address> =
                set.iter().filter_map(|r| of_relay.get(&r.0)).collect();
            let cdn = distinct
                .iter()
                .filter(|a| newest.get(**a).is_some_and(|(_, cdn)| !cdn.is_empty()))
                .count();
            is_known.then(|| AddressCount {
                addresses: count(distinct.len() - cdn),
                cdn: count(cdn),
            })
        })
        .collect()
}
