//! The copies the load test feeds: events of the test corpus with the replay relays that hold each one, or generated
//! events (`--quick`), read ahead of the feed by worker threads, then fed at the rate of a step.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bigbrotr_core::Event;
use bigbrotr_core::verify;

use super::Relays;
use crate::fixtures::{self, splitmix64};

/// One event and the replay relays that serve it.
#[derive(Clone, Debug)]
pub struct Copy {
    pub event: Event,
    pub relays: Vec<u16>,
}

/// Why a corpus line is not fed: collect would record no sighting for it, so row 0 could not judge its copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// No tab, or the event does not parse (docs/spec/collect.md#verification, steps 1 to 4).
    Unread,
    /// Over `max_event_size` (step 5).
    TooLarge,
    /// The id or the signature fails (steps 6 and 7).
    Invalid,
    /// An ephemeral kind: `skip` by the default kinds rules (docs/spec/config.md#kinds).
    Ephemeral,
    /// None of its relays is a replay relay of the run.
    NoRelay,
}

/// The lines skipped, by reason.
#[derive(Debug, Default)]
pub struct Skipped {
    counts: [AtomicU64; 5],
}

impl Skipped {
    pub(crate) fn add(&self, skip: Skip) {
        let at = match skip {
            Skip::Unread => 0,
            Skip::TooLarge => 1,
            Skip::Invalid => 2,
            Skip::Ephemeral => 3,
            Skip::NoRelay => 4,
        };
        self.counts[at].fetch_add(1, Ordering::Relaxed);
    }

    /// `(reason, lines)` for each reason with at least one line.
    pub fn counts(&self) -> Vec<(&'static str, u64)> {
        let names = ["unread", "too_large", "invalid", "ephemeral", "no_relay"];
        names
            .iter()
            .zip(&self.counts)
            .map(|(n, c)| (*n, c.load(Ordering::Relaxed)))
            .filter(|(_, c)| *c > 0)
            .collect()
    }
}

/// One line of the corpus file of a run: `<relay>,<relay>,… TAB <event JSON>`. The relays at or past `relays` are
/// dropped. Kinds 4 and 1059 and the other restricted kinds are fed like any kind: a live copy of them is recorded;
/// only samples and absences leave them out (docs/spec/collect.md#restricted).
pub fn read_line(line: &[u8], relays: usize, max_event_size: usize) -> Result<Copy, Skip> {
    let tab = line.iter().position(|b| *b == b'\t').ok_or(Skip::Unread)?;
    let (list, json) = (&line[..tab], &line[tab + 1..]);
    let event = bigbrotr_core::parse(json).map_err(|_| Skip::Unread)?.event;
    if event.canonical_size() > max_event_size {
        return Err(Skip::TooLarge);
    }
    if (20000..=29999).contains(&event.kind.0) {
        return Err(Skip::Ephemeral);
    }
    verify::stored(&event).map_err(|_| Skip::Invalid)?;
    let relays: BTreeSet<u16> = std::str::from_utf8(list)
        .map_err(|_| Skip::Unread)?
        .split(',')
        .filter_map(|r| r.trim().parse::<u16>().ok())
        .filter(|r| usize::from(*r) < relays)
        .collect();
    if relays.is_empty() {
        return Err(Skip::NoRelay);
    }
    Ok(Copy {
        event,
        relays: relays.into_iter().collect(),
    })
}

/// The copies of a source in batches; the source ends when the channel closes.
pub struct Source {
    rx: Receiver<Vec<Copy>>,
    pub skipped: Arc<Skipped>,
    pending: std::vec::IntoIter<Copy>,
    ended: bool,
}

/// Batches waiting between the readers and the feed: at 100 × live about 2 s of feed.
const AHEAD: usize = 32;
const BATCH: usize = 1_000;

impl Source {
    /// The lines of `path`, read by `workers` threads: each parses and verifies a batch of lines at a time, so the
    /// Schnorr checks of 11,570 events/s spread over cores. The order of the batches is not kept.
    pub fn file(
        path: &Path,
        relays: usize,
        max_event_size: usize,
        workers: usize,
    ) -> io::Result<Source> {
        let lines = Arc::new(Mutex::new(BufReader::new(File::open(path)?).split(b'\n')));
        let skipped = Arc::new(Skipped::default());
        let (tx, rx) = sync_channel(AHEAD);
        for _ in 0..workers.max(1) {
            let (lines, skipped, tx) = (Arc::clone(&lines), Arc::clone(&skipped), tx.clone());
            std::thread::spawn(move || read_batches(&lines, &skipped, &tx, relays, max_event_size));
        }
        Ok(Source::of(rx, skipped))
    }

