//! The document of one author: the profile, the kinds, the months, the marks, the rank, the followers and the requests to
//! delete.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_core::doc::{AuthorDoc, AuthorMarked, MissingWord, OutboxReason, RankState, Stored};
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{Kind, Level, PubKey, nip19};
use bigbrotr_query::{Budget, Query, ReadError};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::testkit::ranking::{Ranked, Ranking};
use bigbrotr_store::testkit::{self, TempDb};
use serde_json::json;

use common::{
    ANSWER, Reads, budget, database, done, maintain_says, query, query_storing, rebuild_day, run,
    too_broad,
};

/// The insert day 2026-12-09, the last closed one.
const D: u16 = 20_796;
const DAY: u64 = 86_400;
const A: [u8; 32] = [0xaa; 32];
const TABLES: [&str; 6] = [
    "author_counts",
    "author_kind",
    "current",
    "deletion",
    "list_span",
    "write_relay_span",
];

/// 12:00 UTC of the day `days` before `D`.
fn ago(days: u64) -> u64 {
    (u64::from(D) - days) * DAY + DAY / 2
}

/// 00:00 UTC of the day `days` before `D`.
fn start(days: u64) -> u64 {
    ago(days) - DAY / 2
}

/// A stored event: its id is the byte `n` 32 times.
async fn event(db: &TempDb, n: u8, key: [u8; 32], kind: u16, created_at: u64, tags: &str) {
    insert(db, n, key, kind, created_at, tags, "full", D).await;
}

#[allow(clippy::too_many_arguments)] // the columns of one row
async fn insert(
    db: &TempDb,
    n: u8,
    key: [u8; 32],
    kind: u16,
    created_at: u64,
    tags: &str,
    level: &str,
    insert_day: u16,
) {
    run(
        db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) VALUES \
             ({kind}, unhex('{}'), {created_at}, unhex(repeat('{n:02x}', 32)), unhex(repeat('00', 64)), {tags}, 'x', 1, \
              '{level}', {insert_day})",
            hex::encode(key)
        ),
    )
    .await;
    run(
        db,
        &format!(
            "INSERT INTO by_author VALUES (unhex('{}'), {created_at}, {kind}, unhex(repeat('{n:02x}', 8)))",
            hex::encode(&key[..8])
        ),
    )
    .await;
}

/// A sighting of the event `n` on the address `relay` at noon of the insert day `insert_day`.
async fn seen(db: &TempDb, n: u8, relay: u32, insert_day: u16) {
    run(
        db,
        &format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) \
             SELECT created_at, id, {relay}, 'req', 0, fromUnixTimestamp64Milli({}), {insert_day}, kind FROM events \
             WHERE id = unhex(repeat('{n:02x}', 32))",
            (u64::from(insert_day) * DAY + DAY / 2) * 1_000
        ),
    )
    .await;
}

/// The registry `wss://r<id>.example` of these addresses, each on the host of its number.
async fn relays(db: &TempDb, ids: impl IntoIterator<Item = u32>) {
    let rows: Vec<String> = ids
        .into_iter()
        .map(|id| format!("({id}, 'wss://r{id}.example', 'clearnet', {id}, now64(3), 'seed')"))
        .collect();
    run(
        db,
        &format!(
            "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES {}",
            rows.join(", ")
        ),
    )
    .await;
}

/// The relay lists of `key`, whose events are there: one version for each of `versions`, `(created_at, id, the addresses
/// for writes)`, the newest one with the addresses `reads` too. It gives the events these tags, and writes what the job
/// makes of them.
async fn lists(db: &TempDb, key: [u8; 32], versions: &[(u64, u8, &[u32])], reads: &[u32]) {
    let key = hex::encode(key);
    let mut rows = Vec::new();
    for (i, (from, n, writes)) in versions.iter().enumerate() {
        let to = versions.get(i + 1).map_or(u64::MAX, |next| next.0);
        let reads = if to == u64::MAX { reads } else { &[] };
        let of = |ids: &[u32], marker: &'static str| -> Vec<_> {
            let url = |id| (format!("wss://r{id}.example"), marker);
            ids.iter().map(url).collect()
        };
        let itself = vec![(String::new(), "")];
        for (url, marker) in [of(writes, "write"), of(reads, "read"), itself].concat() {
            rows.push(format!(
                "(unhex('{key}'), '{url}', '{marker}', {from}, unhex(repeat('{n:02x}', 32)), {to}, 1)"
            ));
        }
        let tags = [of(writes, "write"), of(reads, "read")].concat();
        let tags = tags
            .iter()
            .map(|(url, marker)| format!("['r', '{url}', '{marker}']"));
        let tags = tags.collect::<Vec<_>>().join(", ");
        run(
            db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
                 SELECT kind, pubkey, created_at, id, sig, [{tags}], content, content_len, level, insert_day FROM events \
                 WHERE id = unhex(repeat('{n:02x}', 32)) LIMIT 1"
            ),
        )
        .await;
    }
    run(
        db,
        &format!("INSERT INTO write_relay_span (pubkey, url, marker, valid_from, list, valid_to, tags_known) VALUES {}", rows.join(", ")),
    )
    .await;
}

/// The rows of the steps `current`, `author_kind` and `deletion` of the day job, from the events of the days up to `day`,
/// and the checkpoint of every table that the document reads. An event arrived at noon of its insert day.
async fn close(db: &TempDb, day: u16) {
    for sql in [
        "TRUNCATE TABLE author_kind".to_owned(),
        format!(
            "INSERT INTO author_kind SELECT pubkey, kind, count(), min(created_at), max(created_at), min(insert_day) \
             FROM events FINAL WHERE insert_day <= {day} GROUP BY pubkey, kind"
        ),
        format!(
            "INSERT INTO current \
             SELECT kind, pubkey, if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '') AS dt, \
                    max((created_at, bitNot(id))), 1 \
             FROM events FINAL \
             WHERE insert_day <= {day} AND created_at <= toUInt64(insert_day) * 86400 + 43200 + 86400 \
               AND (kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999) \
             GROUP BY kind, pubkey, dt"
        ),
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) \
             SELECT if(t[1] = 'e', 'e', 'a') AS tk, if(t[1] = 'e', unhex(t[2]), t[2]) AS target, pubkey, '', \
                    max(created_at) \
             FROM events FINAL ARRAY JOIN tags AS t \
             WHERE kind = 5 AND insert_day <= {day} AND t[1] IN ('e', 'a') GROUP BY tk, target, pubkey"
        ),
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) \
             SELECT 'v', substring(pubkey, 1, 32), pubkey, \
                    multiIf(empty(r), 'none', has(r, 'ALL_RELAYS'), '', arrayStringConcat(r, ' ')) AS scope, \
                    max(created_at) \
             FROM (SELECT pubkey, created_at, \
                          arraySort(arrayMap(t -> t[2], arrayFilter(t -> t[1] = 'relay', tags))) AS r \
                   FROM events FINAL WHERE kind = 62 AND insert_day <= {day}) GROUP BY pubkey, scope"
        ),
    ] {
        run(db, &sql).await;
    }
    for table in TABLES {
        done(db, table, day, "ok").await;
    }
}

