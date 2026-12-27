//! `author_volume_month` (docs/spec/statistics.md#author-volume-month): the monthly table that is counted from the
//! events of each author. Its clock is the last insert day that `kind_day` holds.

use bigbrotr_jobs::Error;
use bigbrotr_jobs::stats::monthly::{self, Run, Table};
use bigbrotr_jobs::stats::run::Session;
use bigbrotr_store::governor::{Bulk, Turns};

use crate::rig::{self, D, DAY, Ev, ONE, Rig, T, hex32};
use crate::run::{Sent, limited, memory, sent};

/// The first second of 2026-10 and of 2026-11.
const OCTOBER: u64 = 20_727 * DAY;
const NOVEMBER: u64 = 20_758 * DAY;

const ROWS: &str = "SELECT month, toString(scope) AS s, kind, label, b, authors, events, in_no_other, top \
                    FROM author_volume_month ORDER BY month, s, kind, label, b";

/// The definition over `events`: each event stands once in each of its four groups, and each group once in the row of
/// all its authors and once in the row of its bucket.
const DIRECT: &str = "\
WITH ev AS (
  SELECT toStartOfMonth(toDate(toDateTime(created_at))) AS month, pubkey, kind FROM events FINAL
  WHERE kind NOT IN (445, 1059) AND created_at BETWEEN 1577836800 AND 2208988799),
groups AS (
  SELECT ev.month AS month, ev.pubkey AS pubkey, g.1 AS scope, g.2 AS kind, g.3 AS label, count() AS n
  FROM ev LEFT JOIN kinds AS k ON k.kind = ev.kind
  ARRAY JOIN [('all', 0, ''), ('kind', ev.kind, ''), ('nip', 0, toString(k.nip)),
              ('family', 0, if(k.family = '', 'other', toString(k.family)))] AS g
  GROUP BY ALL),
whole AS (SELECT month, pubkey, count() AS total FROM ev GROUP BY month, pubkey)
SELECT month, scope, kind, label, b, count(), sum(n), countIf(n = total),
       if(b = 0, arraySlice(arrayReverseSort(groupArray(n)), 1, 1000), [])
FROM groups INNER JOIN whole USING (month, pubkey)
ARRAY JOIN [0, length(trimLeft(bin(n), '0'))] AS b
GROUP BY month, scope, kind, label, b ORDER BY month, scope, kind, label, b";

fn volume() -> Table {
    crate::overlap::table("author_volume_month")
}

async fn rig() -> Rig {
    let rig = Rig::new().await;
    rig.checkpoint(volume().name, D, "ok").await;
    rig
}

async fn session(rig: &Rig) -> Session {
    Session::open(rig.job()).await.unwrap()
}

/// The months that are due once `kind_day` holds the insert day `day`.
async fn due(rig: &Rig, day: i32) -> Vec<u32> {
    rig.checkpoint("kind_day", day, "ok").await;
    let due = monthly::due(rig.job(), &session(rig).await, volume()).await;
    due.unwrap()
}

/// Runs `month` once `kind_day` holds the insert day `day`, in ranges of at most `k` events.
async fn run_k(rig: &Rig, month: u32, day: i32, k: u64) {
    rig.checkpoint("kind_day", day, "ok").await;
    let run = rig::month(rig.job(), &session(rig).await, volume(), month, k).await;
    assert_eq!(run.unwrap(), Some(Run::Done { as_of: day }));
}

async fn run(rig: &Rig, month: u32, day: i32) {
    run_k(rig, month, day, ONE).await;
}

/// Adds `n` events of `kind` on the day `day` of `created_at` to `kind_day`, new on the insert day `ins`.
async fn counted(rig: &Rig, day: &str, kind: u16, ins: i32, n: u64) {
    rig.ch(&format!(
        "INSERT INTO kind_day VALUES ('{day}', {kind}, {ins}, {n}, 0, 0)"
    ))
    .await;
}

/// `kind_day` of every event that `events` holds.
async fn count_all(rig: &Rig) {
    rig.ch(
        "INSERT INTO kind_day SELECT toDate(toDateTime(least(created_at, 4294967295))) AS day, kind, ins, count(), 0, 0 \
         FROM events FINAL GROUP BY day, kind, ins",
    )
    .await;
}

fn note(kind: u16, author: u8, at: u64, n: u64) -> Ev {
    Ev::new(kind, &hex32(author, 1), at, &hex32(author, n), D)
}

