//! The events that no audited holder still has: `no_holder_left` (docs/spec/statistics.md#no-holder-left).

use crate::deletions::{Audit, Back, Below, Given, Gone, Horizon, Says, relays, say};
use crate::overlap::{MONTH, START, monthly_rows, run};
use crate::rig::{D, DAY, Ev, ONE, Rig, T, hex32};

/// The first sighting of each event on each relay.
const SEEN: u64 = T;
const LATER: u64 = T + 3_600;
/// The end of the audits.
const AUDIT: u64 = T + 2 * DAY;

const ROWS: &str = "SELECT kind, sum(events), sum(not_audited), sum(caused), sum(none_left) FROM no_holder_left \
                    WHERE month = 202611 GROUP BY kind ORDER BY kind";

/// The same cells from the record, with one row per holder and per change of a copy. Relay 3 is an alias of 1, and 4 a
/// pseudo relay.
const DIRECT: &str = "\
WITH
  ev AS (SELECT DISTINCT kind, pubkey, created_at, id, tags, lower(hex(id)) AS name FROM events),
  copies AS (SELECT created_at, id, kind, if(relay = 3, 1, relay) AS r, min(first_seen) AS at
             FROM sightings WHERE relay != 4 AND toYYYYMM(toDateTime(created_at)) = 202611
             GROUP BY created_at, id, kind, relay, method, src),
  holders AS (SELECT created_at, id, any(kind) AS kind, r, min(at) AS first, max(at) AS last FROM copies GROUP BY created_at, id, r),
  explained AS (
    SELECT e.id AS id, 'superseded' AS cause FROM ev AS e INNER JOIN ev AS n ON n.kind = e.kind AND n.pubkey = e.pubkey
    WHERE e.kind = 30023 AND n.tags[1] = e.tags[1] AND n.created_at > e.created_at
    UNION ALL
    SELECT e.id, 'deleted' FROM ev AS e INNER JOIN ev AS q ON q.pubkey = e.pubkey
    WHERE q.kind = 5 AND has(q.tags, ['e', e.name])),
  changes AS (
    SELECT created_at, id, if(relay = 3, 1, relay) AS r, at,
           multiIf(state = 'back', '', id IN (SELECT id FROM explained), 'explained', 'unexplained') AS cause
    FROM transitions
    UNION ALL
    SELECT h.created_at, h.id, h.r, t.at, 'retention'
    FROM holders AS h INNER JOIN retention AS t ON if(t.relay = 3, 1, t.relay) = h.r
    WHERE t.t_from <= h.created_at AND h.created_at < t.t_min AND NOT arrayExists(k -> k.1 <= h.kind AND h.kind <= k.2, t.skipped)
      AND h.id NOT IN (SELECT id FROM explained WHERE cause = 'superseded')
      AND (t.access = 'auth' OR (h.id, h.r) IN (SELECT id, if(relay = 3, 1, relay) FROM sightings WHERE NOT endsWith(toString(method), '_auth')))),
  audited AS (
    SELECT DISTINCT h.id AS id, h.r AS r FROM holders AS h INNER JOIN sessions AS s ON if(s.relay = 3, 1, s.relay) = h.r
    WHERE s.method = 'neg' AND s.status = 'ok' AND s.compared > 0 AND s.t_from <= h.created_at AND h.created_at < s.t_to
      AND s.ended > h.first AND s.filter != concat('{\"skipped\":[[', toString(h.kind), ',', toString(h.kind), ']]}')
      AND (s.access = 'auth' OR (h.id, h.r) IN (SELECT id, if(relay = 3, 1, relay) FROM sightings WHERE NOT endsWith(toString(method), '_auth')))),
  copy AS (
    SELECT h.id AS id, h.kind AS kind, h.r AS r, (h.id, h.r) IN (SELECT id, r FROM audited) AS audited,
           argMaxIf(c.cause, (c.at, c.cause != ''), c.at > h.last) AS cause
    FROM holders AS h LEFT JOIN changes AS c ON c.id = h.id AND c.r = h.r GROUP BY id, kind, r, audited)
SELECT kind, count(), countIf(NOT stated AND NOT known), countIf(stated), countIf(known AND lost)
FROM (SELECT id, kind, max(cause NOT IN ('', 'unexplained')) AS stated, min(audited) AS known, min(cause = 'unexplained') AS lost
      FROM copy GROUP BY id, kind)
WHERE kind NOT IN (4, 1059, 78, 30078)
GROUP BY kind ORDER BY kind";

/// The kind of a case, its cell, the relays that gave the event, and what each relay says of it.
type Case = (u16, &'static str, &'static [u32], Vec<(u32, Says)>);