async fn author(q: &Query, key: [u8; 32]) -> AuthorDoc {
    q.author(&PubKey(key), ANSWER).await.unwrap()
}

/// The word of an author with events, of which no sighting names a relay.
/// The two blocks on where the events are: they wait for the new form of that question (#2655), and no other block does.
const WAIT: [(&str, MissingWord); 2] = [
    ("found_on", MissingWord::NotYet),
    ("relays_per_event", MissingWord::NotYet),
];

/// The words of `doc` less those of `WAIT`.
fn missing(doc: &AuthorDoc) -> Vec<(&str, MissingWord)> {
    let words = doc.missing.0.iter();
    let words = words.map(|(field, word)| (field.as_str(), *word));
    words.filter(|word| !WAIT.contains(word)).collect()
}

const TAGS: &str = "[]";

/// The tags of an event that expires at `at`.
fn expires(at: impl std::fmt::Display) -> String {
    format!("[['expiration', '{at}']]")
}

// Property: a key with only events of kinds 445 and 1059 is a one-time key and still shows its kinds; any other key is
// counted without them. A one-time key has no count and no follower, also when a follow list names it. A key with no
// stored event is `404`, and `503` while `by_author` can lack rows, also when the key shares its first 8 bytes with a
// stored author. `declared_since` is the version from which each list named the relay, `first_insert_day` the first day
// of a sighting on it. Source of truth: the events written here, and a direct query over the sightings.
#[tokio::test]
async fn one_time_key() {
    let db = database().await;
    relays(&db, [1, 2]).await;
    let wraps = [0xbb; 32];
    for n in 1..=3 {
        event(&db, n, wraps, 1059, ago(n.into()), TAGS).await;
    }
    event(&db, 4, wraps, 445, ago(2), TAGS).await;
    event(&db, 0x11, A, 10_002, ago(70), "[['r', 'wss://r1.example']]").await;
    event(&db, 0x12, A, 10_002, ago(40), "[['r', 'wss://r2.example']]").await;
    event(
        &db,
        0x13,
        A,
        10_002,
        ago(10),
        "[['r', 'wss://r1.example'], ['r', 'wss://r2.example']]",
    )
    .await;
    event(&db, 0x14, A, 1059, ago(9), TAGS).await;
    event(&db, 0x16, A, 445, ago(8), TAGS).await;
    event(&db, 0x15, A, 1, ago(200), TAGS).await;
    // r1 left the list and came back
    let versions: &[(u64, u8, &[u32])] = &[
        (ago(70), 0x11, &[1]),
        (ago(40), 0x12, &[2]),
        (ago(10), 0x13, &[1, 2]),
    ];
    lists(&db, A, versions, &[]).await;
    for (n, relay, insert_day) in [
        (0x11, 1, D - 3),
        (0x12, 1, D - 8),
        (0x13, 1, D),
        (0x15, 2, D - 1),
    ] {
        seen(&db, n, relay, insert_day).await;
    }
    // A follows the one-time key too.
    named(&db, 3, A, &[(ago(9), 0x17, &[wraps], D)]).await;
    close(&db, D).await;
    rebuild_by_author(&db).await;
    let q = query(&db).await;

    let doc = author(&q, wraps).await;
    assert!(doc.one_time_key);
    let kinds = |doc: &AuthorDoc| -> Vec<(u16, u64, Option<Stored>)> {
        let kinds = doc.kinds.iter().flatten();
        kinds.map(|k| (k.kind, k.events, k.level)).collect()
    };
    let full = Some(Stored::Full);
    assert_eq!(kinds(&doc), [(1059, 3, full), (445, 1, full)]);
    assert_eq!(doc.events.unwrap().total, 4);
    assert_eq!(doc.months.as_ref().unwrap()[0].events, 4);
    // No statistic holds its relays, which is not "found nowhere", nor a count of it, though others name it.
    assert_eq!(doc.found_on, None);
    assert_eq!((&doc.counts, &doc.follows_change), (&None, &None));
    assert_eq!(
        missing(&doc),
        ["found_on", "counts", "follows_change", "relays_per_event"]
            .map(|field| (field, MissingWord::NotMeasured))
    );

    let doc = author(&q, A).await;
    assert!(!doc.one_time_key);
    assert_eq!(
        kinds(&doc),
        [(10_002, 3, Some(Stored::Full)), (1, 1, Some(Stored::Full))]
    );
    let events = doc.events.unwrap();
    assert_eq!(
        (
            events.total,
            events.first_created_at,
            events.last_created_at
        ),
        (4, ago(200), ago(10))
    );
    let mut near = A;
    near[31] = 0;
    for key in [near, [0xee; 32]] {
        let e = q.author(&PubKey(key), ANSWER).await.unwrap_err();
        assert_eq!(e.problem().status, 404, "{e:?}");
    }
    testkit::is_whole(db.postgres(), Locator::ByAuthor, false).await;
    let e = q.author(&PubKey([0xee; 32]), ANSWER).await.unwrap_err();
    assert!(matches!(e, ReadError::IndexIncomplete { .. }), "{e:?}");
    let doc = author(&q, A).await;
    assert_eq!(doc.months, None);
    assert_eq!(missing(&doc), [("months", MissingWord::NotMeasured)]);
}