    /// `n` generated events of the test keys with seconds from `base`, each on 1 to 19 relays drawn from a fixed seed
    /// (10 on average, near the 9.69 sightings per event of the test corpus). They are signed a batch at a time on
    /// `SIGNERS` threads as the feed takes them: the read load feeds 20,000 events a second, and the 18.9 M events of
    /// its run, signed before the first went out, took longer than its first phase.
    pub fn synthetic(n: usize, base: u64, relays: usize) -> Source {
        let (tx, rx) = sync_channel(AHEAD);
        std::thread::spawn(move || {
            let keys = fixtures::keys();
            let mut drafts = fixtures::synthetic_drafts(n, base);
            let mut seed = 0x10ad_u64;
            let relays = u64::try_from(relays.max(1)).unwrap_or(1);
            loop {
                let drafts: Vec<_> = drafts.by_ref().take(BATCH).collect();
                if drafts.is_empty() {
                    return;
                }
                let batch = sign(drafts, &keys)
                    .into_iter()
                    .map(|event| {
                        let k = 1 + splitmix64(&mut seed) % 19;
                        let chosen: BTreeSet<u16> = (0..k)
                            .filter_map(|_| u16::try_from(splitmix64(&mut seed) % relays).ok())
                            .collect();
                        Copy {
                            event,
                            relays: chosen.into_iter().collect(),
                        }
                    })
                    .collect();
                if tx.send(batch).is_err() {
                    return;
                }
            }
        });
        Source::of(rx, Arc::new(Skipped::default()))
    }

    /// This source with each event on `copies` distinct relays of `0 .. relays` in place of its own, drawn from a
    /// fixed seed: the read load feeds a set number of sightings per event. `copies` above `relays` is all of them.
    pub fn with_copies(self, copies: usize, relays: usize) -> Source {
        let (tx, rx) = sync_channel(AHEAD);
        let Source {
            rx: from, skipped, ..
        } = self;
        std::thread::spawn(move || {
            let mut seed = 0x0c0_u64;
            let n = u16::try_from(relays.min(usize::from(u16::MAX))).unwrap_or(u16::MAX);
            let want = copies.min(usize::from(n));
            for mut batch in from {
                for copy in &mut batch {
                    let mut chosen = BTreeSet::new();
                    while chosen.len() < want {
                        let r = splitmix64(&mut seed) % u64::from(n.max(1));
                        chosen.insert(u16::try_from(r).unwrap_or(0));
                    }
                    copy.relays = chosen.into_iter().collect();
                }
                if tx.send(batch).is_err() {
                    return;
                }
            }
        });
        Source::of(rx, skipped)
    }

    pub(super) fn of(rx: Receiver<Vec<Copy>>, skipped: Arc<Skipped>) -> Source {
        Source {
            rx,
            skipped,
            pending: Vec::new().into_iter(),
            ended: false,
        }
    }

    /// The next copy that is ready; `None` when none is ready now or the source ended (`ended`).
    fn next_ready(&mut self) -> Option<Copy> {
        loop {
            if let Some(c) = self.pending.next() {
                return Some(c);
            }
            match self.rx.try_recv() {
                Ok(batch) => self.pending = batch.into_iter(),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    self.ended = true;
                    return None;
                }
            }
        }
    }
}

/// The threads that sign the events of `Source::synthetic`.
const SIGNERS: usize = 4;

