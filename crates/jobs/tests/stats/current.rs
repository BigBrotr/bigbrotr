//! `current` and `deletion` (docs/spec/data.md#current-state).

use crate::rig::{D, DAY, Ev, Rig, T, hex32};

/// The winners of `current`: kind, author, d, created_at, id, versions.
const WINNERS: &str = "SELECT kind, lower(hex(pubkey)), d, max(w).1, lower(hex(bitNot(max(w).2))), sum(versions) \
                       FROM current GROUP BY kind, pubkey, d ORDER BY kind, pubkey, d";

/// The winners by the rules of docs/spec/data.md#current-state over the record. The arrival of a version is the earliest
/// first sighting of the relays known by its first insert day, each relay on its first insert day, and the end of that
/// day with none. Relay 3 is an alias of 1, and 4 a pseudo relay.
const DIRECT: &str = "\
WITH versions AS (
  SELECT kind, pubkey, created_at, id, ins,
         if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '') AS d
  FROM events FINAL
  WHERE kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999),
pairs AS (
  SELECT created_at, id, if(relay = 3, 1, relay) AS r, min(ins) AS mi, argMin(first_seen, (ins, first_seen)) AS fs
  FROM sightings WHERE relay != 4 GROUP BY created_at, id, r),
arrivals AS (
  SELECT v.created_at AS created_at, v.id AS id, min(p.fs) AS fs, count() AS n
  FROM versions AS v INNER JOIN pairs AS p ON p.created_at = v.created_at AND p.id = v.id
  WHERE p.mi <= v.ins GROUP BY created_at, id),
competing AS (
  SELECT v.* FROM versions AS v LEFT JOIN arrivals AS a ON a.created_at = v.created_at AND a.id = v.id
  WHERE v.created_at <= if(a.n = 0, (toUInt64(v.ins) + 1) * 86400, toUInt64(toUnixTimestamp(a.fs))) + 86400)
SELECT kind, lower(hex(pubkey)), d, created_at, lower(hex(id)), n
FROM (SELECT *, count() OVER (PARTITION BY kind, pubkey, d) AS n FROM competing)
ORDER BY kind, pubkey, d, created_at DESC, id ASC LIMIT 1 BY kind, pubkey, d";

/// The winners with the mark `deleted`: an `e` or an `a` deletion of the same author, the `a` one at or after the
/// version.
const DELETED: &str = "\
SELECT c.kind, lower(hex(c.pubkey)), c.d, lower(hex(c.id)),
       (substring(c.id, 1, 32), c.pubkey) IN (SELECT target, author FROM deletion WHERE tk = 'e')
       OR arrayExists(x -> x.1 = concat(toString(c.kind), ':', lower(hex(c.pubkey)), ':', c.d) AND x.2 = c.pubkey
                           AND x.3 >= c.created_at,
                      (SELECT groupArray((target, author, del_ca)) FROM deletion WHERE tk = 'a')) AS deleted
FROM (SELECT kind, pubkey, d, max(w).1 AS created_at, bitNot(max(w).2) AS id FROM current GROUP BY kind, pubkey, d) AS c
WHERE deleted ORDER BY c.kind, c.pubkey, c.d";

