//! The checks of a 6 h cadence (docs/spec/census.md#cadence), beside the `GET`: `http` of a relay, which costs no
//! connection, `dns` of a
//! host, and `ssl` of a port of a host. Each subject has intervals of 6 h at an offset of its own
//! (`Installation::interval`), and the first check of a relay of it in an interval makes its check. So the start of a
//! census checks each subject once, and from then on the checks spread over the 6 h. A `skip` takes the turn of the
//! interval too; an `unknown` one does not, nor an `ssl` that this installation held back (`Periodic::of`), so it comes
//! again with the next check of a relay.
//!
//! An `ssl` check is one connection to the relay: in the turn of the host, `HOST_GAP` after the open before, with the
//! shared budget of the relay that it is made for and a unit of the rest of its host (`part`). A `dns` check is no connection to the relay.

use bigbrotr_core::RelayId;
use bigbrotr_core::url::Network;
use bigbrotr_net::dial::Resolve;
use bigbrotr_net::ssl;
use bigbrotr_store::census_reads::{CensusRelay, Periodic};
use bigbrotr_store::chain;
use bigbrotr_store::writer::{CheckKind, CheckRow};
use tokio::time::Instant;

use super::{Checks, Held, REDIRECT_MS, Shared, left};
use crate::certificates;
use crate::hold::Content;
use crate::monitor::{Check, Subject};
use crate::part::{Share, Use};

/// The interval of the `http`, `dns` and `ssl` checks (start value, docs/spec/census.md#cadence).
pub(super) const PERIOD_MS: i64 = 21_600_000;

/// The checks of a host that a relay of it made in a round.
#[derive(Default)]
pub(super) struct OfHost {
    pub(super) rows: Vec<CheckRow>,
    /// The round holds its `ssl` row, with the certificate.
    is_held: bool,
}

impl OfHost {
    /// Whether a check of the host was made.
    pub(super) fn is_made(&self) -> bool {
        self.is_held || !self.rows.is_empty()
    }
}

