//! The own events of the installation (docs/spec/nip66.md#own-events): what the census signs for NIP-66, and the
//! delivery of every own event. PostgreSQL holds both (`own_events`, `own_event_send`), so a run goes on where the one
//! before stopped: with the same bytes, and no signature of what is already said.
//!
//! `Monitor` is the publication of NIP-66: after each judged round, once the chain has stored it, it signs the 30166 of
//! each relay whose hour has come (`nip66::build`, from the stored rows) and what changed of its 10166, 10002 and
//! kind 0. `deliver` sends the own events of each `Route`, those of NIP-66 and of every other publication: one line for
//! each relay that a user listed, on one connection that stays open, so a batch each round costs the host no new
//! connection of its hour (docs/spec/collect.md#limits). It reads what is due from the table alone, so it needs no key of
//! a publication. Without a publication only `expire` runs.
//!
//! A relay sees no event that it is not listed for, and a log names no relay.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use bigbrotr_core::pace::host_interval_s;
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::sign::{Signer, Template, may_sign};
use bigbrotr_core::unix_ms;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_net::addr::{Kind, LIVE_PER_HOST, LIVE_PER_RELAY, Reach};
use bigbrotr_net::dial::Resolve;
use bigbrotr_net::fetch::{DOCUMENT_MAX, Fetch, HttpUrl, NIP11, Step};
use bigbrotr_net::publish::{self, Answer, Opened, Outgoing};
use bigbrotr_store::Store;
use bigbrotr_store::census_reads::CensusRelay;
use bigbrotr_store::chain::Clock;
use bigbrotr_store::pg::rows::own_events::{OwnEvent, Publication, Send, Try};
use bigbrotr_store::pg::rows::relay_status::{self, RelayStatus};
use bigbrotr_store::writer::IpInfoRow;
use futures_util::future::{BoxFuture, join_all};

use crate::checks::{GET_GAP, HOST_GAP, Net, active_on, document, system_time};
use crate::installation::Installation;
use crate::judge::Judge;
use crate::monitor::clean;
use crate::nip11;
use crate::nip66::{self, AGE_MAX_S, LIFE_S, Limits, Observed, Publish, REPORT};
use crate::places::Editions;
use crate::validate::{self, Budget};

/// How often the line of a relay reads its due sends (start value). A try that is due and an event of another process
/// wait this long at most.
const POLL_MS: i64 = 10_000;
/// The due sends that a line reads at once: 50 s of one relay.
const BATCH: i64 = 500;
/// Between two events to one relay: at most 10 in a second (start value).
const GAP: Duration = Duration::from_millis(100);
/// From a try of a send to the next one: tries at 1, 5, 30 and 60 min after the first, then every 30 min.
const STEPS_MS: [i64; 4] = [60_000, 240_000, 1_500_000, 1_800_000];
/// A connection that the shared budget has no room for is asked for again after this.
const LATE_MS: i64 = 60_000;
/// The relays whose rows are read at once for their 30166.
const PART: usize = 50;
/// After this many answers in a row that refuse a NIP-85 event for good, a relay gets the newest due one alone, once in
/// `REFUSES_MS`, until it takes one: a floor set of 80,000 events that a relay refuses would else fill its cap for ever
/// (start values, `DECISIONS.md`, "A relay that refuses every NIP-85 own event").
const REFUSALS: usize = 10;
const REFUSES_MS: i64 = 1_800_000;
/// The NIP-11 document of a publish relay that the census does not measure is read once a day, and after a `GET` that
/// gave none an hour later (start values).
const LIMITS_MS: [i64; 2] = [86_400_000, 3_600_000];

/// The own events of a publication that is on go to these relays.
#[derive(Clone, Debug)]
pub struct Route {
    pub publication: Publication,
    pub relays: Vec<RelayUrl>,
}

/// The `own_events` row of the event of `publication` that `signer` makes of `event` at the address `addr` (`kind:d`):
/// its exact bytes. `life_s`: how long after its `created_at` a send of it is still tried; `None`: as long as the table
/// holds it.
pub fn signed(
    publication: Publication,
    signer: &Signer,
    event: Template,
    addr: String,
    life_s: Option<i64>,
) -> OwnEvent {
    let event = signer.sign(event, rand::random());
    let created_at = i64::try_from(event.created_at).unwrap_or(i64::MAX);
    let until = life_s.map(|s| system_time(created_at.saturating_add(s).saturating_mul(1_000)));
    OwnEvent::of(publication, &event, addr, until)
}

