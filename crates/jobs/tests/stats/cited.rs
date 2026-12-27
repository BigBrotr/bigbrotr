//! `cited_day`: the events that the most different authors referred to on an insert day.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_jobs::stats::run::{Limits, Session};
use bigbrotr_store::testkit::ranking::{Ranked, Ranking};

use crate::rig::{D, DAY, Ev, Numbers, ONE, Rig, T, after, hex32};

/// The kinds of a reference, in the order of the columns.
const REFS: [&str; 5] = ["reply", "quote", "reaction", "repost", "zap"];
const REPLY: usize = 0;
const QUOTE: usize = 1;
const REACTION: usize = 2;
const REPOST: usize = 3;

/// An event that refers to `target` as `reference`. Only the tag of the target counts: `other` is the root of the thread,
/// a mention, or the first of two e tags of a reaction.
fn referring(numbers: &mut Numbers, reference: usize, target: &str, other: &str) -> Ev {
    let ev = |kind: u16| Ev::new(kind, "", T, "", D);
    match (reference, numbers.below(4)) {
        (REPLY, 0) => ev(1)
            .tag(&["e", other, "", "root"])
            .tag(&["e", target, "", "reply"])
            .tag(&["e", other, "", "mention"]),
        (REPLY, 1) => ev(1).tag(&["e", other]).tag(&["e", target]),
        (REPLY, 2) => ev(1)
            .tag(&["e", target, "", "root"])
            .tag(&["e", other, "", "mention"]),
        (REPLY, _) => ev(1111).tag(&["E", other]).tag(&["e", target, "", other]),
        (QUOTE, 0) => ev(1111).tag(&["q", target]),
        (QUOTE, _) => ev(1)
            .tag(&["e", other, "", "mention"])
            .tag(&["q", "30023:address"])
            .tag(&["q", target]),
        (REACTION, _) => ev(7).tag(&["e", other]).tag(&["e", target]).text("+"),
        (REPOST, 0) => ev(16).tag(&["e", target]).tag(&["k", "30023"]),
        (REPOST, _) => ev(6).tag(&["e", target]),
        (_, _) => ev(9735).tag(&["p", other]).tag(&["e", target]),
    }
}

/// What the test knows of the references that it wrote: (insert day, target) to the pairs (reference, author).
#[derive(Default)]
struct Direct {
    /// The authors of the events that the record holds.
    authors: BTreeMap<String, String>,
    refs: BTreeMap<(i32, String), BTreeSet<(usize, String)>>,
    /// The keys above the floor of the ranking, and its run.
    ranked: (BTreeSet<String>, u32),
}

impl Direct {
    /// The rows of the table, with `places` events for each kind of reference and for all of them: `ins`, `ref`, `target`,
    /// `authors`, `ranked`, the five counts and `run`.
    fn rows(&self, places: usize) -> Vec<String> {
        let mut rows = Vec::new();
        let days: BTreeSet<i32> = self.refs.keys().map(|(ins, _)| *ins).collect();
        for day in days {
            let mut counted: Vec<(&str, [usize; 6], [usize; 6])> = Vec::new();
            for ((_, target), refs) in self.refs.iter().filter(|((ins, _), _)| *ins == day) {
                let own = self.authors.get(target);
                let others = refs.iter().filter(|(_, by)| Some(by) != own);
                let count = |is: &dyn Fn(&String) -> bool| {
                    let of = |r: usize| others.clone().filter(|x| x.0 == r && is(&x.1)).count();
                    let every = others.clone().map(|(_, by)| by).filter(|by| is(by));
                    let every: BTreeSet<&String> = every.collect();
                    [every.len(), of(0), of(1), of(2), of(3), of(4)]
                };
                let ranked = count(&|by| self.ranked.0.contains(by));
                counted.push((target, count(&|_| true), ranked));
            }
            for (place, name) in ["any"].into_iter().chain(REFS).enumerate() {
                let mut of: Vec<_> = counted.iter().filter(|(_, n, _)| n[place] > 0).collect();
                of.sort_by_key(|(target, n, _)| (usize::MAX - n[place], *target));
                rows.extend(of.iter().take(places).map(|(target, n, ranked)| {
                    let [_, a, b, c, d, e] = n;
                    let (authors, ranked, run) = (n[place], ranked[place], self.ranked.1);
                    format!("{day} {name} {target} {authors} {ranked} {a} {b} {c} {d} {e} {run}")
                }));
            }
        }
        rows
    }
}

const ROWS: &str = "SELECT ins, ref, lower(hex(target)), authors, ranked, replies, quotes, reactions, reposts, zaps, run \
                    FROM cited_day FINAL ORDER BY ins, ref, authors DESC, target";

