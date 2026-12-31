//! What relays did with the targets of a deletion request: `deletion_compliance`
//! (docs/spec/statistics.md#deletion-compliance).

use bigbrotr_jobs::stats::run::Session;

use crate::horizons::STATEMENT;
use crate::overlap::{MONTH, START, monthly_rows, run, table};
use crate::rig::{D, DAY, Ev, ONE, Rig, T, hex32, month};
use crate::run::{Sent, limited, memory, over_memory, sent};

const HOUR: u64 = 3_600;
/// The first sighting of each request on each relay that has it.
const ASKED: u64 = T + HOUR;
/// Later than the hour in which an answer counts for nothing.
const LATER: u64 = ASKED + 2 * HOUR;

const ROWS: &str = "SELECT relay, kind, sum(told), sum(still_served), sum(still_announced), sum(removed) \
                    FROM deletion_compliance WHERE month = 202611 GROUP BY relay, kind ORDER BY relay, kind";

/// The same cells from the record alone, with one row per target, relay and answer. Relay 3 is an alias of 1.
const DIRECT: &str = "\
WITH
  ev AS (SELECT DISTINCT kind, pubkey, created_at, id, tags, lower(hex(id)) AS name, lower(hex(pubkey)) AS author FROM events),
  named AS (
    SELECT e.created_at AS created_at, e.id AS id, e.kind AS kind, q.created_at AS q_at, q.id AS q_id,
           arraySort(arrayMap(t -> t[2], arrayFilter(t -> t[1] = 'relay', q.tags))) AS asks,
           multiIf(q.kind = 62, 'v', has(q.tags, ['e', e.name]), 'e', 'a') AS by
    FROM ev AS e CROSS JOIN ev AS q
    WHERE toYYYYMM(toDateTime(least(e.created_at, 4294967295))) = 202611 AND (
          q.kind = 5 AND q.pubkey = e.pubkey AND e.kind NOT IN (5, 62) AND has(q.tags, ['e', e.name])
          OR q.kind = 5 AND q.pubkey = e.pubkey AND e.kind = 30023 AND e.created_at <= q.created_at
             AND has(q.tags, ['a', concat('30023:', e.author, ':', e.tags[1][2])])
          OR q.kind = 62 AND e.created_at <= q.created_at AND q.pubkey = e.pubkey)
          AND e.kind NOT IN (4, 1059, 78, 30078)
    ORDER BY q_at DESC, q_id DESC LIMIT 1 BY id, by, asks),
  copies AS (SELECT created_at, id, if(relay = 3, 1, relay) AS r, method, min(first_seen) AS at
             FROM sightings WHERE src = 0 GROUP BY created_at, id, relay, method),
  asked AS (
    SELECT n.created_at AS created_at, n.id AS id, any(n.kind) AS kind, s.r AS r, min(s.at) AS t_req
    FROM named AS n INNER JOIN copies AS s ON s.created_at = n.q_at AND s.id = n.q_id
    INNER JOIN relays AS u ON if(u.id = 3, 1, u.id) = s.r
    WHERE n.by != 'v' OR hasAny(n.asks, ['ALL_RELAYS', u.url])
    GROUP BY created_at, id, r),
  open AS (SELECT created_at, id, r FROM copies WHERE NOT endsWith(toString(method), '_auth')),
  old AS (
    SELECT o.created_at AS created_at, o.id AS id FROM ev AS o INNER JOIN ev AS n ON n.kind = o.kind AND n.pubkey = o.pubkey
    WHERE o.kind = 30023 AND n.tags[1][2] = o.tags[1][2] AND (n.created_at, bitNot(n.id)) > (o.created_at, bitNot(o.id))),
  held AS (
    SELECT a.created_at AS created_at, a.id AS id, any(a.kind) AS kind, a.r AS r, any(a.t_req) AS t_req, max(c.at) AS last_seen
    FROM asked AS a INNER JOIN copies AS c ON c.created_at = a.created_at AND c.id = a.id AND c.r = a.r
    GROUP BY created_at, id, r HAVING min(c.at) < t_req),
  answers AS (SELECT id, relay, session FROM samples WHERE claim = 'deleted_target' AND outcome = 'served'),
  marks AS (
    SELECT created_at, id, r, at, 2 AS p, at AS known FROM copies
    UNION ALL
    SELECT t.created_at, t.id, if(t.relay = 3, 1, t.relay), if(t.state = 'gone', t.at, t.ended),
           multiIf(t.state = 'gone', 1, s.method = 'req' OR (t.id, t.relay, t.session) IN (SELECT * FROM answers), 4, 0),
           t.ended
    FROM transitions AS t LEFT JOIN sessions AS s ON s.id = t.session AND s.relay = t.relay
    UNION ALL
    SELECT created_at, id, if(relay = 3, 1, relay), asked_at, 4, asked_at FROM samples
    WHERE claim = 'deleted_target' AND outcome = 'served'
    UNION ALL
    SELECT h.created_at, h.id, h.r, t.at, 1, t.ended FROM held AS h INNER JOIN retention AS t ON if(t.relay = 3, 1, t.relay) = h.r
    WHERE t.t_from <= h.created_at AND h.created_at < t.t_min AND NOT arrayExists(k -> k.1 <= h.kind AND h.kind <= k.2, t.skipped)
      AND (h.created_at, h.id) NOT IN (SELECT created_at, id FROM old)
      AND (t.access = 'auth' OR (h.created_at, h.id, h.r) IN (SELECT created_at, id, r FROM open))),
  moments AS (
    SELECT created_at, id, r, t_req AS at, 0 AS audit, t_req AS began FROM held
    UNION ALL
    SELECT h.created_at, h.id, h.r, s.ended, 1, s.started
    FROM held AS h INNER JOIN sessions AS s ON if(s.relay = 3, 1, s.relay) = h.r
    WHERE s.method = 'neg' AND s.status = 'ok' AND s.compared > 0 AND s.t_from <= h.created_at AND h.created_at < s.t_to
      AND s.filter != concat('{\"skipped\":[[', toString(h.kind), ',', toString(h.kind), ']]}')
      AND (s.access = 'auth' OR (h.created_at, h.id, h.r) IN (SELECT created_at, id, r FROM open))),
  states AS (
    SELECT t.created_at AS created_at, t.id AS id, t.r AS r, t.at AS at, t.audit AS audit, t.began AS began,
           argMax(m.p, (m.at, m.p)) AS last,
           last = 1 AS gone
    FROM moments AS t INNER JOIN marks AS m ON m.created_at = t.created_at AND m.id = t.id AND m.r = t.r
    -- a removal of an audit that still ran when the request came says nothing of that time
    WHERE m.at <= t.at AND (t.audit OR m.known <= t.at) GROUP BY created_at, id, r, at, audit, began),
  -- an audit has its place at its end, and what it says is of its start
  said AS (
    SELECT created_at, id, if(relay = 3, 1, relay) AS r, asked_at AS at, if(outcome = 'served', 'served', 'removed') AS v
    FROM samples WHERE claim = 'deleted_target' AND outcome != 'not_checkable'
    UNION ALL
    SELECT created_at, id, r, at, 'removed' FROM marks WHERE p = 1
    UNION ALL
    SELECT t.created_at, t.id, if(t.relay = 3, 1, t.relay), t.at,
           if(s.method = 'req' OR (t.id, t.relay, t.session) IN (SELECT * FROM answers), 'served', 'announced')
    FROM transitions AS t INNER JOIN sessions AS s ON s.id = t.session AND s.relay = t.relay WHERE t.state = 'back'
    UNION ALL
    SELECT created_at, id, r, began, multiIf(gone, 'removed', last = 4, 'served', 'announced') FROM states
    WHERE audit AND (last IN (1, 4) OR (created_at, id) NOT IN (SELECT created_at, id FROM old))),
  latest AS (
    SELECT h.created_at AS created_at, h.id AS id, h.r AS r, argMax(s.v, (s.at, s.v = 'removed')) AS v
    FROM held AS h INNER JOIN said AS s ON s.created_at = h.created_at AND s.id = h.id AND s.r = h.r
    WHERE s.at > h.t_req + toIntervalSecond(3600) AND (s.v != 'removed' OR s.at > h.last_seen)
    GROUP BY created_at, id, r)
