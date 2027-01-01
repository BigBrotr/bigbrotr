use super::*;
use crate::count;
use crate::save::Month;
use crate::save::list::folder;

const HERE: &str = "0b7b";

fn d(text: &str) -> Date {
    Date::parse_day(text).unwrap()
}

fn events(partition: u32) -> What {
    What::Month(Month {
        table: "events",
        partition,
    })
}

/// The copies `names`, each `<what>/<stamp>`, with what follows a space: `damaged`, `cut`, or nothing for a whole one.
fn shelf(names: &[&str]) -> Shelf {
    let files = names.iter().flat_map(|name| {
        let (copy, is) = name.split_once(' ').unwrap_or((name, ""));
        let files: &[&str] = match is {
            "cut" => &["events-0001.parquet"],
            "damaged" => &["damaged", "events-0001.parquet", "list.json"],
            _ => &["events-0001.parquet", "list.json"],
        };
        let paths: Vec<String> = files.iter().map(|f| format!("{HERE}/{copy}/{f}")).collect();
        paths
    });
    let files: Vec<String> = files.collect();
    Shelf::of(HERE, files.iter().map(String::as_str))
}

fn named(copies: Vec<(What, Stamp)>) -> Vec<String> {
    let name = |(what, at)| folder(HERE, what, at)[HERE.len() + 1..].to_owned();
    copies.into_iter().map(name).collect()
}

/// Its name, the copies at the target, the days on which the record got rows, and what is due.
type Case<'a> = (&'a str, &'a [&'a str], &'a [&'a str], &'a [What]);

// Property: a month is saved when it has no whole copy, or when a day since the begin of its copy has none; else only the
// oldest have their turn, one in 90. Source of truth: each case, by hand.
#[test]
fn a_month_that_would_not_come_back_whole_is_due() {
    let stored = BTreeSet::from([events(202611), events(202612)]);
    let wrote = |days: &[&str]| days.iter().map(|day| d(day)).collect::<BTreeSet<Date>>();
    let (nov, dec) = (events(202611), events(202612));
    let (nov_1, nov_9) = (
        "months/events-202611/2026-12-01T031000Z",
        "months/events-202611/2026-12-09T031000Z",
    );
    let dec_8 = "months/events-202612/2026-12-08T031000Z";
    let day_8 = "days/2026-12-08/2026-12-09T030000Z";
    let cases: [Case<'_>; 10] = [
        ("a new target", &[], &["2026-12-08"], &[nov, dec]),
        ("all is there: the oldest", &[nov_1, dec_8], &[], &[nov]),
        (
            "a day is there",
            &[nov_1, dec_8, day_8],
            &["2026-12-08"],
            &[nov],
        ),
        (
            "a day is lost",
            &[nov_9, dec_8],
            &["2026-12-08"],
            &[dec, nov],
        ),
        (
            "a day is damaged",
            &[nov_9, dec_8, "days/2026-12-08/2026-12-09T030000Z damaged"],
            &["2026-12-08"],
            &[dec, nov],
        ),
        (
            "the day was still going on when it was saved",
            &[nov_9, dec_8, "days/2026-12-08/2026-12-08T140000Z"],
            &["2026-12-08"],
            &[dec, nov],
        ),
        (
            "a damaged copy, and one that was cut",
            &[
                "months/events-202611/2026-12-01T031000Z damaged",
                "months/events-202612/2026-12-08T031000Z cut",
            ],
            &[],
            &[nov, dec],
        ),
        (
            "a count that was joined with others is none to save",
            &[nov_1, dec_8, "counts/17/2026-11-01T031000Z"],
            &[],
            &[nov],
        ),
        (
            "the night has made its share",
            &[nov_1, "months/events-202612/2026-12-10T031000Z"],
            &[],
            &[],
        ),
        (
            "the record has a month no more: its copy has its turn too",
            &["months/events-202001/2026-11-01T031000Z", nov_9, dec_8],
            &[],
            &[events(202001)],
        ),
    ];
    for (case, names, days, expected) in cases {
        assert_eq!(
            due(&shelf(names), &stored, &wrote(days), d("2026-12-10")),
            expected,
            "{case}"
        );
    }
}

