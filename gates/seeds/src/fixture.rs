//! The self-tests of `build` and of `pass`: a fixture record with one relay per rule, whose list is computed by hand, in
//! a database pair of its own with every migration and the real users (store's TempDb, on the engines of compose.yaml).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use bigbrotr_store::testkit::TempDb;
use clickhouse::Client;

use crate::list::{self, Exclude};
use crate::pass::{self, Outside, Pass};
use crate::scratch::{Hold, MARK, host};
use crate::{build, file};

/// The hand-computed list. a: 3 declaring authors, the most events of the tie at 3. m and b: 2 new authors each
/// after a, m has more events. f and q: 1 author each (f: an older version whose span reaches into the window; q: a
/// version that only the future rule keeps), f has more events. Then the kind 0 cover: g (2 authors); then i and h,
/// which add no author, by their events.
const WANT: [&str; 8] = [
    "wss://a.example",
    "wss://m.example",
    "wss://b.example",
    "wss://f.example",
    "wss://q.example",
    "wss://g.example",
    "wss://i.example",
    "wss://h.example",
];

/// id, URL, host, secret_path. Every relay that is not on WANT breaks one rule and has an author of its own, so that
/// it would be on the list if the rule were not read.
const RELAYS: [(u32, &str, u32, u8); 22] = [
    (1, "wss://a.example", 1, 0),
    (2, "wss://b.example", 2, 0),
    (3, "wss://a.example/path", 1, 0), // a second URL of host 1
    (4, "wss://c.example", 3, 0),      // answered 8 of 9 attempts
    (5, "wss://d.example", 4, 0),      // an inconsistent history session
    (6, "wss://e.example", 5, 0),      // an alias
    (7, "wss://f.example", 6, 0),
    (8, "wss://g.example", 7, 0),
    (9, "wss://h.example", 8, 0),
    (10, "wss://i.example", 9, 0), // serves only gift wraps
    (
        11,
        "wss://j.example/4f1c8e0b7a2d9c3e5f6a1b8c7d0e9f2a3b4c5d6e7f8091a2b3c4d5e6f708192a",
        10,
        1,
    ), // secret path
    (12, "wss://k.example", 11, 0), // answers every read with auth-required
    (13, "wss://l.example", 12, 0), // no event served in the last 7 days of the window, one announced
    (14, "wss://m.example", 13, 0),
    (15, "wss://n.example", 14, 0), // no history session ended ok
    (16, "wss://q.example", 15, 0),
    (17, "wss://r.example", 16, 0),       // served only after AUTH
    (18, "wss://s.example", 17, 0), // no history session: it was not asked, so it is in no sum of the NIP-77 share
    (19, "wss://t.example", 18, 0), // another URL of its host is on the list of those that asked to leave
    (20, "wss://u.example/inbox", 19, 0), // its host is
    (21, "wss://v.example/yankee-ivory-whiskey", 20, 0), // a path that a bot made up
    (22, "wss://one-two-three.trycloudflare.com", 21, 0), // a quick tunnel
];
/// The relays that asked to leave, in the form of docs/spec/census.md#seeds-exclude.
const EXCLUDED: &str =
    "# A comment line.\n\nwss://t.example/chat  # 2027-01-02 #12\nu.example  # 2027-01-03 #13\n";
/// The header line `nip77_share`. a, e and m have a session of NIP-77 that ended ok, and 13 of the 37 copies on the
/// relays with a history session; with one URL per host, the shortest, the copy of a.example/path is not counted: 13 of
/// 36. A sum with the copy of s would be 13 of 38.
const NIP77_SHARE: &str = "0.35 0.36";

/// A relay that no relay of the fixture is: the newer versions list it.
const W: &str = "wss://zzz.example";

fn hx(tag: u8, n: u32) -> String {
    format!("{tag:02x}{n:062x}")
}
fn pk(n: u32) -> String {
    hx(0xaa, n)
}

struct Event {
    kind: u16,
    pubkey: String,
    created_at: u64,
    id: String,
    tags: Vec<Vec<String>>,
}

/// What the fixture record holds, for the numbers that the checks compute without `build`.
struct Record {
    window: (u64, u64),
    served: HashMap<u32, Vec<String>>,
    events: Vec<Event>,
}

