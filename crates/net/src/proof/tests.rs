use super::*;

const PAGE: usize = 500;

fn asked(until: u64, held: bool) -> Asked {
    Asked {
        from: 100,
        until,
        limit: PAGE,
        usual: PAGE,
        held,
        above: None,
    }
}

fn gave(events: usize, oldest: Option<u64>) -> Came {
    Came {
        events,
        oldest,
        unnamed: false,
    }
}

// Property: each row, at its edges, and the question that follows. Source of truth: the cases by hand, named by the relay that
// gives them.
#[test]
fn each_row_at_its_edges() {
    let relay = |largest, leaves_out| Seen {
        largest,
        leaves_out,
    };
    let (new, knows, hides) = (
        relay(None, false),
        relay(Some(PAGE), false),
        relay(Some(PAGE), true),
    );
    let (at, day) = (200, 100 + DAY_S);
    let small = Asked {
        limit: 7,
        ..asked(at, false)
    };
    // A relay that states a `max_limit` of 10.
    let ten = Asked {
        limit: 10,
        usual: 10,
        ..asked(at, false)
    };
    let unnamed = Came {
        unnamed: true,
        ..gave(1, Some(150))
    };
    for (case, asked, seen, came, proof, until) in [
        (
            "a set of 999 of 472,154",
            asked(at, true),
            knows,
            unnamed,
            Proof::SetIsCut,
            None,
        ),
        (
            "a small page with nothing",
            small,
            knows,
            gave(0, None),
            Proof::Nothing,
            Some(at),
        ),
        (
            "sets, and no broad question",
            asked(at, true),
            knows,
            gave(0, None),
            Proof::Unclaimed,
            None,
        ),
        (
            "a relay with no event",
            asked(at, false),
            new,
            gave(0, None),
            Proof::Unclaimed,
            None,
        ),
        (
            "20 events of another time",
            asked(at, false),
            knows,
            gave(20, None),
            Proof::Unclaimed,
            None,
        ),
        (
            "10 of 10 too large to read",
            ten,
            knows,
            gave(10, None),
            Proof::Unclaimed,
            None,
        ),
        ("9 of 10", ten, knows, gave(9, None), Proof::All, None),
        (
            "19 events of another time",
            asked(at, false),
            knows,
            gave(19, None),
            Proof::All,
            None,
        ),
        (
            "the end of a window",
            asked(at, false),
            knows,
            gave(0, None),
            Proof::All,
            None,
        ),
        (
            "500 events left out",
            asked(day, false),
            hides,
            gave(0, None),
            Proof::Above(100),
            Some(100),
        ),
        (
            "and less than a day",
            asked(day - 1, false),
            hides,
            gave(0, None),
            Proof::All,
            None,
        ),
        (
            "a page",
            asked(at, true),
            new,
            gave(500, Some(150)),
            Proof::Above(150),
            Some(150),
        ),
        (
            "125 events in each second",
            asked(at, true),
            knows,
            gave(125, Some(at)),
            Proof::Second,
            Some(199),
        ),
        (
            "no larger answer yet",
            asked(at, true),
            relay(Some(125), false),
            gave(125, Some(at)),
            Proof::InDoubt,
            Some(199),
        ),
        (
            "and it leaves events out",
            asked(at, true),
            hides,
            gave(125, Some(at)),
            Proof::InDoubt,
            Some(199),
        ),
        (
            "19 events in one second",
            asked(at, true),
            relay(Some(1), true),
            gave(19, Some(at)),
            Proof::Second,
            Some(199),
        ),
        (
            "20 events in one second",
            asked(at, true),
            relay(Some(1), false),
            gave(20, Some(at)),
            Proof::InDoubt,
            Some(199),
        ),
        (
            "500 and more by a stranger",
            asked(at, true),
            relay(Some(900), false),
            gave(500, Some(at)),
            Proof::InDoubt,
            Some(199),
        ),
        (
            "7 of 7 asked",
            small,
            knows,
            gave(7, Some(at)),
            Proof::InDoubt,
            Some(199),
        ),
        (
            "the first second",
            asked(100, true),
            knows,
            gave(1, Some(100)),
            Proof::Second,
            None,
        ),
    ] {
        let got = proves(&asked, seen, &came);
        assert_eq!(got, proof, "{case}");
        assert_eq!(asked.next(got, &came).map(|a| a.until), until, "{case}");
    }
}