/// The columns `authors`, `events` and `in_no_other` of one group of 2026-11.
async fn group(rig: &Rig, scope: &str, kind: u16, label: &str) -> Vec<String> {
    let row = format!(
        "SELECT b, authors, events, in_no_other FROM author_volume_month \
         WHERE month = '2026-11-01' AND scope = '{scope}' AND kind = {kind} AND label = '{label}' ORDER BY b"
    );
    rig.read(&row).await
}

// Property: every row of a month is the count of its definition, in the four scopes, for a month in one range and in many:
// authors with one event and with many, with kinds of one family and of two, with a kind that the registry lacks; an event
// stored twice counts once and a gift wrap not at all. The first and the last second of the months are in them; the events
// at 0, of 2019, of 2040 and at the last second that a relay can send are in no row, and the times of those are no month
// that is due. A month with no event has no row. Source of truth: the direct query over `events`, and the months written
// here.
#[tokio::test]
async fn author_volume_month_equals_direct() {
    const FIRST: u64 = 1_577_836_800;
    const LAST: u64 = 2_208_988_799;
    let rig = rig().await;
    rig.ch("SYSTEM STOP MERGES events").await;
    let mut events = vec![
        note(1, 9, 0, 1),
        note(1, 9, 1_560_000_000, 2),
        note(1, 9, FIRST - 1, 3),
        note(1, 9, LAST + 1, 4),
        note(1, 9, u64::MAX, 5),
        note(1, 9, FIRST, 6),
        note(1, 9, LAST, 7),
        note(1, 8, NOVEMBER - 1, 1),
        note(1, 8, NOVEMBER, 2),
        note(1, 8, 20_788 * DAY - 1, 3),
        note(1059, 7, NOVEMBER, 1),
        note(1059, 8, NOVEMBER, 4),
        note(445, 7, NOVEMBER + 1, 2),
        note(445, 8, NOVEMBER + 1, 5),
        note(40_404, 6, NOVEMBER + 5, 1),
    ];
    // Authors 1 to 5 with 1, 3, 9, 27 and 81 events of 2026-11, over five kinds.
    for author in 1..=5_u8 {
        for n in 0..3_u64.pow(u32::from(author) - 1) {
            let kind = [1, 1_111, 7, 6, 16][usize::try_from(n % 5).unwrap()];
            events.push(note(kind, author, NOVEMBER + n * 3_600, 100 + n).unseen());
        }
    }
    rig.write(&events).await;
    rig.write(&events[7..]).await;
    rig.run(D).await;

    assert_eq!(due(&rig, D).await, [202_001, 202_610, 202_611]);
    for month in [202_001, 202_610, 202_611, 203_912, 202_609] {
        run(&rig, month, D).await;
    }
    let direct = rig.read(DIRECT).await;
    assert_eq!(rig.read(ROWS).await, direct);
    let months = "SELECT DISTINCT month, as_of FROM author_volume_month ORDER BY month";
    let expected = ["2020-01-01", "2026-10-01", "2026-11-01", "2039-12-01"];
    assert_eq!(rig.read(months).await, expected.map(|m| format!("{m} {D}")));
    let all = group(&rig, "all", 0, "").await;
    let hand = [
        "0 7 124 7",
        "1 2 2 2",
        "2 2 5 2",
        "4 1 9 1",
        "5 1 27 1",
        "7 1 81 1",
    ];
    assert_eq!(all, hand);

    let before = sent(&rig, "author_month_work", 5).await.len();
    run_k(&rig, 202_611, D, 40).await;
    assert_eq!(rig.read(ROWS).await, direct);
    let ranges = sent(&rig, "author_month_work", before + 4).await;
    assert!(ranges.len() >= before + 4, "{ranges:?}");
    let left = "SELECT count() FROM author_month_work";
    assert_eq!(
        rig.read(left).await,
        ["0"],
        "the working table is new at the end"
    );
}