/// Writes the fixture record into the database of `ch`.
async fn record(ch: &Client) -> Result<Record, String> {
    let (f, t) = build::parse_window("2027-01-11T18:00Z..2027-01-19T18:00Z")?;
    // The window is 8 days, so "the last 7 days" is a part of it; what happens in it happens in its last 6 h.
    let b = t - 6 * 3600;
    let day = 86_400;
    let exec = |sql: String| async move {
        ch.query(&sql)
            .execute()
            .await
            .map_err(|e| format!("fixture: {e}"))
    };
    let at = |s: u64| format!("toDateTime64({s}, 3, 'UTC')");

    exec(format!(
        "INSERT INTO relay_urls (id, url, network, host, norm_version, secret_path, discovered_at, discovered_source) VALUES {}",
        RELAYS
            .iter()
            .map(|(id, url, host, secret)| format!("({id}, '{url}', 'clearnet', {host}, 1, {secret}, {}, 'operator')", at(f - day)))
            .collect::<Vec<_>>()
            .join(", ")
    ))
    .await?;
    let mut log: Vec<String> = RELAYS
        .iter()
        .map(|r| {
            format!(
                "({}, {}, '', 'active', 'unknown', '', 0, 'validated', 0)",
                r.0,
                at(f - day)
            )
        })
        .collect();
    log.push(format!(
        "(6, {}, 'active', 'alias', '', '', 1, 'alias', 0)",
        at(f - 3600)
    ));
    exec(format!(
        "INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, round_outcome, alias_of, reason, round) VALUES {}",
        log.join(", ")
    ))
    .await?;

    // Rounds 1 to 10 are ok, 30 min apart; round 11 failed the canary, so nothing of it is relay evidence.
    let round_at = |r: u64| b + (r - 1) * 1800 + 60;
    exec(format!(
        "INSERT INTO rounds (round, monitor, started, finished, canary, status, subjects) VALUES {}",
        (1..=11)
            .map(|r| {
                let (canary, status) = if r == 11 { ("fail", "unknown") } else { ("ok", "ok") };
                format!("({r}, 1, {}, {}, '{canary}', '{status}', 17)", at(round_at(r)), at(round_at(r) + 30))
            })
            .collect::<Vec<_>>()
            .join(", ")
    ))
    .await?;
    // The census worked all the time of the window: a round each 5 min, whose checks say nothing here.
    exec(format!(
        "INSERT INTO rounds (round, monitor, started, finished, canary, status, subjects) \
         SELECT 100 + number, 1, toDateTime64({f} + number * 300, 3, 'UTC'), toDateTime64({f} + (number + 1) * 300, 3, 'UTC'), \
                'ok', 'ok', 17 FROM numbers({})",
        (t - f) / 300
    ))
    .await?;
    // Checks: open and read of every relay in every round, but these. Columns: type, relay, round, method,
    // status, reason, http_status, auth_challenge.
    let mut checks = Vec::new();
    let check = |checks: &mut Vec<String>,
                 ty: &str,
                 relay: u32,
                 round: u64,
                 method: u8,
                 status: &str,
                 reason: &str,
                 http: &str| {
        let host = RELAYS.iter().find(|r| r.0 == relay).map_or(0, |r| r.2);
        let when = if round == 0 {
            b + 7200
        } else {
            round_at(round) + 1
        };
        checks.push(format!(
            "('{ty}', {host}, {relay}, {}, {round}, 1, {method}, '{status}', '{reason}', {http}, 0)",
            at(when)
        ));
    };
    for &(relay, ..) in &RELAYS {
        for round in 1..=10u64 {
            match (relay, round) {
                (4, 1) => check(
                    &mut checks,
                    "open",
                    relay,
                    round,
                    1,
                    "fail",
                    "timeout",
                    "NULL",
                ),
                (2, 1) => {
                    check(&mut checks, "open", relay, round, 1, "ok", "", "NULL");
                    check(
                        &mut checks,
                        "read",
                        relay,
                        round,
                        1,
                        "fail",
                        "timeout",
                        "NULL",
                    );
                }
                // a: a pace skip and a refused upgrade are no attempt: 8 of 8, not 8 of 10.
                (1, 3) => check(
                    &mut checks,
                    "open",
                    relay,
                    round,
                    1,
                    "skip",
                    "monitor",
                    "NULL",
                ),
                (1, 4) => check(&mut checks, "open", relay, round, 1, "fail", "http", "429"),
                // m: a read of status unknown and a refused read are no attempt: 8 of 8.
                (14, 5) => {
                    check(&mut checks, "open", relay, round, 1, "ok", "", "NULL");
                    check(
                        &mut checks,
                        "read",
                        relay,
                        round,
                        1,
                        "unknown",
                        "monitor",
                        "NULL",
                    );
                }
                // c: so is one that `blocked:` closed: 8 of 9, not 9 of 10.
                (14, 6) | (4, 2) => {
                    check(&mut checks, "open", relay, round, 1, "ok", "", "NULL");
                    check(
                        &mut checks,
                        "read",
                        relay,
                        round,
                        1,
                        "fail",
                        if relay == 4 {
                            "blocked"
                        } else {
                            "rate-limited"
                        },
                        "NULL",
                    );
                }
                (12, _) => {
                    check(&mut checks, "open", relay, round, 1, "ok", "", "NULL");
                    check(
                        &mut checks,
                        "read",
                        relay,
                        round,
                        1,
                        "fail",
                        "auth-required",
                        "NULL",
                    );
                }
                _ => {
                    check(&mut checks, "open", relay, round, 1, "ok", "", "NULL");
                    check(&mut checks, "read", relay, round, 1, "ok", "", "NULL");
                }
            }
        }
    }
    // b: a failed open in the round that failed the canary, and three failed connections of collect: no census
    // attempt, else b would answer 9 of 14.
    check(&mut checks, "open", 2, 11, 1, "fail", "timeout", "NULL");
    for _ in 0..3 {
        check(&mut checks, "open", 2, 0, 128, "fail", "timeout", "NULL");
    }
    exec(format!(
        "INSERT INTO checks (type, host, relay_url_id, at, round, monitor, method, status, reason, http_status, auth_challenge) VALUES {}",
        checks.join(", ")
    ))
    .await?;

    // History sessions: one ok per relay but s; d also one inconsistent, of NIP-77; n only one interrupted. Those of a, e
    // and m are of NIP-77.
    let mut sessions = Vec::new();
    for &(relay, ..) in RELAYS.iter().filter(|r| r.0 != 18) {
        let status = if relay == 15 { "interrupted" } else { "ok" };
        let method = if [1, 6, 14].contains(&relay) {
            "neg"
        } else {
            "req"
        };
        sessions.push((relay, method, status));
    }
    sessions.push((5, "neg", "inconsistent"));
    exec(format!(
        "INSERT INTO sessions (id, relay, access, method, started, ended, status) VALUES {}",
        sessions
            .iter()
            .enumerate()
            .map(|(i, (relay, method, status))| format!(
                "({}, {relay}, 'anon', '{method}', {}, {}, '{status}')",
                i + 1,
                at(b + 600 + i as u64),
                at(b + 700 + i as u64)
            ))
            .collect::<Vec<_>>()
            .join(", ")
    ))
    .await?;

    // Events. x1 to x30: kind 1 in the last 6 h of the window; w1, w2: gift wraps of key G there; x0: in the window,
    // 7 days before its end.
    let mut events: Vec<Event> = Vec::new();
    let ev = |kind: u16, pubkey: String, created_at: u64, id: String, tags: &[&[&str]]| Event {
        kind,
        pubkey,
        created_at,
        id,
        tags: tags
            .iter()
            .map(|t| t.iter().map(|s| (*s).to_owned()).collect())
            .collect(),
    };
    for n in 0..=32u32 {
        let when = if n == 0 {
            b - 7 * day
        } else {
            b + 60 * u64::from(n)
        };
        events.push(ev(1, pk(1), when, hx(0x11, n), &[]));
    }
    events.push(ev(
        1059,
        hx(0x99, 1),
        b + 3000,
        hx(0x12, 1),
        &[&["p", &pk(1)]],
    ));
    events.push(ev(
        1059,
        hx(0x99, 1),
        b + 3060,
        hx(0x12, 2),
        &[&["p", &pk(1)]],
    ));
    // Kind 0 of K1 to K4; K3 also has a kind 10002, so it is no kind 0 author; K4's kind 0 is only announced.
    for k in 101..=104 {
        events.push(ev(0, pk(k), f - 10 * day, hx(0x13, k), &[]));
    }
    // Kind 10002 versions: (author, created_at, id, r tags).
    let versions: Vec<(u32, u64, String, Vec<&[&str]>)> = vec![
        // P1: a in four forms that are one canonical URL or none, and malformed tags.
        (
            1,
            f - 5 * day,
            hx(0x21, 1),
            vec![
                &["r", "wss://a.example"],
                &["r", "WSS://A.EXAMPLE/"],
                &["r", "https://a.example"],
                &["r", "wss://user:pw@a.example"],
                &["r", "wss://192.168.1.1"],
                &["r"],
                &["r", "wss://a.example", "write"],
            ],
        ),
        (
            2,
            f - 5 * day,
            hx(0x21, 2),
            vec![&["r", "wss://a.example", "write"]],
        ),
        (
            3,
            f - 5 * day,
            hx(0x21, 3),
            vec![&["r", "wss://a.example"], &["r", "wss://b.example"]],
        ),
        (4, f - 5 * day, hx(0x21, 4), vec![&["r", "wss://b.example"]]),
        (
            10,
            f - 5 * day,
            hx(0x21, 10),
            vec![&["r", "wss://b.example"]],
        ),
        (
            21,
            f - 5 * day,
            hx(0x21, 21),
            vec![&["r", "wss://b.example", "read"]],
        ), // read only: no declaration
        (
            5,
            f - 5 * day,
            hx(0x21, 5),
            vec![&["r", "wss://a.example/path"]],
        ),
        (8, f - 5 * day, hx(0x21, 8), vec![&["r", "wss://m.example"]]),
        (9, f - 5 * day, hx(0x21, 9), vec![&["r", "wss://m.example"]]),
        // P6: the version that lists f holds until a version after the window: it overlaps the window.
        (
            6,
            f - 10 * day,
            hx(0x21, 6),
            vec![&["r", "wss://f.example"]],
        ),
        (6, t + day / 2, hx(0x22, 6), vec![&["r", W]]),
        // P7: the version that lists f ended a day before the window.
        (
            7,
            f - 10 * day,
            hx(0x21, 7),
            vec![&["r", "wss://f.example"]],
        ),
        (7, f - day, hx(0x22, 7), vec![&["r", W]]),
        // P11: the version after the one that lists q came more than a day before its created_at: it does not
        // compete (the future rule), so the version that lists q still holds.
        (
            11,
            f - 10 * day,
            hx(0x21, 11),
            vec![&["r", "wss://q.example"]],
        ),
        (11, f - day, hx(0x22, 11), vec![&["r", W]]),
        // P20: two versions with one created_at, inside the window; the lowest id wins, the other lists h and
        // holds no time.
        (20, b + 600, hx(0x23, 1), vec![&["r", W]]),
        (20, b + 600, hx(0x23, 2), vec![&["r", "wss://h.example"]]),
        (103, f - 20 * day, hx(0x21, 103), vec![&["r", W]]),
        // The relays that break a rule: each has an author of its own.
        (
            13,
            f - 5 * day,
            hx(0x21, 13),
            vec![&["r", "wss://e.example"]],
        ),
        (
            14,
            f - 5 * day,
            hx(0x21, 14),
            vec![&["r", "wss://c.example"]],
        ),
        (
            15,
            f - 5 * day,
            hx(0x21, 15),
            vec![&["r", "wss://d.example"]],
        ),
        (16, f - 5 * day, hx(0x21, 16), vec![&["r", RELAYS[10].1]]),
        (
            17,
            f - 5 * day,
            hx(0x21, 17),
            vec![&["r", "wss://k.example"]],
        ),
        (
            18,
            f - 5 * day,
            hx(0x21, 18),
            vec![&["r", "wss://l.example"]],
        ),
        (
            19,
            f - 5 * day,
            hx(0x21, 19),
            vec![&["r", "wss://n.example"]],
        ),
        (
            22,
            f - 5 * day,
            hx(0x21, 22),
            vec![&["r", "wss://r.example"]],
        ),
        (
            23,
            f - 5 * day,
            hx(0x21, 23),
            vec![&["r", "wss://s.example"]],
        ),
        (
            24,
            f - 5 * day,
            hx(0x21, 24),
            vec![&["r", "wss://t.example"]],
        ),
        (
            25,
            f - 5 * day,
            hx(0x21, 25),
            vec![&["r", "wss://u.example/inbox"]],
        ),
    ];
    for (author, created_at, id, tags) in &versions {
        events.push(ev(10002, pk(*author), *created_at, id.clone(), tags));
    }
    // One event of the groups app and other, with no sighting.
    events.push(ev(30078, pk(1), f - 30 * day, hx(0x14, 1), &[&["d", "x"]]));
    events.push(ev(30023, pk(1), f - 30 * day, hx(0x14, 2), &[&["d", "y"]]));
    let insert_day = t / day;
    exec(format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) VALUES {}",
        events
            .iter()
            .map(|e| {
                let tags: Vec<String> = e
                    .tags
                    .iter()
                    .map(|t| format!("[{}]", t.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(",")))
                    .collect();
                format!(
                    "({}, unhex('{}'), {}, unhex('{}'), unhex(repeat('00', 64)), [{}], 'text of the event', 17, 'full', {insert_day})",
                    e.kind, e.pubkey, e.created_at, e.id, tags.join(",")
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    ))
    .await?;

    // Sightings: relay -> the events it has a sighting of. All `live`, but r only after AUTH and l's x1 by `neg`:
    // l served x0 only, in the window and before its last 7 days, and in them only announced x1, which is not
    // served (collect.md#nip77).
    let x = |ns: &[u32]| ns.iter().map(|&n| hx(0x11, n)).collect::<Vec<_>>();
    let mut served: HashMap<u32, Vec<String>> = HashMap::new();
    served.insert(1, x(&[1, 2, 3, 4, 5]));
    served.insert(2, x(&[1, 6]));
    served.insert(3, x(&[1]));
    served.insert(4, x(&[17]));
    served.insert(5, x(&[18]));
    served.insert(6, x(&[19, 20, 21, 22, 23]));
    served.insert(7, x(&[10, 11, 12, 13]));
    served.insert(8, x(&[15]));
    served.insert(9, x(&[16]));
    served.insert(10, vec![hx(0x12, 1), hx(0x12, 2)]);
    served.insert(11, x(&[24]));
    served.insert(12, x(&[25]));
    served.insert(14, x(&[7, 8, 9]));
    served.insert(15, x(&[26]));
    served.insert(13, x(&[0, 1]));
    served.insert(16, x(&[14]));
    served.insert(17, x(&[27]));
    served.insert(18, x(&[28]));
    served.insert(19, x(&[29]));
    served.insert(20, x(&[30]));
    served.insert(21, x(&[31]));
    served.insert(22, x(&[32]));
    let by_id: HashMap<&str, &Event> = events.iter().map(|e| (e.id.as_str(), e)).collect();
    let mut rows = Vec::new();
    let mut sighting = |relay: u32, e: &Event, first_seen: u64, method: &str| {
        rows.push(format!(
            "({}, unhex('{}'), {relay}, '{method}', 0, {}, {insert_day}, {})",
            e.created_at,
            e.id,
            at(first_seen),
            e.kind
        ));
    };
    for (&relay, ids) in &served {
        for id in ids {
            let e = by_id[id.as_str()];
            let method = match relay {
                17 => "req_auth",
                13 if *id == hx(0x11, 1) => "neg",
                _ => "live",
            };
            sighting(relay, e, e.created_at + 1, method);
        }
    }
    // g served the kind 0 of K1 and K2, h of K1 and K3. h only announced the kind 0 of K4: if it counted, h would
    // add an author and come before i.
    for (relay, k, method) in [
        (8, 101, "live"),
        (8, 102, "live"),
        (9, 101, "live"),
        (9, 103, "live"),
        (9, 104, "neg"),
    ] {
        sighting(relay, by_id[hx(0x13, k).as_str()], b + 4000, method);
    }
    // The 10002 of P11 that does not compete arrived three days before the window.
    sighting(4, by_id[hx(0x22, 11).as_str()], f - 3 * day, "live");
    exec(format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, insert_day, kind) VALUES {}",
        rows.join(", ")
    ))
    .await?;
    Ok(Record {
        window: (f, t),
        served,
        events,
    })
}

