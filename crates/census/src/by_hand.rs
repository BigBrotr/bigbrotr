//! Every check of one relay by hand, now, whatever is due (`bigbrotr relay check`, docs/spec/census.md#checks): the
//! checks of a round on one relay, and after a failure the probe of the canary. Nothing is stored: a row counts for the
//! health of a relay only in a round of the census.

use std::net::Ipv6Addr;
use std::time::SystemTime;

use bigbrotr_core::doc::{CheckStatus, Health, RelayState};
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_net::dial::Resolve;
use bigbrotr_store::Store;
use bigbrotr_store::census_reads::CensusRelay;
use bigbrotr_store::chain;
use bigbrotr_store::writer::{CertRow, CheckKind, CheckRow, DocRow, IpInfoRow};
use tokio::sync::Semaphore;

use crate::Error;
use crate::canary::tor::Tor;
use crate::canary::{self, Canary, Probe};
pub use crate::checks::Counts;
use crate::checks::{Checks, GETS, NO_ROW, PARALLEL};
use crate::monitor;

/// The checks in the order in which they are shown.
const SHOWN: [CheckKind; 9] = [
    CheckKind::Open,
    CheckKind::Read,
    CheckKind::Write,
    CheckKind::Nip11,
    CheckKind::Http,
    CheckKind::Dns,
    CheckKind::Ssl,
    CheckKind::Net,
    CheckKind::Geo,
];

/// The relay of one check by hand.
#[derive(Clone, Debug)]
pub struct Named {
    pub url: RelayUrl,
    /// The row that counts the connections; `None`: no relay of the host is known, and nothing counts them.
    pub counts: Option<Counts>,
    /// `[census] write_probe`.
    pub write_probe: bool,
    /// The relays that show whether Tor works, beside those of the registry, when this one is on Tor and says nothing.
    pub seeds: Vec<RelayUrl>,
}

/// What the checks of one relay found.
#[derive(Debug)]
pub struct ByHand {
    /// At least one row of each check, in the order of docs/spec/census.md#checks. A check that did not run is a `skip`.
    pub rows: Vec<CheckRow>,
    /// The rows that those of `rows` name.
    pub docs: Vec<DocRow>,
    pub certs: Vec<CertRow>,
    pub infos: Vec<IpInfoRow>,
    /// What the probe of this host's own network found; `None`: the relay answered over each address family that it was
    /// tried on, which shows the same, and no other relay was asked. After one that failed, a failure of `rows` with no
    /// answer of the relay is none of the relay: it is `unknown`.
    pub canary: Option<Probe>,
    /// What the checks say of Tor; `None` for a relay that is not on Tor, or to which no connection went.
    pub tor: Option<OnTor>,
    /// The answer that refused a request or a connection, with the wait in seconds that it asked for, of a relay whose
    /// host has no row: no pause of the shared budget says it.
    pub refused: Option<(Refusal, Option<u32>)>,
}

/// What the checks of a relay on Tor say of Tor. When it reached no relay, the silence of this one says nothing of it:
/// it is `unknown`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnTor {
    /// Tor reached this relay, or one of the `asked` others.
    Reached { asked: usize },
    /// This relay was silent, and so was each of the `asked` others. 0: none could be asked, so Tor can work.
    Silent { asked: usize },
    /// The proxy of this installation does not answer.
    NoProxy,
}

