//! How collect reaches the relays: the guard of its dials, the proxy of the Tor relays (docs/spec/collect.md#tor) and
//! the key that answers an AUTH challenge (docs/spec/collect.md#auth), with the offset of the clock that lets it sign.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_core::clock;
use bigbrotr_core::sign::{Signer, may_sign};
use bigbrotr_core::url::{Network, canonical};
use bigbrotr_net::auth::Identity;
use bigbrotr_net::dial::DialError;
use bigbrotr_net::socks::Proxy;
use bigbrotr_store::Store;
use bigbrotr_store::applied::STALE_MS;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};
use bigbrotr_store::pg::{Registered, State as RelayState};
use tokio::sync::watch;

use super::history::Setup;
use super::stages::Tally;
use crate::config::Config;
use crate::date::unix_ms;

/// The proxy answers its greeting within this time, or it reads as down.
pub(crate) const PROXY_WAIT: Duration = Duration::from_secs(5);

/// The clock offset is read again after this time.
const CLOCK_EVERY: Duration = Duration::from_secs(10);

pub(super) struct Reach<'a> {
    pub(super) config: &'a Config,
    /// `None`: `networks` has no `"tor"`.
    pub(super) tor: Option<Proxy>,
    /// `None`: `[collect] auth` is off.
    pub(super) signer: Option<Arc<Signer>>,
}

impl Reach<'_> {
    /// The key and the offset of the clock as the census writes it now; the future keeps the offset, also for `tally`.
    /// `None`: collect answers no challenge.
    pub(super) async fn identity(
        &self,
        pg: &str,
        tally: &Tally,
    ) -> Result<Option<(Identity, impl Future<Output = ()> + Send + 'static)>, bigbrotr_store::Error>
    {
        let Some(signer) = &self.signer else {
            return Ok(None);
        };
        let coordination = Coordination::connect(pg).await?;
        let first = offset_of(&coordination.role_statuses().await?, clock::now());
        let (offset, now) = watch::channel(first);
        let tally = tally.clone();
        tally.clock(first.filter(|s| !may_sign(Some(*s))));
        let keep = async move {
            loop {
                tokio::time::sleep(CLOCK_EVERY).await;
                // A read that fails leaves the last offset.
                if let Ok(rows) = coordination.role_statuses().await {
                    let new = offset_of(&rows, clock::now());
                    tally.clock(new.filter(|s| !may_sign(Some(*s))));
                    offset.send_replace(new);
                }
            }
        };
        Ok(Some((Identity::new(Arc::clone(signer), now), keep)))
    }

    /// Says at the start of the role that the proxy does not answer, with the number of the relays that wait for it.
    /// Each of them dials again by itself.
    pub(super) fn proxy_down(
        &self,
        store: Arc<Store>,
        setup: &Setup,
    ) -> Option<impl Future<Output = ()> + Send + 'static> {
        let proxy = self.tor.clone()?;
        let listed = setup.listed.clone();
        Some(async move {
            if proxy.answers(PROXY_WAIT).await {
                return;
            }
            match store.relays().await {
                Ok(registry) => {
                    let is_listed =
                        |r: &&Registered| listed.as_ref().is_none_or(|l| l.contains(&r.url));
                    let relays = of_tor(registry.iter().filter(is_listed));
                    tracing::warn!("{}", waiting(relays));
                }
                Err(e) => tracing::warn!(error = %e, "{}", DialError::ProxyUnreachable),
            }
        })
    }
}

/// How many of `registry` are active Tor relays.
pub(crate) fn of_tor<'a>(registry: impl Iterator<Item = &'a Registered>) -> usize {
    registry
        .filter(|r| r.state == RelayState::Active)
        .filter_map(|r| canonical(&r.url).ok())
        .filter(|url| url.network() == Network::Tor)
        .count()
}

/// The line of a proxy that does not answer.
pub(crate) fn waiting(relays: usize) -> String {
    let relays = match relays {
        1 => "1 relay".to_owned(),
        n => format!("{n} relays"),
    };
    format!("{}, {relays} waiting", DialError::ProxyUnreachable)
}

/// The offset of the clock of the host, in seconds, as a census that runs says it; `None`: it is not known.
pub(crate) fn offset_of(rows: &[RoleStatus], now: SystemTime) -> Option<i64> {
    let census = rows.iter().find(|r| r.role == Role::Census)?;
    let fresh = unix_ms(now).saturating_sub(unix_ms(census.at)) <= STALE_MS;
    (census.state == State::Running && fresh)
        .then(|| census.fields.get("clock_offset_s")?.as_i64())
        .flatten()
}
