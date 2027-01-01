//! What a relay learns of this installation: the program, its version, the page for operators and, when its user gave one,
//! a contact. Source of truth: the request heads that the replay relay read.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;

use bigbrotr_core::Window;
use bigbrotr_core::url::canonical;
use bigbrotr_net::addr::{Kind, Table, TokioClock};
use bigbrotr_net::dial::{Guard, dial};
use bigbrotr_net::fetch::{DOCUMENT_MAX, Fetch, HttpUrl, NIP11};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_net::validate::{Validation, attempt};
use bigbrotr_net::{BadContact, user_agent};
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, synthetic};
use common::actor::{Record, Spawn, config, replay};
use common::{At, LOOPBACK};

const CONTACT: &str = "mailto:ops@example.org";

/// The headers of an upgrade (RFC 6455, 4.1), the `Accept` of a document and the `User-Agent`: any other one could name the
/// installation.
const ALLOWED: [&str; 7] = [
    "host",
    "connection",
    "upgrade",
    "sec-websocket-version",
    "sec-websocket-key",
    "accept",
    "user-agent",
];

/// Every request that reaches a relay names the program and nothing else: a dial, a validation, a document, and both sockets
/// of an actor.
#[tokio::test(start_paused = true)]
async fn every_request() {
    let corpus = synthetic(2);
    for contact in [None, Some(CONTACT)] {
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        net.set_nip11(0, Some(r#"{"name":"ua"}"#.parse().unwrap()));
        let mut guard = Guard::default();
        if let Some(contact) = contact {
            guard = guard.with_contact(contact).unwrap();
        }
        let table = Table::new(Arc::new(TokioClock::default()), &NetMetrics::default());
        let relay = canonical(&format!("ws://replay.test:{}", net.addr(0).port())).unwrap();
        let names = At(LOOPBACK);
        drop(dial(&relay, &guard, &names, &table, Kind::Other, 1 << 20).await);
        let validated = attempt(&relay, &guard, &names, &table).await;
        assert_eq!(validated, Validation::Pass);
        let document = Fetch::new(HttpUrl::nip11(&relay), NIP11, DOCUMENT_MAX);
        document.step(&guard, &names, &table).await.unwrap();
        let mut spawn = Spawn::of(&net, 0);
        spawn.guard = guard;
        let mut run = spawn.start();
        let mut record = Record::default();
        let all = Window {
            t_from: SYNTHETIC_BASE,
            t_to: SYNTHETIC_BASE + 1,
        };
        run.read(record.order(all, false), &mut record).await;

        let version = bigbrotr_net::VERSION;
        assert!(version.starts_with(env!("CARGO_PKG_VERSION")));
        let contact = contact.map_or_else(String::new, |c| format!("; {c}"));
        let want = format!("bigbrotr/{version} (+https://bigbrotr.com/operators{contact})");
        let seen = net.counters(0);
        assert_eq!((seen.upgrades.len(), seen.http.len()), (4, 5));
        for request in seen.http {
            let names: Vec<&str> = request.headers.iter().map(|(n, _)| n.as_str()).collect();
            assert!(names.iter().all(|n| ALLOWED.contains(n)), "{names:?}");
            let agents = request.headers.iter().filter(|(n, _)| n == "user-agent");
            let agents: Vec<&str> = agents.map(|(_, v)| v.as_str()).collect();
            assert_eq!(agents, [want.as_str()]);
        }
    }
}

/// A contact that ends the comment of the header or starts another header is refused.
#[test]
fn a_contact_stays_in_its_place() {
    for bad in [
        "",
        "mailto:ops@example.org\r\nX-Installation: 7",
        "mailto:a b@example.org",
        "https://example.org/(x",
        "https://example.org/x)",
        "nostr:npub1\\",
        "mailto:\u{e9}@example.org",
    ] {
        assert_eq!(user_agent(Some(bad)), Err(BadContact), "{bad:?}");
        assert!(Guard::strict().with_contact(bad).is_err(), "{bad:?}");
    }
}