/// `passing` on the forms that it takes and on those that it leaves.
fn passing_self_test() -> Result<(), String> {
    for (address, want) in [
        ("wss://one-two-three.trycloudflare.com", true),
        ("wss://a.ngrok-free.app/relay", true),
        ("wss://203-0-113-7.sslip.io", true),
        ("ws://1.1.1.1:4848", true),
        ("wss://a.example/lantern", true),
        ("wss://a.example/yankee-ivory-whiskey", true),
        ("wss://a.example/chat/alpha-prism", true),
        ("wss://trycloudflare.com", false),
        ("wss://nottrycloudflare.com", false),
        ("wss://lantern.example", false),
        ("wss://a.example", false),
        ("wss://a.example/inbox", false),
        ("wss://a.example/nostr-relay", false),
        ("wss://a.example/r/infinity-appels", false),
        ("wss://a.example/lantern/inbox", false),
    ] {
        let url =
            bigbrotr_core::url::canonical(address).map_err(|e| format!("{address}: {e:?}"))?;
        if list::passing(&url) != want {
            return Err(format!("passing({address}) is not {want}"));
        }
    }
    Ok(())
}

/// The self-test of `build`.
pub async fn run() -> Result<String, String> {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    let record = record(ch).await?;
    let window = record.window;
    passing_self_test()?;
    let exclude = Exclude::parse(EXCLUDED)?;
    let now = 1_800_000_000;
    let staging =
        "/data/staging · bigbrotr 0.3.0 · commit 4e1a9c2d0b7f61e5a3c8d92b40f6e1a7c3b5d809";
    let hold = build::may_build(ch).await?;
    // The engine drops no table of more than 1 byte for this client, as it drops none of more than 50 GB for each other
    // one.
    let small = ch
        .clone()
        .with_setting("max_table_size_to_drop", "1")
        .with_setting("max_partition_size_to_drop", "1");
    let (text, summary) = build::build(&small, &hold, window, staging, &exclude, now).await?;
    check_list(&text, &record, now, staging)?;
    if !summary.contains(", name that does not last or path of a bot 2,") {
        return Err(format!(
            "build self-test: want 2 URLs that do not last: {summary}"
        ));
    }
    leftover(ch).await?;

    // The two relays that asked to leave are on the list of a file that does not name them: only the file keeps them out.
    // A job is in the middle of its run: 1 MB in a working table is no part of the bytes per event.
    ch.query(
        "CREATE TABLE author_relay_part ENGINE = MergeTree ORDER BY n \
         AS SELECT number AS n, randomString(100) AS t FROM numbers(10000)",
    )
    .execute()
    .await
    .map_err(|e| format!("the working table: {e}"))?;
    let (all, _) = build::build(ch, &hold, window, staging, &Exclude::default(), now).await?;
    let total = |text: &str| -> f64 {
        let line = text
            .lines()
            .find_map(|l| l.strip_prefix("# bytes: total 1 "));
        line.and_then(|n| n.parse().ok()).unwrap_or(0.0)
    };
    if total(&all) <= 0.0 || total(&all) > 2.0 * total(&text) {
        return Err(format!(
            "build self-test: the total counts a working table:\n{all}"
        ));
    }
    for url in [RELAYS[18].1, RELAYS[19].1] {
        if !all.contains(&format!("{url}  # ")) {
            return Err(format!("build self-test: {url} breaks another rule too"));
        }
    }
    // The first hours of the window, in which nothing passed, and windows that the census did not measure to 90%: with a
    // day of 9 before its first round (the other 8 and the ten rounds of half a minute), and with no round at all.
    let (from, to, day) = (window.0, window.1, 86_400);
    for (window, says) in [
        ((from, from + 6 * 3600), "the list has no relay"),
        (
            (from - day, to),
            "the census measured 11525 min of the 12960",
        ),
        (
            (from - 30 * day, to - 30 * day),
            "the census measured 0 min",
        ),
    ] {
        match build::build(ch, &hold, window, staging, &exclude, now).await {
            Err(e) if e.contains(says) => {}
            other => {
                return Err(format!(
                    "build self-test: want an error with {says:?}: {:?}",
                    other.map(|r| r.1)
                ));
            }
        }
    }
    grows(ch, &hold, window, staging, &exclude, now).await?;

    // The reader user, with its real grants (migrations/clickhouse/access.sql): it reads the record but may
    // not create the scratch database, so the run fails and an old file stays whole.
    let dir = file::scratch("build")?;
    let out = dir.join("seeds.txt");
    file::replace_text(&out, &text)?;
    let reader = db.clickhouse_as(&db.reader().await);
    match build::build(&reader, &hold, window, staging, &exclude, now).await {
        Err(e) if e.contains("scratch database") => {}
        other => {
            return Err(format!(
                "build self-test: the reader user gave {:?}",
                other.map(|r| r.1)
            ));
        }
    }
    if std::fs::read_to_string(&out).map_err(|e| e.to_string())? != text {
        return Err("build self-test: the old file changed".to_owned());
    }
    leftover(ch).await?;
    fs::write(dir.join("excluded.txt"), EXCLUDED).map_err(|e| e.to_string())?;
    alone(&db, hold, &dir).await?;
    std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(format!("build self-test ok: {summary}"))
}