// Property: an author with events of two kinds of one family is one author of the family and one of all, `in_no_other` of
// the family and of all, and of neither kind; an author with one event is in the bucket 1 and in no other group; a key
// with gift wraps only is in no row. Source of truth: the rows counted by hand, in the order b, authors, events,
// in_no_other.
#[tokio::test]
async fn one_author_per_group() {
    let rig = rig().await;
    rig.write(&[
        note(1, 1, NOVEMBER, 1),
        note(1, 1, NOVEMBER + 1, 2),
        note(1_111, 1, NOVEMBER + 2, 3),
        note(7, 2, NOVEMBER, 1),
        note(1059, 3, NOVEMBER, 1),
        note(445, 4, NOVEMBER, 1),
    ])
    .await;
    count_all(&rig).await;
    run(&rig, 202_611, D).await;
    let of = async |scope, kind, label| group(&rig, scope, kind, label).await;
    assert_eq!(of("family", 0, "note").await, ["0 1 3 1", "2 1 3 1"]);
    assert_eq!(of("all", 0, "").await, ["0 2 4 2", "1 1 1 1", "2 1 3 1"]);
    assert_eq!(of("kind", 1, "").await, ["0 1 2 0", "2 1 2 0"]);
    assert_eq!(of("kind", 1_111, "").await, ["0 1 1 0", "1 1 1 0"]);
    assert_eq!(of("nip", 0, "10").await, ["0 1 2 0", "2 1 2 0"]);
    assert_eq!(of("family", 0, "reaction").await, ["0 1 1 1", "1 1 1 1"]);
    let wraps = "SELECT count() FROM author_volume_month WHERE kind IN (445, 1059) OR label IN ('message', '59', 'EE')";
    assert_eq!(rig.read(wraps).await, ["0"]);
}

// Property: with 1,001 authors `top` holds the 1,000 largest counts, the largest first, and `authors` and `events` count
// all of them; only the row of all authors has it. Source of truth: the authors written here: one with 1 event, and 200
// with each number from 2 to 6.
#[tokio::test]
async fn top_holds_the_largest() {
    let rig = rig().await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins) \
         SELECT 1, toFixedString(unhex(leftPad(hex(author), 64, '0')), 32), {NOVEMBER} + n, \
                toFixedString(unhex(hex(sipHash128(author, n))), 32), 1, 'full', {D} \
         FROM (SELECT number AS author, arrayJoin(range(if(author = 500, 1, 2 + (author - (author > 500)) % 5))) AS n \
               FROM numbers(1001))"
    ))
    .await;
    count_all(&rig).await;
    run(&rig, 202_611, D).await;
    let top = "SELECT scope, authors, events, top = arrayFlatten(arrayMap(n -> arrayWithConstant(200, n), [6, 5, 4, 3, 2])), \
                      length(top) FROM author_volume_month WHERE b = 0 ORDER BY scope";
    let rows = ["all", "family", "nip", "kind"].map(|scope| format!("{scope} 1001 4001 1 1000"));
    assert_eq!(rig.read(top).await, rows);
    let others = "SELECT max(length(top)) FROM author_volume_month WHERE b > 0";
    assert_eq!(rig.read(others).await, ["0"]);
}

// Property: with no sighting stored, as with provenance `off`, a month whose last run is 30 days old and that got 1% more
// events is due, and not with 0.9% more, nor after 29 days, nor for gift wraps; a second run replaces the month, with no row
// of the first left, and leaves the other month as it is. Source of truth: docs/spec/statistics.md#author-volume-rerun
// and the events written here.
#[tokio::test]
async fn reruns_on_events() {
    let rig = rig().await;
    rig.write(&[
        note(7, 1, NOVEMBER, 1).unseen(),
        note(1, 2, OCTOBER, 1).unseen(),
    ])
    .await;
    counted(&rig, "2026-11-30", 7, D, 1_000).await;
    counted(&rig, "2026-10-01", 1, D, 1_000).await;
    assert_eq!(due(&rig, D).await, [202_610, 202_611]);
    run(&rig, 202_610, D).await;
    run(&rig, 202_611, D).await;
    let kinds = "SELECT month, kind, as_of FROM author_volume_month WHERE scope = 'kind' AND b = 0 ORDER BY month";
    let october = format!("2026-10-01 1 {D}");
    let first = [october.clone(), format!("2026-11-01 7 {D}")];
    assert_eq!(rig.read(kinds).await, first);

    counted(&rig, "2026-11-01", 1, D + 1, 9).await;
    counted(&rig, "2026-11-01", 1059, D + 1, 500).await;
    assert_eq!(due(&rig, D + 30).await, Vec::<u32>::new(), "0.9%");
    counted(&rig, "2026-11-02", 1, D + 2, 1).await;
    assert_eq!(due(&rig, D + 29).await, Vec::<u32>::new(), "29 days");
    assert_eq!(due(&rig, D + 30).await, [202_611]);

    rig.ch("DELETE FROM events WHERE kind = 7").await;
    let mut late = note(1, 3, NOVEMBER, 1).unseen();
    late.ins = D + 2;
    rig.write(&[late]).await;
    run(&rig, 202_611, D + 30).await;
    let second = [october, format!("2026-11-01 1 {}", D + 30)];
    assert_eq!(rig.read(kinds).await, second);
    assert_eq!(rig.read(ROWS).await, rig.read(DIRECT).await);
    assert_eq!(due(&rig, D + 30).await, Vec::<u32>::new());
}

