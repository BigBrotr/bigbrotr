//! The tables of the follow graph: `follow_span` with the two reads of its section, and `mutes`.

use crate::rig::{D, DAY, Ev, Rig, T, hex32};

/// The insert day 2026-11-10 and its first second.
const DAY_10: i32 = D - 29;
const T_10: u64 = T - 29 * DAY;
const NONE: u64 = u64::MAX;

/// The edges of the graph at the cut `cut` (docs/spec/statistics.md#rank).
fn at_cut(cut: i32) -> String {
    format!(
        "WITH toUInt64(toUnixTimestamp(toDateTime(toDate({cut}) + 1, 'UTC'))) AS T, \
         w AS (SELECT author, argMax((list, tags_known), (t_from, bitNot(list))) AS win FROM follow_span \
               WHERE target = toFixedString(unhex(repeat('00', 32)), 32) AND t_from < T AND ins <= {cut} \
               GROUP BY author) \
         SELECT lower(hex(author)) AS src, lower(hex(target)) AS dst FROM follow_span \
         WHERE target != toFixedString(unhex(repeat('00', 32)), 32) \
           AND (author, list) IN (SELECT author, win.1 FROM w WHERE win.2 = 1) ORDER BY src, dst"
    )
}

/// The same edges from the record: of the versions that came up to `cut`, are older than its end and are not dated more
/// than a day after their arrival, the newest of each author, at an equal `created_at` that with the lowest id. The
/// arrival is the first sighting on the first insert day, by a relay other than 4.
fn direct_at(cut: i32) -> String {
    format!(
        "WITH arrived AS (
           SELECT id, min(first_seen) AS fs FROM sightings
           WHERE relay != 4 AND (id, ins) IN (SELECT id, ins FROM events) GROUP BY id),
         held AS (
           SELECT e.pubkey AS pubkey, e.level AS level, e.tags AS tags
           FROM events AS e FINAL LEFT JOIN arrived AS a ON a.id = e.id
           WHERE e.kind = 3 AND e.ins <= {cut} AND e.created_at < ({cut} + 1) * 86400
             AND e.created_at <= if(a.fs = 0, (e.ins + 1) * 86400, toUInt64(toUnixTimestamp(a.fs))) + 86400
           ORDER BY e.created_at DESC, e.id ASC LIMIT 1 BY e.pubkey)
         SELECT DISTINCT lower(hex(pubkey)) AS src, t[2] AS dst FROM held ARRAY JOIN tags AS t
         WHERE t[1] = 'p' AND level != 'meta' AND match(t[2], '^[0-9a-f]{{64}}$') AND t[2] != repeat('0', 64)
           AND t[2] != src
         ORDER BY src, dst"
    )
}

/// The followers gained and lost by `key` in the window `[t0, t1)`, by the read of the section of the table.
async fn gained_and_lost(rig: &Rig, key: &str, (t0, t1): (u64, u64)) -> String {
    let sql = format!(
        "WITH unhex('{key}') AS p,
         s AS (SELECT author, t_from, t_to FROM follow_span WHERE target = p AND t_from < t_to),
         v AS (SELECT author, t_to FROM follow_span
               WHERE target = toFixedString(unhex(repeat('00', 32)), 32) AND t_from < t_to)
         SELECT (SELECT count() FROM s WHERE t_from >= {t0} AND t_from < {t1}
                   AND (author, t_from) IN (SELECT author, t_to FROM v)
                   AND (author, t_from) NOT IN (SELECT author, t_to FROM s)) AS gained,
                (SELECT count() FROM s WHERE t_to >= {t0} AND t_to < {t1}
                   AND (author, t_to) NOT IN (SELECT author, t_from FROM s)) AS lost"
    );
    rig.read(&sql).await.remove(0)
}