// Property: `current` has one winner per coordinate, the highest `created_at` and then the lowest id; a version dated
// 86,401 s after its arrival does not compete, and one dated 86,400 s after it does; a version with no sighting arrives
// at the end of its insert day; an addressable version at `meta` counts at its own `d`, as one at `full`, and a `d` tag
// with no value or no `d` tag is ''; every competing version is counted, over three insert days and with a version of
// an old month that comes last. A deleted winner stays the winner and is shown deleted; a request of another author, and
// an `a` request older than the winner, mark nothing. Source of truth: the winners written here, and the direct query
// over the record.
#[tokio::test]
async fn current_equals_direct() {
    let rig = Rig::new().await;
    let [a, b] = [hex32(1, 1), hex32(0xfe, 2)];
    let id = |n: u64| hex32(u8::try_from(n % 251).unwrap(), n);
    let at = T + 100;
    let address = |kind: u16, author: &str, d: &str| format!("{kind}:{author}:{d}");
    // The higher id comes first: the tie is broken by the id, not by the order.
    let (low, high) = (hex32(0x10, 0), hex32(0x11, 0));
    rig.write(&[
        Ev::new(0, &a, at, &high, D),
        Ev::new(0, &a, at, &low, D),
        Ev::new(3, &a, at + DAY + 1, &id(3), D).arrives(at),
        Ev::new(3, &a, at, &id(4), D),
        Ev::new(3, &b, at + DAY, &id(5), D).arrives(at),
        Ev::new(3, &b, at, &id(6), D),
        // No sighting: the arrival is the end of the insert day.
        Ev::new(10_002, &a, T + 2 * DAY, &id(7), D).unseen(),
        Ev::new(10_002, &a, T + 2 * DAY + 1, &id(8), D).unseen(),
        Ev::new(30_023, &a, at, &id(9), D)
            .tag(&["d", "post"])
            .tag(&["t", "x"]),
        Ev::new(30_023, &a, at + 1, &id(10), D)
            .tag(&["d", "post"])
            .level("meta"),
        Ev::new(30_023, &b, at, &id(11), D)
            .tag(&["d"])
            .level("meta"),
        Ev::new(30_023, &b, at + 1, &id(12), D).tag(&["t", "no d"]),
        Ev::new(1, &a, at, &id(13), D),
    ])
    .await;
    rig.run(D).await;
    let row = |kind: u16, author: &str, d: &str, at: u64, id: &str, versions: u64| {
        format!("{kind} {author} {d} {at} {id} {versions}")
    };
    let first = [
        row(0, &a, "", at, &low, 2),
        row(3, &a, "", at, &id(4), 1),
        row(3, &b, "", at + DAY, &id(5), 2),
        row(10_002, &a, "", T + 2 * DAY, &id(7), 1),
        row(30_023, &a, "post", at + 1, &id(10), 2),
        row(30_023, &b, "", at + 1, &id(12), 2),
    ];
    assert_eq!(rig.read(WINNERS).await, first);
    assert_eq!(rig.read(DIRECT).await, first);

    let old = T - 400 * DAY;
    rig.write(&[
        // The richer row of a stored version, and an import that saw a version in the future before: no change.
        Ev::new(30_023, &a, at + 1, &id(10), D)
            .tag(&["d", "post"])
            .tag(&["t", "late"])
            .unseen(),
        Ev::new(3, &a, at + DAY + 1, &id(3), D).seen(2, "import", at + DAY, D + 1),
        // A late version of an old month, and a newer profile.
        Ev::new(0, &b, old, &id(20), D + 1),
        Ev::new(0, &a, at + DAY, &id(21), D + 1).seen(4, "import", 1, D + 1),
        Ev::new(5, &a, at + DAY + 9, &id(22), D + 1)
            .tag(&["e", &id(21)])
            .tag(&["a", &address(30_023, &a, "post")]),
        Ev::new(5, &a, at + DAY + 9, &id(23), D + 1)
            .tag(&["e", &id(20)])
            .tag(&["a", &address(30_023, &b, "")]),
        Ev::new(5, &b, at, &id(24), D + 1).tag(&["a", &address(30_023, &b, "")]),
        Ev::new(0, &b, old + 5, &id(25), D + 2),
    ])
    .await;
    let days = rig.run(D + 2).await.days.len();
    assert_eq!(days, 2);
    let mut last = first.to_vec();
    last[0] = row(0, &a, "", at + DAY, &id(21), 3);
    last.insert(1, row(0, &b, "", old + 5, &id(25), 2));
    assert_eq!(rig.read(WINNERS).await, last);
    assert_eq!(rig.read(DIRECT).await, last);
    let deleted = [
        format!("0 {a}  {} 1", id(21)),
        format!("30023 {a} post {} 1", id(10)),
    ];
    assert_eq!(rig.read(DELETED).await, deleted);
}

