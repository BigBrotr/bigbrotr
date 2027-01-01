//! The NIP-66 events against docs/spec/nip66.md: rows written here by hand go into the builder, and every event is
//! signed with a key made here, goes through its JSON bytes and is read as a reader of the specification reads it. No
//! engine, no relay, no key of a real identity.
#![allow(clippy::unwrap_used, clippy::panic)]

mod nip66 {
    use std::collections::HashSet;
    use std::net::{IpAddr, Ipv6Addr};
    use std::sync::Arc;
    use std::time::Duration;

    use bigbrotr_census::installation::Installation;
    use bigbrotr_census::nip66::{
        self, AGE_MAX_S, FREQUENCY_S, LIFE_S, Limits, Observed, PROBE_AGE_MAX_S, Publish, Report,
        announced,
    };
    use bigbrotr_core::doc::{CheckStatus, Health, RelayState};
    use bigbrotr_core::relay_state::{CheckReason, Outcome, Round};
    use bigbrotr_core::sign::{Signer, Template};
    use bigbrotr_core::url::{RelayUrl, canonical};
    use bigbrotr_core::{RelayId, parse, verify};
    use bigbrotr_net::addr::{CdnRanges, Table, TokioClock};
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_store::pg::rows::relay_status::Socket;
    use bigbrotr_store::writer::{CertRow, CheckKind, CheckRow, DocRow, IpInfoRow, Verify};
    use serde_json::{Value, json};

    const SPEC: &str = include_str!("../../../docs/spec/nip66.md");
    const OF: Installation = Installation::new(22_886);
    const HOUR: i64 = 3_600;
    /// The slice of a round, in seconds.
    const SLICE: i64 = 300;
    /// `created_at` of the first example.
    const T: i64 = 1_796_825_112;
    /// The `method` of the rows of collect.
    const COLLECT: u8 = 128;

    /// The times of no event.
    const NEVER: [i64; 0] = [];

    type Tags = Vec<Vec<String>>;

    /// The JSON blocks of docs/spec/nip66.md#examples, in their order; the second is a list of tags.
    fn spec_examples() -> Vec<Value> {
        let section = SPEC.split("<a id=\"examples\"></a>").nth(1).unwrap();
        let section = section.split("<a id=").next().unwrap();
        let blocks = section.split("```json\n").skip(1);
        blocks
            .map(|b| b.split("```").next().unwrap().trim())
            .map(|b| match b.starts_with('{') {
                true => serde_json::from_str(b).unwrap(),
                false => serde_json::from_str(&format!("[{b}]")).unwrap(),
            })
            .collect()
    }

    fn tags(tags: &Value) -> Tags {
        serde_json::from_value(tags.clone()).unwrap()
    }

    /// `row` with its time `ms`.
    fn took(row: CheckRow, ms: u32) -> CheckRow {
        CheckRow {
            ms: Some(ms),
            ..row
        }
    }

    /// The tags of `t` with the name `name`, without the name.
    fn named(t: &Template, name: &str) -> Tags {
        let of = t.tags.iter().filter(|t| t[0] == name);
        of.map(|t| t[1..].to_vec()).collect()
    }

    fn row(kind: CheckKind, at_s: i64, status: CheckStatus) -> CheckRow {
        let (host, relay) = match kind {
            CheckKind::Dns | CheckKind::Ssl | CheckKind::Net | CheckKind::Geo => (7, 0),
            _ => (7, 41),
        };
        let mut row = CheckRow::new(kind, host, relay, at_s * 1_000, status);
        (row.method, row.round) = (1, 100);
        row
    }

    fn ok(kind: CheckKind, at_s: i64) -> CheckRow {
        row(kind, at_s, CheckStatus::Ok)
    }

    fn not(kind: CheckKind, at_s: i64, status: CheckStatus, reason: CheckReason) -> CheckRow {
        CheckRow {
            reason: Some(reason),
            ..row(kind, at_s, status)
        }
    }

    fn fail(kind: CheckKind, at_s: i64, reason: CheckReason) -> CheckRow {
        not(kind, at_s, CheckStatus::Fail, reason)
    }

    /// The last round of a relay: a connection at `at_s` that gave `outcome`.
    fn round(at_s: i64, outcome: Outcome) -> Round {
        Round {
            at_ms: at_s * 1_000,
            outcome,
            evidence_ms: at_s * 1_000,
        }
    }

    /// A slice from `from_s` in which only a `live` row answered, 20 s before its end.
    fn live_round(from_s: i64) -> Round {
        Round {
            evidence_ms: (from_s + SLICE - 20) * 1_000,
            ..round(from_s, Outcome::Answered)
        }
    }

    /// What the census holds of the relay 41 on the host 7.
    #[derive(Clone)]
    struct World {
        url: RelayUrl,
        state: RelayState,
        health: Health,
        last: Round,
        interval: Duration,
        socket: Option<Socket>,
        collect_runs: bool,
        published_at: Option<i64>,
        checks: Vec<CheckRow>,
        unknown_rounds: HashSet<u32>,
        docs: Vec<DocRow>,
        certs: Vec<CertRow>,
        asn: Vec<IpInfoRow>,
        geo: Vec<IpInfoRow>,
    }

    impl World {
        /// An `up` relay with one answered check at `at_s`, on a host whose relays are checked every 30 min.
        fn new(url: &str, at_s: i64) -> World {
            World {
                url: canonical(url).unwrap(),
                state: RelayState::Active,
                health: Health::Up,
                last: round(at_s, Outcome::Answered),
                interval: Duration::from_secs(1_800),
                socket: None,
                collect_runs: true,
                published_at: None,
                checks: vec![ok(CheckKind::Open, at_s), ok(CheckKind::Read, at_s)],
                unknown_rounds: HashSet::new(),
                docs: Vec::new(),
                certs: Vec::new(),
                asn: Vec::new(),
                geo: Vec::new(),
            }
        }

        /// The check of the NIP-11 document `body`.
        fn document(&mut self, at_s: i64, body: &str) {
            let sha256 = [u8::try_from(self.docs.len() + 1).unwrap(); 32];
            self.docs.push(DocRow {
                sha256,
                body: body.to_owned(),
                first_at_ms: at_s * 1_000,
                facts: String::new(),
                rule_version: 1,
            });
            self.checks.push(CheckRow {
                doc: Some(sha256),
                ..ok(CheckKind::Nip11, at_s)
            });
        }

