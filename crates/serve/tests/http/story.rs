//! The events of one author, written by hand, over the relays of `world`: a note with a relay of every presence word,
//! the profile and the relay list of its author, two events without their text, and requests to delete.

use bigbrotr_store::testkit::TempDb;

use crate::recorded::{AUTHOR, D, world_with};

/// The note whose relays have every word.
pub(crate) const NOTE: u32 = 101;
/// The kind 10002 that held when the note was made.
pub(crate) const LIST: u32 = 102;
const PROFILE: u32 = 103;
/// A reaction to the note, without its text.
pub(crate) const REACTION: u32 = 104;
/// An encrypted message, without its text.
pub(crate) const MESSAGE: u32 = 105;
/// Two notes that the author asked to delete: one whole, one without its text.
pub(crate) const DELETED: u32 = 106;
pub(crate) const BARE: u32 = 107;
/// The kind 5 of both.
pub(crate) const REQUEST: u32 = 108;
/// The note with the content and the tags of the story.
pub(crate) const WRITTEN: u32 = 109;
/// The two versions of the article `ARTICLE`.
pub(crate) const FIRST: u32 = 110;
pub(crate) const VERSION: u32 = 111;
/// The `d` of the article, with characters that a path does not take as they are.
pub(crate) const ARTICLE: &str = "a/b, c";
const REPLY: u32 = 112;
/// A path that can be a secret (docs/spec/census.md#url-rules, R11), of a write relay of the author.
pub(crate) const SECRET: &str = "k7v2q9m4x1z8c3b6n0p5r2t7w9y3ad";
/// 2026-11-28 14:03:11 UTC, `created_at` of the note.
pub(crate) const MADE: u64 = 1_795_874_591;
/// 2026-12-01 10:00:00 UTC, when the author asked to delete.
pub(crate) const ASKED: u64 = 1_796_119_200;

/// The id of the event `n`. Its first 8 bytes are of no other event: `bb.event_by_id` reads 8 events of one prefix.
pub(crate) fn id(n: u32) -> String {
    format!("{n:016x}{n:048x}")
}

/// The row of the event `n` of `key`; `None`: its text is not kept.
pub(crate) fn event(
    key: &str,
    n: u32,
    kind: u16,
    at: u64,
    tags: &str,
    content: Option<&str>,
) -> String {
    let content_len = content.map_or(9, str::len);
    let content = content
        .unwrap_or_default()
        .replace('\\', "\\\\")
        .replace('\'', "\\'");
    // the clickhouse crate reads a `?` as a place of a value
    let content = content.replace('?', "??");
    let tags = tags.replace('?', "??");
    format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, insert_day) VALUES \
         ({kind}, unhex('{key}'), {at}, unhex('{}'), unhex(repeat('00', 64)), {tags}, '{content}', {content_len}, {D})",
        id(n)
    )
}

/// The note came to `relay`, noticed `ms` after it was made.
fn appeared(relay: u32, method: &str, ms: u64) -> String {
    format!(
        "({MADE}, unhex('{}'), {relay}, '{method}', ({D}, fromUnixTimestamp64Milli({}), ''), 1)",
        id(NOTE),
        MADE * 1_000 + ms
    )
}

