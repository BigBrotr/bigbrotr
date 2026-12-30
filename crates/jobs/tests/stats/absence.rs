//! The events that a relay was expected to hold and does not: `selective_absence` and `selective_absence_author`
//! (docs/spec/statistics.md#selective-absence).

use std::collections::BTreeSet;

use crate::deletions::{Audit, Below, Given, Gone, Horizon, relays, say};
use crate::overlap::{MONTH, START, monthly_rows, run};
use crate::rig::{D, DAY, Ev, Numbers, ONE, Rig, T, hex32};

/// The first sighting of each event.
const SEEN: u64 = T;
const LATER: u64 = T + 3_600;
/// The end of the audits.
const AUDIT: u64 = T + 2 * DAY;

const ROWS: &str = "SELECT relay, kind, expected, refused_or_never, removed, audited FROM selective_absence \
                    WHERE month = 202611 ORDER BY relay, kind";
const AUTHORS: &str = "SELECT relay, lower(hex(author)) AS who, kind, expected, days, refused_or_never, removed, audited \
                       FROM selective_absence_author WHERE month = 202611 ORDER BY relay, who, kind";

/// Each expected pair from the record, one row per event and relay, with every condition in words of its own.
const PAIRS: &str = "\
WITH
  ev AS (SELECT DISTINCT kind, pubkey, created_at, id, tags, content_len, lower(hex(id)) AS name FROM events
         WHERE toYYYYMM(toDateTime(created_at)) = 202611 AND kind NOT IN (4, 1059, 78, 30078)),
  requests AS (SELECT DISTINCT kind, pubkey, created_at, tags FROM events WHERE kind IN (5, 62)),
  copies AS (SELECT id, relay AS r, method, src, first_seen AS at FROM sightings WHERE relay != 4),
  born AS (SELECT id, min(at) AS at FROM copies GROUP BY id),
  declares AS (
    SELECT DISTINCT e.id AS id, r.id AS r FROM ev AS e INNER JOIN write_relay_span AS w ON w.pubkey = e.pubkey
    INNER JOIN relays AS r ON r.url = w.url
    WHERE w.t_from <= e.created_at AND e.created_at < w.t_to AND w.tags_known = 1),
  gives AS (SELECT DISTINCT id, r FROM copies WHERE src = 0 AND method IN ('live', 'req')),
  old AS (SELECT e.id AS id FROM ev AS e INNER JOIN ev AS n ON n.kind = e.kind AND n.pubkey = e.pubkey
          WHERE e.kind = 30023 AND n.tags[1] = e.tags[1] AND n.created_at > e.created_at),
  deleted AS (SELECT e.id AS id FROM ev AS e INNER JOIN requests AS q ON q.pubkey = e.pubkey
              WHERE q.kind = 5 AND has(q.tags, ['e', e.name])),
  vanished AS (SELECT e.id AS id, r.id AS r FROM ev AS e INNER JOIN requests AS q ON q.pubkey = e.pubkey CROSS JOIN relays AS r
               WHERE q.kind = 62 AND e.created_at <= q.created_at AND hasAny(q.tags, [['relay', r.url], ['relay', 'ALL_RELAYS']])),
  asks AS (
    SELECT p.id AS id, p.r AS r, max(s.method = 'neg' AND s.compared > 0) AS audited
    FROM (SELECT id, r FROM declares UNION DISTINCT SELECT id, r FROM gives) AS p
    INNER JOIN ev AS e ON e.id = p.id INNER JOIN born AS b ON b.id = p.id INNER JOIN sessions AS s ON s.relay = p.r
    WHERE s.status = 'ok' AND s.method IN ('req', 'neg') AND s.t_from <= e.created_at AND e.created_at < s.t_to
      AND s.ended >= b.at + toIntervalSecond(3600)
      AND s.filter != concat('{\"skipped\":[[', toString(e.kind), ',', toString(e.kind), ']]}')
    GROUP BY id, r),
  last AS (SELECT id, r, max(at) AS at FROM copies GROUP BY id, r),
  below AS (SELECT e.id AS id, t.relay AS r FROM ev AS e CROSS JOIN retention AS t
            LEFT JOIN last AS c ON c.id = e.id AND c.r = t.relay
            WHERE t.t_from <= e.created_at AND e.created_at < t.t_min AND t.at > c.at
              AND NOT arrayExists(k -> k.1 <= e.kind AND e.kind <= k.2, t.skipped)),
  small AS (SELECT e.id AS id, l.relay AS r FROM ev AS e CROSS JOIN relay_latest AS l INNER JOIN docs AS d ON d.sha256 = l.doc
            WHERE position(d.facts, 'max_content_length\":10}') > 0 AND e.content_len > 10),
  lost AS (SELECT t.id AS id, t.relay AS r FROM transitions AS t
           LEFT JOIN last AS c ON c.id = t.id AND c.r = t.relay
           WHERE t.state = 'gone' AND t.at > c.at),
  pairs AS (
    SELECT e.pubkey AS author, e.kind AS kind, e.created_at AS created_at, a.id AS id, a.r AS r, a.audited AS audited,
           (a.id, a.r) IN (SELECT id, r FROM declares) AS declared, (a.id, a.r) IN (SELECT id, r FROM gives) AS given,
           (a.id, a.r) IN (SELECT id, r FROM copies) AS reached, (a.id, a.r) IN (SELECT id, r FROM lost) AS gone
    FROM asks AS a INNER JOIN ev AS e ON e.id = a.id
    WHERE e.id NOT IN (SELECT id FROM old) AND e.id NOT IN (SELECT id FROM deleted)
      AND toUInt32OrZero(arrayFirst(t -> t[1] = 'expiration', e.tags)[2]) = 0
      AND (a.id, a.r) NOT IN (SELECT id, r FROM vanished) AND (a.id, a.r) NOT IN (SELECT id, r FROM below)
      AND (a.id, a.r) NOT IN (SELECT id, r FROM small)),
  keeps AS (   -- the author and a relay, when the author's events reach the other relays of the list
    SELECT p.author AS author, p.r AS r FROM (SELECT DISTINCT author, r FROM pairs WHERE declared) AS p
    INNER JOIN (SELECT * FROM pairs WHERE declared) AS q ON q.author = p.author
    WHERE q.r != p.r GROUP BY author, r HAVING countIf(q.reached) / count() >= 0.8),
  others AS (SELECT p.id AS id, p.r AS r, uniqExactIf(c.r, c.r != p.r AND c.method != 'neg') AS n
             FROM pairs AS p INNER JOIN copies AS c ON c.id = p.id GROUP BY id, r)