// Property: a relay is seen to leave events out by two answers that differ in number and have more below them; a cut at one
// number, a page that came full and the last answer of a window teach nothing of it. Source of truth: the answers by hand, each
// as its `limit`, its events and its oldest second, from second 1,000 down.
#[test]
fn what_shows_that_a_relay_leaves_events_out() {
    let a = PAGE;
    for (case, answers, leaves_out) in [
        (
            "a cut at 100",
            &[(a, 100, 900), (a, 100, 800), (a, 100, 700)][..],
            false,
        ),
        (
            "246 and 383 with more below",
            &[(a, 246, 900), (a, 383, 800), (a, 300, 700)],
            true,
        ),
        (
            "the larger one first",
            &[(a, 383, 900), (a, 246, 800), (a, 300, 700)],
            true,
        ),
        (
            "the last answer has fewer",
            &[(a, 383, 900), (a, 246, 800), (a, 1, 800)],
            false,
        ),
        (
            "small pages that came full",
            &[(a, 500, 900), (37, 37, 800), (a, 500, 700)],
            false,
        ),
        (
            "a second between them",
            &[(a, 383, 900), (a, 3, 900), (a, 20, 800), (a, 383, 700)],
            true,
        ),
    ] {
        let mut seen = Seen::default();
        let mut next = asked(1_000, false);
        for &(limit, events, oldest) in answers {
            let of = Asked { limit, ..next };
            let came = gave(events, Some(oldest));
            let proof = proves(&of, seen, &came);
            seen.learns(&of, &came);
            next = of.next(proof, &came).unwrap();
        }
        assert_eq!(seen.leaves_out, leaves_out, "{case}");
    }
}

/// The events that stand for one of the model: 2 are `FEW`, and 4 are a page.
const EACH: usize = 10;
/// A second of the model.
const STEP: u64 = DAY_S / 2;

/// A row of a relay: its second of the model, its place in it, whether the relay leaves it out, and its size.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Row {
    at: u64,
    n: usize,
    out: bool,
    size: usize,
}

/// How a relay answers: at most `cut` rows, at most `room` in size after the first, `extra` events of another time; or nothing.
#[derive(Clone, Copy)]
struct Relay {
    cut: usize,
    extra: usize,
    room: usize,
    refuses: bool,
}

const PLAIN: Relay = Relay {
    cut: 4,
    extra: 0,
    room: usize::MAX,
    refuses: false,
};

impl Relay {
    fn page<'a>(&self, rows: &'a [Row], until: u64) -> impl Iterator<Item = &'a Row> {
        let (room, mut size) = (self.room, 0);
        let taken = rows.iter().filter(move |r| r.at * STEP <= until);
        let taken = taken
            .take(if self.refuses { 0 } else { self.cut })
            .enumerate();
        let fits = taken.take_while(move |(i, r)| {
            size += r.size;
            *i == 0 || size <= room
        });
        fits.map(|(_, r)| r).filter(|r| !r.out)
    }
}

/// Reads the model down from its top as a walk does, or as a session does after its set `names`: the longest time, in seconds,
/// from a missed event to the top of the claim that it lies in.
fn missed(relay: Relay, rows: &[Row], names: Option<&[Row]>, mut seen: Seen, seconds: u64) -> u64 {
    let top = seconds * STEP - 1;
    let mut named: Vec<Row> = names.unwrap_or_default().to_vec();
    let least = named.iter().map(|r| r.at * STEP).min();
    let mut next = Some(Asked {
        from: 0,
        until: least.unwrap_or(top),
        limit: 4 * EACH,
        usual: 4 * EACH,
        held: least.is_some(),
        above: None,
    });
    // `(first, last)` of each claim. That of a set stands when the questions after it come to an end.
    let mut claims: Vec<(u64, u64)> = Vec::new();
    let mut set = names.and(least).map(|least| (least + 1, top));
    let mut questions = 0;
    while let Some(asked) = next {
        questions += 1;
        assert!(questions <= 3 * seconds, "no end");
        let shown: Vec<Row> = relay.page(rows, asked.until).copied().collect();
        let came = Came {
            events: (shown.len() + relay.extra) * EACH,
            oldest: shown.iter().map(|r| r.at * STEP).min(),
            unnamed: names.is_some_and(|names| shown.iter().any(|r| !names.contains(r))),
        };
        let proof = proves(&asked, seen, &came);
        seen.learns(&asked, &came);
        named.extend(shown);
        match proof {
            Proof::Above(second) => claims.push((second + 1, asked.until)),
            Proof::All => claims.push((0, asked.until)),
            Proof::Second => claims.push((asked.until, asked.until)),
            Proof::InDoubt => {}
            Proof::Nothing | Proof::Unclaimed => set = None,
            Proof::SetIsCut => return 0,
        }
        next = asked.next(proof, &came);
    }
    claims.extend(set);
    let lost = rows.iter().filter(|r| !r.out && !named.contains(r));
    let lost = lost.map(|r| r.at * STEP);
    let of = |at: u64| claims.iter().find(|(a, b)| (*a..=*b).contains(&at));
    lost.filter_map(|at| Some(of(at)?.1 - at + 1))
        .max()
        .unwrap_or(0)
}

