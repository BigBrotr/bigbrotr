//! The record of the tests of the read paths: a few bodies with every form of a tag, an author and an id that a locator
//! holds and a filter does not take.

use bigbrotr_store::testkit::TempDb;

use super::{A1, ALL, INS, T0, database, rebuild, run};

pub(crate) const A2: &str = "2222222222222222222222222222222222222222222222222222222222222222";
pub(crate) const A3: &str = "3333333333333333333333333333333333333333333333333333333333333333";
/// The first 8 bytes of A1: one `by_author` prefix and one `by_time` prefix for two authors.
pub(crate) const A4: &str = "1111111111111111999999999999999999999999999999999999999999999999";
/// Two ids with one 8-byte prefix and one `created_at`: one `id_index` group.
pub(crate) const TWIN1: &str = "aaaaaaaaaaaaaaaa000000000000000000000000000000000000000000000001";
pub(crate) const TWIN2: &str = "aaaaaaaaaaaaaaaa000000000000000000000000000000000000000000000002";

/// The id of body `i`: its first byte out of the order of `i`, so the id order is not the insert order.
pub(crate) fn id_of(i: usize) -> String {
    format!("{:02x}{i:062x}", (i * 37 + 11) % 256)
}

#[derive(Clone, Debug)]
pub(crate) struct Ev {
    pub(crate) id: String,
    pub(crate) pubkey: &'static str,
    pub(crate) kind: u16,
    pub(crate) created_at: u64,
    pub(crate) level: &'static str,
    pub(crate) tags: Vec<Vec<String>>,
}

pub(crate) fn tag(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

/// 60 bodies of four authors and five kinds, three per second, with tags of every form a filter meets: a value, two
/// values, an upper-case name, a name with no value, a two-letter name, a `d` tag; two prefix twins; one body at the
/// edges of the partitions of `created_at`.
pub(crate) fn bodies() -> Vec<Ev> {
    let authors = [A1, A2, A3, A4];
    let kinds = [1, 1, 7, 30023, 0];
    let mut out = Vec::new();
    for i in 0..60 {
        let mut tags = Vec::new();
        if i % 2 == 0 {
            tags.push(tag(&["e", &id_of(i + 1)]));
        }
        if i % 3 == 0 {
            tags.push(tag(&["t", "nostr"]));
        }
        if i % 5 == 0 {
            tags.push(tag(&["t", "bitcoin", "extra"]));
        }
        if i % 7 == 0 {
            tags.push(tag(&["T", "Up"]));
        }
        if i % 11 == 0 {
            tags.push(tag(&["t"]));
        }
        if i % 13 == 0 {
            tags.push(tag(&["tt", "nostr"]));
        }
        let kind = kinds[i % 5];
        if kind == 30023 {
            tags.push(tag(&["d", &format!("d{}", i % 2)]));
        }
        out.push(Ev {
            id: id_of(i),
            pubkey: authors[i % 4],
            kind,
            created_at: T0 + u64::try_from(i / 3).unwrap(),
            level: match i {
                6 => "lean",
                8 => "meta",
                _ => "full",
            },
            tags,
        });
    }
    for id in [TWIN1, TWIN2] {
        out.push(Ev {
            id: id.to_owned(),
            pubkey: A2,
            kind: 1,
            created_at: T0 + 100,
            level: "full",
            tags: vec![tag(&["t", "nostr"])],
        });
    }
    for (i, created_at) in [(70, 1_000_000), (71, 2_300_000_000)] {
        out.push(Ev {
            id: id_of(i),
            pubkey: A3,
            kind: 1,
            created_at,
            level: "full",
            tags: vec![tag(&["t", "nostr"])],
        });
    }
    out
}

pub(crate) fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// The tags of an event at `meta` (docs/spec/data.md#levels).
fn kept(e: &Ev) -> String {
    let names: &[&str] = match e.kind {
        30000..=39999 => &["d", "expiration"],
        _ => &["expiration"],
    };
    let first = |name: &&str| e.tags.iter().find(|t| t.first().is_some_and(|n| n == name));
    let tags: Vec<String> = names
        .iter()
        .filter_map(first)
        .map(|t| {
            format!(
                "[{}]",
                t.iter()
                    .take(2)
                    .map(|v| quote(v))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect();
    format!("[{}]", tags.join(", "))
}

pub(crate) fn insert_events(rows: &[Ev]) -> String {
    let rows: Vec<String> = rows
        .iter()
        .map(|e| {
            let tags: Vec<String> = e
                .tags
                .iter()
                .map(|t| format!("[{}]", t.iter().map(|v| quote(v)).collect::<Vec<_>>().join(", ")))
                .collect();
            let (tags, content) = match e.level {
                "meta" => (kept(e), ""),
                "lean" => (format!("[{}]", tags.join(", ")), ""),
                _ => (format!("[{}]", tags.join(", ")), "text"),
            };
            format!(
                "({}, unhex('{}'), {}, unhex('{}'), unhex(repeat('{}', 2)), {tags}, '{content}', 4, '{}', {INS})",
                e.kind, e.pubkey, e.created_at, e.id, e.id, e.level
            )
        })
        .collect();
    format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) VALUES {}",
        rows.join(", ")
    )
}

/// The fixture: the bodies (one of them twice, in two parts, and the lean body raised to full in a later part), the
/// relays 1 to 4 with 3 an alias of 1 in the relay map, a sighting of each body on relay 4 and on some of 1, 2 and 3,
/// and every locator.
pub(crate) async fn fixture() -> TempDb {
    let db = database().await;
    let bodies = bodies();
    run(&db, &insert_events(&bodies)).await;
    run(&db, &insert_events(&bodies[5..6])).await;
    let mut raised = bodies[6].clone();
    raised.level = "full";
    run(&db, &insert_events(&[raised])).await;
    run(
        &db,
        "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
         (1, 'wss://r1.example.com', 'clearnet', 1, now64(3), 'test'), \
         (2, 'wss://r2.example.com', 'clearnet', 2, now64(3), 'test'), \
         (3, 'wss://r1-alias.example.com', 'clearnet', 3, now64(3), 'test'), \
         (4, 'wss://r4.example.com', 'clearnet', 4, now64(3), 'test')",
    )
    .await;
    let mut sightings = Vec::new();
    for (i, e) in bodies.iter().enumerate() {
        let mut on = vec![4];
        if i % 2 == 0 {
            on.push(1);
        }
        if i % 3 == 0 {
            on.push(2);
        }
        if i % 5 == 1 {
            on.push(3);
        }
        for relay in on {
            sightings.push(format!(
                "({}, unhex('{}'), {relay}, 'live', 0, fromUnixTimestamp64Milli({}), {INS}, {})",
                e.created_at,
                e.id,
                // seen half a second after it was made: no version is from the future (data.md#current-state)
                i64::try_from(e.created_at).unwrap() * 1000 + 500,
                e.kind
            ));
        }
    }
    run(
        &db,
        &format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) VALUES {}",
            sightings.join(", ")
        ),
    )
    .await;
    for sql in [
        "INSERT INTO relay_of_url (relay_url_id, relay_id, version, at, reason) VALUES (3, 1, 1, now64(3), 'alias-test')"
            .to_owned(),
        format!("SYSTEM RELOAD DICTIONARY {}.relay_of_url_now", db.name()),
    ] {
        run(&db, &sql).await;
    }
    rebuild(&db, &ALL).await;
    db
}