// Property: the profile, the follows and the relay list are those of the newest version by the rule of the current
// state, also before the first closed day and for an author, or a list, that came after the last one, whose relays wait
// for their first check. Each part that is `null` for a known cause has its word: a kind at `skip`, a version at `meta`,
// a count that comes with the next closed day: of a key with no event up to it, the counts of its own events. A count that does not fit the budget is refused as a whole. Source of truth: the versions written here and docs/spec/api.md#res-author.
#[tokio::test]
async fn parts_and_their_words() {
    let db = database().await;
    relays(&db, [1]).await;
    let [p, q_] = ["11", "22"].map(|b| b.repeat(32));
    let me = hex::encode(A);
    // twice the same, not a key, the zero key, the author itself
    let follows = format!(
        "[['p', '{p}'], ['p', '{q_}', 'wss://r1.example'], ['p', '{p}'], ['p', 'x'], ['p'], \
          ['p', repeat('0', 64)], ['p', '{me}'], ['e', '{p}']]"
    );
    event(&db, 1, A, 0, ago(9), TAGS).await;
    event(&db, 2, A, 0, ago(8), TAGS).await;
    event(&db, 3, A, 3, ago(9), TAGS).await;
    event(&db, 4, A, 3, ago(8), &follows).await;
    event(
        &db,
        5,
        A,
        10_002,
        ago(8),
        "[['r', 'http://no.relay'], ['r']]",
    )
    .await;
    // a list at `meta`, a list that came after the last closed day, and an author who came after it
    let (b, c, d) = ([0xbb; 32], [0xcc; 32], [0xdd; 32]);
    for (n, kind) in [(0x21, 0), (0x22, 3), (0x23, 10_002)] {
        insert(&db, n, b, kind, ago(8), TAGS, "meta", D).await;
    }
    seen(&db, 0x21, 1, D).await;
    event(&db, 0x31, c, 1, ago(8), TAGS).await;
    let list = "[['r', 'wss://r1.example'], ['r', 'wss://new.example', 'read']]";
    insert(&db, 0x32, c, 10_002, ago(8), list, "full", D + 1).await;
    insert(&db, 0x41, d, 1, ago(8), TAGS, "full", D + 1).await;
    rebuild_by_author(&db).await;

    // before the first closed day
    let q = query(&db).await;
    let doc = author(&q, A).await;
    assert_eq!(doc.complete_to, None);
    assert_eq!(
        (doc.events, doc.kinds.clone(), doc.found_on.clone()),
        (None, None, None)
    );
    let months = doc.months.iter().flatten();
    let months: Vec<(&str, u64)> = months.map(|m| (m.month.as_str(), m.events)).collect();
    assert_eq!(months, [("2026-11", 2), ("2026-12", 3)]);
    let not_yet = ["events", "kinds", "counts", "follows_change", "marked"]
        .map(|field| (field, MissingWord::NotYet));
    assert_eq!(missing(&doc), not_yet);
    assert_eq!((doc.rank, doc.rank_state), (None, Some(RankState::NoSeeds)));
    let before = (doc.profile, doc.follows, doc.relay_list);

    close(&db, D).await;
    let doc = author(&q, A).await;
    let now = (doc.profile.clone(), doc.follows, doc.relay_list.clone());
    assert_eq!(before, now);
    let profile = doc.profile.as_ref().unwrap();
    assert_eq!(
        (
            profile.id.clone(),
            profile.versions.get(),
            profile.content.as_deref()
        ),
        ("02".repeat(32), 2, Some("x"))
    );
    assert_eq!(doc.follows, Some(2));
    // the list names no relay by the URL rules
    assert_eq!(doc.relay_list, Some(vec![]));
    assert_eq!(missing(&doc), []);
    assert_eq!(doc.deletions.unwrap().requests, 0);

    let doc = author(&q, b).await;
    let profile = doc.profile.as_ref().unwrap();
    assert_eq!(
        (profile.content.as_deref(), profile.level),
        (None, Stored::Meta)
    );
    assert_eq!((doc.follows, doc.relay_list.clone()), (None, None));
    let at_meta = ["follows", "relay_list"].map(|field| (field, MissingWord::NotMeasured));
    assert_eq!(missing(&doc), at_meta);

    let doc = author(&q, c).await;
    assert_eq!((&doc.profile, doc.follows), (&None, None));
    let waits: Vec<_> = doc.relay_list.iter().flatten().collect();
    let waits: Vec<_> = waits.iter().map(|r| (r.relay.as_str(), r.reason)).collect();
    let (new, read) = (OutboxReason::NotYet, OutboxReason::NotDeclaredForWrites);
    let list = [
        ("wss://new.example", Some(read)),
        ("wss://r1.example", Some(new)),
    ];
    assert_eq!(waits, list);
    assert_eq!(missing(&doc), []);
    let doc = author(&q, d).await;
    assert_eq!((doc.events, doc.found_on.clone()), (None, None));
    let of_its_own = [
        "events",
        "kinds",
        "counts.reports_sent",
        "counts.notes",
        "counts.replies",
        "marked",
    ];
    assert_eq!(
        missing(&doc),
        of_its_own.map(|field| (field, MissingWord::NotYet))
    );
    // what others wrote of it up to the closed day is counted
    let counts = doc.counts.unwrap();
    assert_eq!((counts.followers, counts.notes), (Some(0), None));

    let skipped = KindPolicy::new(&[(Selector::Kind(Kind(3)), Level::Skip)], Level::Full).unwrap();
    let doc = author(&query_storing(&db, skipped).await, c).await;
    assert_eq!(
        missing(&doc),
        [
            ("follows", MissingWord::NotCollected),
            ("counts.followers", MissingWord::NotCollected),
            ("follows_change", MissingWord::NotCollected),
        ]
    );
    let skipped = KindPolicy::new(&[(Selector::Kind(Kind(5)), Level::Skip)], Level::Full).unwrap();
    let doc = author(&query_storing(&db, skipped).await, c).await;
    assert_eq!(doc.deletions, None);
    assert_eq!(
        missing(&doc),
        [
            ("marked.deletion_requested", MissingWord::NotCollected),
            ("deletions", MissingWord::NotCollected),
        ]
    );

    let e = q.author(&PubKey(A), budget(1)).await.unwrap_err();
    assert_eq!(too_broad(&e).1, ["use SQL for scans"]);
}

