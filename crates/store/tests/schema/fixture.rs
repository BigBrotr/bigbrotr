//! One made record whose answers are known: every kind of row that the `bb.*` views read, written as SQL rows, so that a
//! test can write it again as a replayed epoch does, merge it, and remove a part. What happened stands here, hour by hour;
//! the tests that read it state their answers from this script, never from a view.

use bigbrotr_store::migrations::Target;
use bigbrotr_store::testkit::TempDb;

pub(crate) const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// created_at of most events: 2026-11-01 02:26:40 UTC.
pub(crate) const C1: u64 = 1_793_500_000;
/// created_at of the events that are there for one question alone.
pub(crate) const C2: u64 = C1 + 40;
/// The hostile created_at that a relay may send: the largest `UInt64`.
pub(crate) const C_MAX: u64 = u64::MAX;
/// created_at of E5, in 2026-10, the month that an operator removes.
pub(crate) const C5: u64 = 1_791_000_000;
/// created_at of AHEAD: 2026-12-20, after every instant that a test asks.
pub(crate) const C_AHEAD: u64 = 1_797_724_800;
/// 2026-10-01 and 2026-11-01, 00:00 UTC: the removed month.
pub(crate) const OCT: u64 = 1_790_812_800;
pub(crate) const NOV: u64 = 1_793_491_200;
/// Live arrival of E1 on `live`, ms: 100 s after created_at.
pub(crate) const F1: i64 = 1_793_500_100_000;
/// Hour 0 of the readings: 2026-12-01 00:00 UTC, ms.
pub(crate) const S0: i64 = 1_796_083_200_000;
/// An instant after everything: 2026-12-10 00:00.
pub(crate) const AT: i64 = S0 + 9 * DAY;
/// The insert days: of the events of 2026-11, and of E5.
pub(crate) const INS: u16 = 20_758;
pub(crate) const INS_OLD: u16 = 20_729;
/// 2026-12-01, the day of the prune and of most readings.
pub(crate) const DEC: u16 = 20_788;

/// `hour` hours and `minute` minutes after S0, ms.
pub(crate) const fn h(hour: i64, minute: i64) -> i64 {
    S0 + hour * HOUR + minute * 60_000
}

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
pub(crate) const EXPIRED: &str = "4040404040404040404040404040404040404040404040404040404040404040";
pub(crate) const DELETED: &str = "4141414141414141414141414141414141414141414141414141414141414141";
/// Its author asked `live`, by its address, to forget all that is older.
pub(crate) const LEFT: &str = "4242424242424242424242424242424242424242424242424242424242424242";
pub(crate) const AHEAD: &str = "4343434343434343434343434343434343434343434343434343434343434343";
pub(crate) const LIST_OLD: &str =
    "5050505050505050505050505050505050505050505050505050505050505050";
pub(crate) const LIST_NEW: &str =
    "5151515151515151515151515151515151515151515151515151515151515151";
pub(crate) const NOTE_OLD: &str =
    "6060606060606060606060606060606060606060606060606060606060606060";
pub(crate) const NOTE_NEW: &str =
    "6161616161616161616161616161616161616161616161616161616161616161";
pub(crate) const NOTE_OTHER: &str =
    "6262626262626262626262626262626262626262626262626262626262626262";
pub(crate) const NOTE_ALONE: &str =
    "6363636363636363636363636363636363636363636363636363636363636363";
const NOTE_AHEAD: &str = "6464646464646464646464646464646464646464646464646464646464646464";
/// The authors: P1 of most of E1 to E8, P3 of LEFT, P4 of the other events for one question.
pub(crate) const P1: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
pub(crate) const P2: &str = "b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";
const P3: &str = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
const P4: &str = "d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4";

