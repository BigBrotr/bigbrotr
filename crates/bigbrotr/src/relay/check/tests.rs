use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::pace::{Conns, HOST_CONNS, RELAY_CONNS};
use bigbrotr_core::refusal::{RateWord, Refusal};
use bigbrotr_core::sign::Signer;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Access, Class, Event, KindPolicy, Level, RelayId, unix_ms};
use bigbrotr_net::actor::status::ReqFilter;
use bigbrotr_net::auth::Identity;
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::probe::{End, Form, Probe, Probed, Reconciliation, Step};
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_replay::{Class as ReplayClass, Config, Hostile, Over, Rate, Refusal as Mode, Server};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::testkit::TempDb;
use tokio::sync::watch;
use tokio::time::Instant;

use super::{
    AnswerDoc, Asking, CheckDoc, DEADLINE, Host, NoClass, OthersDoc, Seen, Sent, admitted,
    document, guarded, probe, without_class,
};
use crate::cli::Style;
use crate::render::screens::PIPE;

/// A step that asks every kind, before any `AUTH`.
const OPEN: Form = Form {
    filter: ReqFilter::All,
    access: Access::Anon,
};

/// Every name has `ip`: the replay relays listen on loopback, which the URL rules refuse as a literal.
struct At(IpAddr);

impl Resolve for At {
    async fn lookup(&self, _host: &str) -> Result<Vec<IpAddr>, Dns> {
        Ok(vec![self.0])
    }
}

/// Events two hours old by the wall clock that the probe reads: below `until` of step 3 (now − 1 h) and outside
/// the last hour that step 2 reconciles.
fn old(n: usize) -> Vec<Event> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    synthetic_at(n, now - 7_200)
}

/// One replay relay with `corpus`, playing `hostile` when given, of class `class`, live events at `rate`.
async fn relay(
    corpus: Vec<Event>,
    hostile: Option<Hostile>,
    class: ReplayClass,
    rate: Rate,
) -> bigbrotr_replay::Handle {
    Server::spawn(Config {
        corpus,
        relays: usize::from(hostile.is_none()),
        rate,
        hostile: hostile.into_iter().collect(),
        classes: vec![class],
        served_log: None,
    })
    .await
    .unwrap()
}

/// The defaults of a file with no list of kinds of the record.
fn asking() -> Asking {
    Asking {
        policy: Arc::new(KindPolicy::all(Level::Full)),
        lists: None,
        auth: None,
    }
}

/// The probe of the relay of `net` by a name that resolves to its loopback address, never interrupted.
async fn run(net: &bigbrotr_replay::Handle) -> Result<CheckDoc, NoClass> {
    run_until(net, DEADLINE).await.0
}