/// One run at a time has the scratch database, and none drops one that is not proven to be a copy of this tool on this
/// host: while a run measures, another one ends at once and leaves the copy; a killed run frees the record, and the next
/// run drops its copy; a database of somebody else, or of a run of another host, stays with its rows. `dir` holds the list
/// of the relays that asked to leave.
async fn alone(db: &TempDb, mut hold: Hold, dir: &Path) -> Result<(), String> {
    let ch = db.clickhouse();
    let (name, lock) = (hold.name.clone(), hold.path.clone());
    let says = |got: Result<Hold, String>, words: &[&str]| match got {
        Err(e) if words.iter().all(|w| e.contains(w)) => Ok(()),
        other => Err(format!(
            "build self-test: want an error with {words:?}: {:?}",
            other.map(|_| "a hold")
        )),
    };
    let sql =
        |sql: String| async move { ch.query(&sql).execute().await.map_err(|e| e.to_string()) };
    says(
        build::may_build(ch).await,
        &["another run", "changed nothing"],
    )?;
    // A run whose installation got new engines meanwhile has no hold on them: it makes no copy there, and drops none.
    let server = std::mem::replace(&mut hold.server, "another".to_owned());
    for there in [false, true] {
        for got in [hold.make(ch).await, hold.discard(ch).await] {
            match got {
                Err(e) if e.contains("has new engines") => {}
                got => return Err(format!("build self-test: on new engines: {got:?}")),
            }
        }
        if there {
            break;
        }
        leftover(ch).await?;
        hold.server.clone_from(&server);
        hold.make(ch).await?;
        hold.server = "another".to_owned();
    }
    hold.server = server;
    hold.discard(ch).await?;
    leftover(ch).await?;
    drop(hold);

    // A run of its own process, stopped by a signal while it measures a group: it holds the record and goes no further.
    // Its first look at the record makes no table.
    let mut first = Killed(process(db, dir)?);
    let table = "SELECT count() FROM system.tables WHERE database = {n:String}";
    loop {
        let table = ch.query(table).param("n", name.as_str());
        if table.fetch_one::<u64>().await.map_err(|e| e.to_string())? > 0 {
            break;
        }
        if let Some(status) = first.0.try_wait().map_err(|e| e.to_string())? {
            return Err(format!(
                "build self-test: the first run was not seen at work, {status}"
            ));
        }
    }
    first.signal("STOP")?;
    let copy = || async {
        let mark =
            "SELECT concat(toString(uuid), comment) FROM system.databases WHERE name = {n:String}";
        let found = ch.query(mark).param("n", name.as_str());
        found
            .fetch_one::<String>()
            .await
            .map_err(|e| format!("the copy of the first run: {e}"))
    };
    let made = copy().await?;
    says(
        build::may_build(ch).await,
        &["another run", &lock.display().to_string()],
    )?;
    if copy().await? != made || !made.contains(MARK) {
        return Err("build self-test: the copy of a run at work changed".to_owned());
    }
    first.signal("KILL")?;
    first.0.wait().map_err(|e| e.to_string())?;
    if copy().await? != made {
        return Err("build self-test: the killed run left no copy".to_owned());
    }
    drop(build::may_build(ch).await?);
    leftover(ch).await?;

    // Somebody else's: with no mark, with another comment, with the bare word; and that of a run of another host.
    let here = host()?;
    let of_run = format!("{MARK}: run 7 on not-{here} since 2027-01-19T18:00Z");
    for (comment, words) in [
        ("", ["no mark of this tool", "RENAME DATABASE"]),
        ("a study", ["no mark of this tool", "RENAME DATABASE"]),
        (MARK, ["no mark of this tool", "RENAME DATABASE"]),
        (&of_run, ["is not of this host", &of_run[MARK.len() + 2..]]),
    ] {
        sql(format!("CREATE DATABASE {name} COMMENT '{comment}'")).await?;
        let rows = "ENGINE = MergeTree ORDER BY number AS SELECT number FROM numbers(9)";
        sql(format!("CREATE TABLE {name}.encrypted {rows}")).await?;
        says(build::may_build(ch).await, &words)?;
        let count = ch.query(&format!("SELECT count() FROM {name}.encrypted"));
        let left: u64 = count.fetch_one().await.map_err(|e| e.to_string())?;
        if left != 9 {
            return Err(format!(
                "build self-test: {comment:?} kept {left} of 9 rows"
            ));
        }
        sql(format!("DROP DATABASE {name} SYNC")).await?;
    }
    // The file of a record that is no more.
    fs::remove_file(&lock).map_err(|e| e.to_string())
}