/// The addresses, each named by what happened there. One with `ws` is an alias of the relay with its name (relay map).
pub(crate) const RELAYS: [(u32, &str); 23] = [
    (LIVE, "wss://live.example"),
    (MAIN, "wss://main.example"),
    (MAIN_ALIAS, "ws://main.example"),
    (TWIN, "wss://twin.example"),
    (TWIN_ALIAS, "ws://twin.example"),
    (NEVER, "wss://never.example"),
    (REFUSED, "wss://refused.example"),
    (CUT, "wss://cut.example"),
    (KINDS, "wss://kinds.example"),
    (EARLY, "wss://early.example"),
    (OFF, "wss://off.example"),
    (ANNOUNCED, "wss://announced.example"),
    (UNSERVED, "wss://unserved.example"),
    (UNSERVED_LATER, "wss://unserved-later.example"),
    (LOGIN, "wss://login.example"),
    (IMPORT_READ, "wss://import-read.example"),
    (IMPORT, "wss://import.example"),
    (IMPORT_LATE, "wss://import-late.example"),
    (HEARD, "wss://heard.example"),
    (UNREAD, "wss://unread.example"),
    (ANNOUNCED_ALIAS, "ws://announced.example"),
    (LOGIN_ALIAS, "ws://login.example"),
    (CROWDED, "wss://crowded.example"),
];
/// The aliases, each with its canonical relay.
const ALIASES: [(u32, u32); 4] = [
    (MAIN_ALIAS, MAIN),
    (TWIN_ALIAS, TWIN),
    (ANNOUNCED_ALIAS, ANNOUNCED),
    (LOGIN_ALIAS, LOGIN),
];
/// It gave E1 live, lost it, had it again, and lost it.
const LIVE: u32 = 1;
/// Only its alias had E1, and is not read any more; the address itself is.
const MAIN: u32 = 2;
const MAIN_ALIAS: u32 = 3;
/// Both addresses had E1; the alias lost it, and the address was read after that and still has it.
const TWIN: u32 = 4;
const TWIN_ALIAS: u32 = 5;
/// Read twice from the first second on, and it had nothing.
const NEVER: u32 = 6;
/// The relay said no, and the turn ended, above C1.
const REFUSED: u32 = 7;
const CUT: u32 = 8;
/// Every kind but 1 was asked.
const KINDS: u32 = 9;
/// The reading began before E1 was made, and asked for some time ahead.
const EARLY: u32 = 10;
/// Its reading ended on a day with provenance `off`.
const OFF: u32 = 11;
/// Its alias announced E1 and never served it; a reading of the relay by pages did not find it, and says nothing of that.
const ANNOUNCED: u32 = 12;
const ANNOUNCED_ALIAS: u32 = 21;
/// It announced an id that it did not serve: on the day on which E1 came, and long after it.
const UNSERVED: u32 = 13;
const UNSERVED_LATER: u32 = 14;
/// Its alias gave E1 after a login; a reading of the relay with none did not find it.
const LOGIN: u32 = 15;
const LOGIN_ALIAS: u32 = 22;
/// It was read, and does not show all that it has of the second of E1.
const CROWDED: u32 = 23;
/// An import says that it had E1; a reading of ours did not find it.
const IMPORT_READ: u32 = 16;
/// An import says that it had E1, and then lost it. Nobody here read it.
const IMPORT: u32 = 17;
/// It gave E1; an import says that it lost it.
const IMPORT_LATE: u32 = 18;
/// Only live heard it.
const HEARD: u32 = 19;
/// In the registry, and nothing more.
const UNREAD: u32 = 20;

/// One body row: id, pubkey, kind, created_at, level, insert_day, content, tags as SQL.
pub(crate) struct Body {
    pub(crate) id: &'static str,
    pub(crate) pubkey: &'static str,
    pub(crate) kind: u16,
    pub(crate) created_at: u64,
    pub(crate) level: &'static str,
    pub(crate) insert_day: u16,
    pub(crate) content: &'static str,
    pub(crate) tags: &'static str,
}

const OTHER: Body = Body {
    id: "",
    pubkey: P4,
    kind: 7,
    created_at: C2,
    level: "full",
    insert_day: INS,
    content: "",
    tags: "[]",
};

