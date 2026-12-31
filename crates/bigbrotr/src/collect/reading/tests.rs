use std::collections::{BTreeMap, HashSet};

use bigbrotr_core::{Access, EventId, Kind, KindRuns, Method, Window};
use bigbrotr_store::presence::{Copy, Place};
use bigbrotr_store::writer::PresenceChange;

use super::{Asked, How, IDS, Next, Past, Read, Step, bottom};

const NOTE: Kind = Kind(1);
const PROFILE: Kind = Kind(0);
/// Relays give it only to those who take part.
const PRIVATE: Kind = Kind(4);
const START: i64 = 1_000_000;
const NOW: i64 = START + 500;

fn place(second: u64, n: u64) -> Place {
    let mut id = [0; 32];
    // The order of the ids is not that of `n`.
    id[..8].copy_from_slice(&n.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_be_bytes());
    (second, EventId(id))
}

fn copy((created_at, id): Place, kind: Kind) -> Copy {
    Copy {
        created_at,
        id,
        kind,
        seq: 0,
        noticed_ms: START - 1,
        access: Access::Anon,
        is_only_announced: false,
    }
}

fn asked(t_to: u64) -> Asked {
    Asked {
        window: Window { t_from: 0, t_to },
        kinds: KindRuns::all(),
        access: Access::Anon,
        started_ms: START,
    }
}

/// What the record has of the relay.
#[derive(Clone, Default)]
struct Record {
    copies: BTreeMap<Place, Copy>,
    rows: usize,
}

impl Record {
    fn of(copies: impl IntoIterator<Item = Copy>) -> Record {
        let copies = copies.into_iter().map(|k| ((k.created_at, k.id), k));
        Record {
            copies: copies.collect(),
            rows: 0,
        }
    }

    fn write(&mut self, c: &PresenceChange, access: Access) {
        self.rows += 1;
        let row = Copy {
            created_at: c.created_at,
            id: c.id,
            kind: c.kind,
            seq: c.seq,
            noticed_ms: c.noticed_ms,
            access,
            is_only_announced: c.method == Method::Neg,
        };
        let last = self.copies.entry((c.created_at, c.id)).or_insert(row);
        assert!(c.seq <= last.seq + 1, "{c:?} after {last:?}");
        if c.seq > last.seq {
            *last = row;
        } else if c.seq == last.seq {
            last.noticed_ms = last.noticed_ms.min(row.noticed_ms);
            last.is_only_announced &= row.is_only_announced;
            if access == Access::Anon {
                last.access = access;
            }
        }
    }

    /// The answer to `read` from at most `most` copies, and whether it is cut.
    fn answer(&self, read: &Read, most: usize) -> (Vec<Copy>, bool) {
        match read {
            Read::Under(below, from) => {
                let all = self.copies.range(bottom(*from)..*below).rev();
                let copies: Vec<Copy> = all.map(|(_, k)| *k).take(most).collect();
                let is_cut = copies.len() == most;
                (copies, is_cut)
            }
            Read::These(places) => {
                let copies = places.iter().filter_map(|p| self.copies.get(p));
                (copies.copied().collect(), false)
            }
        }
    }
}

/// Writes what `step` says and answers what it reads, until it asks the relay or has nothing left to do. Returns the ids to
/// ask, and how far down all is judged.
fn settles(
    past: &mut Past,
    mut step: Step,
    record: &mut Record,
    most: usize,
) -> (Vec<EventId>, u64) {
    let access = past.asked().access;
    let mut judged = u64::MAX;
    loop {
        for c in &step.there {
            assert_eq!(c.seq % 2, 0);
            record.write(c, access);
        }
        if let Some((from, gone)) = &step.judged {
            assert!(*from <= judged);
            judged = *from;
            for c in gone {
                assert!(c.created_at >= *from && c.seq % 2 == 1);
                record.write(c, access);
            }
        }
        match step.next {
            Next::Done => return (Vec::new(), judged),
            Next::Ask(ids) => {
                assert!(!ids.is_empty() && ids.len() <= IDS);
                return (ids, judged);
            }
            Next::Read(read) => {
                let (known, is_cut) = record.answer(&read, most);
                step = past.known(&known, is_cut, NOW);
            }
        }
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let x = self.0 ^ (self.0 >> 33);
        (x.wrapping_mul(0xff51_afd7_ed55_8ccd) >> 11) % n
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }

    fn of<T: std::marker::Copy>(&mut self, these: &[T]) -> T {
        these[usize::try_from(self.below(u64::try_from(these.len()).unwrap())).unwrap()]
    }
}