// Property: when a release moves a kind to another family, or gives a name to a kind that had none, the months with
// events of that kind are due at once, and their rows show the new family after the run; a month without one is not, nor
// is a month whose first event of the kind came after its last run. Source of truth: the rows of `kinds` that the test
// writes.
#[tokio::test]
async fn moved_kind_reruns() {
    let rig = rig().await;
    let september = OCTOBER - 5 * DAY;
    rig.write(&[
        note(7, 1, NOVEMBER, 1),
        note(1, 1, OCTOBER, 2),
        note(40_404, 1, september, 3),
    ])
    .await;
    count_all(&rig).await;
    let months = [202_609, 202_610, 202_611];
    assert_eq!(due(&rig, D).await, months);
    for month in months {
        run(&rig, month, D).await;
    }
    assert_eq!(due(&rig, D + 1).await, Vec::<u32>::new());
    counted(&rig, "2026-10-01", 7, D + 1, 1).await;

    // In the place of the table, as `migrate` does it.
    for sql in [
        "CREATE TABLE kinds_next AS kinds",
        "INSERT INTO kinds_next SELECT kind, name, nip, if(kind = 7, 'note', family), marks FROM kinds",
        "EXCHANGE TABLES kinds_next AND kinds",
    ] {
        rig.ch(sql).await;
    }
    assert_eq!(due(&rig, D + 1).await, [202_611]);
    run(&rig, 202_611, D + 1).await;
    let family = "SELECT label FROM author_volume_month WHERE month = '2026-11-01' AND scope = 'family' AND b = 0";
    assert_eq!(rig.read(family).await, ["note"]);
    assert_eq!(due(&rig, D + 1).await, Vec::<u32>::new());

    rig.ch("INSERT INTO kinds VALUES (40404, 'a new one', 'Z9', 'other', [])")
        .await;
    assert_eq!(due(&rig, D + 1).await, [202_609], "a new NIP");
    run(&rig, 202_609, D + 1).await;
    assert_eq!(rig.read(ROWS).await, rig.read(DIRECT).await);
}

// Property: a month whose first step does not fit one statement gives the rows of the month in one range: each statement
// that fails is cut in two ranges of kinds, and one kind in ranges of authors, which do not overlap and leave none out.
// Source of truth: the month in one range, the events written here, and `system.query_log`.
#[tokio::test]
async fn cut_ranges_equal_one() {
    const EVENTS: u64 = 600_000;
    let rig = rig().await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins) \
         SELECT if(number % 20 = 0, 1, 7), toFixedString(unhex(hex(sipHash128(number % 250000))), 32), \
                {NOVEMBER} + number, toFixedString(unhex(hex(sipHash128(number, 1))), 32), 1, 'full', {D} \
         FROM numbers({EVENTS})"
    ))
    .await;
    count_all(&rig).await;
    run(&rig, 202_611, D).await;
    let one = rig.read(ROWS).await;
    assert_eq!(one, rig.read(DIRECT).await);

    // Between the 42 MB of kind 7 as one range and the 26 MB of its halves.
    let store = limited(&rig, &memory(33_000_000)).await;
    let ran = rig::month(
        rig.job_on(&store),
        &session(&rig).await,
        volume(),
        202_611,
        ONE,
    )
    .await;
    assert_eq!(ran.unwrap(), Some(Run::Done { as_of: D }));
    assert_eq!(rig.read(ROWS).await, one);
    let sent = sent(&rig, "author_month_work", 5).await;
    assert_eq!((sent[0].code, sent[1].code), (0, 241));
    assert!(sent.iter().all(Sent::whole_or_cut), "{sent:?}");
    let done: Vec<Part> = sent[1..]
        .iter()
        .filter(|s| s.code == 0)
        .map(|s| part(&s.query))
        .collect();
    assert_eq!((done[0].0.0, done[done.len() - 1].0.1), (0, u16::MAX));
    let mut by_author = 0;
    for pair in done.windows(2) {
        let ((kinds, authors), (next, after)) = (&pair[0], &pair[1]);
        if kinds == next {
            assert!(authors.1 < after.0, "{pair:?}");
            by_author += 1;
        } else {
            assert_eq!(kinds.1 + 1, next.0, "{pair:?}");
            assert_eq!(
                (authors.1.as_str(), after.0.as_str()),
                (&*"ff".repeat(32), &*"00".repeat(32))
            );
        }
    }
    assert!(by_author > 0, "no cut by author: {done:?}");
    let rows: u64 = sent[1..]
        .iter()
        .filter(|s| s.code == 0)
        .map(|s| s.rows)
        .sum();
    assert_eq!(rows, sent[0].rows);
}