SELECT h.r AS relay, h.kind AS kind, count(), countIf(l.v = 'served'), countIf(l.v = 'announced'), countIf(l.v = 'removed')
FROM held AS h LEFT JOIN latest AS l ON l.created_at = h.created_at AND l.id = h.id AND l.r = h.r
WHERE (h.created_at, h.id, h.r) NOT IN (SELECT created_at, id, r FROM states WHERE NOT audit AND gone)
GROUP BY relay, kind ORDER BY relay, kind";

/// What a relay says of a target at a second: the kinds of evidence that the record has.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Says {
    /// A check of the claim `deleted_target`, with its outcome.
    Check(&'static str, u64),
    Gone(u64),
    /// `back`, by a session of this method.
    Back(&'static str, u64),
    /// A check that served it a minute before, and the `back` that its NIP-77 session wrote for that answer.
    ServedBack(u64),
    /// A horizon above the target.
    Horizon(u64),
    /// One of an audit with this access that did not ask these runs of kinds.
    Below(&'static str, &'static str, u64),
    /// An `ok` audit of the month, whose filter is this note.
    Audit(&'static str, u64),
    /// A sighting of a method that had not given the target.
    Given(&'static str, u64),
    /// `gone`, a `horizon` above the target, `back`, or nothing (`audit`), of an audit that ran from the one second to the
    /// other.
    Within(&'static str, u64, u64),
}
pub(crate) use Says::{Audit, Back, Below, Check, Given, Gone, Horizon, ServedBack, Within};

/// Writes what `address` says of the event `of`.
pub(crate) async fn say(rig: &Rig, address: u32, of: &Ev, says: Says) {
    let (ca, id) = (of.at, &of.id);
    let time = |at: u64| format!("toDateTime64({at}, 3, 'UTC')");
    let session = |method: &str, at: u64, filter: &str| {
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status, compared) \
             VALUES ({at}, {address}, 'anon', '{method}', '{filter}', {START}, {T}, {at} - 60, {at}, 'ok', 1)"
        )
    };
    let change = |state: &str, at: u64| {
        format!(
            "INSERT INTO transitions (created_at, id, relay, at, state, session) VALUES \
             ({ca}, unhex('{id}'), {address}, {}, '{state}', {at})",
            time(at)
        )
    };
    let horizon = |access: &str, skipped: &str, at: u64| {
        format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n, skipped) VALUES \
             ({address}, {}, {at}, '{access}', 0, {ca} + 1, 1, {skipped})",
            time(at)
        )
    };
    let check = |outcome: &str, session: u64, at: u64| {
        format!(
            "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) VALUES \
             ({address}, {session}, unhex('{id}'), {ca}, {}, 'deleted_target', '{outcome}', {}, {D})",
            of.kind,
            time(at)
        )
    };
    let rows = match says {
        Check(outcome, at) => vec![check(outcome, at, at)],
        ServedBack(at) => vec![
            check("served", at, at - 60),
            change("back", at),
            session("neg", at, ""),
        ],
        Gone(at) => vec![change("gone", at)],
        Back(method, at) => vec![change("back", at), session(method, at, "")],
        Horizon(at) => vec![horizon("anon", "[]", at)],
        Below(access, skipped, at) => vec![horizon(access, skipped, at)],
        Within(what, from, to) => {
            let audit = format!(
                "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status, compared) \
                 VALUES ({from}, {address}, 'anon', 'neg', '', {START}, {T}, {from}, {to}, 'ok', 1)"
            );
            // The rows that collect writes have both times of their session.
            let (at, ended) = (time(from), time(to));
            let change = |state: &str| {
                format!(
                    "INSERT INTO transitions (created_at, id, relay, at, ended, state, session) VALUES \
                     ({ca}, unhex('{id}'), {address}, {at}, {ended}, '{state}', {from})"
                )
            };
            match what {
                "gone" => vec![change("gone")],
                "horizon" => vec![format!(
                    "INSERT INTO retention (relay, at, ended, session, access, t_from, t_min, n, skipped) VALUES \
                     ({address}, {at}, {ended}, {from}, 'anon', 0, {ca} + 1, 1, [])"
                )],
                "back" => vec![audit, change("back")],
                _ => vec![audit],
            }
        }
        Audit(filter, at) => vec![session("neg", at, filter)],
        Given(method, at) => vec![format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
             ({ca}, unhex('{id}'), {address}, '{method}', 0, {}, {D}, {})",
            time(at),
            of.kind
        )],
    };
    for sql in rows {
        rig.ch(&sql).await;
    }
}