/// The body rows. E2 has a lean and a full row of one epoch: full wins. E8 has two full rows with two insert days:
/// the first day wins. E3 is meta: no sig, no tags, no content.
pub(crate) const BODIES: [Body; 21] = [
    Body {
        id: E1,
        pubkey: P1,
        kind: 1,
        created_at: C1,
        level: "full",
        insert_day: INS,
        content: "hello",
        tags: "[['p', 'b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2'], ['t', 'nostr']]",
    },
    Body {
        id: E2,
        pubkey: P1,
        kind: 1,
        created_at: C1 + 20,
        level: "lean",
        insert_day: INS,
        content: "",
        tags: "[['t', 'nostr']]",
    },
    Body {
        id: E2,
        pubkey: P1,
        kind: 1,
        created_at: C1 + 20,
        level: "full",
        insert_day: INS,
        content: "two",
        tags: "[['t', 'nostr']]",
    },
    Body {
        id: E3,
        pubkey: P2,
        kind: 0,
        created_at: C1 + 30,
        level: "meta",
        insert_day: INS,
        content: "",
        tags: "[]",
    },
    Body {
        id: E4,
        pubkey: P2,
        kind: 4,
        created_at: C1 + 10,
        level: "full",
        insert_day: INS,
        content: "dm",
        tags: "[]",
    },
    Body {
        id: E5,
        pubkey: P2,
        kind: 1,
        created_at: C5,
        level: "full",
        insert_day: INS_OLD,
        content: "old",
        tags: "[]",
    },
    Body {
        id: E6,
        pubkey: P1,
        kind: 1,
        created_at: C_MAX,
        level: "full",
        insert_day: INS,
        content: "far",
        tags: "[]",
    },
    Body {
        id: E7,
        pubkey: P1,
        kind: 1,
        created_at: C1,
        level: "full",
        insert_day: INS,
        content: "decoy",
        tags: "[['t', 'bitcoin']]",
    },
    Body {
        id: E8,
        pubkey: P1,
        kind: 1,
        created_at: C1 + 1,
        level: "full",
        insert_day: INS + 2,
        content: "late",
        tags: "[]",
    },
    Body {
        id: E8,
        pubkey: P1,
        kind: 1,
        created_at: C1 + 1,
        level: "full",
        insert_day: INS,
        content: "late",
        tags: "[]",
    },
    // On `live`, and vanished there: each for a cause.
    Body {
        id: EXPIRED,
        tags: "[['expiration', '1796097600']]",
        ..OTHER
    },
    Body {
        id: DELETED,
        ..OTHER
    },
    Body {
        id: LEFT,
        pubkey: P3,
        ..OTHER
    },
    Body {
        id: AHEAD,
        created_at: C_AHEAD,
        ..OTHER
    },
    // Two versions of a list, of which `current` has the newer one.
    Body {
        id: LIST_OLD,
        kind: 10_002,
        ..OTHER
    },
    Body {
        id: LIST_NEW,
        kind: 10_002,
        created_at: C2 + 1,
        ..OTHER
    },
    // Two versions of an address, the newer one of a day that `current` does not have yet; the same author has another
    // address, and one with a version that is dated 3 days after it came, which never wins.
    Body {
        id: NOTE_OLD,
        kind: 30_023,
        tags: "[['d', 'x']]",
        ..OTHER
    },
    Body {
        id: NOTE_NEW,
        kind: 30_023,
        created_at: C2 + 1,
        insert_day: INS + 1,
        tags: "[['d', 'x']]",
        ..OTHER
    },
    Body {
        id: NOTE_OTHER,
        kind: 30_023,
        tags: "[['d', 'y']]",
        ..OTHER
    },
    Body {
        id: NOTE_ALONE,
        kind: 30_023,
        tags: "[['d', 'z']]",
        ..OTHER
    },
    Body {
        id: NOTE_AHEAD,
        kind: 30_023,
        created_at: C1 + 4 * 86_400,
        insert_day: INS + 1,
        tags: "[['d', 'z']]",
        ..OTHER
    },
];