/// The kinds and the authors, in hex, of a statement of step 1.
type Part = ((u16, u16), (String, String));

fn part(query: &str) -> Part {
    let after = |mark: &str, end: char| -> String {
        let (_, text) = query
            .split_once(mark)
            .unwrap_or_else(|| panic!("{mark}: {query}"));
        text.split(end).next().unwrap().to_lowercase()
    };
    let kind = |mark| after(mark, ',').parse().unwrap();
    let author = |mark| after(mark, '\'');
    (
        (kind("kind >= _CAST("), kind("kind <= _CAST(")),
        (author("pubkey >= unhex('"), author("pubkey <= unhex('")),
    )
}

// Property: a run that fails leaves the rows of the month and its last run, and the table `failed`; the next one puts it
// right, whatever the first left in the working table. A run of maintain that ends at the history guard fails nothing. A
// run while another one holds the table changes nothing. A month that `keep` removed from the events keeps its rows, and
// a month whose sightings alone were removed runs. The role of `collect` cannot run it. Source of truth: the rows
// written here.
#[tokio::test]
async fn a_failed_or_held_run_changes_no_row() {
    let rig = rig().await;
    rig.write(&[note(1, 1, NOVEMBER, 1), note(1, 1, OCTOBER, 2)])
        .await;
    count_all(&rig).await;
    run(&rig, 202_611, D).await;
    let first = rig.read(ROWS).await;
    rig.write(&[note(7, 2, NOVEMBER, 1)]).await;

    let mine = session(&rig).await;
    let other = session(&rig).await;
    assert!(other.try_lock("rebuild:author_volume_month").await.unwrap());
    let held = rig::month(rig.job(), &mine, volume(), 202_611, ONE).await;
    assert_eq!(held.unwrap(), None);
    other.unlock("rebuild:author_volume_month").await.unwrap();
    let state = "SELECT state FROM derived_state FINAL WHERE tbl = 'author_volume_month'";
    let before = rig.read(state).await;
    let turns = Turns::default();
    let guarded = rig::month(rig.in_turns(&turns), &mine, volume(), 202_611, ONE);
    let guarded = rig.beside(Bulk::Days, Box::pin(guarded)).await;
    assert!(matches!(guarded, Err(Error::HistoryGuard)), "{guarded:?}");
    assert_eq!(rig.read(state).await, before);
    let collect = rig.db.store_as("collect").await;
    let refused = rig::month(rig.job_on(&collect), &mine, volume(), 202_611, ONE).await;
    assert!(refused.unwrap_err().to_string().contains("privileges"));

    // It fails in the second step, with the working table full.
    rig.ch("ALTER TABLE author_volume_month ADD CONSTRAINT held CHECK kind != 7")
        .await;
    let failed = rig::month(rig.job(), &mine, volume(), 202_611, ONE).await;
    assert!(failed.unwrap_err().to_string().contains("held"));
    assert_eq!(rig.read(state).await, ["failed"]);
    assert_eq!(rig.read(ROWS).await, first);
    assert_eq!(
        rig.read("SELECT count() > 0 FROM author_month_work").await,
        ["1"]
    );
    rig.ch("ALTER TABLE author_volume_month DROP CONSTRAINT held")
        .await;
    run(&rig, 202_611, D).await;
    assert_eq!(rig.read(state).await, ["ok"]);
    let second = rig.read(ROWS).await;
    assert_eq!(
        second,
        rig.read(
            &DIRECT
                .replace("2208988799", &(T - 1).to_string())
                .replace("1577836800", &NOVEMBER.to_string())
        )
        .await
    );

    rig.ch(
        "INSERT INTO prune_log VALUES (77, now64(3), 'keep', '[202611]', ['events', 'sightings'], 'done', 3, 1, now64(3)), \
         (78, now64(3), 'provenance', '[202610]', ['sightings'], 'done', 3, 1, now64(3))",
    )
    .await;
    rig.ch("DELETE FROM events WHERE kind = 7").await;
    let kept = rig::month(rig.job(), &mine, volume(), 202_611, ONE).await;
    assert_eq!(kept.unwrap(), Some(Run::Kept { prune: 77 }));
    assert_eq!(rig.read(ROWS).await, second);
    run(&rig, 202_610, D).await;
    let months = "SELECT DISTINCT month FROM author_volume_month ORDER BY month";
    assert_eq!(rig.read(months).await, ["2026-10-01", "2026-11-01"]);
}