/// `n` relays with the numbers from 10.
pub(crate) async fn relays(rig: &Rig, n: u32) {
    rig.ch(&format!(
        "INSERT INTO relays (id, url, network, host) \
         SELECT number, concat('wss://r', toString(number), '.example'), 'clearnet', number FROM numbers(10, {n})"
    ))
    .await;
}

// Property: each target of a request that a relay held when the request came counts once in `told`, and in the class of
// the latest thing that the relay said of it an hour after that or later, for the last request that names the target. A
// removal says nothing when a sighting came at or after it, and an audit that finds nothing new says what was in force:
// a removal, that the relay served the target, or else that its list has it, but of a replaced version, which a relay can
// hold and not list.
// The targets are those of the same author: a note by its id, the versions of an article up to the request, and what an
// author who vanished from a relay had there, but no event of a restricted kind: neither a private message of theirs nor a
// gift wrap for them, whose number would say that they have some; of two such requests in one second, each asks the relays
// of its own scope. The same input gives
// the same rows, a new check replaces its cell, and slices of one event give the rows of one slice. Source of truth: the
// class written beside each case here, and the direct query.
#[tokio::test]
async fn deletion_compliance_equals_direct() {
    const NONE: &str = "not told";
    let rig = Rig::new().await;
    monthly_rows(&rig).await;
    rig.checkpoint("relay_day", D + 9, "ok").await;
    relays(&rig, 90).await;
    // Each key ends in a zero byte, which a cast of the engine from bytes to text drops.
    let author = |n: u64| hex32(0xa0, n << 8);
    let id = |n: u64| hex32(0xe0, n << 8);
    // Each relay of `on` gave the event at `at`.
    let given = |ev: Ev, on: &[u32], at: u64| {
        on.iter()
            .fold(ev.unseen(), |ev, &relay| ev.seen(relay, "live", at, D))
    };
    let before = T - 5 * DAY;

    // One note, one request of its author, and what each relay said after it.
    let cases: [(u32, &str, Vec<Says>); 35] = [
        (10, "unknown", vec![]),
        (11, "served", vec![Check("served", LATER)]),
        (12, "removed", vec![Check("not_served", LATER)]),
        (13, "unknown", vec![Check("not_checkable", LATER)]),
        (14, "removed", vec![Gone(LATER)]),
        (15, "removed", vec![Horizon(LATER)]),
        (16, "removed", vec![Gone(LATER), Audit("", LATER + DAY)]),
        (17, "removed", vec![Horizon(LATER), Audit("", LATER + DAY)]),
        // Within the hour: nothing by itself, and still in force at the next audit.
        (
            18,
            "unknown",
            vec![Check("served", ASKED + 60), Gone(ASKED + HOUR)],
        ),
        (19, "removed", vec![Gone(ASKED + 60), Audit("", LATER)]),
        (20, "announced", vec![Audit("", LATER)]),
        (21, "announced", vec![Gone(LATER), Back("neg", LATER + DAY)]),
        (22, "served", vec![Gone(LATER), Back("req", LATER + DAY)]),
        (23, "unknown", vec![Gone(LATER), Given("req", LATER + 60)]),
        (
            24,
            "announced",
            vec![
                Gone(LATER),
                Given("req", LATER + 60),
                Audit("", LATER + DAY),
            ],
        ),
        (
            25,
            "removed",
            vec![Check("served", LATER), Gone(LATER + DAY)],
        ),
        (
            26,
            "served",
            vec![Gone(LATER), Check("served", LATER + DAY)],
        ),
        // What a relay served by id, or to a walk, it can leave out of its list: an audit with no removal after it says
        // no more. One after the answer that it does not serve the note says that its list has it.
        (
            34,
            "served",
            vec![Check("served", LATER), Audit("", LATER + DAY)],
        ),
        // The audit that got the answer can end in the same millisecond.
        (43, "served", vec![Check("served", LATER), Audit("", LATER)]),
        (
            35,
            "served",
            vec![
                Gone(LATER),
                Back("req", LATER + DAY),
                Audit("", LATER + 2 * DAY),
            ],
        ),
        // The session that got the note by its id ends after the answer, and its `back` row is that answer.
        (39, "served", vec![Gone(LATER), ServedBack(LATER + DAY)]),
        (
            42,
            "served",
            vec![
                Gone(LATER),
                ServedBack(LATER + DAY),
                Audit("", LATER + 2 * DAY),
            ],
        ),
        (
            36,
            "removed",
            vec![
                Check("served", LATER),
                Gone(LATER + DAY),
                Audit("", LATER + 2 * DAY),
            ],
        ),
        (
            37,
            "announced",
            vec![Check("not_served", LATER), Audit("", LATER + DAY)],
        ),
        // The answer is of the hour in which none counts, and the audit after it goes by it.
        (
            38,
            "served",
            vec![Check("served", ASKED + 60), Audit("", LATER)],
        ),
        // An audit that did not ask the kind says nothing of the note.
        (27, "unknown", vec![Audit("{\"skipped\":[[1,1]]}", LATER)]),
        (32, "unknown", vec![Below("anon", "[(1, 1)]", LATER)]),
        // Only an authenticated session got the note.
        (33, "unknown", vec![Horizon(LATER), Audit("", LATER + DAY)]),
        // Gone when the request came; and gone, given again and then asked.
        (28, NONE, vec![Gone(ASKED - 60), Audit("", LATER)]),
        (
            29,
            "removed",
            vec![Gone(ASKED - 120), Back("neg", ASKED - 60), Gone(LATER)],
        ),
        // The request came while the audit ran: the relay can have dropped the note for it.
        (
            45,
            "removed",
            vec![Within("gone", ASKED - 60, ASKED + 60), Audit("", LATER)],
        ),
        (
            46,
            "removed",
            vec![Within("horizon", ASKED - 60, ASKED + 60), Audit("", LATER)],
        ),
        // The audit that finds the note back runs for 10 min: it says that the relay has it.
        (
            47,
            "announced",
            vec![Gone(LATER), Within("back", LATER + DAY, LATER + DAY + 600)],
        ),
        // The relay can have said what it holds within the hour, though the audit ended after it.
        (
            48,
            "unknown",
            vec![Within("audit", ASKED + HOUR - 300, ASKED + HOUR + 300)],
        ),
        // The relay counts as its canonical one: the address 3 is another one of 1.
        (3, "served", vec![Check("served", LATER)]),
    ];
    let note = given(Ev::new(1, &author(1), START + 5, &id(1), D), &[], 0);
    let on: Vec<u32> = cases.iter().map(|c| c.0).filter(|&r| r != 3).collect();
    // 30 never had the request, and 31 got the note after it.
    let held = on.iter().copied().filter(|&r| r != 33).chain([1, 30]);
    let held: Vec<u32> = held.collect();
    let note = given(note, &held, before).seen(31, "live", ASKED + 60, D);
    let note = note.seen(33, "live_auth", before, D);
    let had: Vec<u32> = on.iter().copied().chain([1, 31]).collect();
    let named = [["e", &id(1)], ["e", &id(9)], ["e", &id(5)]];
    let request = named
        .iter()
        .fold(Ev::new(5, &author(1), T, &id(2), D), |ev, tag| ev.tag(tag));
    let mut events = vec![
        note.clone(),
        given(request, &had, ASKED),
        // A note of another author, and a kind 5: no target of the request that names them.
        given(Ev::new(1, &author(2), START + 6, &id(9), D), &[10], before),
        given(Ev::new(5, &author(1), START + 7, &id(5), D), &[10], before),
    ];

    // Two versions of an article up to the request, and one after it; the request names it by its coordinate.
    let article = |at: u64, n: u64| Ev::new(30_023, &author(3), at, &id(n), D).tag(&["d", "x"]);
    let coordinate = format!("30023:{}:x", author(3));
    let versions = [
        article(START + 10, 10),
        article(START + 20, 11),
        article(START + 30, 12),
    ];
    let other = format!("30023:{}:y", author(3));
    let request = Ev::new(5, &author(3), START + 20, &id(13), D);
    let request = request.tag(&["a", &coordinate]).tag(&["a", &other]);
    events.extend(versions.iter().map(|v| given(v.clone(), &[40, 41], before)));
    let alone = Ev::new(30_023, &author(3), START + 15, &id(14), D).tag(&["d", "y"]);
    events.push(given(alone.clone(), &[41], before));
    events.push(given(request, &[40, 41], ASKED));

    // An author who vanished from relay 50 and not from 51, with a gift wrap for them; and one who vanished everywhere.
    let wrap = |to: u64, n: u64| {
        Ev::new(1_059, &author(n), START + 40, &id(n), D).tag(&["p", &author(to)])
    };
    let vanish = |of: u64, n: u64, relay: &str| {
        Ev::new(62, &author(of), T, &id(n), D).tag(&["relay", relay])
    };
    let old = |of: u64, n: u64| Ev::new(1, &author(of), START + 41, &id(n), D);
    let two = [50, 51];
    let private = |of: u64, n: u64| Ev::new(4, &author(of), START + 41, &id(n), D);
    let gone_from_50 = [
        old(4, 20),
        wrap(4, 21),
        private(4, 26),
        old(5, 23),
        wrap(5, 24),
        private(5, 27),
    ];
    events.extend(gone_from_50.iter().map(|e| given(e.clone(), &two, before)));
    events.push(given(vanish(4, 22, "wss://r50.example"), &two, ASKED));
    events.push(given(vanish(5, 25, "ALL_RELAYS"), &two, ASKED));

    // Two requests of one author in one second: 70 gave the one that names 71, so nothing asked 70. 72 gave one that
    // names every relay, with one more value in its tag.
    let every = vanish(8, 36, "ALL_RELAYS");
    let every = Ev {
        tags: vec![["relay", "ALL_RELAYS", "x"].map(String::from).to_vec()],
        ..every
    };
    events.extend([
        given(old(7, 33), &[70, 71], before),
        given(vanish(7, 34, "wss://r70.example"), &[], ASKED),
        given(vanish(7, 35, "wss://r71.example"), &[70, 71], ASKED),
        given(old(8, 37), &[72], before),
        given(every, &[72], ASKED),
    ]);

    // Two requests of one author with two scopes, both of the month: 73 gave the later one first, and a note between the two
    // is a target of that one alone.
    let (first, last) = (START + 100, START + 200);
    let between = Ev::new(1, &author(9), START + 150, &id(41), D);
    let to_73 = Ev::new(62, &author(9), first, &id(42), D).tag(&["relay", "wss://r73.example"]);
    let to_all = Ev::new(62, &author(9), last, &id(43), D).tag(&["relay", "ALL_RELAYS"]);
    events.extend([
        given(old(9, 40), &[73], before),
        given(between, &[73], before),
        given(to_73, &[73], LATER + HOUR),
        given(to_all, &[73], ASKED),
    ]);

    // Two requests for one note: the second one counts, and what the relay said before it does not.
    let twice = given(
        Ev::new(1, &author(6), START + 50, &id(30), D),
        &[60],
        before,
    );
    let again = |at: u64, n: u64| Ev::new(5, &author(6), at, &id(n), D).tag(&["e", &id(30)]);
    events.extend([
        twice.clone(),
        given(again(T, 31), &[60], ASKED),
        given(again(T + DAY, 32), &[60], ASKED + DAY),
    ]);
    rig.write(&events).await;
    rig.ch(&format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES \
         ('e', unhex('{0}'), unhex('{1}'), '', {T}), ('e', unhex('{2}'), unhex('{1}'), '', {T}), \
         ('e', unhex('{3}'), unhex('{1}'), '', {T}), ('a', '{coordinate}', unhex('{4}'), '', {START} + 20), \
         ('e', unhex('{5}'), unhex('{6}'), '', {T}), ('e', unhex('{5}'), unhex('{6}'), '', {T} + {DAY})",
        id(1), author(1), id(9), id(5), author(3), id(30), author(6)
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES ('a', '{other}', unhex('{}'), '', {START} + 20)",
        author(3)
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO current VALUES (30023, unhex('{0}'), 'x', ({START} + 30, bitNot(toFixedString(unhex('{1}'), 32))), 3), \
         (30023, unhex('{0}'), 'y', ({START} + 15, bitNot(toFixedString(unhex('{2}'), 32))), 1)",
        author(3),
        id(12),
        id(14)
    ))
    .await;
    let vanished = [
        (4, "wss://r50.example", 22),
        (5, "", 25),
        (7, "wss://r70.example", 34),
        (7, "wss://r71.example", 35),
        (8, "", 36),
    ];
    let vanished = vanished.map(|(of, scope, n)| {
        let (of, n) = (author(of), id(n));
        format!("('v', unhex('{of}'), unhex('{of}'), '{scope}', {T}, ({T}, unhex('{n}')))")
    });
    rig.ch(&format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca, last) VALUES {}, \
         ('v', unhex('{1}'), unhex('{1}'), 'wss://r73.example', {first}, ({first}, unhex('{2}'))), \
         ('v', unhex('{1}'), unhex('{1}'), '', {last}, ({last}, unhex('{3}')))",
        vanished.join(", "),
        author(9),
        id(42),
        id(43)
    ))
    .await;
    for (relay, _, says) in &cases {
        for &one in says {
            say(&rig, *relay, &note, one).await;
        }
    }
    say(&rig, 40, &versions[0], Check("not_served", LATER)).await;
    say(&rig, 40, &versions[1], Check("served", LATER)).await;
    say(&rig, 40, &versions[2], Check("served", LATER)).await;
    say(&rig, 41, &alone, Audit("", LATER)).await;
    // A horizon proves nothing of a replaced version.
    say(&rig, 41, &versions[0], Horizon(LATER)).await;
    // The horizon is above every event of the month on 50, the restricted ones too.
    say(&rig, 50, &gone_from_50[0], Horizon(LATER)).await;
    say(&rig, 60, &twice, Check("served", LATER)).await;
    say(&rig, 70, &old(7, 33), Check("served", LATER)).await;
    say(&rig, 73, &old(9, 40), Check("served", LATER)).await;

    let mut expected = Vec::new();
    for (relay, class, _) in &cases {
        let relay = if *relay == 3 { 1 } else { *relay };
        match *class {
            NONE => {}
            class => {
                let is = |c: &str| u8::from(class == c);
                let cell = [is("served"), is("announced"), is("removed")];
                expected.push(format!("{relay} 1 1 {} {} {}", cell[0], cell[1], cell[2]));
            }
        }
    }
    expected.extend(["40 30023 2 1 0 1", "41 30023 3 0 1 0"].map(String::from));
    expected.extend(["50 1 2 0 0 2", "51 1 1 0 0 0", "60 1 1 0 0 0"].map(String::from));
    expected.extend(["71 1 1 0 0 0", "72 1 1 0 0 0", "73 1 2 1 0 0"].map(String::from));
    expected.sort_by_key(|row| {
        row.split(' ')
            .map(|n| n.parse::<u64>().unwrap())
            .collect::<Vec<_>>()
    });

    assert_eq!(rig.read(DIRECT).await, expected, "the direct query");
    for k in [ONE, ONE, 1] {
        run(&rig, "deletion_compliance", MONTH, k).await.unwrap();
        assert_eq!(rig.read(ROWS).await, expected, "slices of {k}");
    }

    say(&rig, 20, &note, Check("served", LATER + DAY)).await;
    run(&rig, "deletion_compliance", MONTH, ONE).await.unwrap();
    let after = rig.read(ROWS).await;
    assert_eq!(after, rig.read(DIRECT).await);
    let changed: Vec<&String> = after.iter().filter(|row| !expected.contains(row)).collect();
    assert_eq!(changed, ["20 1 1 1 0 0"]);
}

