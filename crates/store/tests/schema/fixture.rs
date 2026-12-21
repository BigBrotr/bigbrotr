//! One record of every kind of row that the `bb.*` views read, written as SQL rows so that a test can write it again:
//! an epoch replayed after a crash writes the same rows. The values are chosen here, and the tests that read it state
//! their expected answers from these values and the rules of docs/spec/data.md, never from a view.

use bigbrotr_store::migrations::Target;
use bigbrotr_store::testkit::TempDb;

/// created_at of most events: 2026-11-01 02:26:40 UTC.
pub(crate) const C1: u64 = 1_793_500_000;
/// The hostile created_at that a relay may send: the largest `UInt64`.
pub(crate) const C_MAX: u64 = u64::MAX;
/// created_at of E5, in 2026-10, the month that the prune_log row removed.
pub(crate) const C5: u64 = 1_791_000_000;
/// 2026-11-01 00:00 UTC: the end of the removed month 2026-10.
pub(crate) const NOV: u64 = 1_793_491_200;
/// Live arrival of E1 on relay a, ms: 100 s after created_at.
pub(crate) const F1: i64 = 1_793_500_100_000;
/// Start of every session: 2026-12-01 00:00 UTC, ms.
pub(crate) const S0: i64 = 1_796_083_200_000;
pub(crate) const HOUR: i64 = 3_600_000;
/// The insert days: of the epoch, of an old sighting of E5 before the prune, of its prune (2026-12-01), and of a
/// sighting of E5 written after it.
pub(crate) const INS: u16 = 20_797;
pub(crate) const INS_OLD: u16 = 20_700;
pub(crate) const PRUNE_DAY: u16 = 20_788;
pub(crate) const INS_NEW: u16 = 20_800;
/// An instant after every row of the fixture: 2026-12-09.
pub(crate) const AT: i64 = 1_796_860_000_000;

/// The ids. E7 has the first 4 bytes of E1, and E8 its first 8: the locators find them for E1 too, and the full id
/// or the tags must leave them out.
pub(crate) const E1: &str = "e1e1e1e1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
pub(crate) const E2: &str = "e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2";
pub(crate) const E3: &str = "e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3";
pub(crate) const E4: &str = "e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4e4";
pub(crate) const E5: &str = "e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5";
pub(crate) const E6: &str = "e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6e6";
pub(crate) const E7: &str = "e1e1e1e1b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7";
pub(crate) const E8: &str = "e1e1e1e1a1a1a1a1c8c8c8c8c8c8c8c8c8c8c8c8c8c8c8c8c8c8c8c8c8c8c8c8";
/// The authors.
pub(crate) const P1: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
pub(crate) const P2: &str = "b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";

/// The relays: id and URL. Address 3 is an alias of relay 2 (relay map); the others are their own relays.
pub(crate) const RELAYS: [(u32, &str); 11] = [
    (1, "wss://a.example"),
    (2, "wss://b.example"),
    (3, "ws://b.example"),
    (4, "wss://c.example"),
    (5, "wss://d.example"),
    (6, "wss://e.example"),
    (7, "wss://f.example"),
    (8, "wss://g.example"),
    (9, "wss://h.example"),
    (10, "wss://i.example"),
    (11, "wss://k.example"),
];

/// One body row: id, pubkey, kind, created_at, level, ins, content, tags as SQL.
pub(crate) struct Body {
    pub(crate) id: &'static str,
    pub(crate) pubkey: &'static str,
    pub(crate) kind: u16,
    pub(crate) created_at: u64,
    pub(crate) level: &'static str,
    pub(crate) ins: u16,
    pub(crate) content: &'static str,
    pub(crate) tags: &'static str,
}