// Property: a request counts only the targets of its own author. Its `e` target is found when the stored event has the
// author, also when the id ends in zero bytes; the event of another author is left out; an id that is not stored counts
// apart, as `id_not_stored`; an `a` target counts by the author of the coordinate. A tag whose id is no 64 lower-case
// hex digits, and a tag with no value, name no event. Two requests for one target are one row, with the later time.
// Source of truth: docs/spec/statistics.md#deletion, the rows written here.
#[tokio::test]
async fn deletion_targets_same_author() {
    let rig = Rig::new().await;
    let [a, b] = [hex32(1, 1), hex32(2, 2)];
    let own = hex32(0x20, 0x77);
    let zero = format!("{}00", &hex32(0x21, 0x99)[2..]);
    let (others, missing) = (hex32(0x22, 5), format!("{}00", &hex32(0x23, 6)[2..]));
    let coordinate = |author: &str| format!("30023:{author}:post");
    let request = |n: u64, at: u64| Ev::new(5, &a, at, &hex32(0x30, n), D);
    rig.write(&[
        Ev::new(1, &a, T + 1, &own, D),
        Ev::new(1, &a, T + 2, &zero, D),
        Ev::new(1, &b, T + 3, &others, D),
        request(1, T + 10)
            .tag(&["e", &own])
            .tag(&["e", &zero, "wss://hint.example"])
            .tag(&["e", &others])
            .tag(&["e", &missing])
            .tag(&["a", &coordinate(&a)])
            .tag(&["a", &coordinate(&b)]),
        request(2, T + 20).tag(&["e", &own]).tag(&["k", "1"]),
        request(3, T + 30)
            .tag(&["e"])
            .tag(&["a"])
            .tag(&["e", "short"])
            .tag(&["e", &own.to_uppercase().replace('0', "G")])
            .tag(&["e", &own[..63]]),
        // At `meta` a request keeps no `e` tag.
        request(4, T + 40).level("meta"),
        // A note with an `e` tag is no request.
        Ev::new(1, &a, T + 50, &hex32(0x31, 1), D).tag(&["e", &hex32(0x32, 1)]),
    ])
    .await;
    rig.run(D).await;
    let rows = "SELECT tk, if(tk = 'e', lower(hex(target)), target), scope, max(del_ca), lower(hex(author)) \
                FROM deletion GROUP BY tk, target, scope, author ORDER BY tk, target";
    let row = |tk: &str, target: &str, at: u64| format!("{tk} {target}  {at} {a}");
    let mut expected = vec![
        row("e", &own, T + 20),
        row("e", &zero, T + 10),
        row("e", &others, T + 10),
        row("e", &missing, T + 10),
    ];
    expected.sort();
    expected.push(row("a", &coordinate(&a), T + 10));
    expected.push(row("a", &coordinate(&b), T + 10));
    assert_eq!(rig.read(rows).await, expected);

    let targets = "\
SELECT tk, countIf(author = owner) AS targets, countIf(owner = '') AS id_not_stored
FROM (
  SELECT d.tk AS tk, substring(d.author, 1, 32) AS author, substring(e.pubkey, 1, 32) AS owner
  FROM (SELECT DISTINCT tk, target, author FROM deletion WHERE tk = 'e') AS d
  LEFT JOIN (SELECT DISTINCT substring(id, 1, 32) AS target, toString(pubkey) AS pubkey FROM events) AS e
    ON e.target = d.target
  UNION ALL
  SELECT tk, substring(author, 1, 32), unhex(splitByChar(':', target)[2])
  FROM (SELECT DISTINCT tk, target, author FROM deletion WHERE tk = 'a'))
GROUP BY tk ORDER BY tk";
    assert_eq!(rig.read(targets).await, ["e 2 1", "a 1 0"]);
}

// Property: the scope of a vanish request is '' with `ALL_RELAYS`, also beside a relay; the relays in canonical form,
// sorted and each once, with a list; and `none`, which marks nothing, with no `relay` tag and with only addresses that
// the URL rules refuse. Two requests of one author with one scope are one row with the later time. The target is the
// author, with all its 32 bytes. Source of truth: docs/spec/statistics.md#deletion, the rows written here.
#[tokio::test]
async fn deletion_scopes() {
    let rig = Rig::new().await;
    let author = |n: u8| format!("{}00", &hex32(1, u64::from(n))[2..]);
    let request =
        |n: u8, at: u64| Ev::new(62, &author(n), at, &hex32(n, at), D).tag(&["reason", "?"]);
    rig.write(&[
        request(1, T + 1).tag(&["relay", "ALL_RELAYS"]),
        request(2, T + 2)
            .tag(&["relay", "ALL_RELAYS"])
            .tag(&["relay", "wss://z.example"]),
        request(3, T + 3)
            .tag(&["relay", "WSS://Z.example:443/"])
            .tag(&["relay", "wss://b.example"])
            .tag(&["relay", "wss://z.example"])
            .tag(&["relay", "https://b.example"]),
        request(3, T + 9)
            .tag(&["relay", "wss://z.example"])
            .tag(&["relay", "wss://b.example/"]),
        request(4, T + 4),
        request(5, T + 5)
            .tag(&["relay", "not a relay"])
            .tag(&["relay"]),
    ])
    .await;
    rig.run(D).await;
    let rows = "SELECT tk, lower(hex(target)), author = target, scope, max(del_ca) FROM deletion \
                GROUP BY tk, target, author, scope ORDER BY target";
    let row = |n: u8, scope: &str, at: u64| format!("v {} 1 {scope} {at}", author(n));
    let expected = [
        row(1, "", T + 1),
        row(2, "", T + 2),
        row(3, "wss://b.example wss://z.example", T + 9),
        row(4, "none", T + 4),
        row(5, "none", T + 5),
    ];
    assert_eq!(rig.read(rows).await, expected);
}