/// The locator rows of the events, as the write chain writes them.
const LOCATE: &str = "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events";

// Property: a day has, for each kind of reference and for all of them, the events that the most different authors
// referred to, equal numbers by id, up to the bound: the parent of a reply by its marker, else its last e tag, each
// quote of an event, the last e tag of a reaction, that of a repost and of a zap receipt. An author counts once for an
// event, a day and a kind of reference, also with 1,000 replies and with the same reaction again, and never for an own
// event; an own event of a restricted kind counts as one that the record does not hold, which has its place, as one that
// its author deleted has; a reference dated long
// ago counts on the day that it came, one that came twice on the first of them, and one at `meta`, whose tags are not
// known, nowhere. Of the authors, those above the floor of the newest converged run have a count of their own. The slices
// of a day add up, and a rebuild gives the same rows. Source of truth: the references and the runs that this test wrote,
// counted here.
#[tokio::test]
async fn equals_direct_count() {
    let rig = Rig::new().await;
    let numbers = &mut Numbers(2685);
    // The fourth byte of these keys is zero: `id_index` names an author by 4 bytes.
    let authors: Vec<String> = (1..=12).map(|n| hex32(n, u64::from(n))).collect();
    let mut direct = Direct::default();
    let mut events = Vec::new();
    let targets: Vec<String> = (0..25).map(|_| numbers.id()).collect();
    for (n, target) in targets.iter().enumerate() {
        let author = &authors[n % authors.len()];
        // The record has never seen the last five, and says nothing of one of a restricted kind.
        if n < 20 {
            let kind = if n % 5 == 4 { 4 } else { 1 };
            events.push(Ev::new(kind, author, T, target, D));
            if kind == 1 {
                direct.authors.insert(target.clone(), author.clone());
            }
        }
        if n < 3 {
            let deletion = Ev::new(5, author, T + 9, &numbers.id(), D);
            events.push(deletion.tag(&["e", target]));
        }
    }
    let mut add = |numbers: &mut Numbers, reference: usize, target: &str, by: &str, ins: i32| {
        let other = numbers.id();
        let ev = referring(numbers, reference, target, &other);
        // Some are dated long before the day that they come.
        let at = T - numbers.below(3) * 100 * DAY + numbers.below(1_000);
        let ev = Ev {
            tags: ev.tags,
            text: ev.text,
            ..Ev::new(ev.kind, by, at, &numbers.id(), ins)
        };
        let refs = direct.refs.entry((ins, target.to_owned())).or_default();
        refs.insert((reference, by.to_owned()));
        events.push(ev);
    };
    for _ in 0..700 {
        // The first ones are named more often, so the edge of the bound has equal numbers and different ones.
        let target = &targets[usize::try_from(numbers.below(25).min(numbers.below(25))).unwrap()];
        let by = &authors[usize::try_from(numbers.below(12)).unwrap()];
        let reference = usize::try_from(numbers.below(5)).unwrap();
        let ins = D + i32::try_from(numbers.below(3)).unwrap();
        add(numbers, reference, target, by, ins);
    }
    for _ in 0..1_000 {
        add(numbers, REPLY, &targets[24], &authors[0], D);
    }
    let again = Ev {
        ins: D + 2,
        ..events.last().unwrap().clone()
    };
    events.push(again);
    let unknown = Ev::new(1, &authors[1], T, &numbers.id(), D).tag(&["e", &targets[23]]);
    events.push(unknown.level("meta"));
    rig.write(&events).await;
    rig.ch(LOCATE).await;
    // Half of the authors are above the floor of run 8, one is below it, and the others are not in its graph; run 7 is
    // older, run 9 did not converge, and run 10 has lost its keys, as a run of a restored installation.
    let run = |run: u32, above: &[String], converged: bool| {
        let key = |(key, score): (&String, f64)| Ranked {
            pubkey: hex::decode(key).unwrap().try_into().unwrap(),
            score,
            rank: 50,
        };
        let above = above.iter().map(|k| (k, 0.2));
        let keys = above.chain([(&authors[6], 0.1)]).map(key).collect();
        let ranking = Ranking::of(run, keys, Vec::new());
        Ranking {
            converged,
            ..ranking
        }
    };
    run(7, &authors[7..], true).write(&rig.db).await;
    run(8, &authors[..6], true).write(&rig.db).await;
    run(9, &authors[7..], false).write(&rig.db).await;
    run(10, &authors[7..], true).write(&rig.db).await;
    rig.ch("ALTER TABLE rank DROP PARTITION 10").await;
    direct.ranked = (authors[..6].iter().cloned().collect(), 8);

    let limits = |k: u64, most_cited: u64| Limits {
        most_cited,
        ..k.into()
    };
    let few = direct.rows(7);
    assert!(few.len() > 100, "{}", few.len());
    let ran = rig.run_k(D + 2, limits(200, 7)).await;
    assert!(ran.failed.is_empty(), "{:?}", ran.failed);
    assert_eq!(rig.read(ROWS).await, few, "the day job");
    for (limits, want) in [
        (limits(ONE, 7), few),
        (limits(200, 1_000), direct.rows(1_000)),
    ] {
        let tables = ["cited_day"];
        let ran = rebuild::run(rig.job(), &tables, Removed::Keep, after(D + 2), limits).await;
        assert!(ran.unwrap().unwrap().failed.is_empty());
        assert_eq!(rig.read(ROWS).await, want, "a rebuild, {limits:?}");
    }
}