// Property: the graph at a past cut is the one that the installation knew then, and the newest one is `follows`. Author
// A has three lists (B and C; then B and D, D twice, with a value that is no hex, itself and the zero key; then none), E
// a second list that came two days after its `created_at`, F two lists of one second, of which the lowest id holds, G a
// list at `meta`, whose follows are not known, and H a list dated in the future, which is in no row; B, C and D have no
// list. An import with an earlier sighting takes no list out, a list stored at `meta` and at `full` has its follows, and
// one that came after the last day of the job is not there yet. A follower is gained when the list before named the key
// not, never by a first list, and lost by the next list, an empty one too. Source of truth: the edges and counts of
// docs/spec/statistics.md#follow-span, the versions written here, and the direct query over `events` and `sightings`.
#[tokio::test]
async fn follow_span_equals_direct() {
    let rig = Rig::new().await;
    let [a, e, f, g, h] = [1, 5, 6, 7, 0xff].map(|first| hex32(first, 1));
    let [b, c, d] = [11, 12, 13].map(|first| hex32(first, 1));
    let id = |n: u64| hex32(0x40, n);
    let at = |day: u64| T_10 + day * DAY + 60;
    let list = |author: &str, at: u64, n: u64, ins: i32| Ev::new(3, author, at, &id(n), ins);
    rig.pg(&format!("UPDATE derived SET done_ins = {}", DAY_10 - 1))
        .await;
    // The two rows of the first list of A stay apart until the job reads them.
    rig.ch("SYSTEM STOP MERGES events").await;
    let first = list(&a, at(0), 1, DAY_10);
    rig.write(&[first.clone().level("meta").unseen()]).await;
    rig.write(&[
        first.tag(&["p", &b]).tag(&["p", &c]),
        list(&a, at(1), 2, DAY_10 + 1)
            .tag(&["p", &b])
            .tag(&["p", &d, "wss://hint.example", "name"])
            .tag(&["p", &d])
            .tag(&["p", &"g".repeat(64)])
            .tag(&["p", &a])
            .tag(&["p", &"0".repeat(64)])
            .tag(&["p"])
            .tag(&["e", &c]),
        list(&a, at(2), 3, DAY_10 + 2),
        list(&a, at(3), 4, DAY_10 + 4).tag(&["p", &c]),
        list(&e, at(0), 5, DAY_10).tag(&["p", &f]),
        list(&e, at(1), 6, DAY_10 + 3)
            .tag(&["p", &f])
            .tag(&["p", &b])
            .seen(4, "import", at(0) - 9 * DAY, DAY_10 + 3),
        list(&f, at(0), 8, DAY_10).tag(&["p", &d]),
        list(&f, at(0), 7, DAY_10).tag(&["p", &c]),
        list(&g, at(0), 9, DAY_10).tag(&["d", ""]).level("meta"),
        list(&h, at(0), 10, DAY_10).tag(&["p", &a]),
        list(&h, at(2), 11, DAY_10)
            .tag(&["p", &b])
            .arrives(at(1) - 1),
    ])
    .await;
    rig.run(DAY_10 + 3).await;

    let versions = "SELECT lower(hex(author)), t_from, t_to, lower(hex(list)), ins, tags_known FROM follow_span \
                    WHERE target = toFixedString(unhex(repeat('00', 32)), 32) ORDER BY author, t_from, list";
    let row = |author: &str, from: u64, to: u64, n: u64, ins: i32, known: u8| {
        format!("{author} {from} {to} {} {ins} {known}", id(n))
    };
    let expected = [
        row(&a, at(0), at(1), 1, DAY_10, 1),
        row(&a, at(1), at(2), 2, DAY_10 + 1, 1),
        row(&a, at(2), NONE, 3, DAY_10 + 2, 1),
        row(&e, at(0), at(1), 5, DAY_10, 1),
        row(&e, at(1), NONE, 6, DAY_10 + 3, 1),
        row(&f, at(0), NONE, 7, DAY_10, 1),
        row(&f, at(0), at(0), 8, DAY_10, 1),
        row(&g, at(0), NONE, 9, DAY_10, 0),
        row(&h, at(0), NONE, 10, DAY_10, 1),
    ];
    assert_eq!(rig.read(versions).await, expected);

    let edge = |from: &str, to: &str| format!("{from} {to}");
    let [ef, fc, ha] = [edge(&e, &f), edge(&f, &c), edge(&h, &a)];
    let graphs = [
        vec![
            edge(&a, &b),
            edge(&a, &c),
            ef.clone(),
            fc.clone(),
            ha.clone(),
        ],
        vec![
            edge(&a, &b),
            edge(&a, &d),
            ef.clone(),
            fc.clone(),
            ha.clone(),
        ],
        vec![ef.clone(), fc.clone(), ha.clone()],
        vec![ef, edge(&e, &b), fc, ha],
    ];
    for (cut, graph) in (DAY_10..).zip(&graphs) {
        assert_eq!(&rig.read(&at_cut(cut)).await, graph, "{cut}");
        assert_eq!(&rig.read(&direct_at(cut)).await, graph, "{cut}, direct");
    }
    let newest = "SELECT lower(hex(author)) AS src, lower(hex(target)) AS dst FROM follow_span \
                  WHERE t_to = 18446744073709551615 AND target != toFixedString(unhex(repeat('00', 32)), 32) \
                  ORDER BY src, dst";
    let follows = "SELECT lower(hex(src)) AS s, lower(hex(dst)) AS d FROM follows ORDER BY s, d";
    assert_eq!(rig.read(newest).await, graphs[3]);
    assert_eq!(rig.read(follows).await, graphs[3]);

    let window = (T_10, T_10 + 4 * DAY);
    let mut moved = Vec::new();
    for key in [&b, &c, &d] {
        moved.push(gained_and_lost(&rig, key, window).await);
    }
    assert_eq!(moved, ["1 1", "0 1", "1 1"]);
    // The window is closed at its start and open at its end: the second list of A lies on its end, then on its start.
    let [before, from] = [(at(0), at(1)), (at(1), at(1) + 1)];
    assert_eq!(gained_and_lost(&rig, &d, before).await, "0 0");
    assert_eq!(gained_and_lost(&rig, &d, from).await, "1 0");
}