/// One row of `copy_changes`.
struct Change {
    id: &'static str,
    relay: u32,
    seq: u16,
    method: &'static str,
    with_login: bool,
    import_id: u16,
    noticed_ms: i64,
}

fn changes() -> Vec<Change> {
    let ours = |id, relay, seq, method, noticed_ms| Change {
        id,
        relay,
        seq,
        method,
        with_login: false,
        import_id: 0,
        noticed_ms,
    };
    let login = |id, relay, noticed_ms| Change {
        with_login: true,
        ..ours(id, relay, 0, "req", noticed_ms)
    };
    let import = |id, relay, seq, noticed_ms| Change {
        import_id: 1,
        ..ours(id, relay, seq, "import", noticed_ms)
    };
    let mut all = vec![
        ours(E1, LIVE, 0, "live", F1),
        ours(E1, LIVE, 1, "req", h(5, 0)),
        ours(E1, LIVE, 2, "req", h(9, 0)),
        ours(E1, LIVE, 3, "req", h(12, 0)),
        // Two changes that were written again a day later: the first time and the first day stay.
        ours(E1, LIVE, 0, "live", F1 + DAY),
        ours(E1, LIVE, 1, "req", h(29, 0)),
        ours(E1, MAIN_ALIAS, 0, "req", F1 + 5_000),
        ours(E1, TWIN, 0, "req", F1 + 6_000),
        ours(E1, TWIN_ALIAS, 0, "req", F1 + 7_000),
        ours(E1, TWIN_ALIAS, 1, "req", h(5, 0)),
        ours(E1, ANNOUNCED_ALIAS, 0, "neg", F1 + 8_000),
        login(E1, LOGIN_ALIAS, F1 + 9_000),
        import(E1, IMPORT_READ, 0, F1 + 10_000),
        import(E1, IMPORT, 0, F1 + 11_000),
        import(E1, IMPORT, 1, h(6, 0)),
        ours(E1, IMPORT_LATE, 0, "req", F1 + 12_000),
        import(E1, IMPORT_LATE, 1, h(6, 0)),
        // Announced, then served.
        ours(E2, ANNOUNCED, 0, "neg", F1 + 20_000),
        ours(E2, ANNOUNCED, 0, "req", h(2, 0)),
        login(E3, LIVE, F1 + 30_000),
        // A direct message is an event like the others.
        ours(E4, LIVE, 0, "live", F1 + 10_000),
        import(E4, IMPORT, 0, F1),
        import(E4, IMPORT, 1, h(6, 0)),
        // Before the prune of its month, and on a later day.
        ours(E5, LIVE, 0, "live", 1_791_000_050_000),
        ours(E5, TWIN, 0, "live", h(50, 0)),
        ours(E6, LIVE, 0, "live", F1),
        ours(E7, MAIN_ALIAS, 0, "req", F1 + 7_000),
        // Lost at one address of the relay, then at the other: the relay lost it once.
        ours(EXPIRED, TWIN, 0, "req", F1),
        ours(EXPIRED, TWIN_ALIAS, 0, "req", F1),
        ours(EXPIRED, TWIN_ALIAS, 1, "req", h(5, 0)),
        ours(EXPIRED, TWIN, 1, "req", h(6, 0)),
        ours(LEFT, ANNOUNCED, 0, "req", F1),
        ours(LEFT, ANNOUNCED, 1, "req", h(5, 0)),
        ours(LIST_NEW, TWIN, 0, "req", F1),
        ours(NOTE_NEW, TWIN, 0, "req", F1 + DAY),
        ours(NOTE_AHEAD, TWIN, 0, "req", F1 + DAY),
    ];
    for id in [EXPIRED, DELETED, LEFT, LIST_OLD] {
        all.push(ours(id, LIVE, 0, "live", F1));
        all.push(ours(id, LIVE, 1, "req", h(5, 0)));
    }
    all
}