// Property: 10,000 replies of one key are one author, so an event with the replies of two keys stands above theirs.
// Source of truth: the replies written here.
#[tokio::test]
async fn one_key_cannot_lead() {
    let rig = Rig::new().await;
    let numbers = &mut Numbers(1);
    let [loud, quiet] = [numbers.id(), numbers.id()];
    let mut events = Vec::new();
    for _ in 0..10_000 {
        events.push(Ev::new(1, &hex32(1, 1), T, &numbers.id(), D).tag(&["e", &loud]));
    }
    for n in [2, 3] {
        events.push(Ev::new(1, &hex32(n, 1), T, &numbers.id(), D).tag(&["e", &quiet]));
    }
    rig.write(&events).await;
    rig.run(D).await;
    let of_all = ROWS.replace("FINAL", "FINAL WHERE ref = 'any'");
    let want = [
        format!("{D} any {quiet} 2 0 2 0 0 0 0 0"),
        format!("{D} any {loud} 1 0 1 0 0 0 0 0"),
    ];
    assert_eq!(rig.read(&of_all).await, want);
}

// Property: a note with 5,000 quotes of other events gives a row to its parent and to the first 100 of them, and no more.
// Source of truth: the tags written here.
#[tokio::test]
async fn an_event_quotes_a_hundred() {
    let rig = Rig::new().await;
    let numbers = &mut Numbers(2);
    let parent = numbers.id();
    let quoted: Vec<String> = (0..5_000).map(|_| numbers.id()).collect();
    let note = Ev::new(1, &hex32(1, 1), T, &numbers.id(), D);
    let note = quoted.iter().fold(note, |ev, id| ev.tag(&["q", id]));
    rig.write(&[note.tag(&["e", &parent])]).await;
    rig.run(D).await;
    let of_all = "SELECT lower(hex(target)) FROM cited_day FINAL WHERE ref = 'any' ORDER BY target";
    let mut want = quoted[..100].to_vec();
    want.push(parent);
    want.sort_unstable();
    assert_eq!(rig.read(of_all).await, want);
}

// Property: an event has one place, also when its author and a key that begins with the same 4 bytes refer to it: the
// two together take one author from its counts, and the event after it keeps its place. Source of truth: the references
// written here, `first` with the own one, the one of the like key and three more, `second` with two. The ranking has the
// own key, the like one and one more: the first two count in `ranked` as little as in the count that it is a part of.
#[tokio::test]
async fn one_place_for_an_event() {
    let rig = Rig::new().await;
    let numbers = &mut Numbers(2696);
    let [first, second, third] = [numbers.id(), numbers.id(), numbers.id()];
    let own = hex32(1, 1);
    let like = format!("{}{}", &own[..8], &hex32(2, 2)[..56]);
    let mut events = vec![Ev::new(1, &own, T, &first, D)];
    let cites: [(&str, &[&str]); 3] = [
        (
            &first,
            &[&own, &like, &hex32(3, 3), &hex32(4, 4), &hex32(5, 5)],
        ),
        (&second, &[&hex32(3, 3), &hex32(4, 4)]),
        (&third, &[&hex32(3, 3)]),
    ];
    for (target, keys) in cites {
        for key in keys {
            events.push(Ev::new(1, key, T, &numbers.id(), D).tag(&["e", target]));
        }
    }
    rig.write(&events).await;
    rig.ch(LOCATE).await;
    let above = [&own, &like, &hex32(4, 4)].map(|key| Ranked {
        pubkey: hex::decode(key).unwrap().try_into().unwrap(),
        score: 0.32,
        rank: 50,
    });
    let below = Ranked {
        pubkey: [9; 32],
        score: 0.04,
        rank: 0,
    };
    let keys = above.into_iter().chain([below]).collect();
    Ranking::of(3, keys, Vec::new()).write(&rig.db).await;
    let limits = Limits {
        most_cited: 2,
        ..200.into()
    };
    let ran = rig.run_k(D, limits).await;
    assert!(ran.failed.is_empty(), "{:?}", ran.failed);
    let of_all = ROWS.replace("FINAL", "FINAL WHERE ref = 'any'");
    let want = [
        format!("{D} any {first} 4 1 4 0 0 0 0 3"),
        format!("{D} any {second} 2 1 2 0 0 0 0 3"),
    ];
    assert_eq!(rig.read(&of_all).await, want);
}