/// The address `kind:d` of a replaceable or an addressable event (docs/spec/data.md#postgresql, `own_events.addr`).
fn address(event: &Template) -> String {
    let d = event
        .tags
        .iter()
        .find(|t| t.first().is_some_and(|n| n == "d"));
    let d = d.and_then(|t| t.get(1)).map_or("", String::as_str);
    format!("{}:{d}", event.kind.0)
}

/// The publication of NIP-66: the key that signs it and what the file says of it.
pub struct Monitor {
    signer: Signer,
    /// The limits of its relays are those of `Monitor::limits`, and the editions and the vantage those of the round.
    publish: Publish,
    /// The limits that a `GET` gave, with its time; `None`: it gave none.
    fetched: Mutex<HashMap<RelayUrl, (i64, Option<Limits>)>>,
}

/// A judged round that the chain has stored.
#[derive(Clone, Copy)]
pub(crate) struct Judged<'a> {
    pub(crate) judge: &'a Judge,
    pub(crate) editions: &'a Editions,
    /// `rounds.vantage`: empty when unknown or turned off.
    pub(crate) vantage: &'a str,
}

impl Monitor {
    pub fn new(signer: Signer, publish: Publish) -> Monitor {
        Monitor {
            signer,
            publish,
            fetched: Mutex::default(),
        }
    }

    /// Its relays.
    pub(crate) fn route(&self) -> Route {
        Route {
            publication: Publication::Nip66,
            relays: self
                .publish
                .relays
                .iter()
                .map(|(url, _)| url.clone())
                .collect(),
        }
    }

    /// Takes the events of the keys before out of the table: they speak for a monitor that is no more. `probe`: the key of
    /// the write probe, whose kind 0 is of this publication. It goes on until PostgreSQL has done it, and nothing of the
    /// publication may go out before.
    pub(crate) async fn claim(&self, probe: Option<&Signer>, store: &Store, clock: &dyn Clock) {
        let own = std::iter::once(&self.signer);
        let keys: Vec<[u8; 32]> = own.chain(probe).map(|s| s.public_key().0).collect();
        while let Err(e) = store.keep_own_keys(Publication::Nip66, &keys).await {
            tracing::warn!(error = %e, "the own events of earlier keys are not removed: no own event goes out");
            clock.until(clock.now_ms().saturating_add(POLL_MS)).await;
        }
    }

    /// Signs what `judged` gives, and nothing while the clock of this host is wrong. What fails is made by the next round:
    /// the table says what is signed.
    pub(crate) async fn round<R: Resolve + Sync>(
        &self,
        net: &Net<R>,
        store: &Store,
        clock: &dyn Clock,
        of: Installation,
        judged: Judged<'_>,
    ) {
        if !may_sign(net.clock_offset_s()) {
            return;
        }
        let now_ms = clock.now_ms();
        let made = async {
            let registry = store.census_relays().await?.relays;
            let publish = Publish {
                relays: self.limits(net, store, clock, &registry).await?,
                asn: judged.editions.asn.clone(),
                geo: judged.editions.geo.clone(),
                vantage: Some(judged.vantage.to_owned()).filter(|cell| !cell.is_empty()),
                ..self.publish.clone()
            };
            self.announce(net, store, &publish, now_ms).await?;
            let last = judged.judge;
            self.report(net, store, &publish, of, last, &registry, now_ms)
                .await
        };
        if let Err(e) = made.await {
            tracing::warn!(error = %e, "the NIP-66 events of a round are not all signed: the next round signs them");
        }
    }