/// `run` with the deadline `deadline`, and the dials that the table of the probe let through.
async fn run_until(
    net: &bigbrotr_replay::Handle,
    deadline: Duration,
) -> (Result<CheckDoc, NoClass>, u64) {
    let url = canonical(&format!("ws://relay.test:{}", net.addr(0).port())).unwrap();
    let (guard, at) = (Guard::default(), At(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    if let Err(no) = guarded(&url, &guard, &at).await {
        return (Err(no), 0);
    }
    let never = std::future::pending();
    let (got, sent) = probe((url.clone(), asking()), guard, at, deadline, never).await;
    let doc = got.map(|probed| document(&url, &probed, seen(None), false));
    (doc, sent.dials)
}

/// Returns when the relay of `net` has parsed `n` requests (`REQ`, `COUNT`, `NEG-OPEN`).
async fn requests(net: &bigbrotr_replay::Handle, n: usize) {
    while net.counters(0).requests.len() < n {
        tokio::task::yield_now().await;
    }
}

/// The `type` of the problem document of `no`, and the exit code of the command.
fn outcome(no: &NoClass) -> (String, u8) {
    let url = canonical("wss://relay.test").unwrap();
    let failure = super::failure(&url, no, true);
    (failure.problem.kind, crate::exit_code(failure.class))
}

/// The text of `doc` in a pipe.
fn piped(doc: &CheckDoc) -> String {
    super::text(
        doc,
        &crate::cli::Style {
            tty: false,
            color: false,
            quiet: false,
            detail: false,
            width: 80,
        },
    )
}

/// Each class (docs/spec/collect.md#class, step 5) of a relay behind a proxy that lets one connection per address
/// through and answers the next with HTTP 503 (`limit_conn` of nginx): the input of review round 1 of #1470, where a
/// live socket beside the probe took the one place and the command printed no class.
fn one_place() -> Option<Hostile> {
    Some(Hostile::LimitConn {
        per_address: 1,
        over: Over::Http503,
    })
}

// Property: behind `LimitConn` with one place per address and HTTP 503 past it, the probe gives the class of each
// replay relay, and the command prints it: the relay sees exactly one upgrade and only the probe's requests,
// step 1, `NEG-OPEN` and step 3, none on a `live` subscription. Source of truth: the replay's counters, the
// replay corpus (its event times) against step 5 of docs/spec/collect.md#class, and the class each relay plays.
#[tokio::test(start_paused = true)]
async fn one_socket_and_no_live_req_for_each_class() {
    let cases = [
        (
            old(5),
            ReplayClass::Nip77(Default::default()),
            Class::Nip77,
            "nip77",
        ),
        (old(5), ReplayClass::Paged, Class::Paged, "paged"),
        (Vec::new(), ReplayClass::Paged, Class::Live, "live"),
    ];
    for (corpus, class, want, word) in cases {
        let net = relay(corpus, one_place(), class, Rate::off()).await;
        let (got, dials) = run_until(&net, DEADLINE).await;
        let got = got.unwrap();
        assert_eq!(got.class, Some(want));
        let counters = net.counters(0);
        assert_eq!(counters.upgrades.len(), 1, "{word}");
        assert_eq!(dials, 1, "{word}");
        assert_eq!(counters.requests.len(), 3, "{word}");
        assert!(counters.reqs.iter().all(|r| r.sub != "live"), "{word}");
        assert_eq!(counters.reqs[0].filters[0].limit, Some(0), "{word}");
        assert_eq!(piped(&got).split('\t').nth(3), Some(word));
    }
}

// Property: a flood of `NOTICE`s on the probe's socket, each with an escape byte, while a step waits for its
// answer, is no refusal and no failure: the probe gives the class, on its one socket, and no byte of a `NOTICE`
// reaches the document or its text. Source of truth: the replay's `notice`, its upgrade count, and the corpus.
#[tokio::test(start_paused = true)]
async fn notice_flood_still_gives_the_class() {
    let net = relay(old(5), one_place(), ReplayClass::Paged, Rate::off()).await;
    let probing = run(&net);
    tokio::pin!(probing);
    let mut flooded = false;
    let got = loop {
        tokio::select! {
            biased;
            got = &mut probing => break got,
            () = tokio::task::yield_now() => {
                if !flooded && !net.counters(0).requests.is_empty() {
                    for i in 0..500 {
                        net.notice(0, &format!("note {i} \u{1b}[31m"));
                    }
                    flooded = true;
                }
            }
        }
    };
    assert!(flooded, "the probe ended before the flood");
    let got = got.unwrap();
    assert_eq!(got.class, Some(Class::Paged));
    assert_eq!(net.counters(0).upgrades.len(), 1);
    let json = serde_json::to_string(&got).unwrap();
    assert!(!json.contains('\u{1b}') && !piped(&got).contains('\u{1b}'));
}

// Property: the relay closes the socket in the middle of step 1. When it serves again, the next steps go out on a
// second socket and the class is that of the relay; when it does not, the probe measured nothing: exit 1 with
// `relay-unreachable`, inside the deadline. Neither sends a `live` subscription. The probe gives the command each
// dial of its table for the shared budget: both upgrades when the relay serves again, and the dial to the closed
// port too when it does not (a dial that the budget let through counts, docs/spec/collect.md#limits). Source of
// truth: the replay's `kill` and `restart`, its counters, and the class it plays (`NoEose` keeps step 1 open until
// the close).
#[tokio::test(start_paused = true)]
async fn close_in_the_middle_of_the_probe() {
    for again in [true, false] {
        let net = relay(
            old(5),
            Some(Hostile::NoEose),
            ReplayClass::Nip77(Default::default()),
            Rate::off(),
        )
        .await;
        let start = Instant::now();
        let ((got, dials), ()) = tokio::join!(run_until(&net, DEADLINE), async {
            requests(&net, 1).await;
            net.kill(0).await;
            if again {
                net.restart(0).await.unwrap();
            }
        });
        assert!(start.elapsed() < DEADLINE, "again {again}");
        let counters = net.counters(0);
        assert!(
            counters.reqs.iter().all(|r| r.sub != "live"),
            "again {again}"
        );
        if again {
            assert_eq!(got.unwrap().class, Some(Class::Nip77));
            assert_eq!(counters.upgrades.len(), 2);
            assert_eq!(dials, 2);
        } else {
            assert_eq!(counters.upgrades.len(), 1);
            assert_eq!(dials, 2);
            let no = got.unwrap_err();
            assert_eq!(no, NoClass::Nothing);
            assert_eq!(outcome(&no), ("/guide#relay-unreachable".to_owned(), 1));
        }
    }
}

// Property: the deadline of the command ends the probe in whichever step it falls: no class (`relay-timeout`,
// exit 1), no request after it, and the probe returns within the stop wait after it; a deadline after the end of
// the probe changes nothing. Source of truth: the replay's request times on a `Slow` relay (8 bytes a second of
// the paused clock, so each answer takes seconds) of a probe with no deadline, and the request count of each
// probe with one.
#[tokio::test(start_paused = true)]
async fn deadline_in_each_step() {
    let slow = || {
        relay(
            old(5),
            Some(Hostile::Slow { bytes_per_s: 8 }),
            ReplayClass::Nip77(Default::default()),
            Rate::off(),
        )
    };
    let net = slow().await;
    let start = Instant::now();
    let full = run(&net).await.unwrap();
    let end = start.elapsed();
    let sent: Vec<Duration> = net
        .counters(0)
        .requests
        .iter()
        .map(|t| *t - start)
        .collect();
    assert_eq!(sent.len(), 3, "{sent:?}");
    let mut marks = sent.clone();
    marks.push(end);
    for step in 0..sent.len() {
        let net = slow().await;
        // Halfway between the request of this step and the next request, or the end.
        let deadline = (marks[step] + marks[step + 1]) / 2;
        assert!(
            deadline > marks[step] && deadline < marks[step + 1],
            "{marks:?}"
        );
        let start = Instant::now();
        let no = run_until(&net, deadline).await.0.unwrap_err();
        assert_eq!(no, NoClass::Deadline, "step {}", step + 1);
        assert!(
            start.elapsed() < deadline + super::STOP_WAIT,
            "step {}",
            step + 1
        );
        assert_eq!(net.counters(0).requests.len(), step + 1, "{marks:?}");
        assert_eq!(outcome(&no), ("/guide#relay-timeout".to_owned(), 1));
    }
    let net = slow().await;
    let got = run_until(&net, end + Duration::from_secs(1))
        .await
        .0
        .unwrap();
    assert_eq!(got.class, full.class);
    assert_eq!(full.class, Some(Class::Nip77));
}

// Property: the class of the step 5 table of docs/spec/collect.md#class, one replay relay per class: a NIP-77
// relay with history is `nip77` with its frame limit; a relay that answers NEG-OPEN with NEG-ERR and serves an
// event below `until` is `paged`; the same relay with nothing older than 1 h is `live`. Source of truth: the
// replay corpus (its event times) and the class each replay relay plays.
#[tokio::test(start_paused = true)]
async fn class_of_each_replay_relay() {
    let nip77 = relay(
        old(5),
        None,
        ReplayClass::Nip77(Default::default()),
        Rate::off(),
    )
    .await;
    let got = run(&nip77).await.unwrap();
    assert_eq!(got.class, Some(Class::Nip77));
    // An empty set gives small frames: the limit is the smallest the negentropy reference takes.
    assert_eq!(got.frame_limit_bytes, Some(4_096));
    assert_eq!(got.auth_required, Some(false));

    let paged = relay(old(5), None, ReplayClass::Paged, Rate::off()).await;
    let got = run(&paged).await.unwrap();
    assert_eq!(
        (got.class, got.frame_limit_bytes),
        (Some(Class::Paged), None)
    );

    let live = relay(Vec::new(), None, ReplayClass::Paged, Rate::off()).await;
    let got = run(&live).await.unwrap();
    assert_eq!(
        (got.class, got.frame_limit_bytes),
        (Some(Class::Live), None)
    );

    let json = serde_json::to_string(&got).unwrap();
    assert!(
        json.starts_with("{\"format\":\"bigbrotr.relay.check/1\",\"ok\":true,"),
        "{json}"
    );
    assert!(json.contains("\"class\":\"live\""), "{json}");
}

// Property: a refusal is no class: the probe ends with the refusal and the relay's own wait. Source of truth:
// the replay mode `Refuse` (429 with `Retry-After: 120` on the upgrade).
#[tokio::test(start_paused = true)]
async fn refusal_is_no_class() {
    let net = relay(
        old(5),
        Some(Hostile::Refuse(Mode::Upgrade {
            status: 429,
            retry_after_s: Some(120),
            headers: Vec::new(),
        })),
        ReplayClass::Paged,
        Rate::off(),
    )
    .await;
    let no = run(&net).await.unwrap_err();
    assert_eq!(
        no,
        NoClass::Refused {
            refusal: Refusal::Http(429),
            retry_after_s: Some(120),
        }
    );
    assert_eq!(outcome(&no), ("/guide#relay-refused".to_owned(), 1));
    assert_eq!(net.counters(0).upgrades.len(), 1);
}

/// The probe of a relay that serves everything.
fn served() -> Probed {
    Probed {
        probe: Probe {
            filter: ReqFilter::All,
            class: Class::Nip77,
            auth_required: false,
            frame_limit: 125_184,
        },
        steps: vec![
            Step::Live {
                asks: OPEN,
                end: End::Eose,
                ms: 212,
            },
            Step::Nip77 {
                asks: OPEN,
                done: Some(Reconciliation {
                    rounds: 3,
                    ids: 3_912,
                    largest: 125_184,
                }),
                ms: 1_400,
            },
            Step::History {
                asks: OPEN,
                end: End::Eose,
                events: 1,
                below: 1,
                above: 0,
                created_at: Some(1_796_850_847),
                ms: 90,
            },
        ],
    }
}

/// The probe of a relay that passes no step.
fn passes_nothing() -> Probed {
    Probed {
        probe: Probe {
            filter: ReqFilter::All,
            class: Class::Live,
            auth_required: true,
            frame_limit: 4_096,
        },
        steps: vec![
            Step::Live {
                asks: OPEN,
                end: End::Closed {
                    access: true,
                    blocked: false,
                },
                ms: 9_999,
            },
            Step::Nip77 {
                asks: OPEN,
                done: None,
                ms: 30_000,
            },
            Step::History {
                asks: OPEN,
                end: End::Eose,
                events: 0,
                below: 0,
                above: 0,
                created_at: None,
                ms: 40,
            },
        ],
    }
}

/// The facts of a relay that answers, in their stored forms.
const FACTS: &str = r#"[
    {"name":"document","value":{"doc":{"software":"git+https://github.com/hoytech/strfry.git","version":"1.0.4",
        "supported_nips":[1,2,4,9,11,22,28,40,70,77],"limitation":{"max_limit":500}},"unread":{},"bytes":311}},
    {"name":"certificate","value":{"verify":"ok","issuer":"Let's Encrypt","not_after_ms":1801094400000}},
    {"name":"server","value":{"server":"nginx/1.26.2"}},
    {"name":"addresses","value":{"a":["203.0.113.45"],"aaaa":[],"cname":null,"ns":[]}},
    {"name":"network","value":{"asn":64500,"company":"Example Hosting","prefix":"203.0.113.0/24","cdn":null}}
]"#;

/// Those of one behind a CDN whose document is no JSON object and whose certificate ran out.
const HARD: &str = r#"[
    {"name":"document","value":{"doc":null,"unread":{},"bytes":11}},
    {"name":"certificate","value":{"verify":"expired","issuer":null,"not_after_ms":1796000000000}},
    {"name":"addresses","value":{"a":["203.0.113.45"],"aaaa":["2001:db8::45"],"cname":null,"ns":[]}},
    {"name":"network","value":{"asn":13335,"company":"Cloudflare","prefix":"2001:db8::/32","cdn":"cloudflare"}},
    {"name":"country","value":{"country":"DE"}}
]"#;