// Property: what a newer whole copy replaces goes; a state after 30 nights; a day once every month was saved after it, and
// none while a month has no whole copy; a copy without a list after a day. Source of truth: each case, by hand.
#[test]
fn what_nobody_needs_goes() {
    let now = Stamp::parse("2026-12-10T031500Z").unwrap();
    let stored = BTreeSet::from([events(202611), events(202612), What::Count(18)]);
    let old = "months/events-202611/2026-12-01T031000Z";
    let new = "months/events-202611/2026-12-09T031000Z";
    let dec = "months/events-202612/2026-12-08T031000Z";
    let days = [
        "days/2026-12-07/2026-12-08T030000Z",
        "days/2026-12-08/2026-12-09T030000Z",
    ];
    let cases: [(&str, Vec<&str>, Vec<&str>); 7] = [
        ("a newer month", vec![old, new, dec], vec![old]),
        (
            "a newer one that is damaged or cut replaces nothing",
            vec![
                old,
                "months/events-202611/2026-12-09T031000Z damaged",
                "months/events-202611/2026-12-10T031000Z cut",
                dec,
            ],
            vec![],
        ),
        ("days", vec![new, dec, days[0], days[1]], vec![days[0]]),
        (
            "days, and a month with no copy",
            vec![new, days[0], days[1]],
            vec![],
        ),
        (
            "states",
            vec![
                "state/2026-11-09T031000Z",
                "state/2026-11-10T031000Z",
                "state/2026-12-10T031000Z",
            ],
            vec!["state/2026-11-09T031000Z"],
        ),
        (
            "a count that was joined with others",
            vec![
                "counts/17/2026-12-09T031000Z",
                "counts/18/2026-12-09T031000Z",
            ],
            vec!["counts/17/2026-12-09T031000Z"],
        ),
        (
            "a cut copy of two days ago, and one of now",
            vec![
                "state/2026-12-08T031000Z cut",
                "state/2026-12-10T031000Z cut",
            ],
            vec!["state/2026-12-08T031000Z"],
        ),
    ];
    for (case, names, expected) in cases {
        assert_eq!(
            named(goes(&shelf(&names), &stored, now, Some(30))),
            expected,
            "{case}"
        );
    }
    // The clock was a year ahead for a night: its copies save nothing, and go once one of the right time is there.
    let later = "months/events-202611/2027-12-09T031000Z";
    let wrong = ["state/2027-12-09T031500Z", later, dec, days[0], days[1]];
    let here = shelf(&wrong).seen_at(now);
    assert_eq!(goes(&here, &stored, now, Some(30)), []);
    let all = BTreeSet::from([events(202611), events(202612)]);
    assert_eq!(
        due(&here, &all, &BTreeSet::new(), now.day),
        [events(202611), events(202612)],
        "the one with no copy, and the share of the night"
    );
    let here = shelf(&[later, new, dec]).seen_at(now);
    assert_eq!(named(goes(&here, &stored, now, Some(30))), [later]);
    // A backup by hand does not know how many nights stay.
    let states = shelf(&["state/2026-11-09T031000Z", "state/2026-12-10T031000Z"]);
    assert_eq!(goes(&states, &stored, now, None), []);
}

/// A random number below `n`, the next one of `seed` (xorshift).
fn random(seed: &mut u64, n: u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed % n
}

/// A row: its month, the day when it was written, and its number.
type Row = (u32, Date, u64);