    /// Each publish relay with its limits (docs/spec/nip66.md#size): those of the stored document of a relay of the
    /// registry, else those of the document that a `GET` through the dial guard gives. None stated: none.
    async fn limits<R: Resolve + Sync>(
        &self,
        net: &Net<R>,
        store: &Store,
        clock: &dyn Clock,
        registry: &[CensusRelay],
    ) -> Result<Vec<(RelayUrl, Limits)>, bigbrotr_store::Error> {
        let relays = &self.publish.relays;
        let measured: HashMap<&RelayUrl, &CensusRelay> = registry
            .iter()
            .filter(|r| relays.iter().any(|(url, _)| *url == r.url))
            .map(|r| (&r.url, r))
            .collect();
        let keys: Vec<_> = measured.values().map(|r| (r.id, r.host)).collect();
        let facts: HashMap<_, _> = store.nip11_facts(&keys).await?.into_iter().collect();
        let mut out = Vec::new();
        for (url, _) in relays {
            let stored = measured.get(url).and_then(|r| facts.get(&r.id));
            let limits = match stored {
                Some(facts) => Limits::of(facts),
                None => self.fetched(net, clock, url).await.unwrap_or_default(),
            };
            out.push((url.clone(), limits));
        }
        Ok(out)
    }

    async fn fetched<R: Resolve + Sync>(
        &self,
        net: &Net<R>,
        clock: &dyn Clock,
        url: &RelayUrl,
    ) -> Option<Limits> {
        let known = || self.fetched.lock().unwrap_or_else(PoisonError::into_inner);
        let now = clock.now_ms();
        let had = known().get(url).copied();
        if let Some((at, limits)) = had
            && now < at + LIMITS_MS[usize::from(limits.is_none())]
        {
            return limits;
        }
        let limits = declared(net, clock, url).await;
        known().insert(url.clone(), (now, limits));
        limits
    }

    /// The 10166, the kind 10002 and the kind 0 of the signing key, and the kind 0 of the probe key while the probe is
    /// on: each signed again only when it says something else than the stored one (docs/spec/nip66.md#announcement,
    /// #monitor-identity).
    async fn announce<R: Resolve + Sync>(
        &self,
        net: &Net<R>,
        store: &Store,
        publish: &Publish,
        now_ms: i64,
    ) -> Result<(), bigbrotr_store::Error> {
        let now = u64::try_from(now_ms.div_euclid(1_000)).unwrap_or(0);
        let relays: Vec<String> = urls(publish.relays.iter().map(|(url, _)| url));
        let own = &self.signer;
        let events = [
            Some((own, publish.announcement(now))),
            publish.relay_list(now).map(|event| (own, event)),
            Some((own, publish.profile(now))),
            net.probe_key().map(|key| (key, nip66::probe_profile(now))),
        ];
        for (signer, mut event) in events.into_iter().flatten() {
            let addr = address(&event);
            if let Some(old) = store.own_event(&signer.public_key().0, &addr).await? {
                let said = bigbrotr_core::parse(&old.event).ok().map(|p| p.event);
                if said.is_some_and(|e| e.tags == event.tags && e.content == event.content) {
                    store.send_own_event(&old.id, &relays).await?;
                    continue;
                }
                // Relays keep the newest one, also when the clock of this host went back.
                let after = u64::try_from(old.created_at).unwrap_or(0).saturating_add(1);
                event.created_at = event.created_at.max(after);
            }
            let event = signed(Publication::Nip66, signer, event, addr, None);
            store.put_own_event(&event, &relays).await?;
        }
        Ok(())
    }