fn online() -> AnswerDoc {
    AnswerDoc {
        answer: "online".to_owned(),
        detail: String::new(),
        text: String::new(),
        ip: Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 45))),
        dns_ms: Some(18),
        tcp_ms: Some(61),
        tls_ms: Some(72),
        upgrade_ms: Some(54),
        answer_ms: Some(243),
    }
}

/// A relay to which no connection came, beside others.
fn silent(asked: u32, answered: u32) -> Seen {
    Seen {
        answer: Some(AnswerDoc {
            answer: "silent".to_owned(),
            detail: "timeout".to_owned(),
            ip: None,
            tcp_ms: None,
            tls_ms: None,
            upgrade_ms: None,
            answer_ms: None,
            ..online()
        }),
        others: OthersDoc { asked, answered },
        facts: Vec::new(),
        relay: Some(RelayId(17)),
    }
}

/// What the command knew before the probe of a relay that answers.
fn seen(relay: Option<RelayId>) -> Seen {
    Seen {
        answer: Some(online()),
        others: OthersDoc::default(),
        facts: serde_json::from_str(FACTS).unwrap(),
        relay,
    }
}

/// The documents of `relay check`: one that serves everything, one that passes no step while a collect uses it, one that
/// sends invalid events, or newer ones than asked, with the largest numbers there are, a relay that is down, one on Tor
/// beside others that are silent too, and the same one where no other relay could be asked.
fn checks() -> [CheckDoc; 7] {
    let (url, known) = (canonical("wss://nos.lol").unwrap(), Some(RelayId(17)));
    let history = |above, created_at| Probed {
        steps: vec![Step::History {
            asks: OPEN,
            end: End::Eose,
            events: u32::MAX,
            below: 0,
            above,
            created_at,
            ms: 180_000,
        }],
        ..passes_nothing()
    };
    let (newer, invalid) = (history(u32::MAX, Some(u64::MAX)), history(0, None));
    let down = without_class(&url, silent(3, 3), &NoClass::Nothing, true);
    let onion =
        canonical("ws://2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion").unwrap();
    let on_tor = |asked| without_class(&onion, silent(asked, 0), &NoClass::Tor { asked }, true);
    let far = canonical(&format!("wss://nos.lol/{}", "a".repeat(180))).unwrap();
    let hard = Seen {
        answer: Some(AnswerDoc {
            answer: "auth_required".to_owned(),
            detail: "auth-required".to_owned(),
            text: "auth-required: log in\u{202e}".to_owned(),
            ..online()
        }),
        facts: serde_json::from_str(HARD).unwrap(),
        ..seen(known)
    };
    [
        document(&url, &served(), seen(known), true),
        document(&url, &passes_nothing(), hard, false),
        document(&far, &newer, seen(Some(RelayId(u32::MAX))), false),
        document(&url, &invalid, seen(None), false),
        down,
        on_tor(3),
        on_tor(0),
    ]
}