/// The body rows. E2 has a lean and a full row of one epoch: full wins. E8 has two full rows with two insert days:
/// the first day wins. E3 is meta: no sig, no tags, no content.
pub(crate) const BODIES: [Body; 10] = [
    Body {
        id: E1,
        pubkey: P1,
        kind: 1,
        created_at: C1,
        level: "full",
        ins: INS,
        content: "hello",
        tags: "[['p', 'b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2'], ['t', 'nostr']]",
    },
    Body {
        id: E2,
        pubkey: P1,
        kind: 1,
        created_at: C1 + 20,
        level: "lean",
        ins: INS,
        content: "",
        tags: "[['t', 'nostr']]",
    },
    Body {
        id: E2,
        pubkey: P1,
        kind: 1,
        created_at: C1 + 20,
        level: "full",
        ins: INS,
        content: "two",
        tags: "[['t', 'nostr']]",
    },
    Body {
        id: E3,
        pubkey: P2,
        kind: 0,
        created_at: C1 + 30,
        level: "meta",
        ins: INS,
        content: "",
        tags: "[]",
    },
    Body {
        id: E4,
        pubkey: P2,
        kind: 4,
        created_at: C1 + 10,
        level: "full",
        ins: INS,
        content: "dm",
        tags: "[]",
    },
    Body {
        id: E5,
        pubkey: P2,
        kind: 1,
        created_at: C5,
        level: "full",
        ins: INS_OLD,
        content: "old",
        tags: "[]",
    },
    Body {
        id: E6,
        pubkey: P1,
        kind: 1,
        created_at: C_MAX,
        level: "full",
        ins: INS,
        content: "far",
        tags: "[]",
    },
    Body {
        id: E7,
        pubkey: P1,
        kind: 1,
        created_at: C1,
        level: "full",
        ins: INS,
        content: "decoy",
        tags: "[['t', 'bitcoin']]",
    },
    Body {
        id: E8,
        pubkey: P1,
        kind: 1,
        created_at: C1 + 1,
        level: "full",
        ins: INS + 2,
        content: "late",
        tags: "[]",
    },
    Body {
        id: E8,
        pubkey: P1,
        kind: 1,
        created_at: C1 + 1,
        level: "full",
        ins: INS,
        content: "late",
        tags: "[]",
    },
];

/// One sightings row: event, created_at, kind, address, method, src, first_seen ms, ins.
pub(crate) struct Sighting {
    pub(crate) id: &'static str,
    pub(crate) created_at: u64,
    pub(crate) kind: u16,
    pub(crate) relay: u32,
    pub(crate) method: &'static str,
    pub(crate) src: u16,
    pub(crate) first_seen: i64,
    pub(crate) ins: u16,
}

pub(crate) const SIGHTINGS: [Sighting; 12] = [
    Sighting {
        id: E1,
        created_at: C1,
        kind: 1,
        relay: 1,
        method: "live",
        src: 0,
        first_seen: F1,
        ins: INS,
    },
    Sighting {
        id: E1,
        created_at: C1,
        kind: 1,
        relay: 2,
        method: "req",
        src: 0,
        first_seen: F1 + 2_000,
        ins: INS + 1,
    },
    Sighting {
        id: E1,
        created_at: C1,
        kind: 1,
        relay: 3,
        method: "req",
        src: 0,
        first_seen: F1 + 5_000,
        ins: INS,
    },
    Sighting {
        id: E1,
        created_at: C1,
        kind: 1,
        relay: 2,
        method: "req_auth",
        src: 0,
        first_seen: F1 + 3_000,
        ins: INS,
    },
    Sighting {
        id: E1,
        created_at: C1,
        kind: 1,
        relay: 1,
        method: "import",
        src: 1,
        first_seen: F1 + 9_000,
        ins: INS,
    },
    Sighting {
        id: E2,
        created_at: C1 + 20,
        kind: 1,
        relay: 2,
        method: "neg",
        src: 0,
        first_seen: F1 + 20_000,
        ins: INS,
    },
    Sighting {
        id: E3,
        created_at: C1 + 30,
        kind: 0,
        relay: 1,
        method: "req_auth",
        src: 0,
        first_seen: F1 + 30_000,
        ins: INS,
    },
    Sighting {
        id: E5,
        created_at: C5,
        kind: 1,
        relay: 1,
        method: "live",
        src: 0,
        first_seen: 1_791_000_050_000,
        ins: INS_OLD,
    },
    Sighting {
        id: E5,
        created_at: C5,
        kind: 1,
        relay: 2,
        method: "live",
        src: 0,
        first_seen: S0 + 10 * HOUR,
        ins: INS_NEW,
    },
    // on the alias address only: relay b serves E7 through it
    Sighting {
        id: E7,
        created_at: C1,
        kind: 1,
        relay: 3,
        method: "req",
        src: 0,
        first_seen: F1 + 7_000,
        ins: INS,
    },
    Sighting {
        id: E6,
        created_at: C_MAX,
        kind: 1,
        relay: 1,
        method: "live",
        src: 0,
        first_seen: F1,
        ins: INS,
    },
    // the same key as the first row, later: the earliest first_seen stays
    Sighting {
        id: E1,
        created_at: C1,
        kind: 1,
        relay: 1,
        method: "live",
        src: 0,
        first_seen: F1 + 60_000,
        ins: INS + 3,
    },
];

