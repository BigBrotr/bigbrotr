//! What the test binaries of the census share.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use bigbrotr_census::canary::Canary;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::dial::Resolve;
use bigbrotr_replay::{Config, Handle, Rate, Server};

/// The number of the canary relays: 12 rounds that a test closes within a minute of the wall clock ask each of them
/// twice, which is the ceiling of the census for one host.
const RELAYS: usize = 18;

/// The canary relays of a test run, `ws://c0.canary.test` and so on: replay relays that answer while the network of the
/// test is up.
#[derive(Clone)]
pub(crate) struct Canaries {
    #[allow(dead_code, reason = "not every binary cuts them off")]
    pub(crate) net: Arc<Handle>,
    pub(crate) urls: Vec<RelayUrl>,
    pub(crate) hosts: HashMap<String, Vec<IpAddr>>,
}

impl Canaries {
    pub(crate) async fn spawn() -> Canaries {
        let net = Server::spawn(Config {
            corpus: Vec::new(),
            relays: RELAYS,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        })
        .await
        .unwrap();
        let name = |i: usize| format!("c{i}.canary.test");
        Canaries {
            urls: (0..RELAYS)
                .map(|i| canonical(&format!("ws://{}:{}", name(i), net.addr(i).port())).unwrap())
                .collect(),
            hosts: (0..RELAYS)
                .map(|i| (name(i), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]))
                .collect(),
            net: Arc::new(net),
        }
    }

    /// A canary with these relays as `[census] canary`; `resolver` makes a resolver that knows their names. The relays
    /// serve as long as it lives.
    pub(crate) fn canary<R: Resolve + Sync>(
        self,
        resolver: impl Fn(HashMap<String, Vec<IpAddr>>) -> R + Send + Sync + 'static,
    ) -> Canary<R> {
        let urls = self.urls.clone();
        let fresh = move || {
            // The whole of `self`, so the closure holds the server too.
            let canaries = &self;
            Ok(resolver(canaries.hosts.clone()))
        };
        Canary::new(&urls, &[], Box::new(fresh))
    }
}
