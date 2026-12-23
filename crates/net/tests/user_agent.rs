//! What a relay sees of the installation (docs/spec/collect.md#user-agent, docs/spec/security.md#outbound). Sources of
//! truth: the header lines of the spec file itself, and the request heads that a replay relay records on its socket.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

// The tests sit in `mod net` so that their names are `net::<name>`, the names of the spec and the issue.
mod net {
    use std::path::Path;
    use std::process::{Command, Output};
    use std::sync::Arc;

    use bigbrotr_core::EventId;
    use bigbrotr_core::url::{RelayUrl, canonical};
    use bigbrotr_net::addr::{Kind, Table, TokioClock};
    use bigbrotr_net::dial::{Guard, dial};
    use bigbrotr_net::fetch::{DOCUMENT_MAX, Fetch, HttpUrl, NIP11, Step};
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_net::validate::{Validation, attempt};
    use bigbrotr_net::{BadContact, USER_AGENT, user_agent};
    use bigbrotr_replay::fixtures;

    use super::common::actor::{config, replay, spawn};
    use super::common::{At, LOOPBACK};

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

    /// The contact of the second `User-Agent` line of the spec.
    const CONTACT: &str = "mailto:ops@example.org";

    /// The start of the line that `user_agent_on_every_request` prints for each request that the relay read:
    /// `user_agent_names_the_build` reads these lines of another build.
    const READ: &str = "the relay read: ";

    /// A spec line with the version of this build in place of its own: a build that names its commit has `+` and the
    /// first 7 digits of it after the version.
    fn this_build(line: &str) -> String {
        let (_, rest) = line.split_once(' ').unwrap();
        let commit = option_env!("BIGBROTR_BUILD_COMMIT")
            .map_or_else(String::new, |c| format!("+{}", &c[..7]));
        format!("bigbrotr/{}{commit} {rest}", env!("CARGO_PKG_VERSION"))
    }

