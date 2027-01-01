//! How collect reaches the relays: the guard of its dials, the proxy of the Tor relays and
//! the key that answers an AUTH challenge, with the offset of the clock that lets it sign.

use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::sign::Signer;
use bigbrotr_core::url::{Network, canonical};
use bigbrotr_net::auth::Identity;
use bigbrotr_net::dial::DialError;
use bigbrotr_net::socks::Proxy;
use bigbrotr_store::Store;
use bigbrotr_store::pg::{Registered, State as RelayState};
use tokio::sync::watch;

use super::actors::Listed;
use super::offset::Offset;
use crate::settings::Settings;

/// The proxy answers its greeting within this time, or it reads as down.
pub(crate) const PROXY_WAIT: Duration = Duration::from_secs(5);

/// The clock offset is read again after this time.
const CLOCK_EVERY: Duration = Duration::from_secs(10);

pub(super) struct Reach<'a> {
    pub(super) config: &'a Settings,
    /// `None`: `networks` has no `"tor"`.
    pub(super) tor: Option<Proxy>,
    /// `None`: `[collect] log_in` is off.
    pub(super) signer: Option<Arc<Signer>>,
}

impl Reach<'_> {
    /// The key with the offset of the clock, which the future keeps; `None`: collect answers no challenge.
    pub(super) fn identity(
        &self,
        offset: Offset,
    ) -> Option<(Identity, impl Future<Output = ()> + Send + 'static)> {
        let signer = self.signer.as_ref()?;
        let (to, now) = watch::channel(offset.seconds());
        let keep = async move {
            loop {
                tokio::time::sleep(CLOCK_EVERY).await;
                to.send_replace(offset.seconds());
            }
        };
        Some((Identity::new(Arc::clone(signer), now), keep))
    }

    /// Says at the start of the role that the proxy does not answer, with the number of the relays that wait for it.
    /// Each of them dials again by itself.
    pub(super) fn proxy_down(
        &self,
        store: Arc<Store>,
        relays: &Listed,
    ) -> Option<impl Future<Output = ()> + Send + 'static> {
        let proxy = self.tor.clone()?;
        let listed = relays.urls.clone();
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