SELECT p.author AS author, p.kind AS kind, p.created_at AS created_at, p.r AS r, p.audited AS audited,
       NOT p.reached AS never, p.gone AND p.audited AS removed
FROM pairs AS p INNER JOIN others AS o ON o.id = p.id AND o.r = p.r
WHERE o.n >= 3 AND (p.given OR p.declared AND (p.author, p.r) IN (SELECT author, r FROM keeps))";

/// The relays that hold each event but where a case says otherwise.
const ALWAYS: [u32; 3] = [21, 22, 23];

/// The kind of a case, the relay R with its cell ("": no row), the list of the author, and the relays that gave the event
/// live beside `ALWAYS`.
type Case = (u16, u32, &'static str, Vec<u32>, Vec<u32>);

// Property: an event counts as expected on a relay that its author declares and whose client keeps to the list, or that
// served it here, when three other relays served it, no cause explains its absence, a session asked for it an hour after
// it was first seen, and the relay states no smaller size; and then as missing when the relay never gave it, or when an
// audit found it gone. The relay R is 20, or the one named beside a case. An author has a row with 20 expected events on
// 5 days, not with 19 and not with 20 on 4 days, and slices of ten events give the rows, and the days, of one slice.
// Source of truth: the cell of R written beside each kind here, and the direct query.
#[tokio::test]
async fn selective_absence_equals_direct() {
    let rig = Rig::new().await;
    monthly_rows(&rig).await;
    rig.checkpoint("relay_day", D + 9, "ok").await;
    relays(&rig, 60).await;
    let author = |kind: u16| hex32(0xa0, u64::from(kind));
    let id = |n: u64| hex32(0xe0, n);
    let (missing, there, removed) = ("1 1 0 1", "1 0 0 1", "1 0 1 1");

    let r_and = |r: u32| -> Vec<u32> { [&[r][..], &ALWAYS[..]].concat() };
    let cases: Vec<Case> = vec![
        (2_001, 20, missing, r_and(20), vec![]),
        (2_002, 20, there, r_and(20), vec![20]),
        // The client writes to one relay of its list alone: 24, 25 and 26 never got the event.
        (2_003, 20, "", vec![20, 21, 24, 25, 26], vec![]),
        // Four of the five others of a list got it, and three of five.
        (2_004, 20, missing, vec![20, 21, 22, 23, 24, 25], vec![24]),
        (2_005, 20, "", vec![20, 21, 22, 23, 24, 25], vec![]),
        // A list of one relay shows nothing of the client.
        (2_006, 20, "", vec![20], vec![]),
        // Not declared, and R gave it here.
        (2_007, 20, there, vec![], vec![20]),
        (2_008, 20, removed, r_and(20), vec![20]),
        (2_009, 20, there, r_and(20), vec![20]),
        // R announced it, and no more.
        (2_010, 20, there, r_and(20), vec![]),
        // The session of 30 ended within the hour, that of 31 did not ask the kind, 32 has a walk and no audit.
        (2_011, 30, "", r_and(30), vec![]),
        (2_012, 31, "", r_and(31), vec![]),
        (2_013, 32, "1 0 0 0", r_and(32), vec![32]),
        // 33 has a horizon, whether it gave the event before or never; 34 asks for a payment, 35 takes 10 bytes of content.
        (2_014, 33, "", r_and(33), vec![33]),
        (2_021, 33, "", r_and(33), vec![]),
        // 36 gave the event again after its horizon.
        (2_022, 36, there, r_and(36), vec![36]),
        // The audit of its horizon did not ask this kind.
        (2_023, 36, missing, r_and(36), vec![]),
        (2_015, 34, missing, r_and(34), vec![]),
        (2_016, 35, "", r_and(35), vec![]),
        // Deleted, expired, and an author who vanished from R.
        (2_017, 20, "", r_and(20), vec![]),
        (2_018, 20, "", r_and(20), vec![]),
        (2_019, 20, "", r_and(20), vec![]),
        // The list is stored with no tags.
        (2_020, 20, "", vec![], vec![]),
        (4, 20, "", r_and(20), vec![20]),
    ];
    let mut events = Vec::new();
    for (kind, _, _, _, on) in &cases {
        let at = START + u64::from(*kind);
        let ev = Ev::new(*kind, &author(*kind), at, &id(u64::from(*kind)), D).unseen();
        let on = ALWAYS.iter().chain(on);
        events.push(on.fold(ev, |ev, &relay| ev.seen(relay, "live", SEEN, D)));
    }
    let find = |kind: u16| cases.iter().position(|c| c.0 == kind).unwrap();
    let [long, expires] = [find(2_016), find(2_018)];
    events[long] = events[long].clone().content(11);
    events[expires] = events[expires]
        .clone()
        .tag(&["expiration", &(T - DAY).to_string()]);
    let named = events.clone();
    // 21 and 22 are two others: too few, and the pair still says that the client keeps to the list.
    let few = Ev::new(2_030, &author(2_030), START + 1, &id(2_030), D).unseen();
    events.push(few.seen(21, "live", SEEN, D).seen(22, "live", SEEN, D));
    // An older and the newest version of an article.
    let on_all = |ev: Ev| {
        ALWAYS
            .iter()
            .fold(ev.unseen(), |ev, &relay| ev.seen(relay, "live", SEEN, D))
    };
    for n in [1, 2] {
        events.push(on_all(
            Ev::new(30_023, &author(30_023), START + n, &hex32(0xe1, n), D).tag(&["d", "x"]),
        ));
    }
    // Authors whose notes R lacks: 20 on 5 days, 19 on 5 days, 20 on 4 days.
    for (who, n, days) in [(1_u16, 20, 5), (2, 19, 5), (3, 20, 4)] {
        for i in 0..n {
            let at = START + (i % days) * DAY + i;
            events.push(on_all(Ev::new(
                1,
                &author(who),
                at,
                &hex32(0xf0, u64::from(who) * 100 + i),
                D,
            )));
        }
    }
    let by = |kind: u16, of: u16, n: u64| Ev::new(kind, &author(of), T, &hex32(0xe2, n), D);
    events.push(by(5, 2_017, 1).tag(&["e", &id(2_017)]));
    events.push(by(62, 2_019, 2).tag(&["relay", "wss://r20.example"]));
    rig.write(&events).await;
    // An event with no body: it has no author, so no relay was expected to hold it.
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT {START} + 9, unhex('{}'), arrayJoin([20, 21, 22, 23, 24]), 'live', 0, toDateTime64({SEEN}, 3, 'UTC'), {D}, 1",
        hex32(0xe3, 1)
    ))
    .await;

    let mut lists: Vec<(u16, Vec<u32>)> = cases.iter().map(|c| (c.0, c.3.clone())).collect();
    lists.extend([1, 2, 3, 2_030, 30_023].map(|who| (who, r_and(20))));
    for (who, on) in lists {
        let known = u8::from(who != 2_020);
        let mut rows = vec![format!(
            "(unhex('{}'), '', '', 0, repeat('l', 32), 18446744073709551615, {known})",
            author(who)
        )];
        rows.extend(on.iter().map(|relay| {
            format!("(unhex('{}'), 'wss://r{relay}.example', '', 0, repeat('l', 32), 18446744073709551615, 1)", author(who))
        }));
        rig.ch(&format!(
            "INSERT INTO write_relay_span (pubkey, url, marker, t_from, list, t_to, tags_known) VALUES {}",
            rows.join(", ")
        ))
        .await;
    }
    rig.ch("INSERT INTO current SELECT kind, pubkey, 'x', max((created_at, bitNot(id))), 2 FROM events WHERE kind = 30023 GROUP BY ALL")
        .await;
    rig.ch(&format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES ('e', unhex('{}'), unhex('{}'), '', {T}), ('v', unhex('{2}'), unhex('{2}'), 'wss://r20.example', {T})",
        id(2_017), author(2_017), author(2_019)
    ))
    .await;

    let of = |kind: u16| &named[find(kind)];
    for relay in (20..=26).chain([33, 34, 35, 36]) {
        say(&rig, relay, of(2_001), Audit("", AUDIT)).await;
    }
    say(&rig, 30, of(2_001), Audit("", SEEN + 3_599)).await;
    say(
        &rig,
        31,
        of(2_001),
        Audit("{\"skipped\":[[2012,2012]]}", AUDIT),
    )
    .await;
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, t_from, t_to, started, ended, status) \
         VALUES (1, 32, 'anon', 'req', {START}, {T}, {LATER}, {AUDIT}, 'ok')"
    ))
    .await;
    for (kind, relay, says) in [
        (2_008, 20, Gone(LATER)),
        (2_009, 20, Gone(LATER)),
        (2_009, 20, Given("req", LATER + 60)),
        (2_010, 20, Given("neg", LATER)),
        (2_013, 32, Gone(LATER)),
        (2_014, 33, Horizon(LATER)),
        (2_021, 33, Horizon(LATER)),
        (2_022, 36, Horizon(LATER)),
        (2_022, 36, Given("req", LATER + 60)),
        (2_023, 36, Below("anon", "[(2023, 2023)]", LATER)),
    ] {
        say(&rig, relay, of(kind), says).await;
    }
    for (relay, limits) in [
        (34, "\"payment_required\":true"),
        (35, "\"max_content_length\":10"),
    ] {
        let doc = format!("unhex('{}')", hex32(0xd0, relay));
        rig.ch(&format!("INSERT INTO docs VALUES ({doc}, '{{}}', now64(3), '{{\"limitation\":{{{limits}}}}}', 1)")).await;
        rig.ch(&format!(
            "INSERT INTO relay_latest (host, relay, type, port, at, status, reason, doc, health) \
             VALUES ({relay}, {relay}, 'nip11', 0, now64(3), 'ok', '', {doc}, 'up')"
        ))
        .await;
    }

    let kinds = format!(
        "SELECT r, kind, count(), sum(never), sum(removed), sum(audited) FROM ({PAIRS}) GROUP BY r, kind ORDER BY r, kind"
    );
    let authors = format!(
        "SELECT r, lower(hex(author)) AS who, kind, count() AS n, uniqExact(toDate(toDateTime(created_at))) AS days, \
                sum(never), sum(removed), sum(audited) FROM ({PAIRS}) GROUP BY r, who, kind HAVING n >= 20 AND days >= 5 \
         ORDER BY r, who, kind"
    );
    let (direct, of_authors) = (rig.read(&kinds).await, rig.read(&authors).await);
    let cell = |rows: &[String], relay: u32, kind: u16| -> String {
        let key = format!("{relay} {kind} ");
        rows.iter()
            .find_map(|row| row.strip_prefix(&key))
            .unwrap_or("")
            .to_owned()
    };
    for (kind, relay, expected, ..) in &cases {
        assert_eq!(
            cell(&direct, *relay, *kind),
            *expected,
            "the direct query, kind {kind}"
        );
    }
    assert_eq!(cell(&direct, 20, 2_030), "", "two other relays");
    assert_eq!(
        cell(&direct, 20, 30_023),
        missing,
        "the newest version alone"
    );
    assert_eq!(cell(&direct, 20, 1), "59 59 0 59");
    // 21, 22 and 23 have the notes, and each of them has two others alone.
    let author_row = format!("20 {} 1 20 5 20 0 20", author(1));
    assert_eq!(of_authors, [author_row]);

    // Ten events at a time cut the days of the authors.
    for k in [ONE, 10] {
        run(&rig, "selective_absence", MONTH, k).await.unwrap();
        assert_eq!(rig.read(ROWS).await, direct, "slices of {k}");
        assert_eq!(rig.read(AUTHORS).await, of_authors, "slices of {k}");
    }
    assert_eq!(rig.read("SELECT count() FROM absence_pairs").await, ["0"]);
}