// Property: the published count of an author holds each event, and beside it stands how many of the same events carry
// each mark: 100 events, 10 of them that the author asked to delete by id or by coordinate, 2 expired and 3 replaced.
// Marked by nothing are an event that another author asked to delete, a request that a request names, a version newer
// than the request for its coordinate, a target that is no id, and an `expiration` that is no number. An event on a later
// day is in no number, nor one of a kind that one-time keys sign; a request to vanish at every relay marks what is not
// newer, and one to some relays marks nothing. With kind 5 at `meta` its count alone is not known. Source of truth:
// docs/spec/data.md#current-state, read by hand against the events below.
#[tokio::test]
async fn counts_with_marks() {
    let db = database().await;
    let (b, id) = ([0xbb; 32], |n: u8| hex::encode([n; 32]));
    let me = hex::encode(A);
    // notes 1 to 85, of which 80 is named by the other author, 81 expired, 82 expired with a request, and 83 to 85 do not
    // expire: a time to come, no number, 0
    for n in 1..=85 {
        let tags = match n {
            81 | 82 => expires(ago(1)),
            83 => expires(4_000_000_000_u64),
            84 => expires("soon"),
            85 => expires(0),
            _ => TAGS.to_owned(),
        };
        event(&db, n, A, 1, ago(20), &tags).await;
    }
    // two coordinates: one of three versions, with a request between the second and the third, and one of two
    for (n, d, days) in [
        (90, "a", 19),
        (91, "a", 18),
        (92, "a", 10),
        (93, "b", 19),
        (94, "b", 18),
    ] {
        event(&db, n, A, 30_023, ago(days), &format!("[['d', '{d}']]")).await;
    }
    // the requests: 7 notes and the expired one by id, then the versions of `a` up to it; the last names another request
    let named: Vec<String> = [1, 2, 3, 4, 5, 6, 7, 82]
        .map(|n| format!("['e', '{}']", id(n)))
        .to_vec();
    let requests = [
        (
            100,
            format!(
                "[{}, ['e', 'x'], ['e'], ['p', '{}']]",
                named.join(", "),
                id(9)
            ),
        ),
        (101, format!("[['a', '30023:{me}:a']]")),
        (102, format!("[['e', '{}'], ['a', '']]", id(100))),
    ];
    for (n, tags) in &requests {
        event(&db, *n, A, 5, ago(15), tags).await;
    }
    for n in 103..=109 {
        event(&db, n, A, 7, ago(3), TAGS).await;
    }
    event(
        &db,
        200,
        b,
        5,
        ago(5),
        &format!("[['e', '{}'], ['a', '30023:{me}:b']]", id(80)),
    )
    .await;
    // after the last closed day, and of the kinds that one-time keys sign
    insert(&db, 201, A, 1, ago(1), &expires(ago(1)), "full", D + 1).await;
    for (n, kind) in [(202, 445), (203, 1059)] {
        event(&db, n, A, kind, ago(4), &expires(ago(1))).await;
    }
    // two authors who asked to vanish: from every relay, and from one
    let (c, d) = ([0xcc; 32], [0xdd; 32]);
    for (key, first, relay) in [(c, 210, "ALL_RELAYS"), (d, 220, "wss://r1.example")] {
        event(&db, first, key, 1, ago(9), TAGS).await;
        event(
            &db,
            first + 1,
            key,
            62,
            ago(8),
            &format!("[['relay', '{relay}']]"),
        )
        .await;
        event(&db, first + 2, key, 1, ago(7), TAGS).await;
    }
    close(&db, D).await;
    rebuild_by_author(&db).await;

    let q = query(&db).await;
    let doc = author(&q, A).await;
    assert_eq!(doc.events.unwrap().total, 100);
    let marked = |deletion_requested, vanish_requested, expired, replaced| AuthorMarked {
        deletion_requested,
        vanish_requested,
        expired,
        replaced,
    };
    assert_eq!(doc.marked, Some(marked(Some(10), Some(0), 2, 3)));
    assert_eq!(missing(&doc), []);
    // the note and the request itself, not the note after it
    assert_eq!(
        author(&q, c).await.marked,
        Some(marked(Some(0), Some(2), 0, 0))
    );
    assert_eq!(
        author(&q, d).await.marked,
        Some(marked(Some(0), Some(0), 0, 0))
    );

    // a period with kind 5 at `meta`: a request without its tags can name any event
    run(
        &db,
        "INSERT INTO config_log (at, provenance, levels, since) VALUES \
         (now64(3), 'all', '{\"default\":\"full\",\"5\":\"meta\"}', 0)",
    )
    .await;
    let doc = author(&q, A).await;
    assert_eq!(doc.marked, Some(marked(None, Some(0), 2, 3)));
    let words = [("marked.deletion_requested", MissingWord::NotMeasured)];
    assert_eq!(missing(&doc), words);
}

// Property: an author with more events than the budget reads has every part of the document but `months` and `marked`,
// which are `null` with `over_budget`. Source of truth: the same document with a budget for all of its rows, and the number
// of rows written here.
#[tokio::test]
async fn months_over_the_budget() {
    let db = database().await;
    relays(&db, [1]).await;
    event(&db, 1, A, 10_002, ago(8), "[['r', 'wss://r1.example']]").await;
    event(&db, 2, A, 1, ago(7), TAGS).await;
    lists(&db, A, &[(ago(8), 1, &[1])], &[]).await;
    seen(&db, 1, 1, D).await;
    run(
        &db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level, insert_day) \
             SELECT 1, unhex('{}'), 1700000000 + number, SHA256(toString(number)), 'meta', {D} FROM numbers(200000)",
            hex::encode(A)
        ),
    )
    .await;
    run(
        &db,
        "INSERT INTO by_author SELECT substring(pubkey, 1, 8), created_at, kind, substring(id, 1, 8) FROM events \
         WHERE level = 'meta'",
    )
    .await;
    close(&db, D).await;
    rebuild_by_author(&db).await;
    let q = query(&db).await;
    let mut whole = author(&q, A).await;
    let events: u64 = whole.months.iter().flatten().map(|m| m.events).sum();
    assert_eq!(events, 200_002);
    let mut cut = q.author(&PubKey(A), budget(100_000)).await.unwrap();
    assert_eq!(cut.months, None);
    assert_eq!(cut.marked, None);
    let over = ["months", "marked"].map(|field| (field, MissingWord::OverBudget));
    assert_eq!(missing(&cut), over);
    assert_eq!(whole.marked.map(|m| (m.expired, m.replaced)), Some((0, 0)));
    whole.months = None;
    whole.marked = None;
    whole.missing = cut.missing.clone();
    cut.as_of_ms = whole.as_of_ms;
    assert_eq!(cut, whole);
}

// Property: where the levels of the kinds do not fit the budget, each kind stands with its number and no level, and
// `missing` says why. Source of truth: the rows written here: 300 kinds of the author, each among 299 events of others,
// more than one granule of `events` has.
#[tokio::test]
async fn levels_over_the_budget() {
    let db = database().await;
    event(&db, 1, A, 0, ago(8), "[]").await;
    run(
        &db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level, insert_day) \
             SELECT 2000 + number % 300, if(number < 300, unhex('{}'), SHA256(toString(number))), {}, \
                    SHA256(concat('e', toString(number))), 'full', {D} FROM numbers(90000)",
            hex::encode(A),
            ago(7)
        ),
    )
    .await;
    located(&db).await;
    close(&db, D).await;
    let q = query(&db).await;
    let levels = |doc: AuthorDoc| -> Vec<(u16, u64, Option<Stored>)> {
        let kinds = doc.kinds.unwrap().into_iter();
        kinds.map(|k| (k.kind, k.events, k.level)).collect()
    };
    let mut whole = levels(author(&q, A).await);
    let is_whole = |(_, events, level): &(u16, u64, Option<Stored>)| {
        (*events, *level) == (1, Some(Stored::Full))
    };
    assert_eq!(whole.len(), 301);
    assert!(whole.iter().all(is_whole), "{whole:?}");
    let cut = q.author(&PubKey(A), budget(40_000)).await.unwrap();
    let word = ("kinds.level", MissingWord::OverBudget);
    assert!(missing(&cut).contains(&word), "{:?}", cut.missing);
    for (_, _, level) in &mut whole {
        *level = None;
    }
    assert_eq!(levels(cut), whole);
}

/// `n` notes of `key`, one a minute back from the end of the window; those from the number `tie` on are of one second. A
/// third of them was seen on r1. A version of its relay list `days` before names r1 for writes.
async fn notes(db: &TempDb, key: [u8; 32], (list, days): (u8, u64), n: u64, tie: u64) {
    event(db, list, key, 10_002, ago(days), TAGS).await;
    lists(db, key, &[(ago(days), list, &[1])], &[]).await;
    let key = hex::encode(key);
    let last = start(0) + DAY - 60;
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level, insert_day) \
             SELECT 1, unhex('{key}'), {last} - 60 * least(number, {tie}), SHA256(concat('{key}', toString(number))), \
                    'full', {D} FROM numbers({n})"
        ),
        format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) \
             SELECT created_at, id, 1, 'req', 0, fromUnixTimestamp64Milli({last}000), {D}, kind FROM events \
             WHERE pubkey = unhex('{key}') AND kind = 1 AND cityHash64(id) % 3 = 0"
        ),
    ] {
        run(db, &sql).await;
    }
}