/// `build` as a person starts it, on the record of `db`, in a process of its own.
fn process(db: &TempDb, dir: &Path) -> Result<Child, String> {
    let admin = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
        .args(["build", "--window", "2027-01-11T18:00Z..2027-01-19T18:00Z"])
        .args(["--bigbrotr-version", "0.3.0", "--commit", &"0".repeat(40)])
        .arg("--exclude")
        .arg(dir.join("excluded.txt"))
        .arg("--out")
        .arg(dir.join("killed.txt"))
        .env(
            "BIGBROTR_CLICKHOUSE_URL",
            format!("{}/{}", admin.trim_end_matches('/'), db.name()),
        )
        .spawn()
        .map_err(|e| e.to_string())
}

/// A process that does not outlive its test.
struct Killed(Child);

impl Killed {
    fn signal(&self, name: &str) -> Result<(), String> {
        let pid = self.0.id().to_string();
        let sent = Command::new("kill").args(["-s", name, &pid]).status();
        match sent.map_err(|e| e.to_string())?.success() {
            true => Ok(()),
            false => Err(format!(
                "build self-test: SIG{name} did not reach the first run"
            )),
        }
    }
}

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A record that gets events while the groups are measured, as that of an installation at work: the four shares add up to
/// 1, else the binary refuses the bytes of the list.
async fn grows(
    ch: &Client,
    hold: &Hold,
    window: (u64, u64),
    staging: &str,
    exclude: &Exclude,
    now: u64,
) -> Result<(), String> {
    let more = async {
        for n in 0u64.. {
            let insert = ch.query(&format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
                 SELECT 1, unhex(repeat('bb', 32)), 1000000000 + {n}, unhex(leftPad(hex({n} * 100 + number), 64, '0')), \
                        unhex(repeat('00', 64)), [], 'more', 4, 'full', 11000 FROM numbers(100)"
            ));
            insert.execute().await.map_err(|e| e.to_string())?;
        }
        Ok::<(), String>(())
    };
    let (text, _) = tokio::select! {
        built = build::build(ch, hold, window, staging, exclude, now) => built?,
        ended = more => return Err(format!("build self-test: the inserts ended: {ended:?}")),
    };
    let head = list::header(&text);
    let shares = head.iter().filter(|(k, _)| k == "bytes").take(4);
    let shares = shares.filter_map(|(_, v)| v.split(' ').nth(1)?.parse::<f64>().ok());
    let sum: f64 = shares.sum();
    if (sum - 1.0).abs() > 0.005 {
        return Err(format!(
            "build self-test: the shares of a record that grows add up to {sum}\n{text}"
        ));
    }
    Ok(())
}