// Property: a request that names an address as long as an event counts for each of the 6,000 relays that gave it and the
// event, at the memory of the smallest installation: the statement holds the address once, not beside each relay. Source
// of truth: the relays that both have.
#[tokio::test]
async fn a_long_address_on_many_relays_fits() {
    let rig = Rig::new().await;
    monthly_rows(&rig).await;
    rig.checkpoint("relay_day", D + 9, "ok").await;
    relays(&rig, 6_000).await;
    let author = hex32(0xa0, 1);
    let long = "repeat('d', 480000)";
    let address = format!("concat('30023:{author}:', {long})");
    let asked = START + HOUR;
    for (kind, n, at, tags) in [
        (30_023, 1, START, format!("[['d', {long}]]")),
        (5, 2, asked, format!("[['a', {address}]]")),
    ] {
        let id = hex32(0xe0, n);
        rig.ch(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, tags, level, ins) \
             SELECT {kind}, unhex('{author}'), {at}, unhex('{id}'), {tags}, 'full', {D}"
        ))
        .await;
        rig.ch(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT {at}, unhex('{id}'), number, 'live', 0, toDateTime64({at} + 60, 3), {D}, {kind} FROM numbers(10, 6000)"
        ))
        .await;
    }
    rig.ch(&format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca) SELECT 'a', {address}, unhex('{author}'), '', {asked}"
    ))
    .await;
    let store = limited(&rig, &memory(STATEMENT)).await;
    let session = Session::open(rig.job()).await.unwrap();
    let table = table("deletion_compliance");
    month(rig.job_on(&store), &session, table, MONTH, ONE)
        .await
        .unwrap();
    let told = "SELECT kind, count(), sum(told) FROM deletion_compliance GROUP BY kind";
    assert_eq!(rig.read(told).await, ["30023 6000 6000"]);
}

