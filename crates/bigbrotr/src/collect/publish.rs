//! What this installation says of the relays to others (NIP-66), once its user turned that on: each minute it signs the
//! events of the relays whose minute it is and keeps them in `own_events`. `send` brings them to the relays that the user
//! named, with those of the ranking. It reads what the checks wrote; no check knows of it, or waits for it.

mod send;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::nip66::{self, Asked, Candidate, Known, LIFE_S, Limits, Own, Private, RELAY};
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::relay_fact::{self, FactName};
use bigbrotr_core::sign::{Signer, Template, may_sign};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{RelayId, clock};
use bigbrotr_net::addr::Table;
use bigbrotr_net::dial::{self, Guard, Resolve};
use bigbrotr_net::fetch::{self, DOCUMENT_MAX, Fetch, HttpUrl, NIP11, Step};
use bigbrotr_net::{records, site, validate};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::own_events::{OwnEvent, Publication};
use bigbrotr_store::publication::{Seen, Stands};
use bigbrotr_store::{Error, Store};
use futures_util::future::join_all;

use super::facts::places::Places;
use super::reach::offset_of;
use crate::key::random;
use crate::settings::Settings;
use crate::settings::value::Vantage;

const EVERY: Duration = Duration::from_secs(60);
/// The relays whose record is read at once.
const PART: usize = 50;
/// The document of a relay that takes the events is asked for its limits once a day, and an hour after it gave none.
const LIMITS_MS: i64 = 86_400_000;
const NO_LIMITS_MS: i64 = 3_600_000;
/// The letters of the place that this installation looks from: a country or a part of one.
const HERE: usize = 2;

/// Where this installation looks from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// What the file of the countries says of the address that it goes out with.
    Auto,
    /// A geohash of the user.
    Cell(String),
    Unsaid,
}

/// Who signs, and what the user says of this installation.
pub(crate) struct Monitor {
    pub(crate) signer: Arc<Signer>,
    /// The relays that get the events. With none the events are in our own relay alone.
    pub(crate) to: Vec<RelayUrl>,
    /// Our own relay, as others reach it.
    pub(crate) served_at: Option<RelayUrl>,
    pub(crate) place: Place,
    pub(crate) name: Option<String>,
    pub(crate) nip05: Option<String>,
    pub(crate) contact: Option<String>,
    /// `None`: no past is asked of the relays, so their events cannot be counted.
    pub(crate) asked: Option<Asked>,
}

/// What goes out, by the settings.
#[derive(Default)]
pub(crate) struct Publish {
    /// `None`: the user did not turn it on.
    pub(crate) monitor: Option<Monitor>,
    /// The relays of the events of the ranking, which maintain signs; `None`: it says nothing to others.
    pub(crate) ranks: Option<Vec<RelayUrl>>,
}

impl Publish {
    /// What the settings turn on: `signer` signs the events about relays, and `asked` is what is asked of them.
    pub(super) fn of(
        config: &Settings,
        signer: Option<Arc<Signer>>,
        asked: Option<Asked>,
    ) -> Publish {
        let (about_relays, rank) = (&config.publish, &config.rank);
        let signer = signer.filter(|_| about_relays.enabled);
        Publish {
            monitor: signer.map(|signer| Monitor {
                signer,
                to: about_relays.relays.clone(),
                served_at: config.relay(),
                place: match &about_relays.vantage {
                    Vantage::Auto => Place::Auto,
                    Vantage::Cell(cell) => Place::Cell(cell.clone()),
                    Vantage::Unsaid => Place::Unsaid,
                },
                name: config.identity.name.0.clone(),
                nip05: config.identity.nip05.0.clone(),
                contact: config.identity.contact.0.clone(),
                asked,
            }),
            ranks: rank.publish.then(|| rank.publish_to.clone()),
        }
    }
}

/// The relays that are read, each with whether live hears it now.
pub(super) type Read = Arc<dyn Fn() -> HashMap<RelayId, bool> + Send + Sync>;

/// How a connection is made here.
pub(super) struct Way<R> {
    pub(super) guard: Guard,
    pub(super) resolver: Arc<R>,
    pub(super) table: Table,
}