/// One reading, as its last row says it.
#[derive(Clone)]
struct Reading {
    relay: u32,
    looks_at: &'static str,
    with_login: bool,
    kinds: &'static str,
    t_from: u64,
    t_to: u64,
    reached: u64,
    started_ms: i64,
    ended_ms: i64,
    outcome: &'static str,
    reason: &'static str,
    listed: Option<u32>,
    not_given: u32,
    unread: &'static [u64],
    /// What its row said before the end: when, and how far it was.
    before: (i64, u64),
}

/// The time around C1 that most readings ask for.
pub(crate) const FROM: u64 = C1 - 1_000;
pub(crate) const TO: u64 = C1 + 1_000;
/// The end of what the second reading of `never` asks for: the year 2096.
const FAR: u64 = 4_000_000_000;

fn readings() -> Vec<Reading> {
    let whole = |relay, started_ms, ended_ms| Reading {
        relay,
        looks_at: "past",
        with_login: false,
        kinds: "[(0, 65535)]",
        t_from: FROM,
        t_to: TO,
        reached: FROM,
        started_ms,
        ended_ms,
        outcome: "complete",
        reason: "",
        listed: None,
        not_given: 0,
        unread: &[],
        before: (started_ms + (ended_ms - started_ms) / 2, TO),
    };
    let at = |relay, hour| whole(relay, h(hour, 0), h(hour + 1, 0));
    let from_0 = |r| Reading {
        t_from: 0,
        reached: 0,
        ..r
    };
    let short = |relay, outcome, reason| Reading {
        reached: C1 + 500,
        outcome,
        reason,
        before: (h(2, 30), C1 + 700),
        ..from_0(at(relay, 2))
    };
    let live = |relay, until| Reading {
        looks_at: "live",
        t_from: 0,
        t_to: 0,
        reached: 0,
        outcome: "interrupted",
        reason: "connection-lost",
        before: (F1, 0),
        ..whole(relay, F1 - HOUR, until)
    };
    let with_a_list = |r| Reading {
        listed: Some(1),
        not_given: 1,
        ..r
    };
    vec![
        live(LIVE, h(20, 0)),
        whole(LIVE, h(4, 30), h(5, 0)),
        whole(LIVE, h(8, 30), h(9, 0)),
        whole(LIVE, h(11, 30), h(12, 0)),
        at(MAIN, 2),
        at(TWIN, 6),
        from_0(at(NEVER, 1)),
        Reading {
            t_to: FAR,
            before: (h(3, 30), FAR),
            ..from_0(at(NEVER, 3))
        },
        short(REFUSED, "refused", "auth-required"),
        short(CUT, "interrupted", "turn-ended"),
        Reading {
            kinds: "[(0, 0), (2, 65535)]",
            ..at(KINDS, 2)
        },
        whole(
            EARLY,
            F1 - 110_000, // 10 s before C1
            F1,
        ),
        // It began on 5 December, got to its end before midnight, and its last row is of the day after.
        Reading {
            before: (h(119, 30), FROM),
            ..whole(OFF, h(119, 0), h(121, 0))
        },
        at(ANNOUNCED, 3),
        with_a_list(whole(UNSERVED, F1 + HOUR, F1 + 2 * HOUR)),
        with_a_list(at(UNSERVED_LATER, 2)),
        at(LOGIN, 2),
        Reading {
            unread: &[C1 - 7, C1],
            ..at(CROWDED, 2)
        },
        at(IMPORT_READ, 1),
        live(HEARD, h(1, 0)),
    ]
}

fn time(ms: i64) -> String {
    format!("fromUnixTimestamp64Milli({ms}, 'UTC')")
}