// Property: whatever night the machine dies, with copies that failed, were cut or got damaged on the way, every row up to the
// last day comes back, but for those of the days that `lost` names, and no row of a later day; and the days at the target are
// never more than the nights that the months need. Source of truth: a plain model of the record and of the target, which
// keeps the rows of each copy.
#[test]
fn what_was_saved_comes_back() {
    let (mut restores, mut losses) = (0, 0);
    for round in 1..=1_000_u64 {
        let seed = &mut round.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let start = d("2026-11-20");
        let mut record: BTreeSet<Row> = BTreeSet::new();
        let mut tray: BTreeMap<Date, BTreeSet<Row>> = BTreeMap::new();
        let mut target: BTreeMap<(What, Stamp), (Copy, BTreeSet<Row>)> = BTreeMap::new();
        let (mut number, mut all_days) = (0, BTreeSet::new());
        // How often a write at the target fails, in 16.
        let faults = random(seed, 6);
        let nights = 2 + random(seed, 30);
        // `from` of the list of each state.
        let mut from: BTreeMap<Stamp, Date> = BTreeMap::new();
        for night in 0..nights {
            let today = Date::from_days(start.days() + i64::try_from(night).unwrap());
            let at = |second: u32| {
                Stamp::of_unix(u32::try_from(today.days()).unwrap() * 86_400 + 11_000 + second)
            };
            // The night first: the days that are over, what goes, the state, the months.
            let seen = |target: &BTreeMap<(What, Stamp), (Copy, BTreeSet<Row>)>| {
                let files = target.iter().flat_map(|((what, at), (copy, _))| {
                    let folder = folder(HERE, *what, *at);
                    let names: &[&str] = match copy {
                        Copy::Whole => &["list.json"],
                        Copy::Damaged => &["list.json", "damaged"],
                        Copy::Cut | Copy::Ahead => &["events-0001.parquet"],
                    };
                    names
                        .iter()
                        .map(move |n| format!("{folder}/{n}"))
                        .collect::<Vec<_>>()
                });
                let files: Vec<String> = files.collect();
                Shelf::of(HERE, files.iter().map(String::as_str))
            };
            let write =
                |target: &mut BTreeMap<_, _>, what, at, rows: BTreeSet<Row>, seed: &mut u64| {
                    let fails = random(seed, 16) < faults;
                    let copy = if fails { Copy::Cut } else { Copy::Whole };
                    target.insert((what, at), (copy, rows));
                    !fails
                };
            for day in tray
                .keys()
                .copied()
                .filter(|day| *day < today)
                .collect::<Vec<_>>()
            {
                if write(&mut target, What::Day(day), at(0), tray[&day].clone(), seed) {
                    tray.remove(&day);
                }
            }
            let stored: BTreeSet<What> = record.iter().map(|(m, ..)| events(*m)).collect();
            let before = seen(&target);
            for copy in goes(&before, &stored, at(1), Some(30)) {
                assert!(target.remove(&copy).is_some());
            }
            let first = before.whole(What::State).map(|at| from[&at]);
            let first = needed(&before, &stored).or(first);
            from.insert(at(1), first.unwrap_or(start));
            write(&mut target, What::State, at(1), BTreeSet::new(), seed);
            let open = |day: &Date| *day < today && !tray.contains_key(day);
            let wrote = all_days.iter().copied().filter(open).collect();
            for month in due(&seen(&target), &stored, &wrote, today) {
                let mine = |(m, day, _): &&Row| events(*m) == month && *day < today;
                let rows = record.iter().filter(mine).copied().collect();
                write(&mut target, month, at(2), rows, seed);
                // For its room, the older copy of the month goes at once.
                let goes = goes(&seen(&target), &stored, at(3), Some(30)).into_iter();
                for copy in goes.filter(|(what, _)| *what == month) {
                    target.remove(&copy);
                }
            }
            // A file gets damaged, and `backup check` finds it.
            if random(seed, 64) < faults {
                let copies: Vec<_> = target.keys().copied().collect();
                if let Some(copy) =
                    copies.get(usize::try_from(random(seed, 1 + count(copies.len()))).unwrap())
                    && copy.0 != What::State
                    && target[copy].0 == Copy::Whole
                {
                    let (is, rows) = target.get_mut(copy).unwrap();
                    *is = Copy::Damaged;
                    rows.retain(|_| random(seed, 2) == 0);
                }
            }
            // The day: some have no row at all.
            for _ in 0..random(seed, 4) {
                number += 1;
                let row = (
                    202_609 + u32::try_from(random(seed, 4)).unwrap(),
                    today,
                    number,
                );
                record.insert(row);
                tray.entry(today).or_default().insert(row);
                all_days.insert(today);
            }
            // The disk of the engine is full: the tray gives a day up.
            if random(seed, 200) < faults {
                tray.pop_first();
            }

            // The machine dies.
            let shelf = seen(&target);
            let Some(state) = super::night(&shelf, None) else {
                continue;
            };
            let needs = needs(&shelf, state, from[&state], &BTreeMap::new());
            let mut back: BTreeSet<Row> = BTreeSet::new();
            let mut damaged = BTreeSet::new();
            for copy in &needs.load {
                let (is, rows) = &target[copy];
                if *is == Copy::Damaged {
                    damaged.insert(copy.0);
                }
                back.extend(rows.iter().filter(|(_, day, _)| *day <= needs.last));
            }
            assert!(back.iter().all(|row| record.contains(row)), "round {round}");
            let lost = needs.lost(&all_days);
            for row in &record {
                let (m, day, _) = row;
                let is_told =
                    *day > needs.last || lost.contains(day) || damaged.contains(&events(*m));
                assert!(
                    back.contains(row) || is_told,
                    "round {round}, {today}: {row:?}, {needs:?}"
                );
            }
            restores += 1;
            losses += u64::from(!lost.is_empty());
        }
    }
    assert!(
        restores > 10_000 && losses > 100,
        "{restores} restores, {losses} with a loss"
    );
}

