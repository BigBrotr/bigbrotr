//! The events of one author, written by hand, over the relays of `world`: a note with a relay of every presence word,
//! the profile and the relay list of its author, events of each level, and requests to delete.

use bigbrotr_store::testkit::TempDb;

use crate::recorded::{AUTHOR, D, world_with};

/// The note whose relays have every word.
pub(crate) const NOTE: u32 = 101;
/// The kind 10002 that held when the note was made.
pub(crate) const LIST: u32 = 102;
const PROFILE: u32 = 103;
/// A reaction to the note, at `lean`.
pub(crate) const REACTION: u32 = 104;
/// An encrypted message, at `lean`.
pub(crate) const MESSAGE: u32 = 105;
/// Two notes that the author asked to delete: one whole, one lowered to `lean`.
pub(crate) const DELETED: u32 = 106;
pub(crate) const LOWERED: u32 = 107;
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

/// The row of the event `n` of `key`.
pub(crate) fn event(
    key: &str,
    n: u32,
    kind: u16,
    at: u64,
    tags: &str,
    content: &str,
    level: &str,
) -> String {
    let content = content.replace('\\', "\\\\").replace('\'', "\\'");
    // the clickhouse crate reads a `?` as a place of a value
    let content = content.replace('?', "??");
    let tags = tags.replace('?', "??");
    format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
         ({kind}, unhex('{key}'), {at}, unhex('{}'), unhex(repeat('00', 64)), {tags}, '{content}', 9, '{level}', {D})",
        id(n)
    )
}

/// The first sighting of the note on `relay`, `ms` after it was made.
fn sighting(relay: u32, method: &str, ms: u64) -> String {
    format!(
        "({MADE}, unhex('{}'), {relay}, '{method}', 0, fromUnixTimestamp64Milli({}), {D}, 1)",
        id(NOTE),
        MADE * 1_000 + ms
    )
}

/// The installation with this story. `content` is the text of the event `WRITTEN`, of its tag `x` and of the
/// profile, whose name is `name`.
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
    let both = format!("[['e', '{}'], ['e', '{}']]", id(DELETED), id(LOWERED));
    let article = format!("[['d', '{ARTICLE}']]");
    let mut rows = vec![
        event(AUTHOR, NOTE, 1, MADE, "[['t', 'nostr']]", "Ran the numbers again.", "full"),
        event(AUTHOR, LIST, 10_002, MADE - 86_400, &list, "", "full"),
        event(AUTHOR, PROFILE, 0, MADE - 86_400, "[]", &profile, "full"),
        event(AUTHOR, REACTION, 7, MADE + 60, &cites(NOTE), "", "lean"),
        event(AUTHOR, REPLY, 1, MADE + 90, &cites(NOTE), "a reply", "full"),
        event(AUTHOR, MESSAGE, 4, MADE + 120, "[]", "", "lean"),
        event(AUTHOR, DELETED, 1, MADE + 180, "[]", "a mistake", "full"),
        event(AUTHOR, LOWERED, 1, MADE + 240, "[]", "", "lean"),
        event(AUTHOR, REQUEST, 5, ASKED, &both, "", "full"),
        event(AUTHOR, WRITTEN, 1, MADE + 300, &tags, content, "full"),
        event(AUTHOR, FIRST, 30_023, MADE, &article, "a first version", "full"),
        event(AUTHOR, VERSION, 30_023, MADE + 600, &article, "a second version", "full"),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
            [
                sighting(1, "live", 412),
                sighting(2, "live", 4_100),
                sighting(3, "req", 7_200_000),
                sighting(4, "neg", 86_400_000),
            ]
            .join(", ")
        ),
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES ('e', unhex('{}'), unhex('{AUTHOR}'), '', {ASKED}), \
             ('e', unhex('{}'), unhex('{AUTHOR}'), '', {ASKED})",
            id(DELETED),
            id(LOWERED)
        ),
        "INSERT INTO current SELECT kind, pubkey, '', max((created_at, bitNot(id))), 1 FROM events \
         WHERE kind IN (0, 10002) GROUP BY kind, pubkey"
            .to_owned(),
    ];
    // The sessions of collect: a relay with none is not collected yet. A history session covers `[t_from, t_to)` of the
    // window that its filter asks for: a refused one and an inconsistent one cover nothing. The relays 9 and 10 have only
    // a live session, so nobody asked them for the note.
    const ASKED_FROM: u64 = 1_793_491_200;
    for (session, relay, method, covered_to, ended, status) in [
        (13, 5, "req", 1_796_040_001, 1_796_104_440, "ok"),
        (14, 6, "neg", 1_796_040_001, 1_796_430_000, "ok"),
        (15, 7, "req", ASKED_FROM, 1_796_430_000, "refused_auth"),
        (16, 8, "req", ASKED_FROM, 1_796_430_000, "inconsistent"),
        (17, 3, "live", 0, 1_796_430_000, "ok"),
        (18, 4, "live", 0, 1_796_430_000, "ok"),
        (19, 9, "live", 0, 1_796_430_000, "ok"),
        (20, 10, "live", 0, 1_796_430_000, "ok"),
    ] {
        rows.push(format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES \
             ({session}, {relay}, 'anon', '{method}', '{{\"since\":{ASKED_FROM},\"until\":1796040000}}', {}, \
              {covered_to}, {}, {ended}, '{status}')",
            ASKED_FROM.min(covered_to),
            ended - 60
        ));
    }
    // the windows that a session asked for and did not cover, as the job of the closed day writes them
    rows.push(format!(
        "INSERT INTO coverage_span (relay, access, method, spans, failed, as_of) VALUES \
         (7, 'anon', 'req', [], [({ASKED_FROM}, 1796040001, 'refused_auth')], {D}), \
         (8, 'anon', 'req', [], [({ASKED_FROM}, 1796040001, 'inconsistent')], {D})"
    ));
    world_with(&rows).await
}