// Property: in a pipe the result is one record of words and bare numbers, `-` for not measured, then one record for
// each step; with `-q` the class only. Source of truth: the "Pipe" and `-q` rows of docs/spec/cli.md#output.
#[test]
fn text_in_a_pipe_and_quiet() {
    let [doc, empty, _, invalid, down, ..] = checks();
    assert_eq!(
        super::text(&doc, &PIPE),
        "wss://nos.lol\t17\tclearnet\tnip77\tanon\t125184\twritten\n\
             answer\tok online\t203.0.113.45\tdns 18 ms\ttcp 61 ms\ttls 72 ms\tupgrade 54 ms\tanswer 243 ms\n\
             document\tstrfry 1.0.4\tdeclares NIPs 1 2 4 9 11 22 28 40 70 77\tat most 500 events an answer\n\
             certificate\tok\tLet's Encrypt\texpires 2027-01-28\n\
             server\tnginx/1.26.2\n\
             addresses\t203.0.113.45\n\
             network\tAS64500\tExample Hosting\t203.0.113.0/24\n\
             host\tok this relay answered, so the network of this host works\n\
             live\tok REQ {\"limit\":0} -> EOSE in 212 ms\n\
             nip-77\tok NEG-OPEN last 1 h, empty set -> 3 rounds, 3912 ids in 1.4 s\tlargest frame 125184 B\n\
             history\tok REQ until now\u{2212}1h limit 1 -> 1 event (2026-12-09 21:14:07)\n"
    );
    let quiet = Style {
        quiet: true,
        ..PIPE
    };
    assert_eq!(super::text(&doc, &quiet), "nip77\n");
    assert_eq!(
        super::text(&invalid, &PIPE).lines().next().unwrap(),
        "wss://nos.lol\t-\tclearnet\tlive\tauth\t-\tnot written"
    );
    assert_eq!(
        super::text(&empty, &PIPE).lines().last().unwrap(),
        "history\tok REQ until now\u{2212}1h limit 1 -> answers; gave no event, in 40 ms"
    );
    // with no class the last record says why, on one line with the way forward
    let down_said = super::text(&down, &PIPE);
    assert_eq!(
        down_said.lines().next().unwrap(),
        "wss://nos.lol\t17\tclearnet\t-\t-\t-\tnot written"
    );
    assert_eq!(
        down_said.lines().last().unwrap(),
        "class\twss://nos.lol gave no answer to measure\tthe connection failed or closed before an answer was read; \
             no class was written; its connections, requests and refusals are counted\tbigbrotr relay check \
             wss://nos.lol -v"
    );
    assert_eq!(super::text(&down, &quiet), "-\n");
}