    /// The 30166 of each relay whose last judged round gives one (`nip66::gives`), from its stored rows.
    #[allow(clippy::too_many_arguments, reason = "what a round gives its events")]
    async fn report<R: Resolve + Sync>(
        &self,
        net: &Net<R>,
        store: &Store,
        publish: &Publish,
        of: Installation,
        judge: &Judge,
        registry: &[CensusRelay],
        now_ms: i64,
    ) -> Result<(), bigbrotr_store::Error> {
        let key = self.signer.public_key().0;
        let published = store.own_event_times(&key, i32::from(REPORT.0)).await?;
        let statuses: HashMap<String, RelayStatus> = net
            .coordination
            .relay_statuses()
            .await?
            .into_iter()
            .map(|l| (l.url, l.row))
            .collect();
        let collect_runs = store.collect_runs(system_time(now_ms)).await?;
        let active = active_on(registry);
        // Older rounds and rows than this say nothing in an event of now.
        let from = system_time(now_ms.saturating_sub(nip66::WINDOW_MS));
        let rounds = store.rounds(from, system_time(now_ms)).await?;
        let unknown_rounds: HashSet<u32> = rounds
            .iter()
            // A wrong clock is a fault of this host too: the checks of such a round have wrong times.
            .filter(|r| r.unknown || !may_sign(r.clock_offset_s))
            .map(|r| r.round)
            .collect();
        let due: Vec<Observed<'_>> = registry
            .iter()
            .map(|r| Observed {
                id: r.id,
                host: r.host,
                url: &r.url,
                state: r.state,
                health: r.health,
                last: judge.last(r.id),
                interval: Duration::from_secs(
                    host_interval_s(active.get(&r.host).copied().unwrap_or(1)).into(),
                ),
                socket: statuses.get(r.url.as_str()).map(|s| s.tick.socket),
                collect_runs,
                published_at: published.get(&nip66::report_address(&r.url)).copied(),
                checks: &[],
                unknown_rounds: &unknown_rounds,
                docs: &[],
                certs: &[],
                asn: &[],
                geo: &[],
            })
            .filter(|r| nip66::gives(of, r))
            .collect();
        let editions: Vec<&str> = [&publish.asn, &publish.geo]
            .into_iter()
            .filter_map(|e| e.as_deref())
            .collect();
        for part in due.chunks(PART) {
            let keys: Vec<_> = part.iter().map(|r| (r.id, r.host)).collect();
            let mut facts = store.published_facts(&keys, from, &editions).await?;
            // A clock that was ahead left rows of a time that is still to come.
            facts.checks.retain(|c| c.at_ms <= now_ms);
            let of_edition = |edition: &Option<String>| -> Vec<IpInfoRow> {
                let rows = facts.ip_info.iter();
                let rows = rows.filter(|i| edition.as_ref() == Some(&i.edition));
                rows.cloned().collect()
            };
            let (asn, geo) = (of_edition(&publish.asn), of_edition(&publish.geo));
            for r in part {
                let observed = Observed {
                    checks: &facts.checks,
                    docs: &facts.docs,
                    certs: &facts.certs,
                    asn: &asn,
                    geo: &geo,
                    ..*r
                };
                let Some(report) = nip66::build(publish, of, &observed) else {
                    continue;
                };
                let relays = urls(report.to.iter().copied());
                let addr = nip66::report_address(r.url);
                let life_s = Some(AGE_MAX_S);
                let event = signed(Publication::Nip66, &self.signer, report.event, addr, life_s);
                store.put_own_event(&event, &relays).await?;
            }
        }
        Ok(())
    }
}

/// Removes the expired 30166 events of every key (docs/spec/nip66.md#expiration) and what the ended views of NIP-85 had
/// to say, once it is said (docs/spec/nip85.md#signing), also while nothing is published.
pub(crate) async fn expire(store: &Store, now_ms: i64) {
    let before = now_ms.div_euclid(1_000).saturating_sub(LIFE_S);
    let expired = store.expire_own_events(i32::from(REPORT.0), before);
    if let Err(e) = expired.await {
        tracing::warn!(error = %e, "the expired own events are not removed: the next round removes them");
    }
    let ended = store.forget_ended_views(system_time(now_ms));
    if let Err(e) = ended.await {
        tracing::warn!(error = %e, "the last events of ended views are not removed: the next round removes them");
    }
}

fn urls<'a>(relays: impl Iterator<Item = &'a RelayUrl>) -> Vec<String> {
    relays.map(|url| url.as_str().to_owned()).collect()
}