// Property: an older good copy comes back in the place of a damaged one, and a damaged one where there is none; a month that
// the night had and nobody has now is gone; a damaged last day is told as lost, and no later row takes its place. Source of
// truth: each case, by hand.
#[test]
fn a_damaged_copy_is_never_taken_for_a_good_one() {
    let (nov, dec) = ("months/events-202611", "months/events-202612");
    let here = shelf(&[
        "state/2026-12-09T031000Z",
        "months/events-202611/2026-12-01T031000Z",
        "months/events-202611/2026-12-08T031000Z damaged",
        "months/events-202612/2026-12-08T031000Z damaged",
        "days/2026-12-08/2026-12-09T030000Z damaged",
    ]);
    let state = night(&here, None).unwrap();
    let needs = needs(&here, state, d("2026-12-01"), &BTreeMap::new());
    let taken = [
        format!("{nov}/2026-12-01T031000Z"),
        format!("{dec}/2026-12-08T031000Z"),
    ];
    assert_eq!(named(needs.load.clone()), taken);
    assert_eq!(needs.last, d("2026-12-08"));
    let wrote = BTreeSet::from([d("2026-12-08")]);
    assert_eq!(needs.lost(&wrote), [d("2026-12-08")]);

    let had = ["events-202610", "events-202611", "events-202612"].map(|m| format!("months/{m}"));
    assert_eq!(gone(&here, &had, &BTreeMap::new()), [events(202610)]);
    let loaded = BTreeMap::from([(events(202610), state)]);
    assert_eq!(gone(&here, &had, &loaded), []);
}