/// The rows of `level_raise`: table, kind, state, late, the raise in Unix seconds, and whether it was rebuilt.
async fn marks(rig: &Rig) -> Vec<String> {
    let rows = rig
        .db
        .postgres()
        .query(
            "SELECT concat_ws(' ', tbl, kind, state, late, extract(epoch FROM raised)::bigint, \
                              (rebuilt_at IS NOT NULL)::text) \
             FROM level_raise ORDER BY tbl, kind",
            &[],
        )
        .await
        .unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

// Property: a `config_log` row that raises kind 5 from `meta` marks `deletion` as `waiting` with the time of that row,
// through a rule of the kind, a range or the default; a `skip` or an unreadable row between the two hides no raise; a
// raise of kind 30023 or kind 1 from `meta` and one of kind 5 from `lean` mark nothing, and no raise marks `current`. A
// mark is written once: a rebuilt one stays `done` at the next run, and a new raise makes it wait again and keeps the
// time of its last rebuild. Source of truth: the rows of `config_log` written here, docs/spec/statistics.md#level-raise.
#[tokio::test]
async fn level_raise_marks() {
    let rig = Rig::new().await;
    let levels = |at: u64, levels: &'static str| {
        let sql = format!(
            "INSERT INTO config_log (at, config_hash, provenance, levels) \
             VALUES (toDateTime64({at}, 3, 'UTC'), unhex(repeat('00', 32)), 'all', '{levels}')"
        );
        let rig = &rig;
        async move { rig.ch(&sql).await }
    };
    levels(
        T,
        r#"{"1":"meta","30023":"meta","5":"meta","62":"lean","default":"full"}"#,
    )
    .await;
    rig.run(D).await;
    assert_eq!(marks(&rig).await, Vec::<String>::new());
    levels(
        T + 1,
        r#"{"5":"meta","62":"full","default":"full","encrypted":"lean"}"#,
    )
    .await;
    rig.run(D).await;
    assert_eq!(
        marks(&rig).await,
        Vec::<String>::new(),
        "kinds 1, 30023, 62"
    );

    levels(
        T + 2,
        r#"{"0-9":"lean","62":"skip","default":"meta","encrypted":"lean"}"#,
    )
    .await;
    rig.run(D).await;
    let raised = format!("deletion 5 waiting 0 {} false", T + 2);
    assert_eq!(marks(&rig).await, [raised]);
    rig.pg("UPDATE level_raise SET state = 'done', rebuilt_at = now(), late = 4")
        .await;
    rig.run(D).await;
    let done = format!("deletion 5 done 4 {} true", T + 2);
    assert_eq!(marks(&rig).await, std::slice::from_ref(&done));

    levels(T + 3, r#"{"default":"meta","regular":"meta"}"#).await;
    levels(T + 4, r#"{"5":"skip","default":"meta"}"#).await;
    levels(T + 5, "no levels").await;
    rig.run(D).await;
    assert_eq!(marks(&rig).await, [done]);
    levels(T + 6, r#"{"default":"full"}"#).await;
    rig.run(D).await;
    let both = [
        format!("deletion 5 waiting 0 {} true", T + 6),
        format!("deletion 62 waiting 0 {} false", T + 6),
    ];
    assert_eq!(marks(&rig).await, both);
}