pub(super) struct Publisher<R> {
    pub(super) publish: Arc<Publish>,
    pub(super) store: Arc<Store>,
    pub(super) pg: Coordination,
    pub(super) way: Arc<Way<R>>,
    pub(super) read: Read,
    pub(super) own_hosts: OwnHosts,
    pub(super) places: Arc<Places>,
    /// What each relay of the user takes, and when to ask it again.
    pub(super) limits: HashMap<RelayUrl, (i64, Limits)>,
}

impl<R: Resolve + Send + Sync + 'static> Publisher<R> {
    /// Signs and sends until it is dropped.
    pub(super) async fn run(mut self) {
        let routes = self.routes();
        if self.misses_its_place().await {
            tracing::warn!(
                "the events about relays go out without the place that they are seen from: nothing here says where the \
                 address of this host is, as behind a router; the settings take a place"
            );
        }
        // An event of an earlier key speaks for somebody who is no more, and a relay that the user took off the list gets
        // nothing more: so nothing goes out before this is done.
        while let Err(e) = self.settle(&routes).await {
            tracing::warn!(error = %e, "the events for other relays are not put in order: none goes out");
            tokio::time::sleep(EVERY).await;
        }
        let mut lines = tokio::task::JoinSet::new();
        for line in send::lines(&self.store, &self.way, &routes) {
            lines.spawn(line.run());
        }
        let mut last_ms = clock::now_ms();
        loop {
            let now_ms = clock::now_ms();
            match self.round(last_ms, now_ms).await {
                Ok(()) => last_ms = now_ms,
                Err(e) => {
                    tracing::warn!(error = %e, "the events about relays are not all signed: the next minute signs them");
                }
            }
            tokio::time::sleep(EVERY).await;
        }
    }

    /// Each publication that is on, with its relays.
    fn routes(&self) -> Vec<(Publication, Vec<RelayUrl>)> {
        let monitor = self.publish.monitor.as_ref();
        let monitor = monitor.map(|m| (Publication::Nip66, m.to.clone()));
        let ranks = self.publish.ranks.clone();
        let ranks = ranks.map(|to| (Publication::Nip85, to));
        monitor.into_iter().chain(ranks).collect()
    }

    async fn settle(&self, routes: &[(Publication, Vec<RelayUrl>)]) -> Result<(), Error> {
        if let Some(monitor) = &self.publish.monitor {
            let keys = [monitor.signer.public_key().0];
            self.store.keep_own_keys(Publication::Nip66, &keys).await?;
        }
        for (publication, to) in routes {
            self.store.route_own_events(*publication, &urls(to)).await?;
        }
        Ok(())
    }

    /// Signs what is due since `last_ms`, and nothing while the clock of this host is wrong; takes away what is over, also
    /// when nothing is published.
    async fn round(&mut self, last_ms: i64, now_ms: i64) -> Result<(), Error> {
        let publish = Arc::clone(&self.publish);
        if let Some(monitor) = &publish.monitor {
            let offset_s = offset_of(&self.pg.role_statuses().await?, time(now_ms));
            if may_sign(offset_s) {
                self.says_who(monitor, now_ms).await?;
                self.says_of_relays(monitor, last_ms, now_ms).await?;
            }
        }
        let over_s = now_ms / 1_000 - LIFE_S;
        let kind = i32::from(RELAY.0);
        self.store
            .forget_own_events(kind, over_s, time(now_ms))
            .await
    }

    /// Who publishes, and how it looks: signed again only when one says something else than before.
    async fn says_who(&self, monitor: &Monitor, now_ms: i64) -> Result<(), Error> {
        let relays = monitor.to.iter().chain(&monitor.served_at);
        let contact = monitor.contact.iter();
        let contact: String = contact.map(|c| format!(" Contact: {c}")).collect();
        let who = nip66::Monitor {
            checks: self.checks(),
            place: self.here(&monitor.place).await,
            relays: relays.cloned().collect(),
            name: monitor.name.clone(),
            nip05: monitor.nip05.clone(),
            about: format!(
                "Checks relays, with BigBrotr {}. For operators: {}{contact}",
                bigbrotr_net::VERSION,
                concat!(site!(), "/operators"),
            ),
            method: concat!(site!(), "/nip66").to_owned(),
            form: concat!(site!(), "/nip66/bigbrotr-1").to_owned(),
        };
        let key = monitor.signer.public_key().0;
        for mut event in who.events(&self.own_hosts, now_ms / 1_000) {
            if let Some(old) = self.store.own_event(&key, &nip66::address(&event)).await? {
                let said = bigbrotr_core::parse(&old.event).ok().map(|p| p.event);
                if said.is_some_and(|e| e.tags == event.tags && e.content == event.content) {
                    continue;
                }
                // Relays keep the newest one, also when the clock of this host went back.
                let after = u64::try_from(old.created_at).unwrap_or(0) + 1;
                event.created_at = event.created_at.max(after);
            }
            self.keep(monitor, event, &BTreeMap::new(), &urls(&monitor.to), None)
                .await?;
        }
        Ok(())
    }

    /// The checks that run here, each with its timeout in milliseconds.
    fn checks(&self) -> Vec<(&'static str, Option<u128>)> {
        let ms = |timeout: Duration| Some(timeout.as_millis());
        let (networks, countries) = self.places.has();
        let mut out = vec![
            ("open", ms(dial::OPEN_TIMEOUT)),
            ("read", ms(validate::READ_TIMEOUT)),
            ("nip11", ms(fetch::TIMEOUT)),
            ("http", ms(fetch::TIMEOUT)),
            ("ssl", ms(fetch::TIMEOUT)),
            ("dns", ms(records::TIMEOUT)),
        ];
        out.extend(networks.then_some(("net", None)));
        out.extend(countries.then_some(("geo", None)));
        out
    }

    /// The user asked for the place of this host, and nothing here knows it. Nobody else is asked.
    async fn misses_its_place(&self) -> bool {
        let place = self.publish.monitor.as_ref().map(|m| &m.place);
        place == Some(&Place::Auto) && self.here(&Place::Auto).await.is_none()
    }

    async fn here(&self, place: &Place) -> Option<String> {
        match place {
            Place::Unsaid => None,
            Place::Cell(cell) => Some(cell.clone()),
            Place::Auto => {
                let places = Arc::clone(&self.places);
                let cell = move || {
                    let facts = own_addresses()
                        .into_iter()
                        .flat_map(|ip| places.of(ip, None));
                    facts.into_iter().find_map(|(_, value)| {
                        let (lat, lon) = (value["lat"].as_f64()?, value["lon"].as_f64()?);
                        Some(nip66::geohash(lat, lon, HERE))
                    })
                };
                tokio::task::spawn_blocking(cell).await.ok().flatten()
            }
        }
    }

    async fn says_of_relays(
        &mut self,
        monitor: &Monitor,
        last_ms: i64,
        now_ms: i64,
    ) -> Result<(), Error> {
        let key = monitor.signer.public_key().0;
        let told = self.store.own_event_times(&key, i32::from(RELAY.0)).await?;
        let stands = self.store.relays_that_stand().await?;
        let read = (self.read)();
        let is_due = |s: &&Stands| {
            let heard = read.get(&s.relay);
            let c = Candidate {
                relay: s.relay,
                url: &s.url,
                state: s.state,
                until_ms: s.until_ms,
                answered_ms: s.answered_ms,
                next_ms: s.next_ms,
                is_its_own: s.is_its_own,
                is_read: heard.is_some(),
                is_heard: heard == Some(&true),
                told_s: told.get(&nip66::address_of(&s.url)).copied(),
            };
            nip66::has_event(&c, &self.own_hosts, now_ms) && nip66::is_due(&c, last_ms, now_ms)
        };
        let due: Vec<&Stands> = stands.iter().filter(is_due).collect();
        if due.is_empty() {
            return Ok(());
        }
        let limits = self.limits(&monitor.to, now_ms).await;
        for part in due.chunks(PART) {
            let relays: Vec<RelayId> = part.iter().map(|s| s.relay).collect();
            let mut seen = self.store.seen_of(&relays, now_ms).await?;
            for s in part {
                let seen = seen.remove(&s.relay).unwrap_or_default();
                self.says_of(monitor, s, seen, &limits, now_ms).await?;
            }
        }
        Ok(())
    }

    async fn says_of(
        &self,
        monitor: &Monitor,
        s: &Stands,
        seen: Seen,
        limits: &[Limits],
        now_ms: i64,
    ) -> Result<(), Error> {
        let answered_s = s.answered_ms / 1_000;
        let known = Known {
            url: &s.url,
            state: s.state,
            answered_s,
            checks: seen.checks,
            facts: seen.facts,
            own: Own {
                known_since_s: Some(s.known_since_ms / 1_000),
                ..seen.own
            },
        };
        let (event, to) = nip66::relay_event(&known, monitor.asked, limits, now_ms / 1_000);
        let to: Vec<RelayUrl> = to.iter().map(|&i| monitor.to[i].clone()).collect();
        self.keep(
            monitor,
            event,
            &known.facts,
            &urls(&to),
            Some(answered_s + LIFE_S),
        )
        .await
    }

    /// Signs `event` and keeps it with its sends to `to`, which are tried until `until_s`. One that holds what never goes
    /// out is not signed.
    async fn keep(
        &self,
        monitor: &Monitor,
        event: Template,
        facts: &BTreeMap<FactName, (serde_json::Value, i64)>,
        to: &[String],
        until_s: Option<i64>,
    ) -> Result<(), Error> {
        let private = Private {
            own_hosts: &self.own_hosts,
            own_addresses: &own_addresses(),
            facts,
        };
        if let Some(what) = nip66::breaks(&event, &private) {
            tracing::error!(
                kind = event.kind.0,
                "an event is not signed: it holds {what}"
            );
            return Ok(());
        }
        let address = nip66::address(&event);
        // BIP-340 wants no random bytes, it only likes them.
        let event = monitor.signer.sign(event, random().unwrap_or_default());
        let until = until_s.map(|s| time(s * 1_000));
        let row = OwnEvent::of(Publication::Nip66, &event, address, until);
        self.store.put_own_event(&row, to).await?;
        Ok(())
    }

    /// What each of `relays` takes, by its own document; one that gives none takes what it took before.
    async fn limits(&mut self, relays: &[RelayUrl], now_ms: i64) -> Vec<Limits> {
        let is_old = |url: &&RelayUrl| self.limits.get(*url).is_none_or(|(at, _)| now_ms >= *at);
        let asked = relays.iter().filter(is_old);
        let way = &self.way;
        let asked = join_all(asked.map(|url| async move { (url, way.limits(url).await) })).await;
        for (url, limits) in asked {
            let before = self.limits.get(url).map(|(_, limits)| *limits);
            let next = match limits {
                Some(limits) => (now_ms + LIMITS_MS, limits),
                None => (now_ms + NO_LIMITS_MS, before.unwrap_or_default()),
            };
            self.limits.insert(url.clone(), next);
        }
        let of = |url| self.limits.get(url).map(|(_, limits)| *limits);
        relays
            .iter()
            .map(|url| of(url).unwrap_or_default())
            .collect()
    }
}

impl<R: Resolve + Send + Sync> Way<R> {
    async fn limits(&self, url: &RelayUrl) -> Option<Limits> {
        let mut get = Fetch::new(HttpUrl::nip11(url), NIP11, DOCUMENT_MAX);
        loop {
            let step = get.step(&self.guard, &*self.resolver, &self.table);
            match step.await.ok()? {
                Step::Done(got) => return Some(Limits::of(&relay_fact::document(&got.body))),
                Step::Redirect { to, .. } => get = to,
            }
        }
    }
}

/// The addresses that this host goes out with, as the system picks them: a socket that only chooses its way sends nothing.
/// Behind a router that is an address of the home, and the one that others see is not known here.
fn own_addresses() -> Vec<IpAddr> {
    let ways = [("0.0.0.0:0", "192.0.2.1:9"), ("[::]:0", "[2001:db8::1]:9")];
    let address = |(from, to)| {
        let socket = UdpSocket::bind(from).ok()?;
        socket.connect(to).ok()?;
        Some(socket.local_addr().ok()?.ip())
    };
    ways.into_iter().filter_map(address).collect()
}

fn urls(relays: &[RelayUrl]) -> Vec<String> {
    relays.iter().map(|url| url.as_str().to_owned()).collect()
}

fn time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}