/// Runs the month of `deletion_compliance` with this memory for a statement.
async fn compliance_within(rig: &Rig, bytes: u64) {
    rig.checkpoint("relay_day", D + 9, "ok").await;
    let store = limited(rig, &memory(bytes)).await;
    let session = Session::open(rig.job()).await.unwrap();
    let table = table("deletion_compliance");
    month(rig.job_on(&store), &session, table, MONTH, ONE)
        .await
        .unwrap();
}

// Property: beside 150,000 other authors of the month who asked 20 relays each to forget them, the month ends and the note
// of one author is counted, at the memory of the smallest installation: a slice holds the requests of its own authors, so
// one that does not fit is cut until it does. Source of truth: the note written here.
#[tokio::test]
async fn the_requests_of_others_hold_no_slice() {
    let rig = Rig::new().await;
    monthly_rows(&rig).await;
    relays(&rig, 30).await;
    let (author, asked) = (hex32(0xa0, 1), START + DAY);
    let note = Ev::new(1, &author, START, &hex32(0xe0, 1), D);
    let request = Ev::new(5, &author, asked, &hex32(0xe0, 2), D).tag(&["e", &hex32(0xe0, 1)]);
    rig.write(&[
        note.unseen().seen(20, "live", T, D),
        request.unseen().seen(20, "live", ASKED, D),
    ])
    .await;
    rig.ch(&format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES ('e', unhex('{}'), unhex('{author}'), '', {asked})",
        hex32(0xe0, 1)
    ))
    .await;
    let (key, id) = (
        "toFixedString(concat(sipHash128(number), sipHash128(number, 1)), 32)",
        "toFixedString(concat(sipHash128(number, 2), sipHash128(number, 3)), 32)",
    );
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, tags, level, ins) \
             SELECT 62, {key}, {START} + number, {id}, [['relay', 'ALL_RELAYS']], 'full', {D} FROM numbers(150000)"
        ),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT {START} + number, {id}, arrayJoin(range(10, 30)), 'live', 0, toDateTime64({T}, 3), {D}, 62 \
             FROM numbers(150000)"
        ),
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca, last) \
             SELECT 'v', substring({key}, 1, 32), {key}, '', {START} + number, ({START} + number, {id}) FROM numbers(150000)"
        ),
    ] {
        rig.ch(&sql).await;
    }
    compliance_within(&rig, STATEMENT).await;
    assert_eq!(rig.read(ROWS).await, ["20 1 1 0 0 0"]);
}