// Property: of each event, the list that was in force when it was made says which relays lack it, and a request to vanish
// of its author takes the relays that it names, or every one, from the events up to its time: with up to three lists of an
// author in one slice, lists without tags, names that are no relay here, two requests of one author, and whatever the
// slices. Source of truth: the direct query, over random authors.
#[tokio::test]
async fn the_list_in_force_and_the_requests_equal_direct() {
    let rig = Rig::new().await;
    monthly_rows(&rig).await;
    rig.checkpoint("relay_day", D + 9, "ok").await;
    relays(&rig, 60).await;
    let mut random = Numbers(2_794);
    let (mut events, mut spans, mut requests) = (Vec::new(), Vec::new(), Vec::new());
    for n in 0..12_u64 {
        let author = hex32(0xa0, n);
        let mut starts = vec![0];
        starts.extend((0..n % 3).map(|_| START + random.below(30 * DAY)));
        starts.sort_unstable();
        let ends = starts[1..].iter().copied().chain([u64::MAX]);
        let mut lists: Vec<(u64, Vec<u64>)> = Vec::new();
        for (nth, (&from, to)) in starts.iter().zip(ends).enumerate() {
            let known = !(n == 5 && nth == 1);
            let list = random.id();
            let mut on: Vec<u64> = (20..32).filter(|_| random.below(2) == 0).collect();
            on.retain(|_| known);
            let named = on.iter().map(|relay| format!("wss://r{relay}.example"));
            // of no relay here
            for url in named.chain([String::new(), "wss://nobody.example".to_owned()]) {
                spans.push(format!(
                    "(unhex('{author}'), '{url}', '', {from}, unhex('{list}'), {to}, {})",
                    u8::from(known)
                ));
            }
            lists.push((from, on));
        }
        for _ in 0..40 {
            let at = START + random.below(30 * DAY);
            let ev = Ev::new(1, &author, at, &random.id(), D).unseen();
            let other = 32 + random.below(4);
            let list = lists.iter().rfind(|(from, _)| *from <= at).unwrap();
            let gave = list.1.iter().filter(|_| random.below(10) != 0);
            let gave: BTreeSet<u64> = gave.copied().chain([21, 22, 23, other]).collect();
            events.push(gave.iter().fold(ev, |ev, &relay| {
                ev.seen(u32::try_from(relay).unwrap(), "live", SEEN, D)
            }));
        }
        let half = |random: &mut Numbers| START + 10 * DAY + random.below(10 * DAY);
        let some = |random: &mut Numbers| -> Vec<String> {
            let on = (20..36).filter(|_| random.below(3) == 0);
            on.map(|relay| format!("wss://r{relay}.example")).collect()
        };
        let scopes: Vec<Vec<String>> = match n {
            1 | 7 => vec![some(&mut random)],
            2 => vec![some(&mut random), some(&mut random)],
            3 => vec![vec!["ALL_RELAYS".to_owned()]],
            4 => vec![vec!["ALL_RELAYS".to_owned()], some(&mut random)],
            6 => vec![vec!["wss://nobody.example".to_owned()]],
            _ => Vec::new(),
        };
        for scope in scopes {
            let at = half(&mut random);
            let tags = scope.iter().map(|url| vec!["relay", url.as_str()]);
            let request = Ev::new(62, &author, at, &random.id(), D);
            events.push(tags.fold(request, |ev, tag| ev.tag(&tag)));
            let scope = if scope == ["ALL_RELAYS"] {
                String::new()
            } else {
                scope.join(" ")
            };
            requests.push(format!(
                "('v', unhex('{author}'), unhex('{author}'), '{scope}', {at})"
            ));
        }
    }
    rig.write(&events).await;
    for (table, rows) in [
        (
            "write_relay_span (pubkey, url, marker, t_from, list, t_to, tags_known)",
            spans,
        ),
        ("deletion (tk, target, author, scope, del_ca)", requests),
    ] {
        rig.ch(&format!("INSERT INTO {table} VALUES {}", rows.join(", ")))
            .await;
    }
    for relay in 20..36 {
        say(&rig, relay, &events[0], Audit("", AUDIT)).await;
    }

    let kinds = format!(
        "SELECT r, kind, count(), sum(never), sum(removed), sum(audited) FROM ({PAIRS}) GROUP BY r, kind ORDER BY r, kind"
    );
    let authors = format!(
        "SELECT r, lower(hex(author)) AS who, kind, count() AS n, uniqExact(toDate(toDateTime(created_at))) AS days, \
                sum(never), sum(removed), sum(audited) FROM ({PAIRS}) GROUP BY r, who, kind HAVING n >= 20 AND days >= 5 \
         ORDER BY r, who, kind"
    );
    let (direct, of_authors) = (rig.read(&kinds).await, rig.read(&authors).await);
    assert!(
        direct.len() > 12 && of_authors.len() > 20,
        "{direct:?} {of_authors:?}"
    );
    let missing = |row: &String| row.split(' ').nth(3).unwrap() != "0";
    assert!(
        direct.iter().filter(|row| missing(row)).count() > 5,
        "{direct:?}"
    );
    // Then some ten events at a time, so most slices have one list of an author.
    for k in [ONE, 400] {
        run(&rig, "selective_absence", MONTH, k).await.unwrap();
        assert_eq!(rig.read(ROWS).await, direct, "slices of {k}");
        assert_eq!(rig.read(AUTHORS).await, of_authors, "slices of {k}");
    }
}
