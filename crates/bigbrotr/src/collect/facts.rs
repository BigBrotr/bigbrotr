//! The facts of one relay that stay for days: one GET of its document, which also shows its server and its certificate,
//! and one question to the name server, whose answer tells the network and the country. It gives back the rows and writes
//! none; whom it asks, and when, is decided elsewhere.
//!
//! What could not be seen has no row, so the one before stays and grows old: a fact is never undone by a failure.

mod certificate;
#[cfg(test)]
pub(crate) mod mmdb;
pub(crate) mod places;
#[cfg(test)]
pub(super) mod tests;

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::doc::RelayState;
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::relay_fact::{self, FactName};
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_core::{RelayId, clock};
use bigbrotr_net::addr::Table;
use bigbrotr_net::dial::{DialError, Guard, Resolve};
use bigbrotr_net::fetch::{DOCUMENT_MAX, Fail, Fetch, HttpUrl, Met, NIP11, Step};
use bigbrotr_net::records::Records;
use bigbrotr_net::ssl::{self, Chain};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::relay_fact::Fact;
use serde_json::{Value, json};

use self::places::Places;
use super::offset::Offset;

/// One relay is asked no longer than this; what came until then counts.
const MOST: Duration = Duration::from_secs(60);

/// Asks the facts of a relay. A host in a pause is asked nothing and gives nothing.
pub(crate) type Facts =
    Arc<dyn Fn(RelayId, RelayUrl) -> Pin<Box<dyn Future<Output = Vec<Fact>> + Send>> + Send + Sync>;

pub(crate) fn facts<R: Resolve + Send + Sync + 'static>(
    guard: Guard,
    resolver: Arc<R>,
    table: Table,
    pg: Coordination,
    own_hosts: OwnHosts,
    (places, offset): (Arc<Places>, Offset),
) -> Facts {
    let asks = Arc::new(Asks {
        guard,
        resolver,
        table,
        pg,
        own_hosts,
        places,
        offset,
    });
    Arc::new(move |relay, url| {
        let asks = Arc::clone(&asks);
        Box::pin(async move { asks.of(relay, &url).await })
    })
}

struct Asks<R> {
    guard: Guard,
    resolver: Arc<R>,
    table: Table,
    pg: Coordination,
    own_hosts: OwnHosts,
    places: Arc<Places>,
    offset: Offset,
}

type Found = Vec<(FactName, Value)>;