/// Each filling of `seconds` with `kinds`, newest first: `s` an event, `x` one that the relay leaves out, `L` a large one.
fn fillings(kinds: &[&str], seconds: u64) -> Vec<Vec<Row>> {
    let mut all: Vec<Vec<Row>> = vec![Vec::new()];
    for at in (0..seconds).rev() {
        let more = all.iter().flat_map(|rows| {
            kinds.iter().map(move |kind| {
                let of = kind.chars().enumerate().map(|(n, c)| Row {
                    at,
                    n,
                    out: c == 'x',
                    size: if c == 'L' { 3 } else { 1 },
                });
                rows.iter().copied().chain(of).collect()
            })
        });
        all = more.collect();
    }
    all
}

// Property: no claim of a walk or of a set lacks an event that the relay shows, at every small relay: silent cuts of its pages
// and of its sets, in two orders inside a second, events of another time in each answer, and no answer to a broad question. At
// a relay that was seen to leave events out a claim lacks at most a day, and at one that cuts by bytes a second: what is left
// out shows in no answer. And no relay makes the questions many. Source of truth: the rows of the relay.
#[test]
fn no_claim_lacks_an_event() {
    let knows = |leaves_out| Seen {
        largest: Some(if leaves_out { 4 * EACH } else { 1 }),
        leaves_out,
    };
    let cut_at = |rows: &[Row], n: usize| rows.iter().copied().take(n).collect::<Vec<Row>>();
    let sets = |rows: &[Row]| {
        let mut other = rows.to_vec();
        other.sort_by_key(|r| std::cmp::Reverse((r.at, r.n)));
        let cuts = [1, 3, 4, 99].map(|n| Some(cut_at(rows, n)));
        [None, Some(cut_at(&other, 3))]
            .into_iter()
            .chain(cuts)
            .collect::<Vec<_>>()
    };
    let (sss, five, seven) = ("sss", "sssss", "sssssss");
    let mut relays = 0;
    let mut check = |case: &str, relay, rows: &[Row], set: Option<&[Row]>, seen, seconds, most| {
        relays += 1;
        let lacks = missed(relay, rows, set, seen, seconds);
        let is_set = set.map(<[Row]>::len);
        assert!(
            lacks <= most,
            "{case}: {lacks} s, set {is_set:?} of {}",
            rows.len()
        );
    };
    for rows in fillings(&["", "s", "ss", sss, five, seven], 4) {
        for set in sets(&rows) {
            for (cut, extra) in [2, 3, 4]
                .into_iter()
                .flat_map(|c| [0, 1, 2].map(|x| (c, x)))
            {
                let relay = Relay {
                    cut,
                    extra,
                    ..PLAIN
                };
                check("cuts", relay, &rows, set.as_deref(), knows(false), 4, 0);
            }
            let refuses = Relay {
                refuses: true,
                ..PLAIN
            };
            check(
                "refuses",
                refuses,
                &rows,
                set.as_deref(),
                Seen::default(),
                4,
                0,
            );
        }
    }
    for rows in fillings(&["", "s", "ss", "x", "sx", "xxxxs", "xxxxx"], 5) {
        let shown: Vec<Row> = rows.iter().copied().filter(|r| !r.out).collect();
        for set in [None, Some(&shown[..])] {
            check("leaves out", PLAIN, &rows, set, knows(true), 5, DAY_S);
        }
    }
    for rows in fillings(&["", "s", sss, "L", "LL", "sL", "Lsss"], 5) {
        for set in [None, Some(&rows[..]), Some(&rows[..rows.len().min(3)])] {
            let by_bytes = Relay { room: 3, ..PLAIN };
            check("cuts by bytes", by_bytes, &rows, set, knows(false), 5, 1);
        }
    }
    assert_eq!(relays, 6_usize.pow(4) * 6 * 10 + 7_usize.pow(5) * 5);
}