/// The statements of one write of the fixture, with `bb.` and `bigbrotr.` as the files write them.
fn statements() -> Vec<String> {
    let list = |rows: Vec<String>| rows.join(", ");
    let mut out = Vec::new();
    // each relay on a host of its own number, with its alias
    let relays = RELAYS.map(|(id, url)| {
        let host = ALIASES
            .iter()
            .find(|(alias, _)| *alias == id)
            .map_or(id, |(_, relay)| *relay);
        format!(
            "({id}, '{url}', 'clearnet', {host}, {}, 'listed')",
            time(F1 - DAY)
        )
    });
    out.push(format!(
        "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES {}",
        list(relays.to_vec())
    ));
    let aliases =
        ALIASES.map(|(alias, relay)| format!("({alias}, {relay}, 1, now64(3), 'alias-test')"));
    out.push(format!(
        "INSERT INTO relay_of_url VALUES {}",
        list(aliases.to_vec())
    ));
    // The day with provenance `off` is 6 December.
    out.push(format!(
        "INSERT INTO config_log (at, provenance) VALUES ({}, 'all'), ({}, 'off'), ({}, 'all')",
        time(F1 - 2 * HOUR),
        time(h(130, 0)),
        time(h(132, 0))
    ));
    out.push(format!(
        "INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, round_outcome, alias_of, reason, round) VALUES \
         (1, {}, '', 'active', 'up', '', 0, 'validated', 0), \
         (1, {}, 'active', 'dormant', 'down', 'failed', 0, 'down-7d', 7), \
         (1, {}, 'dormant', 'dormant', 'down', 'refused', 0, 'round', 8), \
         (3, {}, '', 'active', 'up', '', 0, 'validated', 0), \
         (3, {}, 'active', 'alias', 'up', '', 2, 'alias-test', 0)",
        time(h(-48, 0)),
        time(h(-24, 0)),
        time(h(-12, 0)),
        time(h(-48, 0)),
        time(h(-24, 0))
    ));
    let bodies = BODIES.iter().map(|b| {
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
            b.insert_day
        )
    });
    out.push(format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) VALUES {}",
        list(bodies.collect())
    ));
    // The locators, as the chain writes them for every body row.
    out.push("INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events".to_owned());
    out.push("INSERT INTO by_time SELECT kind, created_at, substring(id, 1, 8), substring(pubkey, 1, 4) FROM events".to_owned());
    out.push("INSERT INTO by_author SELECT substring(pubkey, 1, 8), created_at, kind, substring(id, 1, 8) FROM events".to_owned());
    out.push(
        "INSERT INTO tags SELECT t[1], t[2], created_at, kind, substring(pubkey, 1, 4), substring(id, 1, 4) \
         FROM events ARRAY JOIN tags AS t WHERE length(t[1]) = 1"
            .to_owned(),
    );
    let changes = changes().into_iter().map(|c| {
        let body = BODIES.iter().find(|b| b.id == c.id).unwrap();
        format!(
            "({}, unhex('{}'), {}, {}, '{}', {}, {}, {}, {}, {})",
            body.created_at,
            c.id,
            c.relay,
            c.seq,
            c.method,
            c.with_login,
            c.import_id,
            time(c.noticed_ms),
            c.noticed_ms / DAY,
            body.kind
        )
    });
    out.push(format!(
        "INSERT INTO copy_changes (created_at, id, relay_url_id, change_number, method, with_login, import_id, noticed_at, insert_day, kind) \
         VALUES {}",
        list(changes.collect())
    ));
    let readings = readings().into_iter().flat_map(|r| {
        let (ended_ms, reached) = r.before;
        let whole = r.looks_at == "live" || reached <= r.t_from;
        let before = Reading {
            reached,
            ended_ms,
            outcome: if whole { "complete" } else { "interrupted" },
            reason: if whole { "" } else { "turn-ended" },
            not_given: 0,
            ..r.clone()
        };
        [before, r].map(|r| {
            format!(
                "({}, {}, '{}', {}, {}, {}, {}, {}, {}, '{}', '{}', {}, {}, {:?}, {})",
                r.relay,
                time(r.started_ms),
                r.looks_at,
                r.with_login,
                r.kinds,
                r.t_from,
                r.t_to,
                r.reached,
                time(r.ended_ms),
                r.outcome,
                r.reason,
                r.listed.map_or("NULL".to_owned(), |n| n.to_string()),
                r.not_given,
                r.unread,
                r.ended_ms / DAY
            )
        })
    });
    out.push(format!(
        "INSERT INTO readings (relay_url_id, started_at, looks_at, with_login, kinds, created_from, created_to, read_back_to, ended_at, outcome, reason, \
           listed, ids_not_given, incomplete_created_at, insert_day) VALUES {}",
        list(readings.collect())
    ));
    out.push(format!(
        "INSERT INTO current SELECT kind, pubkey, arrayFirst(t -> t[1] = 'd', tags)[2] AS d, max((created_at, bitNot(id))), \
           count() FROM events WHERE kind IN (10002, 30023) AND insert_day = {INS} GROUP BY kind, pubkey, d"
    ));
    out.push(format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES \
         ('e', unhex('{DELETED}'), unhex('{P4}'), '', {C2} + 5), \
         ('v', unhex('{P3}'), unhex('{P3}'), 'wss://live.example wss://nowhere.example', {C2} + 5)"
    ));
    out.push(format!(
        "INSERT INTO relay_latest (host, relay_url_id, type, port, at, status, reason, ms, health) VALUES \
         (1, 1, 'open', 0, {}, 'ok', '', 40, 'up'), \
         (1, 0, 'dns', 0, {}, 'ok', '', 5, ''), \
         (2, 3, 'open', 0, {}, 'ok', '', 30, 'up'), \
         (2, 2, 'open', 0, {}, 'fail', 'timeout', NULL, 'down'), \
         (2, 0, 'dns', 0, {}, 'fail', 'dns', NULL, '')",
        time(h(1, 0)),
        time(h(1, 0)),
        time(h(-24, 0)),
        time(h(2, 0)),
        time(h(1, 0))
    ));
    out.push(format!(
        "INSERT INTO derived_state VALUES ('relay_latest', {INS}, 1, 1, NULL, [], [], 'ok', {0}), \
         ('current', {INS}, 1, 1, NULL, [], [], 'ok', {0})",
        time(S0)
    ));
    // The prune of 2026-10 still runs, which already marks the month removed.
    out.push(format!(
        "INSERT INTO prune_log VALUES (1, {0}, 'months', '[202610]', ['copy_changes', 'events'], 'running', 2, 2, {0})",
        time(h(1, 0))
    ));
    out
}

