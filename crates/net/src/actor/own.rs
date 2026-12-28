//! What this installation itself puts between it and a relay (docs/spec/collect.md#own-fault): what it hides is no fact
//! of the relay. It moves no failure ladder and gives no class, and the relay is asked again once it is over.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bigbrotr_core::url::RelayUrl;

use super::Shared;
use crate::addr::Table;
use crate::auth::Identity;
use crate::way::Way;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnFault {
    /// The Tor proxy is down (`DialError::ProxyUnreachable`).
    Proxy,
    /// The canary of the census says that the network of this host takes no new connection (`Table::path`). The sockets
    /// that are open go on.
    Path,
    /// The relay asks for a login, and the clock of the host is wrong, so no `AUTH` goes out (`auth::Identity`).
    Clock,
}

/// The faults of this installation at one relay; every clone knows the same.
#[derive(Clone)]
pub(super) struct Own {
    /// `None`: no proxy is on the way to the relay.
    proxy: Option<Way>,
    /// `None`: the way to the relay is not that of the new connections of the network.
    path: Option<Way>,
    table: Table,
    url: RelayUrl,
    identity: Option<Identity>,
    /// The relay refused a read whose `AUTH` the clock kept from going out.
    unsigned: Arc<AtomicBool>,
}

impl Own {
    pub(super) fn new<R>(url: &RelayUrl, shared: &Shared<R>) -> Self {
        Self {
            proxy: shared.guard.route(url).map(|route| route.way().clone()),
            path: shared.table.path_to(url),
            table: shared.table.clone(),
            url: url.clone(),
            identity: shared.auth.clone(),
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
        let down = |way: &Option<Way>| way.as_ref().is_some_and(Way::is_down);
        if down(&self.proxy) {
            return Some(OwnFault::Proxy);
        }
        if down(&self.path) && !self.table.has_way(&self.url) {
            return Some(OwnFault::Path);
        }
        let clock = !self.may_sign() && self.unsigned.load(Ordering::Relaxed);
        clock.then_some(OwnFault::Clock)
    }

    /// Whether a fault that holds now keeps the relay from being asked. A proxy that is down is tried again from time
    /// to time, by whoever asks a relay then. A path that takes no new connection keeps nothing from an open socket
    /// (`Table::reach`).
    pub(super) fn holds(&self) -> bool {
        match self.fault() {
            Some(OwnFault::Proxy) => self.proxy.as_ref().is_some_and(Way::waits),
            Some(OwnFault::Clock) => true,
            Some(OwnFault::Path) | None => false,
        }
    }

    /// Ends when `fault` is over, or when it is the turn of this relay to try the way to it.
    pub(super) async fn over(&self, fault: OwnFault) {
        match (fault, &self.proxy, &self.path, &self.identity) {
            (OwnFault::Proxy, Some(way), ..) | (OwnFault::Path, _, Some(way), _) => {
                way.turn().await;
            }
            (OwnFault::Clock, .., Some(identity)) => identity.signs().await,
            // No such fault without a proxy, a path or a key.
            _ => {}
        }
    }
}