/// `by_author` of every event of the record.
async fn located(db: &TempDb) {
    run(
        db,
        "INSERT INTO by_author SELECT substring(pubkey, 1, 8), created_at, kind, substring(id, 1, 8) FROM events",
    )
    .await;
}

/// What the job writes of the lists of `author` of the kind `kind` that hold one after the other: `(created_at, id, the
/// named keys, insert day)`, no list without a row of its own.
async fn named(db: &TempDb, kind: u16, author: [u8; 32], versions: &[(u64, u8, &[[u8; 32]], u16)]) {
    let from = |i: usize| versions.get(i).map_or(u64::MAX, |version| version.0);
    let mut rows = Vec::new();
    for (i, (at, id, keys, insert_day)) in versions.iter().enumerate() {
        rows.push((ZERO, *at, *id, from(i + 1), *insert_day));
        for key in *keys {
            let names = |j: usize| {
                versions
                    .get(j)
                    .is_some_and(|version| version.2.contains(key))
            };
            if i > 0 && names(i - 1) {
                continue; // the span goes on
            }
            let end = (i + 1..=versions.len()).find(|j| !names(*j)).unwrap();
            rows.push((*key, *at, *id, from(end), *insert_day));
        }
    }
    let author = hex::encode(author);
    let rows: Vec<String> = rows
        .iter()
        .map(|(target, at, id, to, insert_day)| {
            let target = hex::encode(target);
            format!(
                "({kind}, unhex('{target}'), unhex('{author}'), {at}, unhex(repeat('{id:02x}', 32)), {to}, {insert_day}, 1, {D}, 0)"
            )
        })
        .collect();
    run(
        db,
        &format!("INSERT INTO list_span VALUES {}", rows.join(", ")),
    )
    .await;
}

const ZERO: [u8; 32] = [0; 32];

/// The row of `key` in `author_counts` for the insert day `insert_day`: the first `created_at`, posts, replies, reactions and
/// reports received, reports sent.
async fn counted(db: &TempDb, key: [u8; 32], insert_day: u16, [first, counts @ ..]: [u64; 6]) {
    let counts = counts.map(|n| n.to_string()).join(", ");
    let key = hex::encode(key);
    let sql = format!(
        "INSERT INTO author_counts VALUES (unhex('{key}'), {insert_day}, {first}, {counts})"
    );
    run(db, &sql).await;
}

// Property (`author::rank_and_counts`): a key of the graph has its rank, score and position with the run, and the counts
// that the run took; a key outside it has `not_in_graph` with the counts at the cut of the run, and no follower. Both
// have the public mutes at that cut, not those of today. With no seeds, and with seeds before the first run and over the
// bound, the counts are those of the last closed day, with the followers of today, and the state says why there is no
// rank. A count of a kind that is not stored has its word. Source of truth: the rows written here, counted by hand, and
// `named_at`, the view that the ranking reads, at every cut.
#[tokio::test]
async fn rank_and_counts() {
    let db = database().await;
    relays(&db, [1]).await;
    let [b, c, f, g] = [[0xbb; 32], [0xcc; 32], [0xf1; 32], [0xf2; 32]];
    for (n, key) in [(1, A), (2, b), (3, c), (4, f), (5, g)] {
        event(&db, n, key, 1, ago(9), TAGS).await;
    }
    rebuild_by_author(&db).await;
    // F names A and B from the day 5 before D, and B alone from the day before D; G names B since that day.
    let day = |days: u16| D - days;
    for kind in [3, 10_000] {
        named(
            &db,
            kind,
            f,
            &[
                (ago(5), 0x31, &[A, b], day(5)),
                (ago(1), 0x32, &[b], day(1)),
            ],
        )
        .await;
        named(
            &db,
            kind,
            g,
            &[(ago(5), 0x33, &[], day(5)), (ago(1), 0x34, &[b], day(1))],
        )
        .await;
    }
    counted(&db, A, day(3), [500, 7, 2, 40, 3, 1]).await;
    counted(&db, b, day(3), [900, 1, 1, 10, 0, 0]).await;
    counted(&db, b, day(1), [800, 4, 2, 5, 2, 1]).await;
    close(&db, D).await;

    let none = query(&db).await;
    let q = query(&db).await.ranking(true);
    let numbers = |doc: &AuthorDoc| {
        let c = doc.counts.clone().unwrap();
        let known = [
            c.followers,
            c.muted_by,
            c.reports_recd,
            c.reports_sent,
            c.notes,
            c.replies,
            c.reactions_recd,
            c.first_created_at,
        ];
        (c.as_of, known.map(|n| n.unwrap_or(u64::MAX)))
    };
    let of_today = [
        (A, [0, 0, 3, 1, 9, 2, 40, 500]),
        (b, [2, 2, 2, 1, 8, 3, 15, 800]),
        (c, [0, 0, 0, 0, 0, 0, 0, u64::MAX]),
    ];
    for (key, expected) in of_today {
        let doc = author(&none, key).await;
        assert_eq!(numbers(&doc), ("2026-12-09".to_owned(), expected));
        assert_eq!((doc.rank, doc.rank_state), (None, Some(RankState::NoSeeds)));
        let doc = author(&q, key).await;
        assert_eq!(numbers(&doc).1, expected);
        assert_eq!(doc.rank_state, Some(RankState::NoConvergedRun));
        assert_eq!(missing(&doc), []);
    }
    let over = json!({"as_of": "2026-12-09", "nodes": 6, "edges": 9, "need_bytes": 180, "bound_bytes": 100});
    let over = json!({"state": "over_memory_bound", "in_force": null, "last": null, "over": over});
    maintain_says(&db, &over).await;
    let doc = author(&q, A).await;
    assert_eq!(doc.rank_state, Some(RankState::OverTheMemoryBound));
    assert_eq!(numbers(&doc).1, of_today[0].1);

    // the last run has no key any more, as after a restore, and maintain has not read the runs yet
    let lost = "INSERT INTO rank_runs (run, as_of, passes, converged) VALUES (40, toUInt16(toDate('2026-12-09')), 80, 1)";
    run(&db, lost).await;
    maintain_says(&db, &json!(null)).await;
    let doc = author(&q, A).await;
    assert_eq!(doc.rank_state, Some(RankState::ComputedAnew));
    assert_eq!(numbers(&doc).1, of_today[0].1);

    // the run read the graph two days before D
    let key = |pubkey, score, rank| Ranked {
        pubkey,
        score,
        rank,
    };
    let keys = vec![key(f, 0.2, 0), key(A, 0.5, 100), key(b, 0.3, 0)];
    let ranking = Ranking {
        as_of: day(2),
        ..Ranking::of(41, keys, vec![(f, A), (f, b)])
    };
    ranking.write(&db).await;
    run(
        &db,
        &format!(
            "ALTER TABLE rank UPDATE first_ca = 500, posts = 7, replies = 2, reactions_recd = 40, reports_recd = 3, \
             reports_sent = 1 WHERE pubkey = unhex('{}') SETTINGS mutations_sync = 2",
            hex::encode(A)
        ),
    )
    .await;
    let doc = author(&q, A).await;
    assert_eq!(
        numbers(&doc),
        ("2026-12-07".to_owned(), [1, 1, 3, 1, 9, 2, 40, 500])
    );
    let rank = doc.rank.unwrap();
    assert_eq!(
        (rank.rank, rank.score, rank.position, doc.rank_state),
        (100, 0.5, 1, None)
    );
    let run_of = &rank.run;
    assert_eq!(
        (run_of.run, run_of.as_of.as_str(), run_of.converged),
        (41, "2026-12-07", true)
    );
    assert_eq!(
        (
            run_of.nodes,
            run_of.listed,
            run_of.dangling,
            run_of.edges,
            run_of.passes
        ),
        (3, 1, 2, 2, 41)
    );
    let seed = nip19::encode(&nip19::Input::Author(PubKey(f)));
    assert_eq!(run_of.seeds, [seed]);
    // not in the graph: the counts of the days up to the cut
    counted(&db, c, day(3), [700, 1, 0, 0, 0, 0]).await;
    counted(&db, c, day(1), [600, 1, 0, 0, 0, 0]).await;
    let doc = author(&q, c).await;
    assert_eq!(
        (&doc.rank, doc.rank_state),
        (&None, Some(RankState::NotInTheGraph))
    );
    assert_eq!(
        numbers(&doc),
        ("2026-12-07".to_owned(), [0, 0, 0, 0, 1, 0, 0, 700])
    );
    // left out by the run as a one-time key, with its first note a day later: one list at the cut names it, another one only after it
    let h = [0xf3; 32];
    named(&db, 3, h, &[(ago(5), 0x35, &[c], day(5))]).await;
    named(&db, 3, [0xf4; 32], &[(ago(1), 0x36, &[c], day(1))]).await;
    let doc = author(&q, c).await;
    assert_eq!(doc.rank_state, Some(RankState::NotInTheGraph));
    assert_eq!(numbers(&doc).1[0], 1);
    // the run of an earlier file, whose seeds are gone
    assert_eq!(author(&none, A).await.rank_state, Some(RankState::NoSeeds));

    // a newer run for each later cut
    for days in (0..=6).rev() {
        let ranking = Ranking {
            run: 60 - u32::from(days),
            as_of: day(days),
            ..ranking.clone()
        };
        ranking.write(&db).await;
        for key in [A, b] {
            let sql = format!(
                "SELECT count() FROM named_at(kind = 10000, cut = {}) WHERE target = unhex('{}')",
                day(days),
                hex::encode(key)
            );
            let of_the_view: u64 = db.clickhouse().query(&sql).fetch_one().await.unwrap();
            let counts = author(&q, key).await.counts.unwrap();
            assert_eq!(counts.muted_by, Some(of_the_view), "{days} days before");
        }
    }
}