/// The installation with this story. `content` is the text of the event `WRITTEN`, of its tag `x` and of the
/// profile, whose name is `name`. It has a row of collect: without one an installation answers for two minutes only, and a
/// busy computer needs longer for a test.
pub(crate) async fn story(name: &str, content: &str) -> TempDb {
    let cites = |n| format!("[['e', '{}']]", id(n));
    let list = format!(
        "[['r', 'wss://r1.example'], ['r', 'wss://r2.example', 'write'], ['r', 'wss://r5.example/'], \
                ['r', 'wss://r9.example'], ['r', 'wss://not.collected.example'], ['r', 'wss://nwc.example/{SECRET}'], ['r', 'wss://r3.example', 'read']]"
    );
    let nip05 = format!("{name}@example.org");
    let profile = serde_json::json!({ "name": name, "nip05": nip05, "about": content }).to_string();
    let quoted = content.replace('\\', "\\\\").replace('\'', "\\'");
    let tags = format!("[['t', 'nostr'], ['t', 'relays'], ['x', '{quoted}']]");
    let both = format!("[['e', '{}'], ['e', '{}']]", id(DELETED), id(BARE));
    let article = format!("[['d', '{ARTICLE}']]");
    let mut rows = vec![
        event(AUTHOR, NOTE, 1, MADE, "[['t', 'nostr']]", Some("Ran the numbers again.")),
        event(AUTHOR, LIST, 10_002, MADE - 86_400, &list, Some("")),
        event(AUTHOR, PROFILE, 0, MADE - 86_400, "[]", Some(&profile)),
        event(AUTHOR, REACTION, 7, MADE + 60, &cites(NOTE), None),
        event(AUTHOR, REPLY, 1, MADE + 90, &cites(NOTE), Some("a reply")),
        event(AUTHOR, MESSAGE, 4, MADE + 120, "[]", None),
        event(AUTHOR, DELETED, 1, MADE + 180, "[]", Some("a mistake")),
        event(AUTHOR, BARE, 1, MADE + 240, "[]", None),
        event(AUTHOR, REQUEST, 5, ASKED, &both, Some("")),
        event(AUTHOR, WRITTEN, 1, MADE + 300, &tags, Some(content)),
        event(AUTHOR, FIRST, 30_023, MADE, &article, Some("a first version")),
        event(AUTHOR, VERSION, 30_023, MADE + 600, &article, Some("a second version")),
        format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, first, kind) VALUES {}",
            [
                appeared(1, "live", 412),
                appeared(2, "live", 4_100),
                appeared(3, "req", 7_200_000),
                appeared(4, "neg", 86_400_000),
            ]
            .join(", ")
        ),
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES ('e', unhex('{}'), unhex('{AUTHOR}'), '', {ASKED}), \
             ('e', unhex('{}'), unhex('{AUTHOR}'), '', {ASKED})",
            id(DELETED),
            id(BARE)
        ),
        "INSERT INTO current SELECT kind, pubkey, '', max((created_at, bitNot(id))), 1 FROM events \
         WHERE kind IN (0, 10002) GROUP BY kind, pubkey"
            .to_owned(),
    ];
    // The readings of collect: a relay with none is not collected yet. The relays 5 and 6 were read down to the note and did
    // not have it; 7 refused and 8 was cut before it; 3, 4, 9 and 10 have only a live reading, so nobody asked them for it.
    const FROM: u64 = 1_793_491_200;
    const TO: u64 = 1_796_040_001;
    for (relay, method, reached, ended, outcome, reason) in [
        (5, "past", FROM, 1_796_104_440, "complete", ""),
        (6, "past", FROM, 1_796_430_000, "complete", ""),
        (7, "past", TO, 1_796_430_000, "refused", "auth-required"),
        (
            8,
            "past",
            TO,
            1_796_430_000,
            "interrupted",
            "connection-lost",
        ),
        (3, "live", 0, 1_796_430_000, "interrupted", "stopped"),
        (4, "live", 0, 1_796_430_000, "interrupted", "stopped"),
        (9, "live", 0, 1_796_430_000, "interrupted", "stopped"),
        (10, "live", 0, 1_796_430_000, "interrupted", "stopped"),
    ] {
        let (from, to) = if method == "live" { (0, 0) } else { (FROM, TO) };
        rows.push(format!(
            "INSERT INTO readings (relay_url_id, started_at, looks_at, with_auth, kinds, created_from, created_to, read_back_to, ended_at, outcome, reason) \
             VALUES ({relay}, {ended} - 60, '{method}', false, [(0, 65535)], {from}, {to}, {reached}, {ended}, '{outcome}', \
             '{reason}')"
        ));
    }
    let db = world_with(&rows).await;
    db.postgres()
        .batch_execute(
            "INSERT INTO governor (id, at, history, history_since, live, bulk, guard, rejected, disk_free, stages) \
             VALUES (1, now(), 'goes', now(), 'reading', 'may_start', 'none', 0, 900000000000, \
               '{\"store\": {\"volume_bytes\": 1000000000000, \"tables_bytes\": 1000000, \"disk_free_min_bytes\": 50000000000}}')",
        )
        .await
        .unwrap();
    db
}