impl<R: Resolve + Sync> Checks<'_, R> {
    /// Whether no stored check of `what` took its turn in the interval of `period` that holds `at_ms`.
    pub(super) fn turn(&self, what: Periodic, period: i64, at_ms: i64) -> bool {
        let id = match what {
            Periodic::Open(relay) | Periodic::Http(relay) | Periodic::Nip11(relay) => relay,
            Periodic::Dns(host) | Periodic::Ssl(host, _) => host,
        };
        let interval = |at| self.of.interval(id, period, at);
        let last = self.periodic.get(&what);
        last.is_none_or(|last| interval(*last) < interval(at_ms))
    }

    /// Whether a check of the host of `r` is due at `at_ms`.
    pub(super) fn host_due(&self, r: &CensusRelay, at_ms: i64) -> bool {
        self.turn(Periodic::Dns(r.host), PERIOD_MS, at_ms)
            || self.turn(Periodic::Ssl(r.host, tls_port(r)), PERIOD_MS, at_ms)
    }

    /// The `dns` check of the host of `r` when it is due and not in `made`. An overlay name has no records, and no
    /// address to look up; a host that is an address has no records either.
    pub(super) async fn dns(
        &self,
        r: &CensusRelay,
        clock: &dyn chain::Clock,
        shared: &Shared<'_>,
        made: &mut Vec<Periodic>,
    ) -> OfHost {
        let what = Periodic::Dns(r.host);
        if made.contains(&what) || !self.turn(what, PERIOD_MS, clock.now_ms()) {
            return OfHost::default();
        }
        made.push(what);
        // The round never closes the places.
        let _place = shared.checks.acquire().await;
        let s = of_host(r, clock.now_ms());
        let not_applicable = |kind| Check::NotApplicable(kind).row(s);
        let rows = if r.network != Network::Clearnet {
            [CheckKind::Dns, CheckKind::Net, CheckKind::Geo]
                .map(not_applicable)
                .to_vec()
        } else if r.url.ip().is_some() {
            vec![not_applicable(CheckKind::Dns)]
        } else {
            let asked = Instant::now();
            let records = self
                .net
                .resolver
                .records(&self.net.guard, r.url.host())
                .await;
            let ms = u32::try_from(asked.elapsed().as_millis()).unwrap_or(u32::MAX);
            vec![Check::Dns(records, ms).row(s)]
        };
        OfHost {
            rows,
            is_held: false,
        }
    }

    /// Adds to `host` the `ssl` check of the port of `r`, in the round that ends at `finished`, when it is due and not
    /// in `made`. A check that the budget holds back, or whose turn comes too late, gives no row: the next check of a
    /// relay of the host makes it.
    pub(super) async fn ssl(
        &self,
        r: &CensusRelay,
        clock: &dyn chain::Clock,
        finished: i64,
        shared: &Shared<'_>,
        made: &mut Vec<Periodic>,
        host: &mut OfHost,
    ) {
        let port = tls_port(r);
        let what = Periodic::Ssl(r.host, port);
        let now = clock.now_ms();
        if made.contains(&what) || !self.turn(what, PERIOD_MS, now) {
            return;
        }
        made.push(what);
        if port == 0 {
            let row = Check::NotApplicable(CheckKind::Ssl).row(of_host(r, now));
            host.rows.push(row);
            return;
        }
        let none = |why: &'static str| {
            tracing::debug!(host = r.host, why, "a host has no ssl row in this check");
        };
        let turn = self.net.get_turn(&r.url).await;
        let _place = shared.checks.acquire().await;
        let s = of_host(r, clock.now_ms());
        let end = finished.saturating_add(REDIRECT_MS);
        if s.at_ms >= end {
            return none("its turn came too long after the round");
        }
        let turn = turn.paced_within(left(s.at_ms, end));
        let Some(_unit) = self.net.parts.unit(r.url.host(), Use::Ssl, s.at_ms) else {
            return none("the rest of its host has no room");
        };
        let kept = self.kept(r.url.as_str()) + self.net.for_live_of(r);
        let mut got = None;
        let mut row = match self.net.budget(r, s.at_ms, kept, Share::Unit).await {
            Ok(_) => {
                let net = self.net;
                let shaken = ssl::handshake(&r.url, &net.guard, &net.resolver, &net.table);
                let shaken = match turn.open(Box::pin(shaken)).await {
                    Ok(shaken) => shaken,
                    Err(why) => return none(why),
                };
                let shaken = shaken.map_err(|failed| failed.reason);
                let presented = shaken.as_ref().ok().and_then(|s| s.presented.as_ref());
                let read = presented.map(certificates::read);
                let cert = read
                    .as_ref()
                    .map(|(row, verify)| (row.fingerprint, *verify));
                got = read.map(|(row, _)| row);
                Check::Ssl(shaken, cert).row(s)
            }
            Err(Held::Paused) => Check::Paused(CheckKind::Ssl).row(s),
            Err(Held::Late) => return none("the budget let no connection of it go"),
            Err(Held::Left) => return none("its relay is an alias or blocked now"),
        };
        row.port = port;
        match got {
            Some(cert) => {
                host.is_held = true;
                shared.hold.take(Content::Certificate(row, cert));
            }
            None => host.rows.push(row),
        }
    }
}

/// A check of the host of `r`: it cites no relay.
fn of_host(r: &CensusRelay, at_ms: i64) -> Subject {
    Subject {
        relay: RelayId(0),
        host: r.host,
        at_ms,
    }
}

/// The port whose certificate the `ssl` check of `r` reads; 0, no port, for a relay with no public certificate.
fn tls_port(r: &CensusRelay) -> u16 {
    match r.network == Network::Clearnet && r.url.tls() {
        true => r.url.port(),
        false => 0,
    }
}