// Property: each event of the month counts once under its kind, and once more when a holder was never audited after its
// first sighting there, when a copy of it is gone for a stated cause, or when it is gone from every holder, each one
// audited, with no cause. A return, or a sighting by another method after the removal, is a copy that is there. The
// pseudo relay of an import holds nothing, two addresses of a relay are one holder, and a restricted kind has no row. A
// horizon takes no copy of a kind that its audit did not ask, none of a replaced version, and an anonymous one, as an
// anonymous audit, says nothing of a copy that only an authenticated session got.
// Slices of one event give the rows of one slice. Source of truth: the cell written beside each kind here, and the
// direct query.
#[tokio::test]
async fn no_holder_left_equals_direct() {
    let rig = Rig::new().await;
    monthly_rows(&rig).await;
    rig.checkpoint("relay_day", D + 9, "ok").await;
    relays(&rig, 20).await;
    let (none_left, not_audited, caused, held) = ("0 0 1", "1 0 0", "0 1 0", "0 0 0");
    // Relays 1 (with 3) and 2 are audited, 10 never, 11 before the first sighting of the events, and 12 with a skipped kind.
    let cases: [Case; 17] = [
        (
            1_001,
            none_left,
            &[1, 2],
            vec![(1, Gone(LATER)), (2, Gone(LATER))],
        ),
        (
            1_002,
            held,
            &[1, 2],
            vec![
                (1, Gone(LATER)),
                (2, Gone(LATER)),
                (2, Back("neg", LATER + 60)),
            ],
        ),
        (
            1_003,
            not_audited,
            &[1, 10],
            vec![(1, Gone(LATER)), (10, Gone(LATER))],
        ),
        (
            1_004,
            caused,
            &[1, 13],
            vec![(1, Gone(LATER)), (13, Horizon(LATER))],
        ),
        (
            1_005,
            not_audited,
            &[1, 11],
            vec![(1, Gone(LATER)), (11, Gone(LATER))],
        ),
        (1_006, none_left, &[1, 4], vec![(1, Gone(LATER))]),
        (
            1_007,
            held,
            &[1],
            vec![(1, Gone(LATER)), (1, Given("req", LATER + 60))],
        ),
        (1_008, none_left, &[3, 1], vec![(1, Gone(LATER))]),
        (1_009, not_audited, &[12], vec![(12, Gone(LATER))]),
        // A kind 5 of the author names it.
        (1_010, caused, &[1, 10], vec![(1, Gone(LATER))]),
        (1_011, held, &[1, 2], vec![(1, Gone(LATER))]),
        // Its removal and its last sighting at one time: the relay gave it.
        (1_012, held, &[1], vec![(1, Gone(SEEN))]),
        (
            1_013,
            held,
            &[14],
            vec![(14, Below("anon", "[(1013, 1013)]", LATER))],
        ),
        (
            1_014,
            caused,
            &[14],
            vec![(14, Below("anon", "[(1013, 1013)]", LATER))],
        ),
        (
            1_015,
            not_audited,
            &[15],
            vec![(15, Below("anon", "[]", LATER))],
        ),
        (1_016, caused, &[16], vec![(16, Below("auth", "[]", LATER))]),
        (4, "", &[1], vec![]),
    ];
    let author = hex32(0xa0, 1);
    let mut events = Vec::new();
    for (kind, _, on, _) in &cases {
        let at = START + u64::from(*kind);
        let ev = Ev::new(*kind, &author, at, &hex32(0xe0, u64::from(*kind)), D).unseen();
        events.push(on.iter().fold(ev, |ev, &relay| {
            let method = match relay {
                4 => "import",
                15 | 16 => "live_auth",
                _ => "live",
            };
            ev.seen(relay, method, SEEN, D)
        }));
    }
    let article = |at: u64, n: u64| {
        Ev::new(30_023, &author, at, &hex32(0xe1, n), D)
            .tag(&["d", "x"])
            .arrives(SEEN)
    };
    let (old, new) = (article(START, 1), article(START + 1, 2));
    let below = article(START, 4).unseen().seen(14, "live", SEEN, D);
    let named = Ev::new(5, &author, T, &hex32(0xe1, 3), D).tag(&["e", &hex32(0xe0, 1_010)]);
    let all = events.iter().chain([&old, &new, &below, &named]);
    let all: Vec<Ev> = all.cloned().collect();
    rig.write(&all).await;
    rig.ch("INSERT INTO current SELECT kind, pubkey, 'x', max((created_at, bitNot(id))), 2 FROM events WHERE kind = 30023 GROUP BY ALL")
        .await;
    rig.ch(&format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES ('e', unhex('{}'), unhex('{author}'), '', {T})",
        hex32(0xe0, 1_010)
    ))
    .await;
    for ((_, _, _, says), ev) in cases.iter().zip(&events) {
        for &(relay, one) in says {
            say(&rig, relay, ev, one).await;
        }
    }
    say(&rig, 1, &old, Gone(LATER)).await;
    for relay in [3, 2, 13, 14, 15, 16] {
        say(&rig, relay, &old, Audit("", AUDIT)).await;
    }
    say(&rig, 11, &old, Audit("", SEEN - 60)).await;
    say(&rig, 12, &old, Audit("{\"skipped\":[[1009,1009]]}", AUDIT)).await;

    let mut expected: Vec<String> = cases[..16]
        .iter()
        .map(|(kind, cell, ..)| format!("{kind} 1 {cell}"))
        .collect();
    expected.push("30023 3 0 1 0".to_owned());
    assert_eq!(rig.read(DIRECT).await, expected, "the direct query");
    for k in [ONE, 1] {
        run(&rig, "no_holder_left", MONTH, k).await.unwrap();
        assert_eq!(rig.read(ROWS).await, expected, "slices of {k}");
    }
}