/// `drafts` signed on `SIGNERS` threads, in their order.
fn sign(drafts: Vec<fixtures::Draft>, keys: &[secp256k1::Keypair]) -> Vec<Event> {
    let mut parts: Vec<Vec<fixtures::Draft>> = Vec::new();
    let per = drafts.len().div_ceil(SIGNERS).max(1);
    let mut drafts = drafts.into_iter();
    loop {
        let part: Vec<_> = drafts.by_ref().take(per).collect();
        if part.is_empty() {
            break;
        }
        parts.push(part);
    }
    std::thread::scope(|s| {
        let handles: Vec<_> = parts
            .into_iter()
            .map(|part| s.spawn(move || part.into_iter().map(|d| d.sign(keys)).collect::<Vec<_>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|h| match h.join() {
                Ok(events) => events,
                // A signer that panicked: the generator thread ends with it, so the source runs out.
                Err(e) => std::panic::resume_unwind(e),
            })
            .collect()
    })
}

fn read_batches(
    lines: &Mutex<io::Split<BufReader<File>>>,
    skipped: &Skipped,
    tx: &SyncSender<Vec<Copy>>,
    relays: usize,
    max_event_size: usize,
) {
    loop {
        let raw: Vec<Vec<u8>> = {
            let mut lines = crate::lock(lines);
            lines.by_ref().take(BATCH).map_while(Result::ok).collect()
        };
        if raw.is_empty() {
            return;
        }
        let mut batch = Vec::with_capacity(raw.len());
        for line in raw.iter().filter(|l| !l.trim_ascii().is_empty()) {
            match read_line(line, relays, max_event_size) {
                Ok(copy) => batch.push(copy),
                Err(skip) => skipped.add(skip),
            }
        }
        if tx.send(batch).is_err() {
            return;
        }
    }
}

/// What one step fed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fed {
    pub events: u64,
    pub copies: u64,
    /// The largest lag of the feed behind its schedule, in seconds: the replay side could not keep the rate.
    pub behind_max_s: f64,
    /// The source ran out before the end of the step.
    pub ran_out: bool,
}

/// The feed ticks this often and sends every event that is due.
const TICK: Duration = Duration::from_millis(10);