/// An event that somebody has.
#[derive(Clone, Copy, Debug)]
struct Made {
    place: Place,
    kind: Kind,
    /// The relay has it, shows it in its answers, and announces it.
    is_there: bool,
    is_shown: bool,
    is_announced: bool,
    /// Its body is stored.
    is_stored: bool,
    known: Option<Copy>,
}

const SECONDS: u64 = 12;

fn made(r: &mut Rng) -> Vec<Made> {
    let events = r.below(40);
    (0..events)
        .map(|n| {
            let place = place(r.below(SECONDS), n);
            let kind = r.of(&[NOTE, NOTE, PROFILE, PRIVATE]);
            let is_there = !r.one_in(3);
            let known = (!r.one_in(3)).then(|| Copy {
                seq: u16::try_from(r.below(4)).unwrap(),
                noticed_ms: START + r.of(&[-1, -1, -1, 0]),
                access: r.of(&[Access::Anon, Access::Anon, Access::Auth]),
                is_only_announced: r.one_in(4),
                ..copy(place, kind)
            });
            Made {
                place,
                kind,
                is_there,
                is_shown: !r.one_in(5),
                is_announced: !r.one_in(6),
                is_stored: known.is_some() || r.one_in(2),
                known,
            }
        })
        .collect()
}

/// Made relays against a plain model. When a reading ends, whole or broken off, the record says of each event under these
/// rules what is true, with one row for each change and none for what it said already:
/// - what came, or was announced, is there;
/// - what did not come, and does not come when it is asked by its id, vanished: only where all was judged, and only if the
///   reading would have shown it, so not in a second with more copies than a piece has room for;
/// - of all else the record says what it said before.
#[test]
fn the_record_says_what_the_reading_saw() {
    let mut vanished = 0;
    let mut kept = 0;
    for seed in 0..60_000 {
        let mut r = Rng(seed);
        let events = made(&mut r);
        let by_lists = r.one_in(2);
        let asked = Asked {
            kinds: r
                .of(&[&[NOTE, PROFILE, PRIVATE][..], &[NOTE]])
                .iter()
                .copied()
                .collect(),
            access: if by_lists {
                Access::Anon
            } else {
                r.of(&[Access::Anon, Access::Auth])
            },
            window: Window {
                t_from: r.below(4),
                t_to: SECONDS - r.below(3),
            },
            ..asked(0)
        };
        let (window, access) = (asked.window, asked.access);
        let is_asked = |e: &Made| window.contains(e.place.0) && asked.kinds.contains(e.kind);
        let named = r
            .one_in(3)
            .then(|| window.t_from + r.below(window.t_to - window.t_from));
        let most = r.of(&[1, 2, 5, 1_000]);
        let mut record = Record::of(events.iter().filter_map(|e| e.known));
        let before = record.clone();
        let mut past = Past::new(asked.clone());
        let mut came: BTreeMap<Place, Method> = BTreeMap::new();
        let mut judged = window.t_to;
        let serves = |past: &mut Past, record: &mut Record, e: &Made| {
            let how = if e.is_stored { How::Served } else { How::New };
            past.came(e.place, e.kind, how, NOW);
            if how == How::New {
                let row = PresenceChange {
                    created_at: e.place.0,
                    id: e.place.1,
                    kind: e.kind,
                    seq: 0,
                    method: Method::Req,
                    noticed_ms: NOW,
                };
                record.write(&row, access);
                record.rows -= 1;
            }
        };
        let mut from = window.t_to;
        let is_broken = 'read: loop {
            let stretch = Window {
                t_from: from.saturating_sub(1 + r.below(6)).max(window.t_from),
                t_to: from,
            };
            let here = events
                .iter()
                .filter(|e| is_asked(e) && stretch.contains(e.place.0));
            let here: Vec<&Made> = here.collect();
            if by_lists {
                let listed = |e: &&&Made| e.is_there && e.is_announced;
                let is_known = |e: &Made| {
                    e.known
                        .is_some_and(|k| k.is_there() && k.noticed_ms < START)
                };
                let gone = here.iter().filter(|e| is_known(e) && !listed(e));
                let need = here.iter().filter(listed).filter(|e| !is_known(e));
                let (stored, lacks): (Vec<&&Made>, Vec<&&Made>) = need.partition(|e| e.is_stored);
                past.announced(
                    stretch,
                    gone.map(|e| e.place.1).collect(),
                    lacks.iter().map(|e| e.place.1).collect(),
                    NOW,
                );
                for e in stored {
                    past.came(e.place, e.kind, How::Announced, NOW);
                }
                came.extend(
                    here.iter()
                        .filter(listed)
                        .filter(|e| is_known(e) || e.is_stored)
                        .map(|e| (e.place, Method::Neg)),
                );
                for e in lacks.iter().filter(|e| e.is_shown) {
                    serves(&mut past, &mut record, e);
                    came.insert(e.place, Method::Req);
                }
            } else {
                for e in here.iter().filter(|e| e.is_there && e.is_shown) {
                    serves(&mut past, &mut record, e);
                    came.insert(e.place, Method::Req);
                }
            }
            if let Some(second) = named.filter(|s| stretch.contains(*s)) {
                past.is_unread(second);
            }
            if r.one_in(12) {
                break true;
            }
            from = stretch.t_from;
            let mut given = None;
            loop {
                let step = past.judge(from, given.as_ref(), NOW);
                let (ids, down) = settles(&mut past, step, &mut record, most);
                judged = judged.min(down);
                if ids.is_empty() {
                    break;
                }
                if r.one_in(12) {
                    break 'read true;
                }
                let gives = |e: &&Made| e.is_there && ids.contains(&e.place.1);
                let of: Vec<&Made> = events.iter().filter(gives).collect();
                for e in &of {
                    serves(&mut past, &mut record, e);
                    came.insert(e.place, Method::Req);
                }
                given = Some(of.iter().map(|e| e.place.1).collect::<HashSet<_>>());
            }
            assert_eq!(judged, from, "{seed}");
            if from == window.t_from {
                break false;
            }
        };
        let step = past.ends();
        let (ids, _) = settles(&mut past, step, &mut record, most);
        let found = past.found();
        for second in &found.unread {
            let copies = record.copies.range(bottom(*second)..bottom(second + 1));
            assert!(named == Some(*second) || copies.count() >= most, "{seed}");
        }
        assert!(ids.is_empty() && past.came.is_empty() && past.lists.is_empty());

        let mut rows = 0;
        for e in &events {
            let now = record.copies.get(&e.place);
            let was = before.copies.get(&e.place);
            let case = format!("{seed} {e:?} {now:?} {by_lists} {window:?} from {judged}");
            let Some(k) = was else {
                assert_eq!(now.is_some(), came.contains_key(&e.place), "{case}");
                rows += usize::from(now.is_some() && e.is_stored);
                continue;
            };
            let now = now.unwrap();
            let shows = (access == Access::Auth || k.access == Access::Anon)
                && (by_lists || !k.is_only_announced)
                && k.noticed_ms < START
                && e.kind != PRIVATE
                && !found.unread.contains(&e.place.0);
            let want = match came.get(&e.place) {
                // A list that was announced and not compared before the end says nothing.
                Some(Method::Neg) if is_broken && k.is_there() && e.place.0 < judged => k.seq,
                Some(_) => k.seq + k.seq % 2,
                None if k.is_there() && is_asked(e) && shows && e.place.0 >= judged => k.seq + 1,
                None => k.seq,
            };
            assert_eq!(now.seq, want, "{case}");
            vanished += usize::from(now.seq > k.seq && !now.is_there());
            kept += usize::from(now.seq == k.seq);
            let method = came.get(&e.place);
            if method == Some(&Method::Req) {
                assert!(!now.is_only_announced, "{case}");
                assert!(
                    access == Access::Auth || now.access == Access::Anon,
                    "{case}"
                );
            }
            let says_more = now.is_only_announced != k.is_only_announced || now.access != k.access;
            rows += usize::from(now.seq != k.seq || says_more);
        }
        assert!(
            record.rows <= rows + usize::from(is_broken) * events.len(),
            "{seed}: {} for {rows}",
            record.rows
        );
        if !is_broken {
            assert_eq!(record.rows, rows, "{seed}");
            let lacks = |e: &&Made| {
                let is_known = e
                    .known
                    .is_some_and(|k| k.is_there() && k.noticed_ms < START);
                is_asked(e)
                    && e.is_there
                    && e.is_announced
                    && !e.is_shown
                    && !(is_known || e.is_stored)
            };
            let unserved = if by_lists {
                events.iter().filter(lacks).count()
            } else {
                0
            };
            assert_eq!(
                past.found().unserved,
                u32::try_from(unserved).unwrap(),
                "{seed}"
            );
        }
    }
    assert!(vanished > 10_000 && kept > 10_000, "{vanished} {kept}");
}

