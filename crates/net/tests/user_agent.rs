//! What a relay sees of the installation (docs/spec/collect.md#user-agent, docs/spec/security.md#outbound). Sources of
//! truth: the header lines of the spec file itself, and the request heads that a replay relay records on its socket.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

// The tests sit in `mod net` so that their names are `net::<name>`, the names of the spec and the issue.
mod net {
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Arc;

    use bigbrotr_core::EventId;
    use bigbrotr_core::url::canonical;
    use bigbrotr_net::USER_AGENT;
    use bigbrotr_net::addr::{Kind, Table, TokioClock};
    use bigbrotr_net::dial::{Dns, Guard, Resolve, dial};
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_net::validate::{Validation, attempt};
    use bigbrotr_replay::fixtures;

    use super::common::actor::{config, replay, spawn};

    /// The `User-Agent` lines of docs/spec/collect.md#user-agent.
    fn spec_lines() -> Vec<String> {
        let spec = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/collect.md"),
        )
        .unwrap();
        spec.lines()
            .filter_map(|l| l.strip_prefix("User-Agent: "))
            .map(str::to_owned)
            .collect()
    }

    /// Property: the header is the form of the spec with the version of this build and no contact: the first line
    /// of the spec (the v0.3 form) with its version replaced. The other line is the v0.5 form with a contact, which
    /// differs only by it.
    #[test]
    fn user_agent_is_fixed() {
        let lines = spec_lines();
        assert_eq!(lines.len(), 2, "{lines:?}");
        let (form, rest) = lines[0].split_once(' ').unwrap();
        assert_eq!(form, "bigbrotr/0.3.0");
        assert_eq!(
            USER_AGENT,
            format!("bigbrotr/{} {rest}", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(rest, "(+https://bigbrotr.com/operators)");
        assert!(lines[1].contains("mailto:") && !USER_AGENT.contains("mailto:"));
    }

    struct Loopback;

    impl Resolve for Loopback {
        async fn lookup(&self, _host: &str) -> Result<Vec<IpAddr>, Dns> {
            Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)])
        }
    }

    /// The headers of a WebSocket upgrade (RFC 6455, section 4.1) and the `User-Agent`: any other one could name the
    /// installation.
    const ALLOWED: [&str; 6] = [
        "host",
        "connection",
        "upgrade",
        "sec-websocket-version",
        "sec-websocket-key",
        "user-agent",
    ];

    /// Property: every upgrade that reaches a relay carries `USER_AGENT` and no other header beyond the upgrade's own:
    /// a dial of its own, a validation (the census and `relay add`), and the live and the history socket of an
    /// actor (collect, `relay probe`, `relay sync`). Source of truth: the request heads that the replay relay read.
    #[tokio::test(start_paused = true)]
    async fn user_agent_on_every_request() {
        let corpus = fixtures::synthetic(2);
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let table = Table::new(Arc::new(TokioClock::default()), &NetMetrics::default());
        let relay = canonical(&format!("ws://replay.test:{}", net.addr(0).port())).unwrap();

        let dialed = dial(
            &relay,
            &Guard::default(),
            &Loopback,
            &table,
            Kind::Other,
            1 << 20,
        )
        .await
        .unwrap();
        drop(dialed);
        assert_eq!(
            attempt(&relay, &Guard::default(), &Loopback, &table).await,
            Validation::Pass
        );
        // The actor: its live socket, then a body fetch on its history socket.
        let mut run = spawn(Some((&net, 0)), None);
        run.open().await;
        let ids: Vec<EventId> = corpus.iter().map(|e| e.id).collect();
        run.actor.fetch(ids, bigbrotr_core::SessionId(77));
        loop {
            if let bigbrotr_net::actor::Report::Fetched { .. } = run.next().await {
                break;
            }
        }

        let counters = net.counters(0);
        assert_eq!(counters.upgrades.len(), 4, "dial, validate, live, history");
        assert_eq!(counters.http.len(), counters.upgrades.len());
        for request in &counters.http {
            assert_eq!(
                request.header("user-agent"),
                Some(USER_AGENT),
                "{request:?}"
            );
            let names: Vec<&str> = request.headers.iter().map(|(n, _)| n.as_str()).collect();
            assert!(
                names.iter().all(|n| ALLOWED.contains(n)),
                "a header beyond the upgrade: {names:?}"
            );
            assert_eq!(
                names.iter().filter(|n| **n == "user-agent").count(),
                1,
                "{names:?}"
            );
        }
    }
}