/// The tables that the fixture writes and that a merge changes.
const TABLES: [&str; 14] = [
    "relay_urls",
    "events",
    "id_index",
    "by_time",
    "by_author",
    "tags",
    "copy_changes",
    "readings",
    "current",
    "deletion",
    "relay_latest",
    "relay_of_url",
    "derived_state",
    "prune_log",
];

async fn run(db: &TempDb, sql: &str) {
    let done = db.clickhouse().query_raw(sql).execute().await;
    done.unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// Stops the merges of the tables of the fixture, so that each write stays a part of its own, loads the relay map loader
/// of the test, and writes the fixture once; the relay map holds the aliases at once.
pub(crate) async fn write(db: &TempDb) {
    for table in TABLES {
        run(db, &format!("SYSTEM STOP MERGES {}.{table}", db.name())).await;
    }
    crate::canon_loader(db).await;
    again(db).await;
    run(
        db,
        &format!("SYSTEM RELOAD DICTIONARY {}.relay_of_url_now", db.name()),
    )
    .await;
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

/// Joins the parts of each table, so that one row of each key is left.
pub(crate) async fn merge(db: &TempDb) {
    for table in TABLES {
        run(db, &format!("SYSTEM START MERGES {}.{table}", db.name())).await;
        run(db, &format!("OPTIMIZE TABLE {table} FINAL")).await;
    }
}

/// `sql` with the names of the views of `db`, as migrate names them.
pub(crate) fn views(db: &TempDb, sql: &str) -> String {
    Target {
        database: db.name().to_owned(),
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