// Property: a silent relay on Tor whose silence nobody can weigh has a text that says so and does not send the reader
// to the log of Tor, and one beside others that are silent too says how many. Source of truth:
// docs/spec/collect.md#class: what was not asked is not known.
#[test]
fn nobody_knows_whether_tor_works() {
    let [.., beside, alone] = checks();
    let said = |doc: &CheckDoc| {
        let text = super::text(doc, &PIPE);
        text.lines().rev().take(2).collect::<Vec<_>>().join("\n")
    };
    let (beside, alone) = (said(&beside), said(&alone));
    for (text, has, has_not) in [
        (
            &beside,
            ["0 of 3 other relays answered", "docker compose logs"],
            "not known",
        ),
        (
            &alone,
            [
                "no other relay was asked: a failure can be one of this host",
                "it is not known whether Tor works",
            ],
            "docker compose logs",
        ),
    ] {
        assert!(has.iter().all(|h| text.contains(h)), "{text}");
        assert!(!text.contains(has_not), "{text}");
    }
}

// Property: a host that resolves to a private address is never dialled, and Ctrl-C ends a probe at once, before
// its relay answered. The first lookup names the address before any count of the budget; a probe of it all the
// same gives no dial for the budget, as its guard refuses before the table. Source of truth: the address table of
// docs/spec/census.md#dial-guard (10.0.0.0/8 blocked), and the upgrades that the replay relay counted.
#[tokio::test(start_paused = true)]
async fn private_address_and_interrupt() {
    let url = canonical("wss://relay.test").unwrap();
    let private = IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3));
    let no = guarded(&url, &Guard::default(), &At(private))
        .await
        .unwrap_err();
    assert_eq!(no, NoClass::Blocked(private));
    assert_eq!(outcome(&no), ("/guide#blocked-address".to_owned(), 2));
    let (got, sent) = probe(
        (url, asking()),
        Guard::default(),
        At(private),
        DEADLINE,
        std::future::pending(),
    )
    .await;
    assert_eq!((got.unwrap_err(), sent.dials), (NoClass::Nothing, 0));

    let net = relay(
        old(5),
        Some(Hostile::LimitConn {
            per_address: 0,
            over: Over::Drop,
        }),
        ReplayClass::Paged,
        Rate::off(),
    )
    .await;
    let url = canonical(&format!("ws://relay.test:{}", net.addr(0).port())).unwrap();
    let start = Instant::now();
    let (got, _) = probe(
        (url, asking()),
        Guard::default(),
        At(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        DEADLINE,
        tokio::time::sleep(Duration::from_secs(1)),
    )
    .await;
    let no = got.unwrap_err();
    assert_eq!(no, NoClass::Interrupted);
    assert_eq!(outcome(&no), ("/guide#interrupted".to_owned(), 130));
    assert!(start.elapsed() < Duration::from_secs(1) + super::STOP_WAIT);
}