impl<R: Resolve + Send + Sync + 'static> Asks<R> {
    async fn of(&self, relay: RelayId, url: &RelayUrl) -> Vec<Fact> {
        if self.table.paused(url).is_some() {
            return Vec::new();
        }
        let before = match self.pg.relay_facts(relay).await {
            Ok(before) => before,
            Err(e) => {
                tracing::warn!(relay_id = relay.0, error = %e, "the facts of a relay are not read: it is not asked");
                return Vec::new();
            }
        };
        let (mut of_host, mut of_name) = (Found::new(), Found::new());
        let asked = async {
            tokio::join!(
                self.host(url, &mut of_host),
                self.name(url, &before, &mut of_name)
            )
        };
        let _ = tokio::time::timeout(MOST, asked).await;
        let seen_ms = clock::now_ms();
        let found = of_host.into_iter().chain(of_name);
        found
            .map(|(name, value)| {
                let value = relay_fact::storable(value);
                let old = before.get(&name);
                Fact {
                    relay,
                    name,
                    seen_ms,
                    is_new: old.is_none_or(|old| relay_fact::differs(name, old, &value)),
                    value: value.to_string(),
                }
            })
            .collect()
    }

    /// What its host shows: the certificate and the server of the first connection, and the document, maybe of another
    /// host that it leads to.
    async fn host(&self, url: &RelayUrl, found: &mut Found) {
        let (guard, resolver, table) = (&self.guard, &*self.resolver, &self.table);
        let get = Fetch::new(HttpUrl::nip11(url), NIP11, DOCUMENT_MAX);
        let mut met = Met::default();
        let mut step = get.meet(guard, resolver, table, &mut met).await;
        found.extend(met.server.map(|s| (FactName::Server, json!({"server": s}))));
        if let Some((leaf, protocol)) = met.certificate {
            let value = certificate::value(&leaf, 0, Chain::Ok, Some(protocol));
            found.push(self.certificate(url, value));
        } else if matches!(step, Err(Fail::Dial(DialError::Tls(_))))
            // No document comes over TLS that does not verify, and only a handshake of its own sees why.
            && let Ok(shaken) = ssl::handshake(url, guard, resolver, table).await
            && let Some(shown) = shaken.presented
        {
            let protocol = shaken.version.ok();
            let value = certificate::value(&shown.leaf, shown.others, shown.chain, protocol);
            found.push(self.certificate(url, value));
        }
        loop {
            match step {
                Ok(Step::Done(got)) => {
                    if let Some(said) = &got.date {
                        self.offset.heard(url.host(), said);
                    }
                    found.push((FactName::Document, relay_fact::document(&got.body)));
                    return;
                }
                Ok(Step::Redirect { to, .. }) if !self.is_barred(to.url().relay()).await => {
                    step = to.step(guard, resolver, table).await;
                }
                _ => return,
            }
        }
    }

    /// The fact of the certificate `value` of `url`.
    fn certificate(&self, url: &RelayUrl, value: Value) -> (FactName, Value) {
        let value = match self.own_hosts.hold(url) {
            true => certificate::of_own_host(value),
            false => value,
        };
        (FactName::Certificate, value)
    }

    /// Whether `url` is a relay that gets no connection: another address of one, or one that the user excluded.
    async fn is_barred(&self, url: &RelayUrl) -> bool {
        let found = self.pg.url_host(url, clock::now()).await;
        found.map_or(true, |found| {
            found.is_some_and(|(row, _)| {
                row.of(url).is_some()
                    && !matches!(row.state, RelayState::Active | RelayState::Dormant)
            })
        })
    }

    /// What the name server says of its host, and where that is. Nothing of a host of the user, whose address goes
    /// nowhere, and of a relay of Tor, which has none.
    async fn name(&self, url: &RelayUrl, before: &BTreeMap<FactName, Value>, found: &mut Found) {
        if url.network() != Network::Clearnet || self.own_hosts.hold(url) {
            return;
        }
        let records = match url.ip() {
            Some(ip) => Records::of_addresses(Ok(vec![ip])),
            None => self.resolver.records(&self.guard, url.host()).await,
        };
        let v4 = records.a.as_deref().ok().and_then(|ips| ips.first());
        let v6 = records.aaaa.as_deref().ok().and_then(|ips| ips.first());
        // The first of a sorted list: the same address each day.
        let Some(ip) = v4.map(|&ip| ip.into()).or(v6.map(|&ip| ip.into())) else {
            return;
        };
        let cdn = self.table.cdn(ip).map(str::to_owned);
        // A question without an answer leaves what the last one said.
        let last = |key| {
            let last = before.get(&FactName::Addresses);
            last.and_then(|a| a.get(key)).cloned().unwrap_or_default()
        };
        let value = json!({
            "a": records.a.map_or_else(|_| last("a"), |ips| json!(ips)),
            "aaaa": records.aaaa.map_or_else(|_| last("aaaa"), |ips| json!(ips)),
            "cname": records.cname.map_or_else(|_| last("cname"), |name| json!(name)),
            "ns": records.ns.map_or_else(|_| last("ns"), |names| json!(names)),
        });
        found.push((FactName::Addresses, value));
        let places = Arc::clone(&self.places);
        let looked = tokio::task::spawn_blocking(move || places.of(ip, cdn.as_deref()));
        found.extend(looked.await.unwrap_or_default());
    }
}