    /// Property: the header is the form of the spec with the version of this build: with no contact the first line
    /// of the spec (the v0.3 form), with `[identity] contact` the second (the v0.5 form), each with its version
    /// replaced. A contact that could end the comment of the header or start another header is refused, so no
    /// setting can make the header other than these two forms.
    #[test]
    fn user_agent_is_fixed() {
        let lines = spec_lines();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0], "bigbrotr/0.3.0 (+https://bigbrotr.com/operators)");
        assert_eq!(
            lines[1],
            format!("bigbrotr/0.5.0 (+https://bigbrotr.com/operators; {CONTACT})")
        );
        assert_eq!(USER_AGENT, this_build(&lines[0]));
        assert_eq!(user_agent(None).unwrap(), USER_AGENT);
        assert_eq!(user_agent(Some(CONTACT)).unwrap(), this_build(&lines[1]));
        assert!(!USER_AGENT.contains("mailto:"));
        for bad in [
            "",
            "mailto:ops@example.org\r\nX-Installation: 7",
            "mailto:a b@example.org",
            "https://example.org/(x",
            "https://example.org/x)",
            "nostr:npub1\\",
            "mailto:é@example.org",
        ] {
            assert_eq!(user_agent(Some(bad)), Err(BadContact), "{bad:?}");
            assert!(Guard::strict().with_contact(bad).is_err(), "{bad:?}");
        }
    }

    /// The headers of a WebSocket upgrade (RFC 6455, section 4.1), the `Accept` of a NIP-11 GET and the
    /// `User-Agent`: any other one could name the installation.
    const ALLOWED: [&str; 7] = [
        "host",
        "connection",
        "upgrade",
        "sec-websocket-version",
        "sec-websocket-key",
        "accept",
        "user-agent",
    ];

    /// The requests of the paths that take a guard: a dial of its own, a validation (the census and `relay add`) and
    /// the NIP-11 GET of the census.
    async fn dial_validate_fetch(relay: &RelayUrl, guard: &Guard, table: &Table) {
        let dialed = dial(relay, guard, &At(LOOPBACK), table, Kind::Other, 1 << 20)
            .await
            .unwrap();
        drop(dialed);
        assert_eq!(
            attempt(relay, guard, &At(LOOPBACK), table).await,
            Validation::Pass
        );
        let get = Fetch::new(HttpUrl::nip11(relay), NIP11, DOCUMENT_MAX);
        let got = get.step(guard, &At(LOOPBACK), table).await.unwrap();
        let Step::Done(doc) = got else {
            panic!("{got:?}");
        };
        assert_eq!(doc.body, br#"{"name":"ua"}"#);
    }

    /// Property: every upgrade and every HTTP request that reaches a relay carries the `User-Agent` and no other
    /// header beyond the request's own: a dial of its own, a validation (the census and `relay add`), the NIP-11 GET,
    /// and the live and the history socket of an actor (collect, `relay check`, `relay sync`). The header is the
    /// first line of the spec, and the second one, with the contact, only from a guard with `[identity] contact`.
    /// Source of truth: the request heads that the replay relay read.
    #[tokio::test(start_paused = true)]
    async fn user_agent_on_every_request() {
        let corpus = fixtures::synthetic(2);
        let net = replay(config(corpus.clone(), 2, Vec::new())).await;
        for i in 0..2 {
            net.set_nip11(i, Some(r#"{"name":"ua"}"#.parse().unwrap()));
        }
        let table = Table::new(Arc::new(TokioClock::default()), &NetMetrics::default());
        let relay = canonical(&format!("ws://replay.test:{}", net.addr(0).port())).unwrap();
        dial_validate_fetch(&relay, &Guard::default(), &table).await;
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

        // A guard with the contact of `[identity]`, on another relay.
        let named = Guard::default().with_contact(CONTACT).unwrap();
        let other = canonical(&format!("ws://replay.test:{}", net.addr(1).port())).unwrap();
        dial_validate_fetch(&other, &named, &table).await;

        let lines = spec_lines();
        let counters = net.counters(0);
        assert_eq!(counters.upgrades.len(), 4, "dial, validate, live, history");
        assert_eq!(counters.http.len(), 5, "the upgrades and the NIP-11 GET");
        let with_contact = net.counters(1).http;
        assert_eq!(with_contact.len(), 3, "dial, validate, the NIP-11 GET");
        for (request, want) in counters
            .http
            .iter()
            .map(|r| (r, this_build(&lines[0])))
            .chain(with_contact.iter().map(|r| (r, this_build(&lines[1]))))
        {
            eprintln!("{READ}{}", request.header("user-agent").unwrap());
            assert_eq!(
                request.header("user-agent"),
                Some(want.as_str()),
                "{request:?}"
            );
            let names: Vec<&str> = request.headers.iter().map(|(n, _)| n.as_str()).collect();
            assert!(
                names.iter().all(|n| ALLOWED.contains(n)),
                "a header beyond the request's own: {names:?}"
            );
            assert_eq!(
                names.iter().filter(|n| **n == "user-agent").count(),
                1,
                "{names:?}"
            );
        }
    }

    /// Builds this test target with `BIGBROTR_BUILD_COMMIT` set to `commit` and runs `tests` of it. The build is in
    /// the target folder of this one and takes its dependencies from there. The debug level of `net`, which nothing
    /// else sets, gives the artefacts of `net` other names, so none of this build is replaced. The runner of a test
    /// sets the variables of its package, which the build script of `ring` watches: with them this build, and then
    /// the next one outside a test, would compile `ring` and the crates above it again, so they go.
    fn build_of(commit: &str, tests: &[&str]) -> Output {
        let mut cargo = Command::new(env!("CARGO"));
        for (name, _) in std::env::vars_os() {
            let of_the_package = |n: &str| {
                n == "OUT_DIR" || n.starts_with("CARGO_PKG_") || n.starts_with("CARGO_MANIFEST_")
            };
            if name.to_str().is_some_and(of_the_package) {
                cargo.env_remove(&name);
            }
        }
        cargo
            .args(["test", "--workspace", "--locked", "--offline"])
            .args(["--test", "user_agent"])
            .args(["--config", "profile.dev.package.bigbrotr-net.debug=0"])
            .arg("--target-dir")
            .arg(Path::new(env!("CARGO_TARGET_TMPDIR")).parent().unwrap())
            .args(["--", "--exact", "--nocapture"])
            .args(tests)
            .env("BIGBROTR_BUILD_COMMIT", commit)
            .output()
            .unwrap()
    }

    /// Property: in a build with `BIGBROTR_BUILD_COMMIT` every upgrade and every HTTP request that a relay reads
    /// names the version and the first 7 digits of the commit, and with a contact the same token before it. A value
    /// that is not a commit as git prints it (cut, too long, in capitals, empty, a version, a line that would start
    /// another header) gives no build. Sources of truth: the commit given here, and the request heads that the replay
    /// relay of the other build read.
    #[test]
    fn user_agent_names_the_build() {
        let commit = "8ecf9941e561488f8b8ace105184317f44249643";
        for bad in [
            &commit[..39],
            &format!("{commit}0"),
            &commit.to_uppercase(),
            "",
            env!("CARGO_PKG_VERSION"),
            &format!("{}\r\nX-Installation: 7", &commit[..21]),
        ] {
            let out = build_of(bad, &[]);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{bad:?} built: {err}");
            assert!(
                err.contains("set it to the 40 hex digits of the commit"),
                "{bad:?} failed for another reason: {err}"
            );
        }

        let out = build_of(
            commit,
            &[
                "net::user_agent_is_fixed",
                "net::user_agent_on_every_request",
            ],
        );
        let (said, err) = (
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        assert!(out.status.success(), "{said}{err}");
        assert!(said.contains("2 passed"), "{said}");
        let token = concat!("bigbrotr/", env!("CARGO_PKG_VERSION"), "+8ecf994");
        let mut want = vec![format!("{token} (+https://bigbrotr.com/operators)"); 5];
        want.extend(vec![
            format!(
                "{token} (+https://bigbrotr.com/operators; {CONTACT})"
            );
            3
        ]);
        let read: Vec<&str> = err.lines().filter_map(|l| l.strip_prefix(READ)).collect();
        assert_eq!(read, want);
    }
}