/// Feeds `per_s` events a second from `source` to the replay relays for `length`. Each event goes live to each of
/// its relays at once, as copies of one event reach several relays in the network.
pub async fn feed(net: &Relays, source: &mut Source, per_s: f64, length: Duration) -> Fed {
    let started = tokio::time::Instant::now();
    let mut ticks = tokio::time::interval(TICK);
    let mut fed = Fed::default();
    let relays = net.len();
    // The events fed, as a number to compare with the schedule.
    let mut events = 0.0_f64;
    while started.elapsed() < length && !source.ended {
        ticks.tick().await;
        let due = (started.elapsed().as_secs_f64() * per_s).floor();
        while events < due {
            let Some(copy) = source.next_ready() else {
                break;
            };
            for r in copy
                .relays
                .iter()
                .map(|r| usize::from(*r))
                .filter(|r| *r < relays)
            {
                net.feed(r, &copy.event);
                fed.copies += 1;
            }
            fed.events += 1;
            events += 1.0;
        }
        let behind = (due - events) / per_s;
        fed.behind_max_s = fed.behind_max_s.max(behind);
    }
    fed.ran_out = source.ended && started.elapsed() < length;
    fed
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::Kind;

    use super::*;
    use crate::fixtures::{keys, signed, synthetic_at};

    const MAX: usize = 524_288;

    fn line(relays: &str, event: &Event) -> Vec<u8> {
        let mut l = relays.as_bytes().to_vec();
        l.push(b'\t');
        l.extend_from_slice(&event.to_json());
        l
    }

    fn event(kind: u16, content: String) -> Event {
        signed(&keys()[0], 1_700_000_000, Kind(kind), Vec::new(), content)
    }

    // Property: a corrupt or oversized corpus row is never fed, and each is counted under its own reason, so row 0
    // never waits for a sighting that collect must refuse. Source of truth: the steps of
    // docs/spec/collect.md#verification that each row breaks, made here by hand.
    #[test]
    fn hostile_corpus_rows_are_skipped_by_reason() {
        let good = event(1, "fine".into());
        assert_eq!(
            read_line(&line("3,1", &good), 10, MAX).unwrap().relays,
            vec![1, 3]
        );
        // No tab, not JSON, a cut line.
        assert_eq!(
            read_line(&good.to_json(), 10, MAX).unwrap_err(),
            Skip::Unread
        );
        assert_eq!(
            read_line(b"1\tnot json", 10, MAX).unwrap_err(),
            Skip::Unread
        );
        let cut = line("1", &good);
        assert_eq!(
            read_line(&cut[..cut.len() / 2], 10, MAX).unwrap_err(),
            Skip::Unread
        );
        // Over max_event_size by one byte of content, though correctly signed.
        let size = event(1, String::new()).canonical_size();
        let huge = event(1, "x".repeat(MAX - size + 1));
        assert_eq!(huge.canonical_size(), MAX + 1);
        assert_eq!(
            read_line(&line("1", &huge), 10, MAX).unwrap_err(),
            Skip::TooLarge
        );
        let edge = event(1, "x".repeat(MAX - size));
        assert!(
            read_line(&line("1", &edge), 10, MAX).is_ok(),
            "max_event_size itself is fed"
        );
        // Another content under the same id and signature; a signature of another event.
        let mut forged = good.clone();
        forged.content = "changed".into();
        assert_eq!(
            read_line(&line("1", &forged), 10, MAX).unwrap_err(),
            Skip::Invalid
        );
        let mut stolen = good.clone();
        stolen.sig = event(1, "other".into()).sig;
        assert_eq!(
            read_line(&line("1", &stolen), 10, MAX).unwrap_err(),
            Skip::Invalid
        );
        // Relays out of range or unreadable: none left.
        assert_eq!(
            read_line(&line("10,x,", &good), 10, MAX).unwrap_err(),
            Skip::NoRelay
        );

        let skipped = Skipped::default();
        for skip in [Skip::Unread, Skip::Unread, Skip::TooLarge, Skip::NoRelay] {
            skipped.add(skip);
        }
        assert_eq!(
            skipped.counts(),
            vec![("unread", 2), ("too_large", 1), ("no_relay", 1)]
        );
    }

    // Property: a synthetic source of 50 M events gives its first event, the first draft signed, while it has signed
    // only the batches ahead of the feed: the read load feeds 18.9 M, which signed before the first went out took
    // longer than its first phase. Source of truth: the first draft, signed here; the deadline is a hang guard.
    #[test]
    fn a_synthetic_source_streams() {
        let mut source = Source::synthetic(50_000_000, 1_700_000_000, 2000);
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        let first = loop {
            if let Some(c) = source.next_ready() {
                break c;
            }
            assert!(std::time::Instant::now() < deadline, "no first event");
            std::thread::yield_now();
        };
        let want = fixtures::synthetic_drafts(50_000_000, 1_700_000_000)
            .next()
            .unwrap()
            .sign(&keys());
        assert_eq!(first.event, want);
        assert!(!source.ended);
    }

    // Property: `with_copies` puts each event of the source on exactly that many distinct relays, each one of the
    // run, keeps every event in its order, and spreads the copies over the relays; asked for more copies than relays
    // it gives each event every relay. Source of truth: the events of the source before the change, counted here.
    #[test]
    fn with_copies_sets_the_copies_of_each_event() {
        let want: Vec<_> = synthetic_at(3_000, 1_700_000_000)
            .into_iter()
            .map(|e| e.id)
            .collect();
        let mut source = Source::synthetic(3_000, 1_700_000_000, 2000).with_copies(15, 2000);
        let mut seen = Vec::new();
        let mut used = BTreeSet::new();
        while !source.ended {
            while let Some(c) = source.next_ready() {
                let distinct: BTreeSet<u16> = c.relays.iter().copied().collect();
                assert_eq!((c.relays.len(), distinct.len()), (15, 15));
                assert!(c.relays.iter().all(|r| *r < 2000));
                used.extend(distinct);
                seen.push(c.event.id);
            }
            std::thread::yield_now();
        }
        assert_eq!(seen, want);
        assert!(used.len() > 1900, "{} relays", used.len());

        let mut few = Source::synthetic(10, 1_700_000_000, 2000).with_copies(15, 3);
        let mut n = 0;
        while !few.ended {
            while let Some(c) = few.next_ready() {
                assert_eq!(c.relays, vec![0, 1, 2]);
                n += 1;
            }
            std::thread::yield_now();
        }
        assert_eq!(n, 10);
    }

    // Property: the restricted kinds 4 and 1059 (and 78, 30078) are fed like any kind, since collect records a live
    // copy of them (docs/spec/collect.md#restricted: only samples and absences leave them out); ephemeral kinds,
    // `skip` by the default rules of docs/spec/config.md#kinds, are not. Source of truth: RESTRICTED of core and the
    // ephemeral range of NIP-01.
    #[test]
    fn restricted_kinds_are_fed_and_ephemeral_are_not() {
        for kind in bigbrotr_core::policy::RESTRICTED {
            let e = event(kind.0, format!("to a party {}", kind.0));
            let copy = read_line(&line("0", &e), 1, MAX).unwrap();
            assert_eq!(copy.event.id, e.id);
        }
        for kind in [20000, 22242, 29999] {
            let e = event(kind, "ephemeral".into());
            assert_eq!(
                read_line(&line("0", &e), 1, MAX).unwrap_err(),
                Skip::Ephemeral
            );
        }
        assert!(read_line(&line("0", &event(30000, "a".into())), 1, MAX).is_ok());
    }
}