/// The limits that the NIP-11 document of `url` states, over a `GET` in the turns and the budget of its hosts; `None`
/// with no document.
async fn declared<R: Resolve + Sync>(
    net: &Net<R>,
    clock: &dyn Clock,
    url: &RelayUrl,
) -> Option<Limits> {
    let mut get = Fetch::new(HttpUrl::nip11(url), NIP11, DOCUMENT_MAX);
    loop {
        let to = get.url().relay().clone();
        let turn = net.host_turn(&to, GET_GAP).await;
        let at = system_time(clock.now_ms());
        if validate::budget(net, &to, at).await != Budget::Dial {
            return None;
        }
        let step = Box::pin(get.step(&net.guard, &net.resolver, &net.table));
        match turn.open(step).await?.ok()? {
            Step::Redirect { to, .. } => get = to,
            Step::Done(got) => {
                let (_, body) = document(Ok(got)).ok()?;
                return Some(Limits::of(
                    &nip11::extract(nip11::parse(&body).ok()?).json(),
                ));
            }
        }
    }
}

/// The route of the NIP-85 assertions, which maintain signs, to `relays`: a relay that the file lists now gets every
/// stored one, and one that it lists no more gets none of those that wait. It goes on until PostgreSQL has done it: an
/// assertion that does not change is never signed again, so nothing else brings it to a new relay.
pub async fn ranks(store: &Store, clock: &dyn Clock, relays: &[RelayUrl]) -> Route {
    let (publication, list) = (Publication::Nip85, urls(relays.iter()));
    loop {
        match store.route_own_events(publication, &list).await {
            Ok((0, 0)) => break,
            Ok((new, gone)) => {
                tracing::info!(new, gone, "the assertions go to the relays of the file");
                break;
            }
            Err(e) => {
                tracing::warn!(error = %e, "the assertions are not brought to the relays of the file: no own event goes out");
            }
        }
        clock.until(clock.now_ms().saturating_add(POLL_MS)).await;
    }
    Route {
        publication,
        relays: relays.to_vec(),
    }
}

/// Sends the own events of `routes` until it is dropped (docs/spec/nip66.md#own-events, "Delivery"): the one deliverer
/// of the installation. A relay of two routes has one line, on which the events of the first one go first.
pub async fn deliver<R: Resolve + Sync>(
    net: &Net<R>,
    store: &Store,
    clock: &dyn Clock,
    routes: &[Route],
) {
    let mut lines: Vec<(&RelayUrl, Vec<Publication>)> = Vec::new();
    for route in routes {
        for url in &route.relays {
            match lines.iter_mut().find(|(of, _)| *of == url) {
                Some((_, publications)) => publications.push(route.publication),
                None => lines.push((url, vec![route.publication])),
            }
        }
    }
    let mut runs: Vec<BoxFuture<'_, ()>> = Vec::new();
    for (url, publications) in lines {
        let line = Line {
            net,
            store,
            clock,
            url,
        };
        runs.push(Box::pin(async move { line.run(&publications).await }));
    }
    join_all(runs).await;
    std::future::pending().await
}

/// The delivery to one relay.
struct Line<'a, R> {
    net: &'a Net<R>,
    store: &'a Store,
    clock: &'a dyn Clock,
    url: &'a RelayUrl,
}

/// A wait that grows with each try in vain, by the steps of a send.
#[derive(Clone, Copy)]
struct Rest {
    vain: usize,
    until_ms: i64,
}

impl Rest {
    const NONE: Rest = Rest {
        vain: 0,
        until_ms: i64::MIN,
    };

    fn grow(&mut self, now_ms: i64) {
        self.until_ms = now_ms.saturating_add(step_ms(self.vain));
        self.vain += 1;
    }
}

/// One publication on the line of a relay.
struct Lane {
    publication: Publication,
    rest: Rest,
    /// The answers since the last taken event that refuse one for good.
    refusals: usize,
}

impl Lane {
    fn new(publication: Publication) -> Lane {
        Lane {
            publication,
            rest: Rest::NONE,
            refusals: 0,
        }
    }

    /// Counts `answer`; `taken`: whether the relay has the event, `None` when that is not written.
    fn hears(&mut self, answer: &Answer, taken: Option<bool>) {
        match answer {
            _ if taken == Some(true) => self.refusals = 0,
            Answer::Ok {
                accepted: false,
                message,
            } => {
                let later = matches!(
                    Closed::parse(message),
                    Closed::RateLimited | Closed::AuthRequired
                );
                self.refusals += usize::from(!later);
            }
            _ => {}
        }
    }

