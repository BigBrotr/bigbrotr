//! What this installation itself puts between it and a relay (docs/spec/collect.md#own-fault): what it hides is no fact
//! of the relay. It moves no failure ladder and gives no class, and the relay is asked again once it is over.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bigbrotr_core::url::RelayUrl;

use crate::auth::Identity;
use crate::dial::Guard;
use crate::socks::Route;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnFault {
    /// The Tor proxy is down (`DialError::ProxyUnreachable`).
    Proxy,
    /// The relay asks for a login, and the clock of the host is wrong, so no `AUTH` goes out (`auth::Identity`).
    Clock,
}

/// The faults of this installation at one relay; every clone knows the same.
#[derive(Clone)]
pub(super) struct Own {
    /// `None`: no proxy is on the way to the relay.
    route: Option<Route>,
    identity: Option<Identity>,
    /// The relay refused a read whose `AUTH` the clock kept from going out.
    unsigned: Arc<AtomicBool>,
}

impl Own {
    pub(super) fn new(url: &RelayUrl, guard: &Guard, identity: Option<&Identity>) -> Self {
        Self {
            route: guard.route(url).cloned(),
            identity: identity.cloned(),
            unsigned: Arc::default(),
        }
    }

    /// The relay refuses to be read before the `AUTH` that the clock keeps from going out now.
    pub(super) fn unsigned(&self) {
        self.unsigned.store(true, Ordering::Relaxed);
    }

    pub(super) fn may_sign(&self) -> bool {
        self.identity.as_ref().is_none_or(|i| i.signer().is_some())
    }

    /// The fault that holds now.
    pub(super) fn fault(&self) -> Option<OwnFault> {
        if self.route.as_ref().is_some_and(Route::is_down) {
            return Some(OwnFault::Proxy);
        }
        let clock = !self.may_sign() && self.unsigned.load(Ordering::Relaxed);
        clock.then_some(OwnFault::Clock)
    }

    /// Whether a fault that holds now keeps the relay from being asked. A proxy that is down is tried again from time
    /// to time, by whoever asks a relay then.
    pub(super) fn holds(&self) -> bool {
        match self.fault() {
            Some(OwnFault::Proxy) => self.route.as_ref().is_some_and(Route::waits),
            Some(OwnFault::Clock) => true,
            None => false,
        }
    }

    /// Ends when `fault` is over, or when it is the turn of this relay to try the proxy.
    pub(super) async fn over(&self, fault: OwnFault) {
        match (fault, &self.route, &self.identity) {
            (OwnFault::Proxy, Some(route), _) => route.turn().await,
            (OwnFault::Clock, _, Some(identity)) => identity.signs().await,
            // No such fault without a proxy or a key.
            _ => {}
        }
    }
}