// Property: 1,000 versions of one address, and 1,000 requests of one second that name it, make one row for each relay that
// gave one of these requests, not one for each version and request: the table grows with what was written, not with the
// product. Source of truth: the four relays written here, and `system.query_log`.
#[tokio::test]
async fn an_address_asked_for_many_times_stands_once() {
    let rig = Rig::new().await;
    monthly_rows(&rig).await;
    relays(&rig, 30).await;
    let (author, asked) = (hex32(0xa0, 1), START + DAY);
    let address = format!("30023:{author}:x");
    for (kind, group, at, tags, seen) in [
        (
            30_023,
            1,
            "+ number".to_owned(),
            "[['d', 'x']]".to_owned(),
            T,
        ),
        (
            5,
            2,
            format!("+ {DAY}"),
            format!("[['a', '{address}']]"),
            ASKED,
        ),
    ] {
        let id = format!("unhex(concat('0{group}', leftPad(hex(number), 62, '0')))");
        rig.ch(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, tags, level, ins) \
             SELECT {kind}, unhex('{author}'), {START} {at}, {id}, {tags}, 'full', {D} FROM numbers(1000)"
        ))
        .await;
        rig.ch(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT {START} {at}, {id}, arrayJoin(range(20, 24)), 'live', 0, toDateTime64({seen}, 3), {D}, {kind} \
             FROM numbers(1000)"
        ))
        .await;
    }
    rig.ch(&format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES ('a', '{address}', unhex('{author}'), '', {asked})"
    ))
    .await;
    compliance_within(&rig, STATEMENT).await;
    assert_eq!(over_memory(&rig, STATEMENT).await, Vec::<String>::new());
    let left = "SELECT name FROM system.tables WHERE database = currentDatabase() \
                AND match(name, '^(deletion_(hits|asked|vanished|checked)|month_(lists|vanished))_')";
    assert_eq!(rig.read(left).await, Vec::<String>::new());
    let told = [20, 21, 22, 23].map(|relay| format!("{relay} 30023 1000 0 0 0"));
    assert_eq!(rig.read(ROWS).await, told);
    let sent = sent(&rig, "deletion_asked", 1).await;
    let filled: Vec<u64> = (sent.iter().filter(|s| s.query.contains("INSERT INTO")))
        .map(|s| s.rows)
        .collect();
    assert_eq!(filled, [4]);
}

