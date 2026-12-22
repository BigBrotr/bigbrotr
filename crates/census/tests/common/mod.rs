//! What the test binaries of the census share.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use bigbrotr_census::canary::{Canary, POOL};
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::dial::Resolve;
use bigbrotr_replay::{Config, Handle, Rate, Server};

/// The canary relays of a test run, `ws://c0.canary.test` and so on: replay relays that answer while the network of the
/// test is up. A full pool, so each host is asked in every third round only: the census sends at most 2 requests a
/// minute to one host, also on a wall clock whose rounds a test closes in seconds.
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
            relays: POOL,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        })
        .await
        .unwrap();
        let name = |i: usize| format!("c{i}.canary.test");
        Canaries {
            urls: (0..POOL)
                .map(|i| canonical(&format!("ws://{}:{}", name(i), net.addr(i).port())).unwrap())
                .collect(),
            hosts: (0..POOL)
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
        Canary::new(
            &urls,
            &[],
            Box::new(move || Ok(resolver(self.hosts.clone()))),
        )
    }
}