/// The scratch database of the record of `ch`: a name of the test's own pair, so the tests remove what a killed one leaves
/// (`pair_of_database` of `crates/store/src/testkit.rs`).
async fn scratch(ch: &Client) -> Result<String, String> {
    let name = ch.query("SELECT concat(currentDatabase(), '_seeds')");
    name.fetch_one().await.map_err(|e| e.to_string())
}

/// No scratch database of this record stayed.
async fn leftover(ch: &Client) -> Result<(), String> {
    let name = scratch(ch).await?;
    let left: u64 = ch
        .query("SELECT count() FROM system.databases WHERE name = {n:String}")
        .param("n", name.as_str())
        .fetch_one()
        .await
        .map_err(|e| e.to_string())?;
    match left {
        0 => Ok(()),
        _ => Err(format!(
            "build self-test: the scratch database {name} stayed"
        )),
    }
}

/// The file against the hand-computed list and against numbers computed here from the fixture alone.
fn check_list(text: &str, record: &Record, now: u64, staging: &str) -> Result<(), String> {
    let Record {
        window: (f, t),
        served,
        events,
    } = record;
    let (f, t) = (*f, *t);
    let fail = |what: String| Err(format!("build self-test: {what}\n{text}"));
    let lines = list::rows(text)?;
    let urls: Vec<&str> = lines.iter().map(|l| l.0.as_str()).collect();
    if urls != WANT {
        return fail(format!("the list is {urls:?}, want {WANT:?}"));
    }

    // Header: every key of the example of census.md#seeds, in its order, and the criteria line as it is there.
    let spec = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/spec/census.md"
    ))
    .map_err(|e| format!("read census.md: {e}"))?;
    let example: Vec<(String, String)> = list::header(
        spec.split("<a id=\"seeds\"></a>")
            .nth(1)
            .and_then(|s| s.split("```").nth(1))
            .unwrap_or_default(),
    );
    let head = list::header(text);
    let keys = |h: &[(String, String)]| h.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
    if keys(&example) != list::HEADER || keys(&head) != keys(&example) {
        return fail(format!(
            "the header keys are {:?}, census.md has {:?}",
            keys(&head),
            keys(&example)
        ));
    }
    let value = |k: &str| {
        head.iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };
    let spec_value = |k: &str| {
        example
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };
    if value("criteria") != spec_value("criteria") {
        return fail("the criteria line differs from census.md".to_owned());
    }
    if value("date") != file::date(now) || value("staging") != staging {
        return fail("the date or staging line".to_owned());
    }
    if value("window") != "2027-01-11T18:00Z/2027-01-19T18:00Z" {
        return fail("the window line".to_owned());
    }

    // The events of the window, from the fixture.
    let in_window: BTreeSet<&str> = events
        .iter()
        .filter(|e| {
            e.created_at >= f && e.created_at < t && served.values().flatten().any(|id| *id == e.id)
        })
        .map(|e| e.id.as_str())
        .collect();
    let total = in_window.len() as f64;
    let pairs: usize = served
        .values()
        .map(|ids| {
            ids.iter()
                .filter(|id| in_window.contains(id.as_str()))
                .count()
        })
        .sum();
    if value("network_rate") != format!("{:.0}", total / ((t - f) as f64 / 86_400.0)) {
        return fail(format!("network_rate, want {total} events in the window"));
    }
    if value("relays_per_event") != format!("{:.2}", pairs as f64 / total) {
        return fail(format!(
            "relays_per_event, want {pairs} pairs over {total} events"
        ));
    }

    if value("nip77_share") != NIP77_SHARE {
        return fail(format!("nip77_share, want {NIP77_SHARE}"));
    }

    // Bytes: the share of each group from the fixture's kinds; a group with events has bytes; total and text.
    let group = |k: u16| match k {
        4 | 13 | 445 | 1059 | 1234 | 7374..=7376 | 10013 | 17375 | 30024 | 31234 => "encrypted",
        30078 | 1000 | 334 => "app",
        0 | 1 | 3 | 5 | 6 | 7 | 9735 | 10002 => "social",
        _ => "other",
    };
    let bytes: Vec<Vec<&str>> = head
        .iter()
        .filter(|(k, _)| k == "bytes")
        .map(|(_, v)| v.split(' ').collect())
        .collect();
    for (i, name) in ["encrypted", "app", "social", "other"].iter().enumerate() {
        let n = events.iter().filter(|e| group(e.kind) == *name).count() as f64;
        let share = format!("{:.3}", n / events.len() as f64);
        let per_event: f64 = bytes[i].get(2).and_then(|b| b.parse().ok()).unwrap_or(0.0);
        if bytes[i].first() != Some(name)
            || bytes[i].get(1) != Some(&share.as_str())
            || per_event <= 0.0
            || bytes[i].get(3) != Some(&"0")
        {
            return fail(format!(
                "the bytes line of {name}: want share {share}, bytes above 0 and no large content"
            ));
        }
    }
    let total_bytes: f64 = bytes[4].get(2).and_then(|b| b.parse().ok()).unwrap_or(0.0);
    if bytes[4][..2] != ["total", "1"] || total_bytes <= 0.0 {
        return fail("the bytes line of total".to_owned());
    }
    let text = ["text", "text_all"].map(|key| -> Vec<f64> {
        let values = value(key).split(' ').filter_map(|v| v.parse().ok());
        values.collect()
    });
    // The content of every event is the same 17 bytes: as many or more before compression, fewer after. The readable
    // kinds are a part of the kinds.
    let [[of_text, packed], [of_all, all_packed]] = [&text[0][..], &text[1][..]] else {
        return fail("the text lines".to_owned());
    };
    let is_packed = |of: &f64| *of > 0.0 && *of < 17.0;
    if *of_all < 17.0
        || !(1.0..*of_all).contains(of_text)
        || ![packed, all_packed].into_iter().all(is_packed)
    {
        return fail(format!("the text lines: {text:?}"));
    }

    // Per line: the share of the window's events that lines 1 to N served, and the mean of those N relays per
    // event, from the fixture.
    let id_of = |url: &str| RELAYS.iter().find(|r| r.1 == url).map_or(0, |r| r.0);
    let mut covered: BTreeSet<&str> = BTreeSet::new();
    let mut copies = 0usize;
    for (n, (url, share, mean)) in lines.iter().enumerate() {
        let ids: Vec<&str> = served[&id_of(url)]
            .iter()
            .map(String::as_str)
            .filter(|id| in_window.contains(id))
            .collect();
        copies += ids.len();
        covered.extend(ids);
        let want_share = covered.len() as f64 / total;
        let want_mean = copies as f64 / covered.len() as f64;
        if (share - want_share).abs() > 0.000_001 || (mean - want_mean).abs() > 0.000_001 {
            return fail(format!(
                "line {}: {share} {mean}, want {want_share:.6} {want_mean:.6}",
                n + 1
            ));
        }
    }
    Ok(())
}