// Property: `mutes` holds the public `p` tags of the current kind 10000 of each author: each valid key once, none of an
// older list, of another kind, of itself or of the zero key, and none that stands in the content, whose private part is
// encrypted; an empty newest list has no row, and a list of a later day replaces the one before. Source of truth: the
// edges written here (docs/spec/statistics.md#mutes).
#[tokio::test]
async fn mutes_equals_direct() {
    let rig = Rig::new().await;
    let [a, b, c] = [hex32(1, 1), hex32(2, 2), hex32(0xff, 3)];
    let to = |n: u64| hex32(0xab, n);
    let list =
        |author: &str, at: u64, n: u64, ins: i32| Ev::new(10_000, author, at, &hex32(0x40, n), ins);
    rig.write(&[
        list(&a, T + 1, 1, D).tag(&["p", &to(9)]),
        list(&a, T + 2, 2, D)
            .tag(&["p", &to(1), "wss://hint.example"])
            .tag(&["p", &to(2)])
            .tag(&["p", &to(1)])
            .tag(&["p", &a])
            .tag(&["p", &to(3).to_uppercase()])
            .tag(&["p", &"g".repeat(64)])
            .tag(&["p", &"0".repeat(64)])
            .tag(&["p"])
            .tag(&["t", "spam"])
            .tag(&["e", &to(4)]),
        list(&b, T + 1, 3, D).tag(&["p", &a]),
        list(&b, T + 2, 4, D),
        list(&c, T + 1, 5, D).tag(&["p", &a]),
        Ev::new(3, &c, T + 9, &hex32(0x40, 6), D).tag(&["p", &to(6)]),
    ])
    .await;
    // The same lists with a key in the content.
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, content, content_len, level, ins) \
         SELECT kind, pubkey, created_at, id, tags, '[[\"p\",\"{}\"]]', 72, level, ins FROM events WHERE kind = 10000",
        to(5)
    ))
    .await;
    rig.run(D).await;
    let mutes = "SELECT lower(hex(src)) AS s, lower(hex(dst)) AS d FROM mutes ORDER BY s, d";
    let edge = |from: &str, to: &str| format!("{from} {to}");
    let first = [edge(&a, &to(1)), edge(&a, &to(2)), edge(&c, &a)];
    assert_eq!(rig.read(mutes).await, first);

    rig.write(&[
        list(&c, T + DAY, 7, D + 1).tag(&["p", &to(7)]),
        list(&b, T, 8, D + 1).tag(&["p", &to(8)]),
    ])
    .await;
    rig.run(D + 1).await;
    let second = [edge(&a, &to(1)), edge(&a, &to(2)), edge(&c, &to(7))];
    assert_eq!(rig.read(mutes).await, second);
}