// Property (`author::follows_change`): the followers gained and lost in the 30 days up to the last closed day. A
// follower is gained when a list names the key and the list before it did not, never by a first list, and lost by the
// next list, an empty one too; a list before the window counts in neither, and one follower can count in both. Source of
// truth: the counts of the fixture of docs/spec/statistics.md#list-span (B 1 and 1, C 0 and 1, D 1 and 1), and the
// edges of the window counted by hand.
#[tokio::test]
async fn follows_change() {
    let db = database().await;
    relays(&db, [1]).await;
    let key = |n: u8| [n; 32];
    let [a, b, c, d, e, f, z] = [1, 11, 12, 13, 5, 6, 0x77].map(key);
    for (n, key) in [(1, b), (2, c), (3, d), (4, z)] {
        event(&db, n, key, 1, ago(20), TAGS).await;
    }
    rebuild_by_author(&db).await;
    let versions: [(u64, u8, &[[u8; 32]], u16); 3] = [
        (ago(9), 0x41, &[b, c], D - 9),
        (ago(8), 0x42, &[b, d], D - 8),
        (ago(7), 0x43, &[], D - 7),
    ];
    named(&db, 3, a, &versions).await;
    named(
        &db,
        3,
        e,
        &[(ago(9), 0x44, &[f], D - 9), (ago(8), 0x45, &[f, b], D - 6)],
    )
    .await;
    named(&db, 3, f, &[(ago(9), 0x46, &[c], D - 9)]).await;
    // Z: a gain one second before the window and a loss at its first second; the first second after it counts not
    let from = start(29);
    let edges: [(u64, u8, &[[u8; 32]], u16); 5] = [
        (from - 9, 0x51, &[], D - 30),
        (from - 1, 0x52, &[z], D - 30),
        (from, 0x53, &[], D - 29),
        (start(0) + DAY - 1, 0x54, &[z], D),
        (start(0) + DAY, 0x55, &[], D),
    ];
    named(&db, 3, key(7), &edges).await;
    close(&db, D).await;

    let q = query(&db).await;
    for (key, gained, lost) in [(b, 1, 1), (c, 0, 1), (d, 1, 1), (z, 1, 1)] {
        let change = author(&q, key).await.follows_change.unwrap();
        let expected = ("2026-11-09", gained, lost);
        assert_eq!(
            (change.since.as_str(), change.gained, change.lost),
            expected
        );
    }
}