// Property: a day keeps the run that counted it when a newer one ends, and the next day has the newer one; a run whose row
// is not written yet, with keys in `rank` already, counts nowhere; a rebuild counts every day with the newest run, and with
// no keys left, as after a restore, no day has one. Source of truth: the replies and the runs written here.
#[tokio::test]
async fn a_day_names_its_run() {
    let rig = Rig::new().await;
    let target = hex32(0xf0, 1);
    let keys = [1, 2, 3].map(|n| hex32(n, u64::from(n)));
    let mut events = Vec::new();
    for (day, by) in [(D, &keys[..]), (D + 1, &keys[..2])] {
        for (key, n) in by.iter().zip(1..) {
            let id = hex32(0xe0, u64::try_from(day).unwrap() * 10 + n);
            events.push(Ev::new(1, key, T, &id, day).tag(&["e", &target]));
        }
    }
    let ranking = |run: u32, above: &[String]| {
        let key = |key: &String| hex::decode(key).unwrap().try_into().unwrap();
        let above = above.iter().map(|k| (key(k), 0.9));
        let keys = above.chain([([9; 32], 0.1)]).map(|(pubkey, score)| Ranked {
            pubkey,
            score,
            rank: 50,
        });
        Ranking::of(run, keys.collect(), Vec::new())
    };
    ranking(1, &keys[..1]).write(&rig.db).await;
    ranking(3, &keys).write(&rig.db).await;
    rig.ch("DELETE FROM rank_runs WHERE run = 3").await;
    rig.write(&events[..3]).await;
    rig.run(D).await;
    let rows =
        "SELECT ins, authors, ranked, run FROM cited_day FINAL WHERE ref = 'any' ORDER BY ins";
    let of = |day: i32, numbers: &str| format!("{day} {numbers}");
    assert_eq!(rig.read(rows).await, [of(D, "3 1 1")]);
    ranking(2, &keys[1..]).write(&rig.db).await;
    rig.write(&events[3..]).await;
    rig.run(D + 1).await;
    assert_eq!(rig.read(rows).await, [of(D, "3 1 1"), of(D + 1, "2 1 2")]);
    for (gone, want) in [("", ["3 2 2", "2 1 2"]), ("1 2 3", ["3 0 0", "2 0 0"])] {
        for run in gone.split_whitespace() {
            rig.ch(&format!("ALTER TABLE rank DROP PARTITION {run}"))
                .await;
        }
        let ran = rebuild::run(rig.job(), &["cited_day"], Removed::Keep, after(D + 1), ONE).await;
        assert!(ran.unwrap().unwrap().failed.is_empty());
        assert_eq!(rig.read(rows).await, [of(D, want[0]), of(D + 1, want[1])]);
    }
}

// Property: a run whose first pass left a table out brings the next day in a second pass, and its counts are those of a
// run for each day. Source of truth: the two references written here.
#[tokio::test]
async fn two_passes_of_one_run() {
    let rig = Rig::new().await;
    let other = Session::open(rig.job()).await.unwrap();
    assert!(other.try_lock("day:kind_day").await.unwrap());
    let target = hex32(0xf0, 1);
    let mut events = Vec::new();
    for (n, day) in [(1, D), (2, D + 1)] {
        rig.epoch(day, 1).await;
        events.push(Ev::new(1, &hex32(1, n), T, &hex32(0xe0, n), day).tag(&["e", &target]));
    }
    rig.write(&events).await;
    let limits = Limits {
        pass: 1,
        ..ONE.into()
    };
    let report = rig.run_k(D + 1, limits).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(
        report
            .days
            .iter()
            .filter(|done| done.pass.is_some())
            .count(),
        2
    );
    let rows = "SELECT ins, ref, authors FROM cited_day FINAL ORDER BY ins, ref";
    let of = |day: i32| [format!("{day} any 1"), format!("{day} reply 1")];
    assert_eq!(rig.read(rows).await, [of(D), of(D + 1)].concat());
}