// Property: an author of the month who asked 5,000 times to be forgotten, each time on 2,000 relays by name, stops neither
// the month nor the removals of a day: no statement of the month is refused. Source of truth: the note written here, which
// the relay that gave the last request still had, and `system.query_log`.
#[tokio::test]
async fn an_author_with_many_long_requests_stops_nothing() {
    const LIMIT: u64 = 192 << 20;
    let rig = Rig::new().await;
    monthly_rows(&rig).await;
    relays(&rig, 2_000).await;
    let (author, asked) = (hex32(0xa0, 1), START + DAY);
    let note = Ev::new(1, &author, START, &hex32(0xe0, 1), D);
    let last = Ev::new(62, &author, asked + 4_999, &format!("{:064x}", 4_999), D);
    rig.write(&[
        note.unseen().seen(20, "live", T, D).seen(21, "live", T, D),
        last.unseen().seen(20, "live", ASKED, D),
    ])
    .await;
    rig.ch(&format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca, last) \
         WITH (SELECT arrayStringConcat(groupArray(url), ' ') FROM relays) AS every \
         SELECT 'v', unhex('{author}'), unhex('{author}'), concat('wss://x', toString(number), '.example ', every), \
                {asked} + number, ({asked} + number, unhex(leftPad(hex(number), 64, '0'))) \
         FROM numbers(5000) SETTINGS max_block_size = 500"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO transitions (created_at, id, relay, at, ended, state, session, ins) \
         SELECT {START}, unhex('{}'), 21, toDateTime64({ASKED} + 60, 3), toDateTime64({ASKED} + 61, 3), 'gone', 1, {D}",
        hex32(0xe0, 1)
    ))
    .await;
    compliance_within(&rig, LIMIT).await;
    assert_eq!(over_memory(&rig, LIMIT).await, Vec::<String>::new());
    assert_eq!(rig.read(ROWS).await, ["20 1 1 0 0 0"]);
    let causes = format!(
        "SELECT relay, cause FROM gone_causes(a = {START}, b = {START}, i = '{}', j = '{}', d1 = {D}, d2 = {D}) \
         SETTINGS max_memory_usage = {LIMIT}, max_threads = 2",
        "00".repeat(32),
        "ff".repeat(32)
    );
    assert_eq!(rig.read(&causes).await, ["21 deleted"]);
}