impl<R: Resolve + Sync> Checks<'_, R> {
    /// Every check of the relay `of` at the time of `clock`. No write probe: it writes an event, once a day. With the
    /// canary off no other relay is asked, and it is not known whose fault a failure is.
    pub async fn by_hand(
        &mut self,
        store: &Store,
        canary: &mut Canary<R>,
        of: &Named,
        clock: &dyn chain::Clock,
    ) -> Result<ByHand, Error> {
        let (id, host) = of.counts.map_or((NO_ROW, 0), |c| (c.relay, c.host));
        // A new relay: each check of it is due, also those that a relay which is down waits for.
        let relay = CensusRelay {
            id,
            url: of.url.clone(),
            host,
            network: of.url.network(),
            state: RelayState::Active,
            health: Health::Unknown,
            state_at: SystemTime::UNIX_EPOCH,
            recheck_at: None,
            refused_since: None,
        };
        let places = [PARALLEL, GETS].map(Semaphore::new);
        let started = clock.now_ms();
        let mut checked = self.every(&relay, clock, &places).await;
        let asks_others = !canary.is_off();
        let probe = match (is_reached(&checked.rows), asks_others) {
            (true, _) => None,
            (false, true) => Some(
                canary
                    .probe(
                        (self.net(), self.installation()),
                        store,
                        clock,
                        started,
                        false,
                    )
                    .await?,
            ),
            (false, false) => Some(Probe::default()),
        };
        let ran = |r: &CheckRow| r.kind == CheckKind::Open && r.status != CheckStatus::Skip;
        let tor = match of.url.network() {
            Network::Tor if checked.rows.iter().any(ran) => {
                let now = (true, clock.now_ms());
                let seeds = asks_others.then_some(&of.seeds[..]);
                let net = (self.net(), self.installation());
                Some(Tor::of(net, store, clock, checked.rows.iter(), seeds, now).await?)
            }
            _ => None,
        };
        let mut docs = Vec::new();
        for found in std::mem::take(&mut checked.documents) {
            let (row, doc) = found.by_hand();
            checked.rows.push(row);
            docs.extend(doc);
        }
        let looked = self.look_all(&checked.rows).await?;
        checked.rows.extend(looked.rows);
        let is_lost = probe.as_ref().is_some_and(|p| !p.passed());
        if is_lost || tor.as_ref().is_some_and(|t| !t.lost.is_empty()) {
            let silent = checked.rows.iter_mut().filter(|r| !is_answer(r));
            silent.for_each(canary::unknown);
        } else if let Some(lost) = probe.as_ref().and_then(Probe::lost) {
            let rows = &mut checked.rows;
            rows.iter_mut().for_each(|r| canary::without(lost, r));
            canary::unreached(rows);
        }
        Ok(ByHand {
            rows: in_order(checked.rows, &relay, started, of.write_probe),
            docs,
            certs: checked.certs,
            infos: looked.infos,
            canary: probe,
            tor: tor.map(|t| match (t.proved, t.lost.is_empty()) {
                (true, _) => OnTor::Reached { asked: t.asked },
                (false, false) => OnTor::Silent { asked: t.asked },
                (false, true) => OnTor::NoProxy,
            }),
            refused: self.net().refused_unseen(),
        })
    }
}

/// Whether the relay answered each `open` among `rows`, and over each address family that it was tried on.
fn is_reached(rows: &[CheckRow]) -> bool {
    let mut opens = rows.iter().filter(|r| r.kind == CheckKind::Open).peekable();
    let is_made = |r: &CheckRow| {
        let mut tried = [r.tcp_v4, r.tcp_v6].into_iter().flatten();
        let answered = r.status == CheckStatus::Ok || is_answer(r);
        answered && tried.all(|t| !canary::is_failure(t))
    };
    opens.peek().is_some() && opens.all(is_made)
}

/// Whether the relay itself gave the result `r`, an HTTP status or an answer to the `REQ`: that is no fault of this host,
/// whatever the canary found.
fn is_answer(r: &CheckRow) -> bool {
    let answered = monitor::answered(r.status, r.reason, r.auth_challenge);
    r.http_status.is_some() || (r.kind == CheckKind::Read && answered)
}

/// `rows` in the order of `SHOWN`, of one check by address, with a `skip` for each check that has none.
fn in_order(
    mut rows: Vec<CheckRow>,
    relay: &CensusRelay,
    at_ms: i64,
    write_probe: bool,
) -> Vec<CheckRow> {
    for kind in SHOWN {
        if rows.iter().any(|r| r.kind == kind) {
            continue;
        }
        let mut row = CheckRow::new(kind, relay.host, relay.id.0, at_ms, CheckStatus::Skip);
        let (reason, text) = match (kind, write_probe) {
            (CheckKind::Write, false) => (Some(CheckReason::Disabled), "write_probe = false"),
            (CheckKind::Write, true) => {
                let once = "the census writes its event once a day, a check by hand writes none";
                (Some(CheckReason::Disabled), once)
            }
            // No check found an address of the host.
            (CheckKind::Net | CheckKind::Geo, _) => (Some(CheckReason::Dependency), ""),
            _ => (None, "it got no new connection to this host"),
        };
        (row.reason, row.reason_text) = (reason, text.to_owned());
        rows.push(row);
    }
    let place = |r: &CheckRow| SHOWN.iter().position(|k| *k == r.kind);
    rows.retain(|r| place(r).is_some());
    rows.sort_by_key(|r| (place(r), r.ip.unwrap_or(Ipv6Addr::UNSPECIFIED)));
    rows
}