/// The program of the test in place of `./bigbrotr`: it prints the documents that lie beside it, and keeps each call and
/// each URL that `relay add` got. With a file `breaks`, `relay add` fails from its second call on.
const PROGRAM: &str = r#"#!/bin/sh
cd "$(dirname "$0")" || exit 9
echo "$*" >> calls
case "$1 $2" in
  'installation --json') cat installation.json ;;
  'events --kind') cat events.json ;;
  'relay list') cat relays.json ;;
  'relay add')
    if [ -s asked ] && [ -e breaks ]; then exit 1; fi
    cat >> asked
    echo '{"format":"bigbrotr.relay.add/1","ok":true,"items":[],"counts":{"added":1,"known":0,"waiting":0,"failed":0,"rejected":0,"repeated":0,"taken":0},"listed":null}' ;;
  *) exit 2 ;;
esac
"#;

/// One wait of a run of the test.
enum Wait {
    /// The run ends in it, as Ctrl-C does.
    Stop,
    /// The installation has another build after it, with this `meta`.
    Build(String),
}

/// The clock of the test: a wait goes on at once. The waits of `plan` come first, each by the time it asks for; those
/// after them go on by a day.
struct Stage {
    now: Cell<u64>,
    plan: RefCell<VecDeque<Wait>>,
    folder: PathBuf,
}

impl Outside for Stage {
    fn now(&self) -> u64 {
        self.now.get()
    }

    async fn wait(&self, seconds: u64) -> Result<(), String> {
        let wait = self.plan.borrow_mut().pop_front();
        let day = if wait.is_none() { 86_400 } else { seconds };
        self.now.set(self.now.get() + seconds.max(day));
        match wait {
            Some(Wait::Stop) => Err("stopped".to_owned()),
            Some(Wait::Build(meta)) => {
                fs::write(self.folder.join("installation.json"), meta).map_err(|e| e.to_string())
            }
            None => Ok(()),
        }
    }

    fn cdn(&self, out: &Path) -> Result<String, String> {
        pass::ranges(out)?; // what a real pass gives to the command
        file::replace_text(out, "# date: 2027-01-19\n")?;
        Ok("cdn: the lists of the test".to_owned())
    }
}

fn fail(what: &str, got: &dyn std::fmt::Debug) -> Result<String, String> {
    Err(format!("pass self-test: {what}: {got:?}"))
}