// Property: a relay that asks for a login gives no class while the clock of this host is wrong, and the problem
// names the clock and not the relay. Source of truth: `AuthRead` of the replay relay;
// docs/spec/collect.md#own-fault.
#[tokio::test(start_paused = true)]
async fn a_wrong_clock_is_named() {
    let hostile = Some(Hostile::AuthRead);
    let net = relay(old(5), hostile, ReplayClass::Paged, Rate::off()).await;
    let url = canonical(&format!("ws://relay.test:{}", net.addr(0).port())).unwrap();
    let signer = Arc::new(Signer::from_secret([200; 32]).unwrap());
    let asks = Asking {
        auth: Some(Identity::new(signer, watch::channel(Some(61)).1)),
        ..asking()
    };
    let (got, _) = probe(
        (url.clone(), asks),
        Guard::default(),
        At(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        DEADLINE,
        std::future::pending(),
    )
    .await;
    let no = got.unwrap_err();
    assert_eq!(no, NoClass::Clock);
    let (kind, code) = outcome(&no);
    assert_eq!((kind.as_str(), code), ("/guide#relay-unreachable", 1));
    let said = super::failure(&url, &no, true).problem;
    assert!(said.detail.contains("the clock of this host"), "{said:?}");
}

// Property: before the first dial of a command, `admitted` reads the pause of the host of the URL and the budgets of
// `at`: a relay that has none of its 12 connections left, or a host none of its 60 over its relays, waits until the
// next one is back, 5 min and 1 min later, with nothing counted; a pause of the host waits until its end, with
// budget left; below both it counts the dial, and `Sent::count` the later dials of a probe less those that reached
// nothing, in the row of the relay itself, also when another relay of its host has a lower id. A URL of no relay has
// the 12 of the row that counts it. On a host of the user the budget of the host holds no dial. A host with no relay
// has no row: the dial goes, with nothing written. Source of
// truth: docs/spec/collect.md#limits (12 a relay, 60 a host; the pause wins) and the rows, read by
// `Coordination::url_host`.
#[tokio::test]
async fn admitted_reads_and_counts_the_budget() {
    let db = TempDb::new().await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let at = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let after = |s: u64| at + Duration::from_secs(s);
    let url = |s: &str| canonical(s).unwrap();
    let relay = async |s: &str| db.store().relay_id(&url(s), "operator").await.unwrap();
    // The connections that are not back at a time: of the relay and of its host.
    let used = async |s: &str, at: SystemTime| {
        let (row, host) = c.url_host(&url(s), at).await.unwrap().unwrap();
        let used = |conns: Conns, full: Option<SystemTime>| {
            conns.used(full.map_or(0, unix_ms), unix_ms(at))
        };
        (
            used(RELAY_CONNS, row.conns_full),
            used(HOST_CONNS, host.conns_full),
        )
    };
    let spent = |s: u64, host: bool| {
        let until = after(s);
        Err(NoClass::Spent {
            until,
            host,
            kept: 0,
        })
    };

    assert_eq!(
        admitted(&c, &url("wss://nobody.test"), at, Host::default())
            .await
            .unwrap(),
        Ok(None)
    );
    let rows: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM relay_status", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(rows, 0);

    // The relay: 12 dials go, each counted, then the next is 5 min away.
    let name = "wss://one.test";
    let one = relay(name).await;
    for i in 0..12 {
        let got = admitted(&c, &url(name), at, Host::default()).await.unwrap();
        assert_eq!(got, Ok(Some(one)), "dial {i}");
    }
    assert_eq!(
        admitted(&c, &url(name), at, Host::default()).await.unwrap(),
        spent(300, false)
    );
    assert_eq!(used(name, at).await, (12, 12));
    assert_eq!(
        admitted(&c, &url(name), after(300), Host::default())
            .await
            .unwrap(),
        Ok(Some(one))
    );
    assert_eq!(used(name, after(300)).await, (12, 8));

    // The host: six relays with 10, 10, 10, 10, 10 and 9; the 60th goes, then the next is 1 min away, with 2 left
    // for the relay itself.
    let mut two = Vec::new();
    for i in 0..6 {
        let r = relay(&format!("wss://two.test/{i}")).await;
        for _ in 0..(if i == 5 { 9 } else { 10 }) {
            c.count_connection(r, at).await.unwrap();
        }
        two.push(r);
    }
    let last = url("wss://two.test/5");
    assert_eq!(
        admitted(&c, &last, at, Host::default()).await.unwrap(),
        Ok(Some(two[5]))
    );
    assert_eq!(
        admitted(&c, &last, at, Host::default()).await.unwrap(),
        spent(60, true)
    );
    assert_eq!(used("wss://two.test/5", at).await, (10, 60));
    let own = Host {
        own: true,
        ..Host::default()
    };
    // A host of the user has no budget of its own: this dial is the 61st, and the relay ends its 12 with the next.
    for _ in 0..2 {
        let got = admitted(&c, &last, at, own).await.unwrap();
        assert_eq!(got, Ok(Some(two[5])));
    }
    let got = admitted(&c, &last, at, own).await.unwrap();
    assert_eq!(got, spent(300, false));

    // A pause with budget left: no dial until its end, nothing counted; after it the dial goes.
    let name = "wss://three.test";
    let three = relay(name).await;
    let until = after(600);
    c.pause_host(three, at, until, 600).await.unwrap();
    assert_eq!(
        admitted(&c, &url(name), at, Host::default()).await.unwrap(),
        Err(NoClass::Paused(until))
    );
    assert_eq!(used(name, at).await, (0, 0));
    assert_eq!(
        admitted(&c, &url(name), until, Host::default())
            .await
            .unwrap(),
        Ok(Some(three))
    );

    // A probe of four dials, one of which reached nothing: two more.
    let sent = |dials, back| Sent {
        dials,
        back,
        ..Sent::default()
    };
    sent(4, 1).count(&c, (three, &url(name)), until).await;
    assert_eq!(used(name, until).await, (3, 3));
    // One whose name had no address any more: it dialled nothing.
    let got = admitted(&c, &url(name), until, Host::default())
        .await
        .unwrap();
    assert_eq!(got, Ok(Some(three)));
    sent(0, 0).count(&c, (three, &url(name)), until).await;
    assert_eq!(used(name, until).await, (3, 3));

    // Two relays of one host: the dials of the one with the higher id count in its own row, so its 13th waits
    // and the other keeps its budget.
    let low = relay("wss://four.test/a").await;
    let high = relay("wss://four.test/b").await;
    assert!(low.0 < high.0);
    let (a, b) = ("wss://four.test/a", "wss://four.test/b");
    for i in 0..12 {
        let got = admitted(&c, &url(b), at, Host::default()).await.unwrap();
        assert_eq!(got, Ok(Some(high)), "dial {i}");
    }
    assert_eq!(
        admitted(&c, &url(b), at, Host::default()).await.unwrap(),
        spent(300, false)
    );
    assert_eq!((used(b, at).await, used(a, at).await), ((12, 12), (0, 12)));
    let hour = after(3_600);
    sent(2, 0).count(&c, (high, &url(b)), hour).await;
    assert_eq!(used(b, hour).await, (1, 1));

    // A URL of no relay on a host that has relays: 12 dials go, in the row of the lowest relay of the host, and
    // the 13th waits, as for a relay; the host itself has budget left.
    let first = relay("wss://five.test/a").await;
    relay("wss://five.test/b").await;
    let unknown = url("wss://five.test/unknown");
    for i in 0..12 {
        let got = admitted(&c, &unknown, at, Host::default()).await.unwrap();
        assert_eq!(got, Ok(Some(first)), "dial {i}");
    }
    assert_eq!(
        admitted(&c, &unknown, at, Host::default()).await.unwrap(),
        spent(300, false)
    );
    assert_eq!(used("wss://five.test/a", at).await, (12, 12));
    assert_eq!(used("wss://five.test/b", at).await, (0, 12));
}

// Property: where collect runs, a command leaves an active relay its last 5 connections for the live socket, and says
// so; a relay that is not active has no live socket, so a command takes all 12. Source of truth:
// docs/spec/collect.md#limits, the row "of these, for live only", and the count by hand: 7 of 12 go, and the next one
// 5 min later.
#[tokio::test]
async fn a_command_leaves_live_the_last_connections() {
    let db = TempDb::new().await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let at = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let here = Host {
        collects: true,
        ..Host::default()
    };
    let name = canonical("wss://live.test").unwrap();
    let relay = db.store().relay_id(&name, "operator").await.unwrap();
    let state = async |state: &str| {
        let to = format!("UPDATE relay_url SET state = '{state}'");
        db.postgres().batch_execute(&to).await.unwrap();
    };
    let taken = async || {
        let mut dials = 0;
        loop {
            match admitted(&c, &name, at, here).await.unwrap() {
                Ok(row) => assert_eq!(row, Some(relay)),
                Err(no) => return (dials, no),
            }
            dials += 1;
        }
    };
    c.count_connection(relay, at).await.unwrap();
    state("active").await;
    let spent = |kept| NoClass::Spent {
        until: at + Duration::from_secs(300),
        host: false,
        kept,
    };
    assert_eq!(taken().await, (6, spent(5)));
    let said = super::failure(&name, &spent(5), false).problem;
    assert!(said.title.ends_with("left for a command"), "{}", said.title);
    assert!(
        said.detail
            .contains("but for the last 5, which are for its live socket"),
        "{}",
        said.detail
    );
    state("dormant").await;
    assert_eq!(taken().await, (5, spent(0)));
}

// Property: the problem of a probe that dialled and gave no class names its counts only when `admitted` gave a
// row; a host with no relay in the registry has none. Source of truth: `admitted`, which gives
// `None` for such a host with no row written (`admitted_reads_and_counts_the_budget`).
#[test]
fn problem_names_only_a_written_count() {
    let url = canonical("wss://relay.test").unwrap();
    let refused = NoClass::Refused {
        refusal: Refusal::Notice(RateWord::Rate),
        retry_after_s: None,
    };
    for no in [
        refused,
        NoClass::Proxy,
        NoClass::Tor { asked: 0 },
        NoClass::Tor { asked: 1 },
        NoClass::Unproved,
        NoClass::Clock,
        NoClass::Nothing,
        NoClass::Deadline,
        NoClass::Interrupted,
    ] {
        let (counted, not) = (
            super::failure(&url, &no, true).problem.detail,
            super::failure(&url, &no, false).problem.detail,
        );
        let class = "; no class was written";
        let counts = "; its connections, requests and refusals are counted";
        assert!(counted.ends_with(&format!("{class}{counts}")), "{counted}");
        assert!(not.ends_with(class), "{not}");
    }
}
