//! `cited_day`: the events that the most different authors referred to on an insert day.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_jobs::stats::run::{Limits, Session};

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
}

impl Direct {
    /// The rows of the table, with `places` events for each kind of reference and for all of them: `ins`, `ref`, `target`,
    /// `authors` and the five counts.
    fn rows(&self, places: usize) -> Vec<String> {
        let mut rows = Vec::new();
        let days: BTreeSet<i32> = self.refs.keys().map(|(ins, _)| *ins).collect();
        for day in days {
            let mut counted: Vec<(&str, [usize; 6])> = Vec::new();
            for ((_, target), refs) in self.refs.iter().filter(|((ins, _), _)| *ins == day) {
                let own = self.authors.get(target);
                let others = refs.iter().filter(|(_, by)| Some(by) != own);
                let of = |r: usize| others.clone().filter(|x| x.0 == r).count();
                let every: BTreeSet<&String> = others.clone().map(|(_, by)| by).collect();
                counted.push((target, [every.len(), of(0), of(1), of(2), of(3), of(4)]));
            }
            for (place, name) in ["any"].into_iter().chain(REFS).enumerate() {
                let mut of: Vec<_> = counted.iter().filter(|(_, n)| n[place] > 0).collect();
                of.sort_by_key(|(target, n)| (usize::MAX - n[place], *target));
                rows.extend(of.iter().take(places).map(|(target, n)| {
                    let [_, a, b, c, d, e] = n;
                    format!("{day} {name} {target} {} {a} {b} {c} {d} {e}", n[place])
                }));
            }
        }
        rows
    }
}

const ROWS: &str = "SELECT ins, ref, lower(hex(target)), authors, replies, quotes, reactions, reposts, zaps \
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
// known, nowhere. The slices of a day add up, and a rebuild gives the same rows. Source of truth: the
// references that this test wrote, counted here.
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
        format!("{D} any {quiet} 2 2 0 0 0 0"),
        format!("{D} any {loud} 1 1 0 0 0 0"),
    ];
    assert_eq!(rig.read(&of_all).await, want);
}

// Property: an event has one place, also when its author and a key that begins with the same 4 bytes refer to it: the
// two together take one author from its counts, and the event after it keeps its place. Source of truth: the references
// written here, `first` with the own one, the one of the like key and three more, `second` with two.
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
    let limits = Limits {
        most_cited: 2,
        ..200.into()
    };
    let ran = rig.run_k(D, limits).await;
    assert!(ran.failed.is_empty(), "{:?}", ran.failed);
    let of_all = ROWS.replace("FINAL", "FINAL WHERE ref = 'any'");
    let want = [
        format!("{D} any {first} 4 4 0 0 0 0"),
        format!("{D} any {second} 2 2 0 0 0 0"),
    ];
    assert_eq!(rig.read(&of_all).await, want);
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