// Property: 400,000 requests of one author in one second that name one note do not fit one statement, which is cut between
// their ids: the note is told on the relay that gave the first half of them, and on the one that gave the other. Source of
// truth: the two relays written here, and `system.query_log`.
#[tokio::test]
async fn the_requests_of_one_second_are_cut() {
    const LIMIT: u64 = 64 << 20;
    let rig = Rig::new().await;
    monthly_rows(&rig).await;
    relays(&rig, 30).await;
    // in the month after, so that only the search for them meets so many
    let (author, asked) = (hex32(0xa0, 1), START + 40 * DAY);
    let note = Ev::new(1, &author, START, &hex32(0xe0, 1), D);
    rig.write(&[note.unseen().seen(20, "live", T, D).seen(21, "live", T, D)])
        .await;
    let id = "unhex(leftPad(hex(number), 64, '0'))";
    for sql in [
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES ('e', unhex('{}'), unhex('{author}'), '', {asked})",
            hex32(0xe0, 1)
        ),
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, tags, level, ins) \
             SELECT 5, unhex('{author}'), {asked}, {id}, [['e', '{}']], 'full', {D} FROM numbers(400000)",
            hex32(0xe0, 1)
        ),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT {asked}, {id}, if(number < 200000, 20, 21), 'live', 0, toDateTime64({ASKED}, 3), {D}, 5 \
             FROM numbers(400000)"
        ),
    ] {
        rig.ch(&sql).await;
    }
    compliance_within(&rig, LIMIT).await;
    let sent = sent(&rig, "deletion_asked", 3).await;
    let codes: Vec<i32> = sent.iter().map(|s| s.code).collect();
    assert!(codes.iter().any(|code| *code != 0), "{codes:?}");
    assert!(sent.iter().all(Sent::whole_or_cut), "{codes:?}");
    assert_eq!(rig.read(ROWS).await, ["20 1 1 0 0 0", "21 1 1 0 0 0"]);
}