        fn build<'a>(&self, p: &'a Publish) -> Option<Report<'a>> {
            let built = nip66::build(
                p,
                OF,
                &Observed {
                    id: RelayId(41),
                    host: 7,
                    url: &self.url,
                    state: self.state,
                    health: self.health,
                    last: Some(self.last),
                    interval: self.interval,
                    socket: self.socket,
                    collect_runs: self.collect_runs,
                    published_at: self.published_at,
                    checks: &self.checks,
                    unknown_rounds: &self.unknown_rounds,
                    docs: &self.docs,
                    certs: &self.certs,
                    asn: &self.asn,
                    geo: &self.geo,
                },
            );
            if let Some(report) = &built {
                read(&report.event);
            }
            built
        }

        /// The event that the relay gives, with the default publication.
        fn event(&self) -> Template {
            self.build(&publish()).unwrap().event
        }
    }

    fn publish() -> Publish {
        Publish {
            ..Publish::default()
        }
    }

    /// `t` as its `EVENT` message, signed.
    fn message(t: &Template) -> String {
        let signer = Signer::from_secret([0x5a; 32]).unwrap();
        let event = signer.sign(t.clone(), [7; 32]);
        let json = String::from_utf8(event.to_json()).unwrap();
        assert_eq!(parse(json.as_bytes()).unwrap().event, event);
        verify::stored(&event).unwrap();
        format!(r#"["EVENT",{json}]"#)
    }

    /// Reads a 30166 by the rules of docs/spec/nip66.md that hold for every one: a canonical `d` that is not secret, the
    /// form of each `c` tag, no value without its `c … ok`, no value older than 28,800 s (of the write probe 90,000 s), no
    /// `expiration` tag.
    fn read(t: &Template) {
        message(t);
        assert_eq!(t.kind.0, 30_166);
        assert!(named(t, "expiration").is_empty());
        let [d] = &named(t, "d")[..] else {
            panic!("one d tag")
        };
        let url = canonical(&d[0]).unwrap();
        let root = if url.path().is_empty() { "/" } else { "" };
        assert_eq!(d[0], format!("{}{root}", url.as_str()));
        assert!(!url.secret_path());
        assert_eq!(named(t, "n"), [[url.network().as_str()]]);
        let created_at = i64::try_from(t.created_at).unwrap();
        let mut told = HashSet::new();
        let mut passed = HashSet::new();
        for c in named(t, "c") {
            assert!(told.insert(c[0].clone()), "two tags of one check: {c:?}");
            let time = c.get(2).map_or("", String::as_str);
            let max = match &*c[0] {
                "write" | "stored" | "retained" => 90_000,
                _ => 28_800,
            };
            assert!(
                time.is_empty() || time.parse::<i64>().unwrap() >= created_at - max,
                "{c:?}"
            );
            match &*c[1] {
                "ok" => {
                    assert!(c.len() <= 3 || c[3..] == ["after-auth"], "{c:?}");
                    passed.insert(c[0].clone());
                }
                "fail" => assert!(!c[3].is_empty() && c[0] != "open", "{c:?}"),
                other => panic!("{other}"),
            }
        }
        for tag in &t.tags {
            assert!(tag.iter().all(|v| !v.contains(char::is_control)), "{tag:?}");
            let of = match (&*tag[0], tag.last().map_or("", String::as_str)) {
                ("rtt-open", _) => "open",
                ("rtt-read", _) => "read",
                ("rtt-write", _) => "write",
                ("R", _) => {
                    let keys = ["auth", "payment", "writes", "pow"];
                    assert!(keys.contains(&tag[1].trim_start_matches('!')), "{tag:?}");
                    assert!(tag.len() == 2 || tag[1] == "pow", "{tag:?}");
                    let measured = told.contains("read") || told.contains("write");
                    assert!(
                        measured || passed.contains("nip11"),
                        "{tag:?} with no source"
                    );
                    continue;
                }
                ("N" | "s" | "t" | "W", _) | (_, "ISO-639-1") => "nip11",
                ("g", _) | (_, "ISO-3166-1") => "geo",
                ("net-ip" | "net-prefix" | "net-asn-org" | "net-cdn", _) | (_, "IANA-asn") => "net",
                ("ssl-expires" | "ssl-issuer" | "ssl-protocol" | "ssl-fingerprint", _) => "ssl",
                ("dns-a" | "dns-aaaa" | "dns-cname", _) => "dns",
                ("http-server", _) => "http",
                ("write-age", _) => "retained",
                ("read-empty", _) => "read",
                ("d" | "n" | "c", _) => continue,
                (name, _) => panic!("{name}"),
            };
            assert!(passed.contains(of), "{tag:?} without c {of} ok");
        }
        if !t.content.is_empty() {
            assert!(passed.contains("nip11") && t.content.len() <= 16_384);
            assert!(
                serde_json::from_str::<Value>(&t.content)
                    .unwrap()
                    .is_object()
            );
        }
    }

    fn mapped(ip: &str) -> Ipv6Addr {
        match ip.parse().unwrap() {
            IpAddr::V4(v4) => v4.to_ipv6_mapped(),
            IpAddr::V6(v6) => v6,
        }
    }

    fn info(ip: &str) -> IpInfoRow {
        IpInfoRow {
            ip: mapped(ip),
            edition: "test".to_owned(),
            asn: None,
            as_org: String::new(),
            prefix: String::new(),
            country: None,
            lat: None,
            lon: None,
            accuracy_km: None,
            cdn: String::new(),
        }
    }

    /// The relay of examples 1 and 2, with the document of `content`.
    fn healthy(content: &str) -> World {
        const HOST: i64 = 1_796_817_641;
        const IP: &str = "203.0.113.45";
        let mut w = World::new("wss://relay.example.com", T);
        (w.checks[0].ip, w.checks[0].ms) = (Some(mapped(IP)), Some(187));
        (w.checks[1].events, w.checks[1].ms) = (Some(1), Some(243));
        w.checks.push(CheckRow {
            ms: Some(198),
            ..ok(CheckKind::Write, 1_796_821_400)
        });
        w.checks.push(ok(CheckKind::Stored, 1_796_821_401));
        w.checks.push(CheckRow {
            probe_age_s: Some(86_390),
            ..ok(CheckKind::Retained, 1_796_821_399)
        });
        w.document(1_796_824_803, content);
        w.checks.push(CheckRow {
            http_status: Some(101),
            server: Some("nginx/1.26.2".to_owned()),
            ..ok(CheckKind::Http, HOST)
        });
        let fingerprint = "970c1d531fbabe5b148fdf0a55ad2736b8e6847dd92f4e64ab0475ee0ffc7771";
        let mut cert = [0; 32];
        for (byte, hex) in cert.iter_mut().zip(fingerprint.as_bytes().chunks(2)) {
            *byte = u8::from_str_radix(std::str::from_utf8(hex).unwrap(), 16).unwrap();
        }
        w.checks.push(CheckRow {
            port: 443,
            cert: Some(cert),
            verify: Some(Verify::Ok),
            tls_version: Some("TLSv1.3".to_owned()),
            ..ok(CheckKind::Ssl, HOST)
        });
        w.certs.push(CertRow {
            fingerprint: cert,
            der: Vec::new(),
            subject_cn: "relay.example.com".to_owned(),
            san: Vec::new(),
            issuer_org: "Let's Encrypt".to_owned(),
            issuer_cn: "R11".to_owned(),
            not_before: 1_793_404_800,
            not_after: 1_801_180_799,
            key_type: "ec-256".to_owned(),
        });
        w.checks.push(CheckRow {
            a: vec![IP.parse().unwrap()],
            cname: Some(String::new()),
            ..ok(CheckKind::Dns, HOST)
        });
        w.asn.push(IpInfoRow {
            asn: Some(24_940),
            as_org: "Hetzner Online GmbH".to_owned(),
            prefix: "203.0.113.0/24".to_owned(),
            ..info(IP)
        });
        // A place in the cell `u0yj`: 8.4 to 8.8 E, 50.1 to 50.3 N.
        w.geo.push(IpInfoRow {
            country: Some(*b"DE"),
            lat: Some(50.2),
            lon: Some(8.6),
            accuracy_km: Some(20),
            ..info(IP)
        });
        w
    }

    fn content(example: &Value) -> String {
        example["content"].as_str().unwrap().to_owned()
    }

    // Property: the rows of the five examples give their events: every tag in its place and the content byte for byte;
    // with `vantage = ""` the 10166 has no `g`. Source of truth: the JSON of docs/spec/nip66.md#examples, read from the
    // file.
    #[test]
    fn examples() {
        let [first, extended, third, tor, monitor] = &spec_examples()[..] else {
            panic!("five examples")
        };
        let same = |event: &Template, example: &Value, want: Tags| {
            assert_eq!(json!(event.created_at), example["created_at"]);
            assert_eq!(json!(event.kind.0), example["kind"]);
            assert_eq!(event.content, content(example));
            assert_eq!(event.tags, want);
        };

        let w = healthy(&content(first));
        same(&w.event(), first, tags(&first["tags"]));
        let p = Publish {
            extended: true,
            ..publish()
        };
        let both = [tags(&first["tags"]), tags(extended)].concat();
        same(&w.build(&p).unwrap().event, first, both);

        let mut w = World::new("wss://private.example.org", 1_796_825_400);
        w.checks[0].ms = Some(412);
        w.checks[1] = CheckRow {
            auth_challenge: true,
            ..fail(CheckKind::Read, 1_796_825_400, CheckReason::AuthRequired)
        };
        w.checks.push(CheckRow {
            ms: Some(455),
            reason: Some(CheckReason::AfterAuth),
            ..ok(CheckKind::Write, 1_796_824_990)
        });
        w.checks.push(ok(CheckKind::Stored, 1_796_824_990));
        w.checks.push(CheckRow {
            http_status: Some(404),
            ..fail(CheckKind::Nip11, 1_796_824_700, CheckReason::Http)
        });
        w.checks.push(CheckRow {
            port: 443,
            verify: Some(Verify::Expired),
            ..fail(CheckKind::Ssl, 1_796_818_000, CheckReason::Tls)
        });
        w.checks.push(ok(CheckKind::Http, 1_796_818_000));
        same(&w.event(), third, tags(&third["tags"]));

        let onion = tor["tags"][0][1].as_str().unwrap();
        let mut w = World::new(onion, 1_796_826_000);
        (w.checks[0].ms, w.checks[1].ms) = (Some(2_140), Some(1_310));
        w.document(1_796_825_100, &content(tor));
        w.checks.push(ok(CheckKind::Http, 1_796_822_000));
        for kind in [
            CheckKind::Dns,
            CheckKind::Ssl,
            CheckKind::Net,
            CheckKind::Geo,
        ] {
            let skip = not(
                kind,
                1_796_822_000,
                CheckStatus::Skip,
                CheckReason::NotApplicable,
            );
            w.checks.push(skip);
        }
        same(&w.event(), tor, tags(&tor["tags"]));

        let p = Publish {
            extended: true,
            write_probe: true,
            asn: Some("DBIP-ASN-Lite 2026-12-01".to_owned()),
            geo: Some("DBIP-Country-Lite 2026-12-01".to_owned()),
            vantage: Some("u0".to_owned()),
            ..publish()
        };
        let at = monitor["created_at"].as_u64().unwrap();
        let event = p.announcement(at);
        message(&event);
        same(&event, monitor, tags(&monitor["tags"]));
        let off = Publish { vantage: None, ..p };
        assert_eq!(named(&off.announcement(at), "g"), Tags::new());
    }

    /// The `R` tags of the event of `w`, joined: `!auth pow 16`.
    fn required(w: &World) -> String {
        named(&w.event(), "R").concat().join(" ")
    }

    // Property: each `R` value follows the derivation table, the measured answer before the one of NIP-11: a refusal of
    // the write says nothing of `auth` and `writes`, a write after AUTH says nothing of them either, `!auth` needs an
    // anonymous read with no challenge and the word of the write side, and `pow` carries the bits that the relay asks
    // for. A write that is `skip`, too old or in an unknown round is no measurement. What a document does not state
    // gives no value; a difficulty that is absent from a `limitation` is none, and one of a wrong type says nothing.
    // Source of truth: the table of docs/spec/nip66.md#layer-1 ("`R` derivation"), applied by hand.
    #[test]
    fn r_table() {
        use CheckReason::{
            AfterAuth, AuthRequired, Blocked, PaymentRequired, Pow, RateLimited, Restricted,
        };
        let open =
            json!({"auth_required": false, "payment_required": false, "restricted_writes": false});
        let closed = json!({"auth_required": true, "payment_required": true, "restricted_writes": true,
            "min_pow_difficulty": 20});
        let write = |reason: Option<CheckReason>, text: &str| {
            let row = match reason {
                None => ok(CheckKind::Write, T - 60),
                Some(AfterAuth) => CheckRow {
                    reason,
                    ..ok(CheckKind::Write, T - 60)
                },
                Some(reason) => fail(CheckKind::Write, T - 60, reason),
            };
            Some(CheckRow {
                reason_text: text.to_owned(),
                ..row
            })
        };
        let of = |write: Option<CheckRow>, limitation: Option<&Value>| {
            let mut w = World::new("wss://relay.example.com", T);
            w.checks.extend(write);
            if let Some(l) = limitation {
                w.document(T - 60, &json!({"limitation": l}).to_string());
            }
            w
        };
        for (row, limitation, want) in [
            (None, None, ""),
            (None, Some(&open), "!auth !payment !writes !pow"),
            (None, Some(&closed), "payment writes pow 20"),
            (None, Some(&json!({})), "!pow"),
            (None, Some(&json!({"min_pow_difficulty": "20"})), ""),
            (None, Some(&json!({"min_pow_difficulty": 0})), "!pow"),
            (None, Some(&json!({"min_pow_difficulty": 256})), "pow 256"),
            (None, Some(&json!({"min_pow_difficulty": 257})), "pow"),
            // The write was taken: what the relay states does not count.
            (write(None, ""), None, "!auth !payment !writes !pow"),
            (
                write(None, ""),
                Some(&closed),
                "!auth !payment !writes !pow",
            ),
            (write(Some(AfterAuth), ""), None, "!payment !pow"),
            (
                write(Some(AfterAuth), ""),
                Some(&closed),
                "!payment writes !pow",
            ),
            // The write was refused.
            (write(Some(AuthRequired), "auth-required: x"), None, ""),
            (
                write(Some(AuthRequired), ""),
                Some(&closed),
                "payment writes pow 20",
            ),
            (write(Some(Restricted), ""), None, ""),
            (
                write(Some(Blocked), ""),
                Some(&open),
                "!auth !payment !writes !pow",
            ),
            (write(Some(RateLimited), ""), None, ""),
            (write(Some(PaymentRequired), ""), None, "payment"),
            (
                write(Some(PaymentRequired), ""),
                Some(&open),
                "!auth payment !writes !pow",
            ),
            (write(Some(Pow), "pow: 28 bits needed. (3)"), None, "pow 28"),
            (
                write(Some(Pow), "pow: difficulty 25 is less than 30"),
                None,
                "pow 30",
            ),
            (
                write(Some(Pow), "pow: x (min_pow_difficulty 16)"),
                None,
                "pow 16",
            ),
            (write(Some(Pow), "pow: at 1796825112 too low"), None, "pow"),
            (
                write(Some(Pow), ""),
                Some(&open),
                "!auth !payment !writes pow",
            ),
        ] {
            let w = of(row.clone(), limitation);
            assert_eq!(required(&w), want, "{row:?} {limitation:?}");
            // The `c` tag of a refused write has the bits too (layer 2, position 5), and no other reason has a detail.
            if let Some(reason) = row.as_ref().filter(|c| c.status == CheckStatus::Fail) {
                let checks = named(&w.event(), "c");
                let c = checks.iter().find(|t| t[0] == "write").unwrap();
                let bits = want
                    .rsplit_once("pow ")
                    .filter(|_| reason.reason == Some(Pow));
                assert_eq!(c.get(4).map(String::as_str), bits.map(|b| b.1), "{row:?}");
            }
        }

        // The read: a challenge, or an answer that needs AUTH.
        let mut w = of(write(None, ""), Some(&open));
        w.checks[1].auth_challenge = true;
        assert_eq!(required(&w), "!payment !writes !pow");
        w.checks[1] = fail(CheckKind::Read, T, AuthRequired);
        assert_eq!(required(&w), "auth !payment !writes !pow");

        // A write that is no measurement, and a document that is no answer.
        let mut w = of(write(Some(Pow), "pow: 28"), Some(&open));
        let nip11 = "!auth !payment !writes !pow";
        let last = w
            .checks
            .iter()
            .position(|c| c.kind == CheckKind::Write)
            .unwrap();
        w.checks[last].at_ms = (T - PROBE_AGE_MAX_S) * 1_000;
        assert_eq!(required(&w), "!auth !payment !writes pow 28");
        w.checks[last].at_ms -= 1;
        assert_eq!(required(&w), nip11);
        w.checks[last].at_ms = (T - 60) * 1_000;
        w.checks[last].status = CheckStatus::Skip;
        assert_eq!(required(&w), nip11);
        w.checks[last].status = CheckStatus::Fail;
        w.checks[last].round = 99;
        w.unknown_rounds.insert(99);
        assert_eq!(required(&w), nip11);
        w.docs[0].body = "{".to_owned();
        assert_eq!(required(&w), "");
    }

    // Property: `rtt-open` and `rtt-read` are the medians, of the nearest rank, of the `ok` census checks of the 24 h
    // before the event, the `open` without its DNS time: no row of collect, no failed one, none of an unknown round,
    // none as old as the window. Each is left out with its `c` tag: the newest `open` 9 h old or failed in an event of a
    // `live` row, or the newest `read` refused, though the window holds `ok` checks. The 10166 has the vantage that the
    // publication gives, and none without one. Source of truth: docs/spec/nip66.md#layer-1, #rules (G4), #announcement;
    // the medians are counted by hand from the times written here.
    #[test]
    fn rtt_median_vantage() {
        const HALF: i64 = HOUR / 2;
        let mut w = World::new("wss://relay.example.com", T);
        w.checks.clear();
        // 48 checks, the newest at `T`, of 101 to 148 ms and 201 to 248 ms in another order than their times: the 24th.
        for k in 0..48_u32 {
            let nth = (k * 7) % 48 + 1;
            let at = T - i64::from(k) * HALF;
            let phases = CheckRow {
                dns_ms: Some(5_000),
                tcp_ms: Some(40),
                tls_ms: Some(50),
                ..ok(CheckKind::Open, at)
            };
            w.checks.push(took(phases, 100 + nth));
            w.checks.push(took(ok(CheckKind::Read, at), 200 + nth));
        }
        let rtt = |w: &World| {
            let event = w.event();
            let of = |name| named(&event, name).concat().join(" ");
            (of("rtt-open"), of("rtt-read"))
        };
        let pair = |open: &str, read: &str| (open.to_owned(), read.to_owned());
        assert_eq!(rtt(&w), pair("124", "224"));

        // What does not count: enough of each to move the median.
        let mut noisy = w.clone();
        for k in 0..60 {
            let at = T - 60 - k;
            let collect = CheckRow {
                method: COLLECT,
                ..ok(CheckKind::Open, at)
            };
            noisy.checks.push(took(collect, 9_000));
            let failed = fail(CheckKind::Read, at, CheckReason::Timeout);
            noisy.checks.push(took(failed, 9_000));
            noisy
                .checks
                .push(took(ok(CheckKind::Open, T - 86_400 - k), 9_000));
            let unknown = CheckRow {
                round: 99,
                ..ok(CheckKind::Read, at)
            };
            noisy.checks.push(took(unknown, 9_000));
        }
        noisy.unknown_rounds.insert(99);
        assert_eq!(rtt(&noisy), pair("124", "224"));
        // One second later is in the window: of 49 the 25th.
        let mut more = w.clone();
        let first = T - 86_400 + 1;
        more.checks.push(took(ok(CheckKind::Open, first), 9_000));
        assert_eq!(rtt(&more), pair("125", "224"));

        // An event of a `live` row 9 h after the newest check, and one after a failed `open`.
        let mut live = w.clone();
        live.socket = Some(Socket::Connected);
        live.last = live_round(T + 9 * HOUR);
        assert_eq!(rtt(&live), pair("", ""));
        // The window moves with the event: the two oldest checks, the 35th and the 42nd by size, are out of it.
        live.last = live_round(T + HOUR);
        assert_eq!(rtt(&live), pair("123", "223"));
        live.checks
            .push(fail(CheckKind::Open, T + 60, CheckReason::Timeout));
        assert_eq!(rtt(&live), pair("", ""));

        // A newer check whose `read` was refused.
        let mut refused = w.clone();
        refused.last = live_round(T + HOUR);
        refused.checks.push(took(ok(CheckKind::Open, T + 60), 130));
        let limited = fail(CheckKind::Read, T + 60, CheckReason::RateLimited);
        refused.checks.push(limited);
        assert_eq!(rtt(&refused).1, "");
        assert_ne!(rtt(&refused).0, "");

        for vantage in [Some("u0"), None] {
            let p = Publish {
                vantage: vantage.map(str::to_owned),
                ..publish()
            };
            let g = named(&p.announcement(T.cast_unsigned()), "g").concat();
            assert_eq!(g, Vec::from_iter(vantage));
        }
    }

    // Property: a relay on an address of the CDN ranges, with both databases: no `g` and no country label, as the place
    // is that of the edge, while `net` and `geo` stay `ok` and the AS number stays; with `extended = true` `net-cdn`
    // names the provider. The address beside the range has its place and no `net-cdn`. Source of truth:
    // docs/spec/nip66.md#layer-1 (`g`), #extended (`net-cdn`, the country label), docs/spec/census.md#geo; the ranges
    // file is written here and read by the table of the dialer, which names the provider of the rows.
    #[test]
    fn cdn_no_location() {
        let ranges = CdnRanges::parse("203.0.113.45/32 testcdn https://cdn.example/ranges\n");
        let clock = Arc::new(TokioClock::default());
        let table = Table::with_cdn(clock, &NetMetrics::default(), ranges.unwrap());
        let extended = Publish {
            extended: true,
            ..publish()
        };
        let mut w = healthy(&content(&spec_examples()[0]));
        for ip in ["203.0.113.45", "203.0.113.46"] {
            let provider = table.cdn(ip.parse().unwrap()).unwrap_or_default();
            for row in w.asn.iter_mut().chain(&mut w.geo) {
                (row.ip, row.cdn) = (mapped(ip), provider.to_owned());
            }
            for row in &mut w.checks {
                row.ip = row.ip.map(|_| mapped(ip));
                if row.kind == CheckKind::Dns {
                    row.a = vec![ip.parse().unwrap()];
                }
            }
            let edge = ip == "203.0.113.45";
            assert_eq!(provider, if edge { "testcdn" } else { "" });
            for p in [publish(), extended.clone()] {
                let event = w.build(&p).unwrap().event;
                let checks = named(&event, "c").concat();
                assert!(checks.contains(&"net".to_owned()) && checks.contains(&"geo".to_owned()));
                assert_eq!(named(&event, "g").is_empty(), edge, "{ip}");
                let countries = named(&event, "l")
                    .into_iter()
                    .filter(|l| l[1] == "ISO-3166-1");
                assert_eq!(countries.count(), usize::from(p.extended && !edge), "{ip}");
                let cdn = named(&event, "net-cdn").concat();
                let want = if p.extended && edge {
                    vec!["testcdn"]
                } else {
                    vec![]
                };
                assert_eq!(cdn, want, "{ip}");
                let asn = named(&event, "l").into_iter().any(|l| l[0] == "24940");
                assert_eq!(asn, p.extended);
            }
        }
    }

    // Property: an event whose evidence is a check of the census has the time of that check, and its `c open` and
    // `c read` carry none; it rests on the second of the check, not on its ms. Source of truth: docs/spec/nip66.md#rules
    // (G1, "Times in BigBrotr").
    #[test]
    fn from_census_check() {
        let mut w = World::new("wss://relay.example.com/inbox", T);
        for row in &mut w.checks {
            row.at_ms += 999;
        }
        (w.last.at_ms, w.last.evidence_ms) = (T * 1_000 + 999, T * 1_000 + 999);
        let event = w.event();
        assert_eq!(event.created_at, T.cast_unsigned());
        assert_eq!(named(&event, "c"), [["open", "ok"], ["read", "ok"]]);
        assert_eq!(named(&event, "d"), [["wss://relay.example.com/inbox"]]);

        // A connection of collect that answered after the check: its time, and the times of the check.
        w.last = round(T + 600, Outcome::Answered);
        let event = w.event();
        assert_eq!(event.created_at, (T + 600).cast_unsigned());
        let t = T.to_string();
        assert_eq!(named(&event, "c"), [["open", "ok", &t], ["read", "ok", &t]]);
    }

    /// The times of the events of `w` over `rounds`, each with its checks in the world, as the census publishes them.
    fn published(w: &World, rounds: impl IntoIterator<Item = Round>) -> Vec<i64> {
        let mut w = w.clone();
        let mut out = Vec::new();
        for last in rounds {
            w.last = last;
            if let Some(report) = w.build(&publish()) {
                let at = i64::try_from(report.event.created_at).unwrap();
                w.published_at = Some(at);
                out.push(at);
            }
        }
        out
    }

    // Property: on a clock that goes on by 30 min, a relay that is `up` gives one event an hour, at the first answered
    // round after its point in the hour, for a day; an hour with no answered round gives none, and the next round that
    // answers gives one event, not two. A relay that is not `up`, not `active` or whose URL is secret gives none. Source
    // of truth: docs/spec/nip66.md#cadence; the point is `hash(installation value, relay id) mod 3,600 s`, from the
    // offset that docs/spec/census.md#pace, rule 1, gives.
    #[test]
    fn cadence() {
        let w = World::new("wss://relay.example.com", T);
        let point = OF.offset(RelayId(41), FREQUENCY_S);
        let midnight = T.div_euclid(86_400) * 86_400;
        // Two checks an hour, 10 and 40 min after the point.
        let check = |k: i64| midnight + point + 600 + k * 1_800;
        let answered = |k| round(check(k), Outcome::Answered);
        let hourly: Vec<i64> = (0..24).map(|h| check(2 * h)).collect();
        assert_eq!(published(&w, (0..48).map(answered)), hourly);
        // The checks of the hours 5 and 6 and the first one of the hour 7 get no answer.
        let failing = (0..48).map(|k| match k {
            10..=14 => round(check(k), Outcome::Failed),
            _ => answered(k),
        });
        let mut late = hourly.clone();
        late.splice(5..8, [check(15)]);
        assert_eq!(published(&w, failing), late);
        // A round that starts with its point is after it; one 1 s before belongs to the hour before.
        let edge = [-HOUR + 600, -1, 0].map(|s| round(midnight + point + s, Outcome::Answered));
        assert_eq!(
            published(&w, edge),
            [midnight + point - HOUR + 600, midnight + point]
        );

        let none = |w: &World| assert_eq!(published(w, (0..48).map(answered)), NEVER);
        for health in [Health::Down, Health::Unknown] {
            none(&World {
                health,
                ..w.clone()
            });
        }
        for state in [RelayState::Dormant, RelayState::Alias, RelayState::Excluded] {
            none(&World { state, ..w.clone() });
        }
        let secret = "wss://relay.example.com/0123456789abcdef0123456789abcdef0123456789abcdef";
        let secret = World::new(secret, T);
        assert!(secret.url.secret_path());
        none(&secret);
    }

    // Property: an event that rests on a `live` row has the time of its last delivery, and `c open` and `c read` the
    // time of their check. A relay that is checked every 4 h gives one event an hour while collect holds a live socket
    // to it, and none when collect is stopped, nor in `revisit`, from the `live` row of a walk or from its next check;
    // one that is checked every 2 h gives them in `revisit` too, and one checked 1 s less often does not. Source of
    // truth: docs/spec/nip66.md#rules (G1), #cadence.
    #[test]
    fn from_live_row() {
        let mut w = World::new("wss://relay.example.com", T);
        w.interval = Duration::from_secs(4 * 3_600);
        w.socket = Some(Socket::Connected);
        w.last = live_round(T + HOUR);
        let event = w.event();
        assert_eq!(event.created_at, (T + HOUR + 280).cast_unsigned());
        let t = T.to_string();
        assert_eq!(named(&event, "c"), [["open", "ok", &t], ["read", "ok", &t]]);

        let slices = || (0..72).map(|k| live_round(T + k * SLICE));
        let times = published(&w, slices());
        assert!((6..=7).contains(&times.len()), "{times:?}");
        // Slices of 5 min: two events are an hour and at most a slice apart, but the first, which has none before it.
        let apart = times.windows(2).skip(1).map(|t| t[1] - t[0]);
        assert!(
            apart
                .clone()
                .all(|s| (HOUR - SLICE..=HOUR + SLICE).contains(&s)),
            "{times:?}"
        );

        w.collect_runs = false;
        assert_eq!(published(&w, slices()), NEVER);
        w.collect_runs = true;
        w.socket = Some(Socket::Revisit);
        assert_eq!(published(&w, slices()), NEVER);
        let checked = || [round(T + 4 * HOUR, Outcome::Answered)];
        assert_eq!(published(&w, checked()), NEVER);
        w.interval = Duration::from_secs(2 * 3_600 + 1);
        assert_eq!(published(&w, checked()), NEVER);
        w.interval = Duration::from_secs(2 * 3_600);
        assert_eq!(published(&w, checked()), [T + 4 * HOUR]);
        assert_eq!(published(&w, slices().take(1)).len(), 1);

        // Every other state of the socket is no live socket.
        let sparse = Duration::from_secs(4 * 3_600);
        for socket in [
            Socket::Probe,
            Socket::Backoff,
            Socket::Refused,
            Socket::Revisit,
        ] {
            assert!(!announced(sparse, Some(socket), true), "{socket:?}");
        }
        assert!(!announced(sparse, None, true));
        assert!(announced(sparse, Some(Socket::Connected), true));
    }

    // Property: in an event that rests on a `live` row, `c open` and `c read` come from the newest check that ran.
    // `c open` is `ok` or left out: an `open` older than 28,800 s or failed gives none, also when an older check was
    // `ok`. `c read` is left out after a refusal or no answer. A check that is `skip` or `unknown`, that is stored in an
    // unknown round or that has no `read` leaves the word to the one before it. Source of truth: docs/spec/
    // nip66.md#rules (G1, G4) and the table of #internal-model.
    #[test]
    fn from_live_row_old_open() {
        use CheckKind::{Open, Read};
        use CheckReason::{Blocked, Dependency, Monitor, Protocol, RateLimited, Timeout};
        use CheckStatus::{Skip, Unknown};
        let mut w = World::new("wss://relay.example.com", T);
        w.socket = Some(Socket::Connected);
        w.last = live_round(T + HOUR);
        let created_at = T + HOUR + 280;
        let checks = |checks: Vec<CheckRow>| {
            let w = World {
                checks,
                unknown_rounds: HashSet::from([66]),
                ..w.clone()
            };
            let event = w.event();
            assert_eq!(event.created_at, created_at.cast_unsigned());
            named(&event, "c")
        };
        let pair = |at| [ok(Open, at), ok(Read, at)];
        let told = |at: i64| {
            let at = at.to_string();
            ["open", "read"]
                .map(|c| [c, "ok", &at].map(str::to_owned).to_vec())
                .to_vec()
        };
        let none = Tags::new();
        let oldest = created_at - AGE_MAX_S;
        assert_eq!(checks(pair(oldest).to_vec()), told(oldest));
        assert_eq!(checks(pair(oldest - 1).to_vec()), none);

        let before = pair(T - 1_800);
        let then = |rows: &[CheckRow]| checks([&before, rows].concat());
        let open = told(T)[..1].to_vec();
        for reason in [RateLimited, Timeout, Protocol, Blocked] {
            assert_eq!(
                then(&[ok(Open, T), fail(Read, T, reason)]),
                open,
                "{reason:?}"
            );
        }
        // It refused the `REQ`, and it answered: the reason is a fact of the relay.
        for (reason, word) in [
            (CheckReason::AuthRequired, "auth-required"),
            (CheckReason::PaymentRequired, "payment-required"),
            (CheckReason::Restricted, "restricted"),
        ] {
            let mut tags = open.clone();
            tags.push(
                ["read", "fail", &T.to_string(), word]
                    .map(str::to_owned)
                    .to_vec(),
            );
            assert_eq!(then(&[ok(Open, T), fail(Read, T, reason)]), tags);
        }
        let failed = [fail(Open, T, Timeout), not(Read, T, Skip, Dependency)];
        assert_eq!(then(&failed), none);

        let earlier = told(T - 1_800);
        for status in [Skip, Unknown] {
            let rows = [not(Open, T, status, Monitor), not(Read, T, status, Monitor)];
            assert_eq!(then(&rows), earlier, "{status:?}");
            assert_eq!(then(&[ok(Open, T), not(Read, T, status, Monitor)]), earlier);
        }
        assert_eq!(then(&[ok(Open, T)]), earlier);
        let unknown = pair(T).map(|row| CheckRow { round: 66, ..row });
        assert_eq!(then(&unknown), earlier);
        let collect = pair(T).map(|row| CheckRow {
            method: COLLECT,
            ..row
        });
        assert_eq!(then(&collect), earlier);
    }

    // Property: only an answered round gives an event: an unknown, a refused, a `limited` and a failed one give none,
    // also with a `live` row in the slice, a live socket and an older answered check. Source of truth: docs/spec/
    // nip66.md#rules (G1), #cadence ("never from a refused, limited or unknown round").
    #[test]
    fn unknown_round() {
        let mut w = World::new("wss://relay.example.com", T);
        w.socket = Some(Socket::Connected);
        for outcome in [
            Outcome::Unknown,
            Outcome::Refused,
            Outcome::Limited,
            Outcome::Failed,
        ] {
            w.last = round(T + 1_800, outcome);
            assert_eq!(w.build(&publish()), None, "{outcome:?}");
            w.last = Round {
                outcome,
                ..live_round(T + 1_800)
            };
            assert_eq!(w.build(&publish()), None, "{outcome:?}, live");
        }
    }

    // Property: a check whose newest row is `skip`, `unknown`, in an unknown round, a refusal of the dial guard, or older
    // than 28,800 s (25 h for the three of the write probe) has no `c` tag and gives no value, also when an older row of it was `ok`; each other check keeps
    // its tags. A row of another relay, of another host, of another port or of collect counts for nothing. A `fail`
    // carries its reason and no value; the reason of a certificate is its `verify`, and `tls` when the handshake
    // failed. Source of truth: the table of docs/spec/nip66.md#internal-model, #rules (G3, G4).
    #[test]
    fn stored_status_to_tags() {
        use CheckKind::{Dns, Http, Nip11, Retained, Ssl, Stored, Write};
        const KINDS: [(CheckKind, &str); 7] = [
            (Write, "write"),
            (Stored, "stored"),
            (Retained, "retained"),
            (Nip11, "nip11"),
            (Http, "http"),
            (Ssl, "ssl"),
            (Dns, "dns"),
        ];
        let p = Publish {
            extended: true,
            ..publish()
        };
        let w = healthy(&content(&spec_examples()[0]));
        let whole = w.build(&p).unwrap().event;
        // What the event has of `check`, and of the checks that follow from it: an address comes from `dns`.
        let gone = |t: &Template, check: &str| {
            let told: Vec<String> = named(t, "c").into_iter().map(|mut c| c.remove(0)).collect();
            let all: Vec<String> = named(&whole, "c")
                .into_iter()
                .map(|mut c| c.remove(0))
                .collect();
            let left: Vec<String> = all.into_iter().filter(|c| !told.contains(c)).collect();
            let of = match check {
                "dns" => vec!["dns", "net", "geo"],
                _ => vec![check],
            };
            assert_eq!(left, of);
        };
        for (kind, name) in KINDS {
            let row = w.checks.iter().find(|c| c.kind == kind).unwrap();
            let newer = |change: &dyn Fn(&mut CheckRow)| {
                let mut w = w.clone();
                let mut row = row.clone();
                row.at_ms += 1_000;
                change(&mut row);
                w.checks.push(row);
                w.unknown_rounds.insert(66);
                w.build(&p).unwrap().event
            };
            if kind != Dns {
                // `net` and `geo` follow the latest `dns` that returned the address: the one before.
                gone(&newer(&|c| c.status = CheckStatus::Skip), name);
                gone(&newer(&|c| c.status = CheckStatus::Unknown), name);
                gone(&newer(&|c| c.round = 66), name);
                gone(
                    &newer(&|c| {
                        (c.status, c.reason, c.verify) =
                            (CheckStatus::Fail, Some(CheckReason::BlockedAddress), None);
                    }),
                    name,
                );
            }
            let mut old = w.clone();
            let i = old.checks.iter().position(|c| c.kind == kind).unwrap();
            let max = match kind {
                Write | Stored | Retained => PROBE_AGE_MAX_S,
                _ => AGE_MAX_S,
            };
            old.checks[i].at_ms = (T - max - 1) * 1_000;
            gone(&old.build(&p).unwrap().event, name);
            old.checks[i].at_ms += 1_000;
            assert_eq!(
                named(&old.build(&p).unwrap().event, "c").len(),
                11,
                "{name}"
            );
            // A failure of another subject says nothing of this one.
            let failed = |c: &mut CheckRow| {
                (c.status, c.reason) = (CheckStatus::Fail, Some(CheckReason::Timeout));
            };
            assert_eq!(
                newer(&|c| {
                    failed(c);
                    c.host += 1;
                    c.relay += 1;
                }),
                whole,
                "{name}"
            );
            assert_eq!(
                newer(&|c| {
                    failed(c);
                    c.method = COLLECT;
                }),
                whole,
                "{name}"
            );
            if kind == Ssl {
                assert_eq!(
                    newer(&|c| {
                        failed(c);
                        c.port = 8_443;
                    }),
                    whole
                );
            }
        }

        let one = |row: CheckRow| {
            let mut w = World::new("wss://relay.example.com", T);
            w.checks.push(CheckRow { port: 443, ..row });
            let event = w.build(&p).unwrap().event;
            named(&event, "c").pop().unwrap()[1..].to_vec()
        };
        let tls = |verify| CheckRow {
            verify: Some(verify),
            ..fail(Ssl, T, CheckReason::Tls)
        };
        let t = T.to_string();
        assert_eq!(one(tls(Verify::SelfSigned)), ["fail", &t, "self-signed"]);
        // A handshake that failed with no fault of the certificate: what ended it.
        for (reason, said) in [
            (CheckReason::Tls, "tls"),
            (CheckReason::Timeout, "timeout"),
            (CheckReason::Protocol, "protocol"),
        ] {
            let failed = CheckRow {
                verify: Some(Verify::Error),
                ..fail(Ssl, T, reason)
            };
            assert_eq!(one(failed), ["fail", &t, said]);
        }
        assert_eq!(
            one(fail(Ssl, T, CheckReason::PortClosed)),
            ["fail", &t, "port-closed"]
        );
        assert_eq!(
            one(fail(Dns, T, CheckReason::Timeout)),
            ["fail", &t, "timeout"]
        );
        assert_eq!(
            one(fail(Retained, T, CheckReason::Missing)),
            ["fail", &t, "missing"]
        );
        assert_eq!(
            one(fail(Write, T, CheckReason::PaymentRequired)),
            ["fail", &t, "payment-required"]
        );
        assert_eq!(
            one(fail(Nip11, T, CheckReason::Protocol)),
            ["fail", &t, "protocol"]
        );
    }

    // Property: `net` and `geo` have the time of the latest `dns` check that returned the address that the newest `open`
    // reached; an address of the URL has the time of the `open`. An address that no `dns` check of the last 28,800 s
    // returned has neither, one that a database does not hold is `ok` with no value. The first `g` is as long as leaves
    // the cell not smaller than the accuracy radius, at most 4, and 2 where the file gives no radius; each shorter
    // prefix follows. Source of truth: docs/spec/census.md#checks, #geo (20 km → 4, 200 km → 3, 1,000 km → 2); the
    // geohash alphabet of the place.
    #[test]
    fn address_and_place() {
        let first = content(&spec_examples()[0]);
        let mut w = healthy(&first);
        let ladder = |w: &World| {
            let event = w.build(&publish()).unwrap().event;
            named(&event, "g").concat().join(" ")
        };
        for (km, g) in [
            (Some(1_000), "u0 u"),
            (Some(200), "u0y u0 u"),
            (Some(50), "u0y u0 u"),
            (Some(20), "u0yj u0y u0 u"),
            (Some(1), "u0yj u0y u0 u"),
            (None, "u0 u"),
            (Some(0), "u0 u"),
            (Some(u16::MAX), ""),
        ] {
            w.geo[0].accuracy_km = km;
            assert_eq!(ladder(&w), g, "{km:?}");
        }
        w.geo[0].accuracy_km = Some(1);
        w.geo[0].lat = None;
        assert_eq!(ladder(&w), "");
        let times = |w: &World| {
            let c = named(&w.event(), "c");
            let of = |name: &str| c.iter().find(|c| c[0] == name).map(|c| c[2].clone());
            (of("net"), of("geo"))
        };
        let at = |s: i64| Some(s.to_string());
        assert_eq!(times(&w), (at(1_796_817_641), at(1_796_817_641)));

        // A newer answer without the address: the one before it.
        let mut moved = w.clone();
        moved.checks.push(CheckRow {
            a: vec!["203.0.113.46".parse().unwrap()],
            ..ok(CheckKind::Dns, T - 60)
        });
        assert_eq!(times(&moved), (at(1_796_817_641), at(1_796_817_641)));
        let open = moved
            .checks
            .iter()
            .position(|c| c.kind == CheckKind::Open)
            .unwrap();
        moved.checks[open].ip = Some(mapped("203.0.113.46"));
        assert_eq!(
            times(&moved),
            (None, None),
            "no database has the new address"
        );
        moved.asn.push(info("203.0.113.46"));
        assert_eq!(times(&moved), (at(T - 60), None));
        moved.checks[open].ip = Some(mapped("203.0.113.47"));
        moved.asn.push(info("203.0.113.47"));
        assert_eq!(times(&moved), (None, None), "no check returned the address");

        let mut literal = World::new("wss://93.184.215.14", T);
        literal.checks[0].ip = Some(mapped("93.184.215.14"));
        literal.asn.push(info("93.184.215.14"));
        assert_eq!(times(&literal), (at(T), None));
    }

    // Property: an event over the limits of the strictest publish relay drops its parts in the order of the rule, one
    // whole part after the other and no more than it must, and keeps `d`, `n`, the `rtt-*`, `R` and `c` tags; the
    // limit on the message counts the signed `EVENT`. A relay below the smallest event is left out and does not shrink
    // the event of the others. Source of truth: docs/spec/nip66.md#size; the length of the message is counted here.
    #[test]
    fn size_drop_order() {
        let mut nips: Vec<u16> = (1..=40).collect();
        nips.push(1);
        let body = json!({
            "software": "https://a.example", "supported_nips": nips, "tags": ["bitcoin", "news"],
            "language_tags": ["en"], "attributes": ["Search"], "description": "x".repeat(400),
        })
        .to_string();
        let w = healthy(&body);
        let limits = |max_event_tags: Option<usize>, max_message_length: Option<usize>| Limits {
            max_event_tags: max_event_tags.map(|n| u64::try_from(n).unwrap()),
            max_message_length: max_message_length.map(|n| u64::try_from(n).unwrap()),
        };
        let url = |name: &str| canonical(&format!("wss://{name}.example")).unwrap();
        let to = |relays: Vec<(RelayUrl, Limits)>| Publish {
            extended: true,
            relays,
            ..publish()
        };
        let count = |t: &Template| {
            let of = |names: &[&str]| t.tags.iter().filter(|t| names.contains(&&*t[0])).count();
            let labels = |space| t.tags.iter().filter(|t| t.last().unwrap() == space).count();
            let least = ["d", "n", "rtt-open", "rtt-read", "rtt-write", "R", "c"];
            let known = [&least[..], &["N", "s", "t", "g"]].concat();
            let extended = t.tags.len() - of(&known) - labels("ISO-639-1");
            let language = labels("ISO-639-1");
            assert_eq!(of(&least), 5 + 4 + 11);
            [
                extended,
                of(&["g"]),
                of(&["N"]),
                t.content.len(),
                of(&["t"]),
                language,
                of(&["s"]),
            ]
        };
        let free = to(Vec::new());
        let whole = w.build(&free).unwrap();
        assert!(whole.to.is_empty());
        let full = count(&whole.event);
        assert_eq!(full, [15, 4, 40, body.len(), 2, 2, 1]);

        // The event that `config check` holds the limits against has the tags of the smallest one.
        let names = |t: &Template| {
            let name = |t: &Vec<String>| match &*t[0] {
                "c" | "R" => format!("{} {}", t[0], t[1].trim_start_matches('!')),
                name => name.to_owned(),
            };
            let mut names: Vec<String> = t.tags.iter().map(name).collect();
            names.sort_unstable();
            names
        };
        let least = to(vec![(url("a"), limits(Some(20), None))]);
        let least = w.build(&least).unwrap().event;
        let every_check = Publish {
            write_probe: true,
            asn: Some("asn".to_owned()),
            geo: Some("geo".to_owned()),
            ..free.clone()
        };
        assert_eq!(names(&every_check.smallest()), names(&least));

        // Each limit from the whole event down to the smallest one, 20 tags: the parts that are left.
        let mut steps = Vec::new();
        for max in (20..=whole.event.tags.len()).rev() {
            let p = to(vec![(url("a"), limits(Some(max), None))]);
            let report = w.build(&p).unwrap();
            assert!(report.event.tags.len() <= max);
            assert_eq!(report.to, [&url("a")]);
            let left = count(&report.event);
            if steps.last() != Some(&left) {
                steps.push(left);
            }
        }
        assert_eq!(
            steps,
            [
                full,
                [0, 4, 40, body.len(), 2, 2, 1],
                [0, 1, 40, body.len(), 2, 2, 1],
                [0, 1, 20, body.len(), 2, 2, 1],
                // An empty content is no tag less: the next part goes with it.
                [0, 1, 0, 0, 2, 2, 1],
                [0, 1, 0, 0, 0, 2, 1],
                [0, 1, 0, 0, 0, 0, 1],
                [0, 1, 0, 0, 0, 0, 0],
                [0, 0, 0, 0, 0, 0, 0],
            ]
        );
        // Example 1, whose content has 10 NIPs, at 36 tags: the prefixes of its place go.
        let example = healthy(&content(&spec_examples()[0]));
        let p = to(vec![(url("a"), limits(Some(36), None))]);
        let event = example.build(&p).unwrap().event;
        assert_eq!(
            (event.tags.len(), named(&event, "g")),
            (35, vec![vec!["u0yj".to_owned()]])
        );
        assert_eq!(
            (named(&event, "c").len(), named(&event, "N").len()),
            (11, 10)
        );

        // The message: 1 byte less than the event with 20 NIPs costs the content.
        let twenty = w
            .build(&to(vec![(url("a"), limits(Some(51), None))]))
            .unwrap()
            .event;
        let bytes = message(&twenty).len();
        let sized = |max| {
            w.build(&to(vec![(url("a"), limits(None, Some(max)))]))
                .unwrap()
                .event
        };
        assert_eq!(sized(bytes), twenty);
        assert_eq!(count(&sized(bytes - 1)), [0, 1, 20, 0, 2, 2, 1]);
        let least = message(
            &w.build(&to(vec![(url("a"), limits(Some(20), None))]))
                .unwrap()
                .event,
        );
        assert_eq!(message(&sized(least.len())).len(), least.len());

        // Two relays below the smallest event, one that takes it whole, one that takes 66 tags.
        let p = to(vec![
            (url("tags"), limits(Some(19), None)),
            (url("bytes"), limits(None, Some(least.len() - 1))),
            (url("open"), Limits::default()),
            (url("fewer"), limits(Some(66), Some(1 << 20))),
        ]);
        let report = w.build(&p).unwrap();
        assert_eq!(report.to, [&url("open"), &url("fewer")]);
        assert_eq!(count(&report.event)[..3], [0, 1, 40]);
    }

    // Property: the texts and the lists of a hostile NIP-11 document are bounded: 64 tags of one list, each value once,
    // at most 128 characters and no control character in a text, no content above 16 KiB; a list of a wrong type, a list
    // of NIPs over the 4,096 bytes that a fact keeps and a document that is not in the rows give nothing, and the event
    // stays. Source of truth: docs/spec/nip66.md#layer-1, #extended, docs/spec/census.md#nip11-rules; the documents are
    // written here.
    #[test]
    fn hostile_document() {
        let p = Publish {
            extended: true,
            ..publish()
        };
        let event = |body: &Value| {
            let mut w = World::new("wss://relay.example.com", T);
            w.document(T, &body.to_string());
            w.build(&p).unwrap().event
        };
        let long = "a".repeat(129);
        let many: Vec<String> = (0..5_000).map(|i| format!("topic {i}")).collect();
        let t = event(
            &json!({"tags": many, "attributes": many, "supported_nips": (0..1_000).collect::<Vec<u16>>()}),
        );
        for name in ["t", "W", "N"] {
            assert_eq!(named(&t, name).len(), 64, "{name}");
        }
        assert_eq!(t.content, "", "more than 16 KiB");
        let nips = |n: u16| {
            event(&json!({ "tags": ["a"], "supported_nips": (0..n).collect::<Vec<u16>>() }))
        };
        // 0 to 999 take 3,891 bytes as JSON, and 5 more for each number after them
        let (whole, over) = (nips(1_041), nips(1_042));
        assert_eq!(named(&whole, "N").len(), 64);
        assert_eq!(named(&over, "N"), Tags::new(), "over 4,096 bytes");
        assert_eq!(named(&over, "t"), [["a"]]);
        let texts = json!([&long, "a\nb", "", "a", "a", "\u{7f}", &long[1..]]);
        let t = event(&json!({
            "tags": texts, "attributes": texts, "supported_nips": [1, 1, 11],
            "language_tags": ["en-419", "EN", "*", "deu", "", "it", "e1", "\u{e8}"],
        }));
        for name in ["t", "W"] {
            assert_eq!(named(&t, name), [["a"], [&long[1..]]], "{name}");
        }
        assert_eq!(named(&t, "N"), [["1"], ["11"]]);
        assert_eq!(named(&t, "L"), [["ISO-639-1"]]);
        assert_eq!(named(&t, "l"), [["en", "ISO-639-1"], ["it", "ISO-639-1"]]);
        assert!(!t.content.is_empty());
        let t = event(
            &json!({"tags": ["a", 1], "language_tags": {}, "attributes": "a", "supported_nips": ["1"]}),
        );
        assert_eq!(named(&t, "c").len(), 3);
        assert_eq!(t.tags.len(), 2 + 3);

        let exact = |bytes: usize| {
            let empty = json!({"x": ""}).to_string().len();
            event(&json!({"x": "x".repeat(bytes - empty)}))
                .content
                .len()
        };
        assert_eq!((exact(16_384), exact(16_385)), (16_384, 0));
        let mut w = World::new("wss://relay.example.com", T);
        w.document(T, r#"{"tags":["a"]}"#);
        w.docs.clear();
        let t = w.build(&p).unwrap().event;
        assert_eq!((named(&t, "t"), &*t.content), (Tags::new(), ""));
    }

    // Property: the kind 0 has a `name` and a `nip05` only when `[identity]` sets them, and always says what the key is,
    // with the contact when it is set; that of the probe key names nobody. The 10166 has the method page and the
    // frequency, only the checks that run, and the extension only with `extended`; a 30166 expires 3 of its frequencies
    // after its time. The kind 10002 names each publish relay as `write`, none with a secret path, and the archive
    // relay of the installation, once. `s` is the software
    // as stated, and there is none with a control character, with more than 128 characters or after a failed `nip11`.
    // Source of truth: docs/spec/nip66.md#monitor-identity, #announcement, #layer-1.
    #[test]
    fn monitor_profile() {
        let at = T.cast_unsigned();
        let profile = |t: &Template| {
            message(t);
            assert_eq!((t.kind.0, t.created_at, t.tags.len()), (0, at, 0));
            serde_json::from_str::<Value>(&t.content).unwrap()
        };
        let keys = |v: &Value| {
            v.as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(" ")
        };
        let bare = profile(&publish().profile(at));
        assert_eq!(keys(&bare), "about website");
        assert_eq!(bare["website"], "https://bigbrotr.com/nip66");
        let about = bare["about"].as_str().unwrap();
        for part in [
            "NIP-66",
            "BigBrotr",
            bigbrotr_net::VERSION,
            "https://bigbrotr.com/operators",
        ] {
            assert!(about.contains(part), "{about}");
        }
        let named_by = Publish {
            name: Some("Example \"monitor\"".to_owned()),
            nip05: Some("_@relays.example.org".to_owned()),
            contact: Some("mailto:relays@example.org".to_owned()),
            ..publish()
        };
        let full = profile(&named_by.profile(at));
        assert_eq!(keys(&full), "about name nip05 website");
        assert_eq!(full["name"], "Example \"monitor\"");
        assert_eq!(full["nip05"], "_@relays.example.org");
        assert!(
            full["about"]
                .as_str()
                .unwrap()
                .contains("mailto:relays@example.org")
        );
        let probe = profile(&nip66::probe_profile(at));
        let expected =
            json!({"name": "BigBrotr write probe", "website": "https://bigbrotr.com/operators"});
        assert_eq!(probe, expected);

        let t = publish().announcement(at);
        message(&t);
        assert_eq!((t.kind.0, &*t.content), (10_166, ""));
        assert_eq!(named(&t, "method"), [["https://bigbrotr.com/nip66"]]);
        assert_eq!(named(&t, "frequency"), [["3600"]]);
        assert_eq!(LIFE_S, 3 * FREQUENCY_S);
        assert_eq!(
            named(&t, "c").concat().join(" "),
            "open read nip11 http ssl dns"
        );
        let names = |t: &Template| t.tags.iter().map(|t| t[0].clone()).collect::<HashSet<_>>();
        assert_eq!(
            names(&t),
            ["frequency", "c", "timeout", "method"]
                .map(str::to_owned)
                .into()
        );

        let secret = "wss://a.example/0123456789abcdef0123456789abcdef0123456789abcdef";
        let to = |urls: &[&str]| Publish {
            relays: urls
                .iter()
                .map(|u| (canonical(u).unwrap(), Limits::default()))
                .collect(),
            ..publish()
        };
        let list = to(&["wss://a.example", secret, "wss://b.example/x"])
            .relay_list(at)
            .unwrap();
        message(&list);
        assert_eq!(list.kind.0, 10_002);
        assert_eq!(
            list.tags,
            [
                ["r", "wss://a.example/", "write"],
                ["r", "wss://b.example/x", "write"]
            ]
        );
        let served = |urls: &[&str]| {
            let served_at = Some(canonical("wss://own.example/relay").unwrap());
            Publish {
                served_at,
                ..to(urls)
            }
            .relay_list(at)
            .unwrap()
            .tags
        };
        let own = ["r", "wss://own.example/relay", "write"];
        assert_eq!(
            served(&["wss://a.example"]),
            [["r", "wss://a.example/", "write"], own]
        );
        assert_eq!(served(&[]), [own]);
        assert_eq!(served(&["wss://own.example/relay"]), [own]);
        assert_eq!(to(&[secret]).relay_list(at), None);
        assert_eq!(publish().relay_list(at), None);

        let software = |s: &str| {
            let mut w = World::new("wss://relay.example.com", T);
            w.document(T, &json!({ "software": s }).to_string());
            (named(&w.event(), "s").concat().concat(), w)
        };
        let (s, mut w) = software("strfry, not a URL");
        assert_eq!(s, "strfry, not a URL");
        assert_eq!(software("https://a.example/\u{1b}[2J").0, "");
        assert_eq!(software(&"s".repeat(129)).0, "");
        assert_eq!(software(&"s".repeat(128)).0.len(), 128);
        w.checks
            .push(fail(CheckKind::Nip11, T + 1, CheckReason::Timeout));
        let t = w.event();
        assert_eq!((named(&t, "s"), &*t.content), (Tags::new(), ""));
    }
}