// Property: a restore that goes on after a kill loads what is not loaded yet, in the same order, also when the other machine
// has replaced a copy meanwhile; `--to` takes the newest night up to that day and no later row. Source of truth: each case,
// by hand.
#[test]
fn a_restore_goes_on_where_it_stood() {
    let names = [
        "state/2026-12-08T031000Z",
        "state/2026-12-09T031000Z",
        "state/2026-12-10T031000Z cut",
        "months/events-202611/2026-12-07T031000Z",
        "months/events-202612/2026-12-09T031000Z",
        "days/2026-12-06/2026-12-07T030000Z",
        "days/2026-12-07/2026-12-08T030000Z",
        "days/2026-12-08/2026-12-09T030000Z",
    ];
    let here = shelf(&names);
    let newest = night(&here, None).unwrap();
    assert_eq!(newest.to_string(), "2026-12-09T031000Z");
    let from = d("2026-12-06");
    let all = needs(&here, newest, from, &BTreeMap::new());
    assert_eq!(all.last, d("2026-12-08"));
    let order = &names[3..];
    assert_eq!(named(all.load.clone()), order);
    assert!(
        all.lost(&BTreeSet::from([d("2026-12-05"), d("2026-12-08")]))
            .is_empty()
    );

    // The day that went on: as it was before the state, and not as it was later.
    for (at, comes_back) in [("030959Z", true), ("031000Z", false), ("031001Z", false)] {
        let open = format!("days/2026-12-09/2026-12-09T{at}");
        let needs = needs(&shelf(&[names[1], &open]), newest, from, &BTreeMap::new());
        assert_eq!(!needs.load.is_empty(), comes_back, "{at}");
    }

    let loaded: BTreeMap<What, Stamp> = all.load[..3].iter().copied().collect();
    let rest = needs(&here, newest, from, &loaded);
    assert_eq!(named(rest.load), order[3..]);
    // The other machine saved November anew and took the days before that away: what was loaded of it lacks one.
    let changed = shelf(&[
        names[1],
        "months/events-202611/2026-12-09T040000Z",
        names[7],
    ]);
    let rest = needs(&changed, newest, from, &loaded);
    assert_eq!(named(rest.load.clone()), order[4..]);
    assert_eq!(
        rest.lost(&BTreeSet::from([d("2026-12-07")])),
        [d("2026-12-07")]
    );

    let earlier = night(&here, Some(d("2026-12-08"))).unwrap();
    assert_eq!(earlier.day, d("2026-12-08"));
    let earlier = needs(&here, earlier, from, &BTreeMap::new());
    assert_eq!(earlier.last, d("2026-12-07"));
    assert_eq!(night(&here, Some(d("2026-12-07"))), None);
}

// Property: an event is held when its month was saved after its day, or its day has a whole copy; of the day that is not over
// what its copy has. All that was stored before a time is held when no day before it lacks a copy that a restore needs. Source
// of truth: each case, by hand.
#[test]
fn what_the_copies_hold_is_counted() {
    let (nov_9, dec_8) = (
        "months/events-202611/2026-12-09T031000Z",
        "months/events-202612/2026-12-08T031000Z",
    );
    let (nov_7, day_8) = (
        "months/events-202611/2026-12-07T031000Z",
        "days/2026-12-08/2026-12-09T030000Z",
    );
    let day_8_damaged = format!("{day_8} damaged");
    let noon = ("days/2026-12-09/2026-12-09T120000Z", 5);
    // Of these events 100 came into November on 1 December, 10 on the 8th and 1 today; into December 20 and 2.
    let stored = [
        (202611, d("2026-12-01"), 100),
        (202611, d("2026-12-08"), 10),
        (202611, d("2026-12-09"), 1),
        (202612, d("2026-12-08"), 20),
        (202612, d("2026-12-09"), 2),
    ];
    let wrote = BTreeSet::from(["2026-12-01", "2026-12-08", "2026-12-09"].map(d));
    let all = BTreeSet::from([events(202611), events(202612)]);
    let midnight = "2026-12-09T000000Z";
    for (case, copies, open, want) in [
        ("none", &[][..], None, (0, "2026-12-01T000000Z")),
        (
            "the day is there",
            &[nov_7, dec_8, day_8],
            None,
            (130, midnight),
        ),
        (
            "and some of today",
            &[nov_7, dec_8, day_8, noon.0],
            Some(2),
            (132, "2026-12-09T120000Z"),
        ),
        (
            "more came twice today than is stored",
            &[nov_7, dec_8, day_8, noon.0],
            Some(noon.1),
            (133, "2026-12-09T120000Z"),
        ),
        (
            "the day is lost",
            &[nov_7, dec_8],
            None,
            (100, "2026-12-08T000000Z"),
        ),
        (
            "the day is damaged, and one month was saved since",
            &[nov_9, dec_8, &day_8_damaged],
            None,
            (110, "2026-12-08T000000Z"),
        ),
        (
            "a month has no copy of its own",
            &[nov_9, day_8],
            None,
            (130, "2026-12-01T000000Z"),
        ),
    ] {
        let here = shelf(copies);
        let today = d("2026-12-09");
        let open = open.map(|n| (here.whole(What::Day(today)).unwrap(), n));
        let (n, to) = held(&here, &all, &stored, &wrote, today, open);
        assert_eq!((n, to.to_string().as_str()), want, "{case}");
    }
}