/// One session: id, address, access, method, filter, written window, ended (hours after S0), status.
pub(crate) struct Session {
    pub(crate) id: u64,
    pub(crate) relay: u32,
    pub(crate) access: &'static str,
    pub(crate) method: &'static str,
    pub(crate) filter: String,
    pub(crate) t_from: u64,
    pub(crate) t_to: u64,
    pub(crate) ended_h: i64,
    pub(crate) status: &'static str,
}

/// The asked window `[since, until]` of a filter, with its other members.
fn asked(since: u64, until: u64, more: &str) -> String {
    format!(r#"{{"since":{since},"until":{until}{more}}}"#)
}

/// The sessions. Every relay of the presence cases has one; the comment names what it proves for E1 (kind 1,
/// created_at C1) and E4 (kind 4, C1 + 10).
pub(crate) fn sessions() -> Vec<Session> {
    let s = |id, relay, access, method, filter, t_from, t_to, ended_h, status| Session {
        id,
        relay,
        access,
        method,
        filter,
        t_from,
        t_to,
        ended_h,
        status,
    };
    vec![
        // a and b: live arrival windows, which cover no created_at
        s(
            10,
            1,
            "anon",
            "live",
            r#"{"start":"EOSE"}"#.to_owned(),
            0,
            0,
            1,
            "ok",
        ),
        s(
            11,
            2,
            "anon",
            "live",
            r#"{"start":"EOSE"}"#.to_owned(),
            0,
            0,
            1,
            "ok",
        ),
        // the alias address of b walked C1
        s(
            12,
            3,
            "anon",
            "req",
            asked(C1 - 5_000, C1 + 4_999, ""),
            C1 - 5_000,
            C1 + 5_000,
            2,
            "ok",
        ),
        // c: two walks over C1, the later proves absence as of its end; a NIP-77 window next to them; a walk with a
        // saturated second; a walk over the end of the removed month; an open walk; an authenticated walk
        s(
            20,
            4,
            "anon",
            "req",
            asked(C1 - 1_000, C1 + 999, ""),
            C1 - 1_000,
            C1 + 1_000,
            3,
            "ok",
        ),
        s(
            21,
            4,
            "anon",
            "req",
            asked(C1 - 1_000, C1 + 999, ""),
            C1 - 1_000,
            C1 + 1_000,
            4,
            "ok",
        ),
        s(
            22,
            4,
            "anon",
            "neg",
            asked(C1 + 1_000, C1 + 1_999, ""),
            C1 + 1_000,
            C1 + 2_000,
            5,
            "ok",
        ),
        s(
            23,
            4,
            "anon",
            "req",
            asked(
                C1 + 5_000,
                C1 + 5_999,
                &format!(r#","saturated":[{{"second":{},"kinds":[1]}}]"#, C1 + 5_500),
            ),
            C1 + 5_000,
            C1 + 6_000,
            5,
            "saturated",
        ),
        s(
            24,
            4,
            "anon",
            "req",
            asked(NOV - 100, NOV + 99, ""),
            NOV - 100,
            NOV + 100,
            5,
            "ok",
        ),
        s(
            25,
            4,
            "anon",
            "req",
            asked(C1 + 7_000, C1 + 7_999, ""),
            C1 + 7_000,
            C1 + 8_000,
            0,
            "open",
        ),
        s(
            26,
            4,
            "auth",
            "req",
            asked(C1 + 9_000, C1 + 9_499, ""),
            C1 + 9_000,
            C1 + 9_500,
            5,
            "ok",
        ),
        // d: refused over C1, covering nothing
        s(
            30,
            5,
            "anon",
            "req",
            asked(C1 - 100, C1 + 99, ""),
            C1 + 100,
            C1 + 100,
            3,
            "refused_auth",
        ),
        // e: kind 1 skipped, the kinds as runs [first, last] (docs/spec/collect.md#sessions)
        s(
            40,
            6,
            "anon",
            "req",
            asked(C1 - 100, C1 + 99, r#","skipped":[[1,1],[7,7]]"#),
            C1 - 100,
            C1 + 100,
            3,
            "ok",
        ),
        // f: C1 is a saturated second
        s(
            50,
            7,
            "anon",
            "req",
            asked(
                C1 - 100,
                C1 + 99,
                &format!(r#","saturated":[{{"second":{C1},"kinds":[1]}}]"#),
            ),
            C1 - 100,
            C1 + 100,
            3,
            "saturated",
        ),
        // g: a NIP-77 session over C1 that a spot check found false
        s(
            60,
            8,
            "anon",
            "neg",
            asked(C1 - 100, C1 + 99, ""),
            C1 + 100,
            C1 + 100,
            3,
            "inconsistent",
        ),
        // h: live only, and a walk over C1 that is still open
        s(
            70,
            9,
            "anon",
            "live",
            r#"{"start":"EOSE"}"#.to_owned(),
            0,
            0,
            1,
            "ok",
        ),
        s(
            71,
            9,
            "anon",
            "req",
            asked(C1 - 100, C1 + 99, ""),
            C1 - 100,
            C1 + 100,
            0,
            "open",
        ),
        // i: only kinds 0 and 3 kept, so kind 1 is skipped
        s(
            80,
            10,
            "anon",
            "req",
            asked(C1 - 100, C1 + 99, r#","kept":[[0,0],[3,3]]"#),
            C1 - 100,
            C1 + 100,
            3,
            "ok",
        ),
    ]
}

/// The statements of one write of the fixture, with `bb.` and `bigbrotr.` as the files write them.
fn statements() -> Vec<String> {
    let mut out = Vec::new();
    // each relay on a host of its own number, but address 3 on the host of relay 2: its host checks are those of b
    let relays: Vec<String> = RELAYS
        .iter()
        .map(|(id, url)| {
            let host = if *id == 3 { 2 } else { *id };
            format!("({id}, '{url}', 'clearnet', {host}, fromUnixTimestamp64Milli({S0} - 30 * 86400000), 'listed')")
        })
        .collect();
    out.push(format!(
        "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) VALUES {}",
        relays.join(", ")
    ));
    out.push("INSERT INTO relay_canon VALUES (3, 2, 1, now64(3), 'alias-test')".to_owned());
    let t = |h: i64| format!("fromUnixTimestamp64Milli({})", S0 + h * HOUR);
    out.push(format!(
        "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, round_outcome, alias_of, reason, round) VALUES \
         (1, {}, '', 'active', 'up', '', 0, 'validated', 0), \
         (1, {}, 'active', 'dormant', 'down', 'failed', 0, 'down-7d', 7), \
         (1, {}, 'dormant', 'dormant', 'down', 'refused', 0, 'round', 8), \
         (3, {}, '', 'active', 'up', '', 0, 'validated', 0), \
         (3, {}, 'active', 'alias', 'up', '', 2, 'alias-test', 0)",
        t(-48),
        t(-24),
        t(-12),
        t(-48),
        t(-24)
    ));
    let bodies: Vec<String> = BODIES
        .iter()
        .map(|b| {
            let sig = if b.level == "meta" {
                "repeat('\\0', 64)".to_owned()
            } else {
                format!("unhex(repeat('{}', 2))", b.id)
            };
            format!(
                "({}, unhex('{}'), {}, unhex('{}'), {sig}, {}, '{}', {}, '{}', {})",
                b.kind,
                b.pubkey,
                b.created_at,
                b.id,
                b.tags,
                b.content,
                b.content.len() + 1,
                b.level,
                b.ins
            )
        })
        .collect();
    out.push(format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES {}",
        bodies.join(", ")
    ));
    // The locators, as the chain writes them for every body row.
    out.push("INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events".to_owned());
    out.push("INSERT INTO by_time SELECT kind, created_at, substring(id, 1, 8), substring(pubkey, 1, 4) FROM events".to_owned());
    out.push("INSERT INTO by_author SELECT substring(pubkey, 1, 8), created_at, kind, substring(id, 1, 8) FROM events".to_owned());
    out.push(
        "INSERT INTO tags SELECT t[1], t[2], created_at, kind, substring(pubkey, 1, 4), substring(id, 1, 4), ins \
         FROM events ARRAY JOIN tags AS t WHERE length(t[1]) = 1"
            .to_owned(),
    );
    let sightings: Vec<String> = SIGHTINGS
        .iter()
        .map(|s| {
            format!(
                "({}, unhex('{}'), {}, '{}', {}, fromUnixTimestamp64Milli({}), {}, {})",
                s.created_at, s.id, s.relay, s.method, s.src, s.first_seen, s.ins, s.kind
            )
        })
        .collect();
    out.push(format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
        sightings.join(", ")
    ));
    for s in sessions() {
        // the row written at open, then the final row, which replaces it in the merge
        let open = format!(
            "({}, {}, '{}', '{}', '{}', {}, {}, fromUnixTimestamp64Milli({S0}), fromUnixTimestamp64Milli(0), 'open')",
            s.id, s.relay, s.access, s.method, s.filter, s.t_from, s.t_to
        );
        let mut rows = vec![open];
        if s.status != "open" {
            rows.push(format!(
                "({}, {}, '{}', '{}', '{}', {}, {}, fromUnixTimestamp64Milli({S0}), fromUnixTimestamp64Milli({}), '{}')",
                s.id,
                s.relay,
                s.access,
                s.method,
                s.filter,
                s.t_from,
                s.t_to,
                S0 + s.ended_h * HOUR,
                s.status
            ));
        }
        out.push(format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES {}",
            rows.join(", ")
        ));
    }
    // k is collected only through a connection row of collect (method 128)
    out.push(format!(
        "INSERT INTO checks (type, host, relay, at, round, monitor, method, status) VALUES \
         ('open', 11, 11, fromUnixTimestamp64Milli({S0}), 0, 1, 128, 'fail')"
    ));
    out.push(format!(
        "INSERT INTO samples VALUES (3, 12, unhex('{E1}'), {C1}, 1, 'known', 'served', fromUnixTimestamp64Milli({}), {INS})",
        S0 + 2 * HOUR
    ));
    out.push(format!(
        "INSERT INTO relay_latest (host, relay, type, port, at, status, reason, ms, health) VALUES \
         (1, 1, 'open', 0, {}, 'ok', '', 40, 'up'), \
         (1, 0, 'dns', 0, {}, 'ok', '', 5, ''), \
         (2, 3, 'open', 0, {}, 'ok', '', 30, 'up'), \
         (2, 2, 'open', 0, {}, 'fail', 'timeout', NULL, 'down'), \
         (2, 0, 'dns', 0, {}, 'fail', 'dns', NULL, '')",
        t(1),
        t(1),
        t(-24),
        t(2),
        t(1)
    ));
    out.push(format!(
        "INSERT INTO derived_state VALUES ('relay_latest', {INS}, 1, 1, 0, [], 'ok', fromUnixTimestamp64Milli({S0}))"
    ));
    // removed 2026-10 as a whole: still running, which already marks the month removed
    out.push(format!(
        "INSERT INTO prune_log VALUES (1, fromUnixTimestamp64Milli({}), 'months', '[202610]', \
         ['sightings', 'samples', 'events'], 'running', 2, 2, now64(3))",
        i64::from(PRUNE_DAY) * 86_400_000 + HOUR
    ));
    out
}

/// The tables that the fixture writes, whose merges stop so that each write stays a part of its own.
const TABLES: [&str; 15] = [
    "relays",
    "relay_canon",
    "relay_state_log",
    "events",
    "id_index",
    "by_time",
    "by_author",
    "tags",
    "sightings",
    "sessions",
    "checks",
    "samples",
    "relay_latest",
    "derived_state",
    "prune_log",
];

/// Stops the merges of the tables of the fixture, loads the relay map loader of the test, and writes the fixture
/// once; the relay map holds the alias at once.
pub(crate) async fn write(db: &TempDb) {
    let ch = db.clickhouse();
    for table in TABLES {
        ch.query_raw(&format!("SYSTEM STOP MERGES {}.{table}", db.name()))
            .execute()
            .await
            .unwrap();
    }
    crate::canon_loader(db).await;
    again(db).await;
    ch.query_raw(&format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()))
        .execute()
        .await
        .unwrap();
}

/// Writes the fixture once more, as a replayed epoch does. The engine keeps every row of an insert, as it does for
/// rows of one key that come in two inserts: no merge on insert.
pub(crate) async fn again(db: &TempDb) {
    let ch = db
        .clickhouse()
        .clone()
        .with_setting("optimize_on_insert", "0");
    for sql in statements() {
        ch.query_raw(&sql)
            .execute()
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

/// `sql` with the names of the views of `db`, as migrate names them.
pub(crate) fn views(db: &TempDb, sql: &str) -> String {
    Target {
        database: db.name().to_owned(),
        reads_threads: 1,
    }
    .statement(sql)
}

/// The rows of `sql` as the reader of the test (`TempDb::reader`), each as one TSV line.
pub(crate) async fn rows(db: &TempDb, sql: &str) -> Vec<String> {
    db.clickhouse_as(&db.reader().await)
        .query_raw(&views(db, sql))
        .fetch_all()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}