/// The relay is read whole at once, and gives of what is asked by id those of `holds`. Returns the record and how many ids
/// were asked.
fn read(
    asked: Asked,
    known: &[Copy],
    came: &[&Copy],
    holds: &HashSet<EventId>,
) -> (Record, usize, u32) {
    let mut record = Record::of(known.iter().copied());
    let mut past = Past::new(asked);
    for k in came {
        past.came((k.created_at, k.id), k.kind, How::Served, NOW);
    }
    let (mut ids, mut given) = (0, None);
    loop {
        let step = past.judge(0, given.as_ref(), NOW);
        let (ask, _) = settles(&mut past, step, &mut record, 1_000_000);
        if ask.is_empty() {
            return (record, ids, past.found().served_by_id);
        }
        ids += ask.len();
        let gives: HashSet<EventId> = ask.into_iter().filter(|id| holds.contains(id)).collect();
        for k in known.iter().filter(|k| gives.contains(&k.id)) {
            past.came((k.created_at, k.id), k.kind, How::Served, NOW);
        }
        given = Some(gives);
    }
}

fn gone(record: &Record) -> Vec<&Copy> {
    record.copies.values().filter(|k| !k.is_there()).collect()
}

/// 500 of them speak for all, as nothing that is older came.
#[test]
fn a_relay_that_dropped_what_is_old_is_not_asked_for_each_event() {
    let all: Vec<Copy> = (0..5_000).map(|n| copy(place(n, n), NOTE)).collect();
    let left: Vec<&Copy> = all[4_000..].iter().collect();
    let (record, ids, _) = read(asked(5_000), &all, &left, &HashSet::new());
    assert_eq!((gone(&record).len(), ids), (4_000, IDS));

    // It gives one of those that are asked for all of them: then each one is asked.
    let one = HashSet::from([all[3_999].id]);
    let (record, ids, by_id) = read(asked(5_000), &all, &left, &one);
    assert_eq!((gone(&record).len(), by_id), (3_999, 1));
    assert_eq!(ids, IDS + 3_999);
}

/// It keeps the profiles of all times and the notes of the last days.
#[test]
fn a_relay_that_drops_one_kind_is_asked_for_some_of_the_kind() {
    let kind = |n| if n % 10 == 0 { PROFILE } else { NOTE };
    let all: Vec<Copy> = (0..10_000).map(|n| copy(place(n, n), kind(n))).collect();
    let left = all
        .iter()
        .filter(|k| k.kind == PROFILE || k.created_at > 8_000);
    let left: Vec<&Copy> = left.collect();
    let (record, ids, _) = read(asked(10_000), &all, &left, &HashSet::new());
    let gone = gone(&record);
    assert_eq!(gone.len(), 7_200);
    assert!(ids <= IDS && gone.iter().all(|k| k.kind == NOTE));
}

#[test]
fn a_relay_that_shows_nothing_has_lost_all() {
    let all = [copy(place(1, 1), NOTE), copy(place(2, 2), PROFILE)];
    let (record, ids, _) = read(asked(10), &all, &[], &HashSet::new());
    assert_eq!((gone(&record).len(), ids), (2, 2));
}