/// The self-test of `pass`: a pass that ends in its second `relay add`, goes on, starts its window again for another
/// build of the installation, ends in the wait, goes on and writes both files; and what a pass refuses. The list is the
/// one of the self-test of `build`, as its window is.
pub async fn pass() -> Result<String, String> {
    let io = |e: std::io::Error| e.to_string();
    let db = TempDb::new().await;
    let record = record(db.clickhouse()).await?;
    let (from, to) = record.window;
    let dir = file::scratch("pass")?;
    let (folder, config) = (dir.join("installation"), dir.join("config"));
    fs::create_dir_all(&folder).map_err(io)?;
    fs::create_dir_all(&config).map_err(io)?;
    let program = folder.join("bigbrotr");
    fs::write(&program, PROGRAM).map_err(io)?;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).map_err(io)?;
    let head = pass::commit("HEAD")?;
    let meta = |version: &str, finds: bool| {
        serde_json::json!({
            "version": format!("{version} ({})", &head[..7]),
            "looks_at": {"finds_relays": finds},
            "work": {"parts": [{"name": "collect"}, {"name": "census"}]}
        })
        .to_string()
    };
    let put = |name: &str, text: &str| fs::write(folder.join(name), text).map_err(io);
    let had = |name: &str| fs::read_to_string(folder.join(name)).unwrap_or_default();
    let event = |d: &str| serde_json::json!({"event": {"kind": 30166, "tags": [["d", d]]}});
    put("installation.json", &meta("0.3.0", true))?;
    // Two pages, one document a line.
    let page = |items: serde_json::Value| {
        serde_json::json!({"items": items, "missing": {}}).to_string() + "\n"
    };
    let listed = |rows: serde_json::Value| {
        serde_json::json!({"events": {"rows": rows}, "not_kept": []}).to_string() + "\n"
    };
    put(
        "events.json",
        &(listed(serde_json::json!([
            event("wss://a.example/"),
            event("no url")
        ])) + &listed(serde_json::json!([event("WSS://b.example")]))),
    )?;
    put(
        "relays.json",
        &page(serde_json::json!([{"relay": "wss://c.example"}])),
    )?;
    let of_pass = |work: &str, folder: &Path| Pass {
        folder: folder.to_owned(),
        ch: db.clickhouse(),
        hours: (to - from) / 3600,
        config: config.clone(),
        work: dir.join(work),
        batch: 1,
    };
    let the_pass = of_pass("work", &folder);
    // Ten minutes and a half before the window of the record: the first look of the wait finds the other build.
    let stage = Stage {
        now: Cell::new(from - 630),
        plan: RefCell::default(),
        folder: folder.clone(),
    };
    let says = |got: Result<String, String>, want: &str| match got {
        Err(e) if e.contains(want) => Ok(()),
        other => Err(format!(
            "pass self-test: want an error with {want:?}: {other:?}"
        )),
    };

    // Without the list of the relays that asked to leave nothing starts.
    says(the_pass.run(&stage).await, "seeds-exclude.txt is missing")?;
    if !had("calls").is_empty() || the_pass.work.exists() {
        return fail("a pass that was refused did something", &had("calls"));
    }
    fs::write(config.join("seeds-exclude.txt"), EXCLUDED).map_err(io)?;
    // An installation that takes a list of relays, and one with no events of monitors.
    put("installation.json", &meta("0.3.0", false))?;
    says(of_pass("list", &folder).run(&stage).await, "discovered")?;
    put("installation.json", &meta("0.3.0", true))?;
    let events = had("events.json");
    for (events, why) in [
        (
            "{\"events\":{\"rows\":[]},\"not_kept\":[]}\n",
            "holds no event of kind 30166",
        ),
        (
            "{\"events\":{\"rows\":[]},\"not_kept\":[30166]}\n",
            "at skip",
        ),
        (
            "{\"events\":{\"rows\":[{\"event\":{\"tags\":[]}}]},\"not_kept\":[]}\n",
            "at meta",
        ),
    ] {
        put("events.json", events)?;
        says(of_pass("none", &folder).run(&stage).await, why)?;
    }
    put("events.json", &events)?;
    // A relay whose name has another key: the tool knows no document that it cannot read whole.
    let relays = had("relays.json");
    put("relays.json", &relays.replace("\"relay\"", "\"url\""))?;
    says(
        of_pass("renamed", &folder).run(&stage).await,
        "the field relay is missing",
    )?;
    put("relays.json", &relays)?;
    put("calls", "")?;
    // A login that may not build the list, and a disk with no room for the copies: known before a relay is asked.
    let reader = db.clickhouse_as(&db.reader().await);
    let of_reader = Pass {
        ch: &reader,
        ..of_pass("reader", &folder)
    };
    says(of_reader.run(&stage).await, "scratch database")?;
    let guard = |bytes: u64| {
        let setting = format!("min_free_disk_bytes_to_perform_insert = {bytes}");
        let set = db
            .clickhouse()
            .query(&format!("ALTER TABLE events MODIFY SETTING {setting}"));
        async move { set.execute().await.map_err(|e| e.to_string()) }
    };
    guard(1 << 60).await?;
    says(of_pass("full", &folder).run(&stage).await, "GB free")?;
    guard(0).await?;
    if !had("calls").is_empty() {
        return fail("a pass that cannot end did something", &had("calls"));
    }

    // The second `relay add` fails: the first one counts.
    put("breaks", "")?;
    says(
        the_pass.run(&stage).await,
        "relay add --file - --json ended with exit 1",
    )?;
    if the_pass.state()?.asked != 1 || had("asked") != "wss://a.example\n" {
        return fail(
            "after the first relay add",
            &(the_pass.state()?, had("asked")),
        );
    }
    fs::remove_file(folder.join("breaks")).map_err(io)?;
    // The next run asks the others; its wait finds another build, so it asks all of them again and starts the window
    // again, and ends in the next wait.
    let build = Wait::Build(meta("0.4.0", true));
    stage.plan.borrow_mut().extend([build, Wait::Stop]);
    says(the_pass.run(&stage).await, "stopped")?;
    let urls = "wss://a.example\nwss://b.example\nwss://c.example\n";
    let state = the_pass.state()?;
    if state.window != Some((from, to)) || state.asked != 3 || had("asked") != urls.repeat(2) {
        return fail("after the other build", &(state, had("asked")));
    }
    // A second pass beside a running one, and one on another installation in the same folder.
    let lock = fs::File::create(the_pass.work.join("lock")).map_err(io)?;
    lock.try_lock().map_err(|e| e.to_string())?;
    says(the_pass.run(&stage).await, "another pass runs")?;
    drop(lock);
    says(of_pass("work", &dir).run(&stage).await, "holds a pass on")?;
    // One with a folder of its own, while another run works on the record.
    let (hold, calls) = (Hold::take(db.clickhouse()).await?, had("calls"));
    says(
        of_pass("beside", &folder).run(&stage).await,
        "another run of gates/seeds",
    )?;
    if had("calls") != calls {
        return fail("a pass beside another one did something", &had("calls"));
    }
    let lock = hold.path.clone();
    drop(hold);

    // The last run goes on in the same window and writes both files.
    let summary = the_pass.run(&stage).await?;
    let text = fs::read_to_string(config.join("seeds.txt")).map_err(io)?;
    let staging = build::staging(&folder.display().to_string(), "0.4.0", &head)?;
    check_list(&text, &record, stage.now(), &staging)?;
    let calls = had("calls");
    let queries = calls.lines().filter(|l| l.starts_with("query ")).count();
    if queries != 1 || had("asked") != urls.repeat(2) || !config.join("cdn-ranges.txt").is_file() {
        return fail("the steps of the pass", &(queries, had("asked")));
    }
    // Once more: nothing to do, and nothing done.
    let again = the_pass.run(&stage).await?;
    if !again.contains("done before") || had("calls") != calls {
        return fail("a pass that was done", &again);
    }
    // A pass in whose window the installation was stopped: the file stays, and the way to a new window is one that works.
    let stopped = of_pass("stopped", &folder);
    stage.now.set(to + 30 * 86_400);
    let error = stopped.run(&stage).await.err().unwrap_or_default();
    let state = stopped.work.join("pass.json");
    if !error.contains("a list needs 90%") || !error.contains(&state.display().to_string()) {
        return fail("a window with no round of the census", &error);
    }
    if fs::read_to_string(config.join("seeds.txt")).map_err(io)? != text {
        return fail("a pass with no list changed the file", &error);
    }
    let first = stopped.state()?.window;
    fs::remove_file(&state).map_err(io)?;
    stage.plan.borrow_mut().push_back(Wait::Stop);
    says(stopped.run(&stage).await, "stopped")?;
    if stopped.state()?.window <= first {
        return fail("the window after a new start", &stopped.state()?);
    }
    fs::remove_dir_all(&dir).map_err(io)?;
    leftover(db.clickhouse()).await?;
    fs::remove_file(&lock).map_err(io)?;
    Ok(format!("pass self-test ok: {summary}"))
}