    /// Whether the relay refuses the publication (`REFUSALS`).
    fn refused(&self) -> bool {
        self.publication == Publication::Nip85 && self.refusals >= REFUSALS
    }
}

/// Why there is no connection to the relay.
enum Shut {
    /// None was made: the host is paused or its hour is full, until this time.
    Until(i64),
    /// What the relay or the network answered to it.
    Answer(Answer),
}

impl<R: Resolve + Sync> Line<'_, R> {
    /// Sends what is due of `publications`, at once and then every `POLL_MS`, a batch of one of them at a time. A relay
    /// that gives no connection or no `OK`, or that stops the sending, rests by the steps of a send before the next batch
    /// of any, and from the first step again once it takes an event: one that is down costs its host no more than a few
    /// connections an hour. One that answers a batch and takes nothing of it rests for that publication alone, whose new
    /// events wait for the same step.
    ///
    /// A relay that refuses the assertions of NIP-85, one after the other, gets one of them in `REFUSES_MS`.
    async fn run(&self, publications: &[Publication]) {
        let mut open: Option<Opened> = None;
        let mut relay = Rest::NONE;
        let mut each: Vec<Lane> = publications.iter().map(|p| Lane::new(*p)).collect();
        loop {
            let now = self.clock.now_ms();
            let mut batch = None;
            for (i, lane) in each.iter().enumerate() {
                if now >= relay.until_ms.max(lane.rest.until_ms) {
                    let due = self.due(lane, now).await;
                    if !due.is_empty() {
                        batch = Some((i, due));
                        break;
                    }
                }
            }
            let Some((i, due)) = batch else {
                let rests = each.iter().map(|lane| lane.rest.until_ms).min();
                let rests = rests.unwrap_or(i64::MIN).max(relay.until_ms);
                let wait = self.clock.until(rests.max(now.saturating_add(POLL_MS)));
                match &mut open {
                    None => wait.await,
                    Some(line) => tokio::select! {
                        () = wait => {}
                        () = line.ended() => open = None,
                    },
                }
                continue;
            };
            let lane = &mut each[i];
            let line = match open.take() {
                Some(line) => Ok(line),
                None => self.open().await,
            };
            match line {
                Err(Shut::Until(at)) => relay.until_ms = at,
                Err(Shut::Answer(answer)) => {
                    for (send, _) in &due {
                        self.answered(send, &answer).await;
                    }
                    relay.grow(self.clock.now_ms());
                }
                Ok(mut line) => {
                    let (sends, events): (Vec<Send>, Vec<Outgoing>) = due.into_iter().unzip();
                    let (mut answers, mut taken, mut last, mut heard) = (0, 0, None, false);
                    let table = &self.net.table;
                    let mut batch = line.send_all(&events, GAP, self.url, table);
                    while let Some((i, answer)) = batch.next().await {
                        // A send whose answer is not written is still due: it waits as one with no answer.
                        let written = self.answered(&sends[i], &answer).await;
                        answers += usize::from(written.is_some());
                        taken += usize::from(written == Some(true));
                        heard |= matches!(answer, Answer::Ok { .. });
                        lane.hears(&answer, written);
                        last = Some(answer);
                        if lane.refused() {
                            break;
                        }
                    }
                    // A connection that gave no `OK` can be dead with no word of it, and on one that a refusal left in
                    // the middle of a batch the answers of that batch still come.
                    if batch.stays() && heard && !(lane.refused() && answers < sends.len()) {
                        open = Some(line);
                    }
                    let mut slower = false;
                    if let Some(last) = last {
                        self.refused(&last).await;
                        slower = matches!(&last, Answer::Ok { accepted: false, message }
                            if Closed::parse(message) == Closed::RateLimited);
                    }
                    if taken > 0 {
                        (relay.vain, lane.rest.vain) = (0, 0);
                    }
                    let now = self.clock.now_ms();
                    let refused = lane.refused();
                    if slower || !heard || (answers < sends.len() && !refused) {
                        relay.grow(now);
                    } else if taken == 0 {
                        lane.rest.grow(now);
                    }
                    if refused {
                        lane.rest.until_ms = now.saturating_add(REFUSES_MS);
                    }
                }
            }
        }
    }

    /// The next due sends of `lane` with their events as they go out.
    async fn due(&self, lane: &Lane, now_ms: i64) -> Vec<(Send, Outgoing)> {
        let (now, most) = (system_time(now_ms), if lane.refused() { 1 } else { BATCH });
        let due = self
            .store
            .due_sends(now, self.url.as_str(), lane.publication, most);
        match due.await {
            // Each row is an event that this installation signed.
            Ok(due) => due
                .into_iter()
                .filter_map(|s| Outgoing::of(&s.event).ok().map(|event| (s, event)))
                .collect(),
            Err(e) => {
                tracing::warn!(error = %e, "the due sends of the own events are not read: read again at the next tick");
                Vec::new()
            }
        }
    }

    /// A connection in the turn and the budget of the host of the relay, of which it leaves the live sockets their part:
    /// a relay that closes after each batch would take the whole hour. It takes a place of the live sockets, which the
    /// checks do not wait for, as it stays open.
    async fn open(&self) -> Result<Opened, Shut> {
        let net = self.net;
        let turn = net.host_turn(self.url, HOST_GAP).await;
        let now = self.clock.now_ms();
        let late = || Shut::Until(now.saturating_add(LATE_MS));
        // A live dial waits for the next hour with the turn in its hand: the table says before whether it would.
        if net.table.reach(self.url) == Reach::Wait {
            return Err(late());
        }
        let (at, kept) = (system_time(now), (LIVE_PER_RELAY, LIVE_PER_HOST));
        let budget = match validate::room(net, self.url, at, kept).await {
            Budget::Dial => validate::budget(net, self.url, at).await,
            none => none,
        };
        match budget {
            Budget::Dial => {}
            Budget::Paused(until) => return Err(Shut::Until(unix_ms(until))),
            Budget::Late => return Err(late()),
        }
        let opened = publish::open(self.url, Kind::Live, &net.guard, &net.resolver, &net.table);
        match turn.open(opened).await.ok_or_else(late)? {
            Ok(opened) => Ok(opened),
            Err(Answer::Paused(pause)) => Err(Shut::Until(pause.until_ms)),
            Err(answer) => {
                self.refused(&answer).await;
                Err(Shut::Answer(answer))
            }
        }
    }

    /// Tells collect of the pause that a refused answer set in the table of the process.
    async fn refused(&self, answer: &Answer) {
        if matches!(answer, Answer::Refused(..)) {
            let at = system_time(self.clock.now_ms());
            validate::write_pause(self.net, self.url, at).await;
        }
    }

    /// Writes the answer to one try of `send`; whether the relay has the event. `None`: it is not written.
    async fn answered(&self, send: &Send, answer: &Answer) -> Option<bool> {
        let (taken, text) = match answer {
            Answer::Ok { accepted, message } => (
                *accepted || Closed::parse(message) == Closed::Duplicate,
                match message.is_empty() {
                    true => "ok".to_owned(),
                    // A text of PostgreSQL holds no NUL.
                    false => clean(&message.replace(char::is_control, " ")),
                },
            ),
            Answer::Failed(failure) => (false, validate::word(failure.reason)),
            Answer::Refused(refusal, _) => (
                false,
                relay_status::Refusal::from(*refusal).as_str().to_owned(),
            ),
            // Only a connection that is not made is paused (`open`).
            Answer::Paused(_) => return None,
        };
        let now = self.clock.now_ms();
        let outcome = match taken {
            true => Try::Sent(system_time(now)),
            false => Try::Again(system_time(now.saturating_add(step_ms(send.attempts)))),
        };
        let url = self.url.as_str();
        // `false`: a newer event took the address while this one was on its way.
        if let Err(e) = self.store.tried_send(&send.id, url, &text, outcome).await {
            tracing::warn!(error = %e, "the answer to an own event is not written: it goes out again");
            return None;
        }
        Some(taken)
    }
}

/// The wait after a try that has `before` tries before it.
fn step_ms(before: impl TryInto<usize>) -> i64 {
    let step = before.try_into().unwrap_or(usize::MAX);
    STEPS_MS
        .get(step)
        .or(STEPS_MS.last())
        .copied()
        .unwrap_or(LATE_MS)
}