// Property (`author::a_lowered_list`): when `prune --marked --to meta` took the tags of the contact list of X, only what
// that list carried is not there. X has no `follows` and its word, and its counts stand. Y, whom nothing was lowered of,
// has its follows. B, whom X named until that list, has the followers whose lists are read: Y and Z. X is no loss of B, as
// nobody can say whom that list named, and Z, whose list came after one without tags, is no gain. Source of truth: the
// lists written here, by hand, with the rows that a rebuild makes of them (docs/spec/api.md#res-author).
#[tokio::test]
async fn a_lowered_list() {
    let db = database().await;
    relays(&db, [1]).await;
    let [b, x, y, z] = [0xb1, 0xa1, 0xa2, 0xa3].map(|n| [n; 32]);
    event(&db, 1, b, 1, ago(9), TAGS).await;
    let names_b = format!("[['p', '{}']]", hex::encode(b));
    insert(&db, 0x62, x, 3, ago(5), "[]", "meta", D - 5).await;
    event(&db, 0x63, y, 3, ago(4), &names_b).await;
    event(&db, 0x65, z, 3, ago(3), &names_b).await;
    rebuild_by_author(&db).await;
    let of_x: [(u64, u8, &[[u8; 32]], u16); 2] =
        [(ago(9), 0x61, &[b], D - 9), (ago(5), 0x62, &[], D - 5)];
    let of_z: [(u64, u8, &[[u8; 32]], u16); 2] =
        [(ago(6), 0x64, &[], D - 6), (ago(3), 0x65, &[b], D - 3)];
    named(&db, 3, x, &of_x).await;
    named(&db, 3, y, &[(ago(4), 0x63, &[b], D - 4)]).await;
    named(&db, 3, z, &of_z).await;
    run(
        &db,
        "INSERT INTO list_span SELECT * REPLACE (0 AS tags_known, written + 1 AS written) FROM list_span \
         WHERE target = toFixedString('', 32) AND list IN (unhex(repeat('62', 32)), unhex(repeat('64', 32)))",
    )
    .await;
    run(
        &db,
        "INSERT INTO prune_log VALUES (1, now64(3), 'level', '{\"marked\":true,\"to\":\"meta\"}', ['events'], 'done', \
         3, 2, now64(3))",
    )
    .await;
    close(&db, D).await;

    let q = query(&db).await;
    let unknown = |doc: &AuthorDoc| {
        let words = missing(doc).into_iter().map(|(field, _)| field.to_owned());
        let others = ["profile", "relay_list", "relays_per_event"];
        let of_lists = words.filter(|field| !others.contains(&field.as_str()));
        of_lists.collect::<Vec<_>>()
    };
    for (key, follows, followers) in [(b, None, 2), (x, None, 0), (y, Some(1), 0)] {
        let doc = author(&q, key).await;
        let counts = doc.counts.as_ref().unwrap();
        assert_eq!((doc.follows, counts.followers), (follows, Some(followers)));
        let rest = [
            counts.muted_by,
            counts.reports_recd,
            counts.notes,
            counts.reactions_recd,
        ];
        assert!(rest.iter().all(Option::is_some), "{counts:?}");
        let change = doc.follows_change.as_ref().unwrap();
        assert_eq!((change.gained, change.lost), (0, 0));
        let expected = if key == x { vec!["follows"] } else { vec![] };
        assert_eq!(unknown(&doc), expected);
    }
}

/// `by_author` from the stored events, as maintain rebuilds it.
async fn rebuild_by_author(db: &TempDb) {
    rebuild_day(db, &[Locator::ByAuthor], D.into()).await;
}

// Property: the document opens the parts of the months that have an event of the author, and none of the others: 24 more
// months of other keys, whose parts begin and end around every key, add no part to it and change nothing. A key with the
// same first eight bytes, which `by_author` cannot tell from the author, changes nothing either. Source of truth: the
// document and its parts before the other months came, from `system.query_log`.
#[tokio::test]
async fn only_the_months_of_the_author() {
    let db = database().await;
    relays(&db, [1]).await;
    run(&db, "SYSTEM STOP MERGES events").await;
    event(&db, 1, A, 0, ago(8), TAGS).await;
    event(&db, 2, A, 3, ago(8), "[['p', repeat('11', 32)]]").await;
    event(&db, 3, A, 10_002, ago(8), TAGS).await;
    event(&db, 4, A, 1, ago(3), TAGS).await;
    let request = format!("[['e', '{}']]", "04".repeat(32));
    event(&db, 5, A, 5, ago(1), &request).await;
    lists(&db, A, &[(ago(8), 3, &[1])], &[]).await;
    seen(&db, 4, 1, D).await;
    let mut twin = A;
    twin[31] = 0;
    event(&db, 6, twin, 0, ago(2), TAGS).await;
    close(&db, D).await;
    let read = async || {
        rebuild_by_author(&db).await;
        let q = query(&db).await;
        let reads = Reads::from_now(&db).await;
        let mut doc = author(&q, A).await;
        doc.as_of_ms = 0;
        let sent = reads.all_so_far(&db).await;
        let of_events = sent.iter().filter(|r| r.reads("events"));
        (doc, of_events.map(|r| r.parts).sum::<u64>())
    };
    let (doc, parts) = read().await;
    assert_eq!(doc.profile.as_ref().map(|p| p.versions.get()), Some(1));
    assert_eq!(
        doc.marked.as_ref().map(|m| m.deletion_requested),
        Some(Some(1))
    );
    assert_eq!(doc.deletions.as_ref().map(|d| d.requests), Some(1));

    let others = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, level, insert_day) \
         SELECT [0, 1, 3, 5, 10002][number % 5 + 1], SHA256(toString(number)), \
                {} - 2592000 * (1 + intDiv(number, 500)), SHA256(concat('other', toString(number))), 'full', {D} \
         FROM numbers(12000)",
        ago(30)
    );
    run(&db, &others).await;
    let months = "SELECT uniqExact(partition) FROM system.parts \
                  WHERE database = currentDatabase() AND table = 'events' AND active";
    let months: u64 = db.clickhouse().query(months).fetch_one().await.unwrap();
    assert!(months >= 24, "{months} months");
    let (after, more) = read().await;
    assert_eq!(after, doc);
    // one statement that opens them adds a part for each
    assert!(more < parts + 24, "{parts} parts, then {more}");
}

// Property: an event in a month that `by_author` does not have yet is on the page of its author, whichever way the table is
// behind: it waits for its rebuild, or the epoch of the event has written `events` and is not acknowledged. Source of
// truth: the events written here, which `by_author` never gets.
#[tokio::test]
async fn a_month_that_by_author_lacks() {
    let db = database().await;
    event(&db, 1, A, 1, ago(3), TAGS).await;
    let old = ago(200);
    for (n, kind, at) in [(2, 0, old), (3, 5, old - 40 * DAY)] {
        let sql = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, content, level, insert_day) VALUES \
             ({kind}, unhex('{}'), {at}, unhex(repeat('{n:02x}', 32)), 'x', 'full', {D})",
            hex::encode(A)
        );
        run(&db, &sql).await;
    }
    close(&db, D).await;
    let q = query(&db).await;
    testkit::is_whole(db.postgres(), Locator::ByAuthor, false).await;
    let waits = author(&q, A).await;
    testkit::is_whole(db.postgres(), Locator::ByAuthor, true).await;

    let epoch = 86_400_000 * (u64::from(D) + 1);
    let landed = format!(
        "INSERT INTO by_arrival SELECT {epoch}, substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4) \
         FROM events WHERE kind != 1"
    );
    run(&db, &landed).await;
    common::acknowledge(&db, &[epoch - 1]).await;
    let sql = format!("INSERT INTO open_epoch (epoch, writer) VALUES ({epoch}, 'live')");
    db.postgres().batch_execute(&sql).await.unwrap();
    let open = author(&q, A).await;

    for (name, doc) in [("waits", &waits), ("open", &open)] {
        let profile = doc.profile.as_ref();
        let profile = profile.map(|p| (p.created_at, p.versions.get()));
        assert_eq!(profile, Some((old, 1)), "{name}");
        assert_eq!(
            doc.deletions.as_ref().map(|d| d.requests),
            Some(1),
            "{name}"
        );
    }
    assert_eq!(missing(&waits)[0], ("months", MissingWord::NotMeasured));
    let months = open
        .months
        .iter()
        .flatten()
        .map(|m| (m.month.as_str(), m.events));
    assert_eq!(months.collect::<Vec<_>>(), [("2026-12", 1)]);
}

