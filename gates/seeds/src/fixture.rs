//! The self-test of `build`: a fixture record with one relay per rule, whose list is computed by hand, in a database
//! pair of its own with every migration and the real users (store's TempDb, on the engines of compose.yaml).

use std::collections::{BTreeSet, HashMap};

use bigbrotr_store::testkit::TempDb;
use clickhouse::Client;

use crate::build;
use crate::file;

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
const RELAYS: [(u32, &str, u32, u8); 17] = [
    (1, "wss://a.example", 1, 0),
    (2, "wss://b.example", 2, 0),
    (3, "wss://a.example/path", 1, 0), // a second URL of host 1
    (4, "wss://c.example", 3, 0),      // answered 8 of 10 rounds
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
    (17, "wss://r.example", 16, 0), // served only after AUTH
];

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

pub async fn run() -> Result<String, String> {
    let (f, t) = build::parse_window("2027-01-11T18:00Z..2027-01-19T18:00Z")?;
    // The window is 8 days, so "the last 7 days" is a part of it; what happens in it happens in its last 6 h.
    let b = t - 6 * 3600;
    let day = 86_400;
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    let exec = |sql: String| async move {
        ch.query(&sql)
            .execute()
            .await
            .map_err(|e| format!("fixture: {e}"))
    };
    let at = |s: u64| format!("toDateTime64({s}, 3, 'UTC')");

    exec(format!(
        "INSERT INTO relays (id, url, network, host, norm_version, secret_path, discovered_at, discovered_source) VALUES {}",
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
        "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, round_outcome, alias_of, reason, round) VALUES {}",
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
                (4, 1 | 2) => check(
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
                (14, 6) => {
                    check(&mut checks, "open", relay, round, 1, "ok", "", "NULL");
                    check(
                        &mut checks,
                        "read",
                        relay,
                        round,
                        1,
                        "fail",
                        "rate-limited",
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
        "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, reason, http_status, auth_challenge) VALUES {}",
        checks.join(", ")
    ))
    .await?;

    // History sessions: one ok per relay; d also one inconsistent; n only one interrupted.
    let mut sessions = Vec::new();
    for &(relay, ..) in &RELAYS {
        let status = if relay == 15 { "interrupted" } else { "ok" };
        sessions.push((relay, status));
    }
    sessions.push((5, "inconsistent"));
    exec(format!(
        "INSERT INTO sessions (id, relay, access, method, started, ended, status) VALUES {}",
        sessions
            .iter()
            .enumerate()
            .map(|(i, (relay, status))| format!(
                "({}, {relay}, 'anon', 'req', {}, {}, '{status}')",
                i + 1,
                at(b + 600 + i as u64),
                at(b + 700 + i as u64)
            ))
            .collect::<Vec<_>>()
            .join(", ")
    ))
    .await?;

    // Events. x1 to x27: kind 1 in the last 6 h of the window; w1, w2: gift wraps of key G there; x0: in the window,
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
    for n in 0..=27u32 {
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
    ];
    for (author, created_at, id, tags) in &versions {
        events.push(ev(10002, pk(*author), *created_at, id.clone(), tags));
    }
    // One event of the groups app and other, with no sighting.
    events.push(ev(30078, pk(1), f - 30 * day, hx(0x14, 1), &[&["d", "x"]]));
    events.push(ev(30023, pk(1), f - 30 * day, hx(0x14, 2), &[&["d", "y"]]));
    let ins = t / day;
    exec(format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES {}",
        events
            .iter()
            .map(|e| {
                let tags: Vec<String> = e
                    .tags
                    .iter()
                    .map(|t| format!("[{}]", t.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(",")))
                    .collect();
                format!(
                    "({}, unhex('{}'), {}, unhex('{}'), unhex(repeat('00', 64)), [{}], 'text of the event', 17, 'full', {ins})",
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
    let by_id: HashMap<&str, &Event> = events.iter().map(|e| (e.id.as_str(), e)).collect();
    let mut rows = Vec::new();
    let mut sighting = |relay: u32, e: &Event, first_seen: u64, method: &str| {
        rows.push(format!(
            "({}, unhex('{}'), {relay}, '{method}', 0, {}, {ins}, {})",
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
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
        rows.join(", ")
    ))
    .await?;

    let now = 1_800_000_000;
    let staging =
        "/work/staging · bigbrotr 0.3.0 · commit 4e1a9c2d0b7f61e5a3c8d92b40f6e1a7c3b5d809";
    let (text, summary) = build::build(ch, (f, t), staging, now).await?;
    check_list(&text, &served, &events, (f, t), now, staging)?;

    // The reader user, with its real grants (migrations/clickhouse/0001_record.sql): it reads the record but may
    // not create the scratch database, so the run fails and an old file stays whole.
    let dir = file::scratch("build")?;
    let out = dir.join("seeds.txt");
    file::replace_text(&out, &text)?;
    let reader = db.clickhouse_as("reader");
    match build::build(&reader, (f, t), staging, now).await {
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
    std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    leftover(ch).await?;
    Ok(format!("build self-test ok: {summary}"))
}

/// The scratch database of this run did not stay, and one that a kill leaves has a name that the prune of
/// `tools/gate` drops: the pattern of that prune, read from the file, matches it.
async fn leftover(ch: &Client) -> Result<(), String> {
    let gate = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/gate"))
        .map_err(|e| format!("read tools/gate: {e}"))?;
    let pattern = gate
        .split("FROM system.databases WHERE match(name, '")
        .nth(1)
        .and_then(|s| s.split('\'').next())
        .ok_or("build self-test: no prune pattern in tools/gate")?
        .replace("\\$", "$");
    let name = build::scratch_db();
    let (left, pruned): (u64, u8) = ch
        .query(
            "SELECT countIf(name = {n:String}), any(match({n:String}, {p:String})) \
             FROM system.databases",
        )
        .param("n", name.as_str())
        .param("p", pattern)
        .fetch_one()
        .await
        .map_err(|e| e.to_string())?;
    if left != 0 {
        return Err(format!(
            "build self-test: the scratch database {name} stayed"
        ));
    }
    if pruned != 1 {
        return Err(format!(
            "build self-test: the prune of tools/gate does not drop {name}"
        ));
    }
    Ok(())
}

/// The file against the hand-computed list and against numbers computed here from the fixture alone.
fn check_list(
    text: &str,
    served: &HashMap<u32, Vec<String>>,
    events: &[Event],
    (f, t): (u64, u64),
    now: u64,
    staging: &str,
) -> Result<(), String> {
    let fail = |what: String| Err(format!("build self-test: {what}\n{text}"));
    let lines = build::url_lines(text);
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
    let example: Vec<(String, String)> = build::header(
        spec.split("<a id=\"seeds\"></a>")
            .nth(1)
            .and_then(|s| s.split("```").nth(1))
            .unwrap_or_default(),
    );
    let head = build::header(text);
    let keys = |h: &[(String, String)]| h.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
    if example.len() != 12 || keys(&head) != keys(&example) {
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
        {
            return fail(format!(
                "the bytes line of {name}: want share {share} and bytes above 0"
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
        if (share - want_share).abs() > 0.0005 || (mean - want_mean).abs() > 0.005 {
            return fail(format!(
                "line {}: {share} {mean}, want {want_share:.3} {want_mean:.2}",
                n + 1
            ));
        }
    }
    Ok(())
}