// Property: a key with 100,000 versions of its profile, the newest 5,000 dated ahead, has the name of the newest version
// that counts, and the read of its three current versions stays inside the budget of a reader without a token. Source of
// truth: the versions written here and the rule of docs/spec/data.md#current-state.
#[tokio::test]
async fn a_key_with_many_versions() {
    let db = database().await;
    let key = hex::encode(A);
    let (first, dated) = (ago(30), u64::from(D) * DAY + 90 * DAY);
    let versions = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
         SELECT 0, unhex('{key}'), if(number < 95000, {first} + number, {dated} + number), \
                unhex(leftPad(lower(hex(number)), 64, '0')), unhex(repeat('00', 64)), [], \
                concat('{{\"name\":\"', toString(number), '\"}}'), 16, 'full', {D} FROM numbers(100000)"
    );
    run(&db, &versions).await;
    insert(
        &db,
        0xf1,
        A,
        10_002,
        ago(8),
        "[['r', 'wss://r1.example']]",
        "full",
        D,
    )
    .await;
    rebuild_by_author(&db).await;
    let anonymous = Budget {
        max_time: ANSWER.max_time,
        ..Budget::ANONYMOUS
    };
    let q = query(&db).await;
    let doc = q.author(&PubKey(A), anonymous).await.unwrap();
    let profile = doc.profile.unwrap();
    assert_eq!(profile.content.as_deref(), Some(r#"{"name":"94999"}"#));
    assert_eq!(profile.versions.get(), 100_000);
    assert_eq!(doc.relay_list.unwrap().len(), 1);
}

// Property: an author with an event of nearly every kind has its page, with the level of each kind. Anybody can sign such events in one month, and the text of a statement ends at 262,144 bytes. Source of
// truth: the events written here.
#[tokio::test]
async fn an_author_of_every_kind() {
    const KINDS: usize = 45_000;
    let db = database().await;
    relays(&db, [1]).await;
    notes(&db, A, (0xe1, 80), 0, 0).await;
    // none of a relay list, and none of a restricted kind
    let events = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content, level, insert_day) \
         SELECT 2000 + number AS k, unhex('{}'), {} + number, SHA256(toString(number)), 'x', 'full', {D} \
         FROM numbers({KINDS}) WHERE k NOT IN (10002, 30078)",
        hex::encode(A),
        ago(3)
    );
    run(&db, &events).await;
    located(&db).await;
    close(&db, D).await;
    let doc = author(&query(&db).await, A).await;
    let kinds = doc.kinds.unwrap();
    let of_full = kinds.iter().filter(|k| k.level == Some(Stored::Full));
    assert_eq!((kinds.len(), of_full.count()), (KINDS - 1, KINDS - 1));
}

// Property: the months count each event once, also where no merge took its copies yet. Source of truth: the events written here.
#[tokio::test]
async fn the_months_count_each_event_once() {
    let db = database().await;
    relays(&db, [1]).await;
    run(&db, "SYSTEM STOP MERGES by_author").await;
    event(&db, 1, A, 0, ago(40), TAGS).await;
    event(&db, 2, A, 1, ago(3), TAGS).await;
    event(&db, 3, A, 1, ago(3), TAGS).await;
    for _ in 0..2 {
        located(&db).await;
    }
    close(&db, D).await;
    let doc = author(&query(&db).await, A).await;
    let months = doc.months.iter().flatten().map(|m| m.events);
    assert_eq!(months.collect::<Vec<_>>(), [1, 2]);
}

// Property: of an event that its author asked to delete, a relay counts as found only when somebody looked there after the
// request and the event was there. One that left known copies without an answer, one that was asked for other kinds and one
// that was read before the request are not checked. When the table of the readings cannot be read, that block alone says so.
// Source of truth: the state of each relay below.
#[tokio::test]
async fn where_a_deleted_event_is_found() {
    let db = database().await;
    relays(&db, 1..=7).await;
    let (written, asked) = (ago(10), ago(5));
    event(&db, 4, A, 1, written, "[]").await;
    let draft = format!("30023:{}:none", hex::encode(A));
    let tags = format!("[['e', '{}'], ['a', '{draft}']]", "04".repeat(32));
    event(&db, 5, A, 5, asked, &tags).await;
    let change = |relay: u32, number: u16, days: u64| {
        format!(
            "({written}, unhex(repeat('04', 32)), {relay}, {number}, 'req', 0, fromUnixTimestamp64Milli({}), {D}, 1)",
            ago(days) * 1_000
        )
    };
    let changes = [
        change(1, 0, 9), // found, and read again after the request
        change(2, 0, 9), // found, and not there after the request
        change(2, 1, 4), //
        change(3, 0, 9), // read before the request alone
        change(4, 0, 9), // read again, with copies that had no answer
        change(5, 0, 4), // found first after the request
        change(6, 0, 9), // read again for other kinds
        change(7, 0, 9), // gone, and back after the request
        change(7, 1, 8), //
        change(7, 2, 3), //
    ];
    let columns = "created_at, id, relay_url_id, change_number, method, import_id, noticed_at, insert_day, kind";
    let sql = format!(
        "INSERT INTO copy_changes ({columns}) VALUES {}",
        changes.join(", ")
    );
    run(&db, &sql).await;
    let reading = |relay: u32, days: u64, kind: u16, unanswered: u32| {
        let at = ago(days) * 1_000;
        format!(
            "({relay}, fromUnixTimestamp64Milli({at}), 'past', [({kind}, {kind})], {}, {}, {}, \
              fromUnixTimestamp64Milli({at} + 1000), 'complete', {unanswered})",
            start(20),
            start(6),
            start(20)
        )
    };
    let readings = [
        reading(1, 4, 1, 0),
        reading(2, 4, 1, 0),
        reading(3, 7, 1, 0),
        reading(4, 4, 1, 1),
        reading(6, 4, 7, 0),
    ];
    let columns = "relay_url_id, started_at, looks_at, kinds, created_from, created_to, read_back_to, ended_at, outcome, \
                   copies_unanswered";
    let sql = format!(
        "INSERT INTO readings ({columns}) VALUES {}",
        readings.join(", ")
    );
    run(&db, &sql).await;
    close(&db, D).await;
    rebuild_day(&db, &[Locator::IdIndex, Locator::ByAuthor], D.into()).await;

    let q = query(&db).await;
    let doc = author(&q, A).await;
    for (field, word) in WAIT {
        assert!(doc.missing.0.contains(&(field.to_owned(), word)));
    }
    let asked = doc.deletions.as_ref().unwrap();
    let [event, draft] = &asked.items[0].targets[..] else {
        panic!("{asked:?}")
    };
    assert_eq!(
        (event.found, event.no_longer_found, event.not_checked),
        (Some(3), Some(1), Some(3))
    );
    assert_eq!((&draft.event, draft.found), (&None, None));

    run(&db, "DROP TABLE readings").await;
    let doc = author(&q, A).await;
    assert_eq!(doc.deletions, None);
    assert_eq!(missing(&doc), [("deletions", MissingWord::NotRead)]);
    assert!(doc.events.is_some());
}
