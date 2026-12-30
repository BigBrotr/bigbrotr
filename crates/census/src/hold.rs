//! What a round holds of what relays send, until it is stored: the bodies of new NIP-11 documents and the certificates
//! (docs/spec/census.md#round-memory).
//!
//! A relay costs nothing to make, so their number is no bound: the bytes of all of them have one, `MOST`. Over it the
//! heaviest goes out, whoever came first: the one with the most bytes for each time that it was asked. So a small document
//! always passes the large ones, and a large one passes those of its size once it has waited longer than they did.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};

use bigbrotr_core::RelayId;
use bigbrotr_store::census_reads::Periodic;
use bigbrotr_store::writer::{CertRow, CheckRow};

use crate::certificates;
use crate::documents::Found;
use crate::monitor::{Check, Subject};

/// The bytes that a round holds at most (start value): a sixteenth of the memory of the census
/// (docs/spec/config.md#shares), and 36 times what the largest round of staging brought (measured on 30 December 2026).
pub(crate) const MOST: usize = 8 << 20;

/// What a check got and its round stores whole.
#[derive(Debug)]
pub(crate) enum Content {
    Document(Found),
    /// With its `ssl` row.
    Certificate(CheckRow, CertRow),
}

impl Content {
    fn bytes(&self) -> usize {
        match self {
            Content::Document(found) => found.bytes(),
            Content::Certificate(_, cert) => certificates::bytes(cert),
        }
    }

    fn row(&self) -> &CheckRow {
        match self {
            Content::Document(found) => found.row(),
            Content::Certificate(row, _) => row,
        }
    }
}

/// How often each check found no room since the last time that it had some: only of those that wait now.
pub(crate) type Waited = HashMap<Periodic, u32>;

/// The contents of the round that is open.
pub(crate) struct Hold<'w> {
    most: usize,
    waited: &'w Waited,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    bytes: usize,
    /// By their weight, and those of one weight by arrival.
    kept: BTreeMap<(u64, u64), (Option<Periodic>, Content)>,
    out: Vec<(Option<Periodic>, CheckRow)>,
    next: u64,
}

/// What a round holds at its end.
pub(crate) struct Ended {
    pub(crate) kept: Vec<Content>,
    /// The checks whose content went out, each with the row that says so.
    pub(crate) out: Vec<(Option<Periodic>, CheckRow)>,
}

impl<'w> Hold<'w> {
    pub(crate) fn new(most: usize, waited: &'w Waited) -> Hold<'w> {
        Hold {
            most,
            waited,
            state: Mutex::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes `content` in, and puts the heaviest out while all are over the bound.
    pub(crate) fn take(&self, content: Content) {
        let what = Periodic::of(content.row());
        let waited = what.and_then(|w| self.waited.get(&w)).copied();
        let bytes = content.bytes();
        let weight = weight(bytes, waited.unwrap_or(0));
        let mut state = self.state();
        state.next += 1;
        let place = (weight, state.next);
        state.bytes += bytes;
        state.kept.insert(place, (what, content));
        while state.bytes > self.most
            && let Some((_, (what, content))) = state.kept.pop_last()
        {
            state.bytes -= content.bytes();
            state.out.push((what, no_room(content.row())));
        }
    }

    pub(crate) fn end(self) -> Ended {
        let state = self.state.into_inner();
        let State { kept, out, .. } = state.unwrap_or_else(PoisonError::into_inner);
        let mut kept: Vec<_> = kept.into_iter().collect();
        kept.sort_unstable_by_key(|((_, n), _)| *n);
        Ended {
            kept: kept.into_iter().map(|(_, (_, content))| content).collect(),
            out,
        }
    }
}

/// The bytes for each time that the check was asked, this one included.
pub(crate) fn weight(bytes: usize, waited: u32) -> u64 {
    let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
    bytes.saturating_mul(1 << 10) / (u64::from(waited) + 1)
}

/// The `reason_text` of a check whose content found no room.
const NO_ROOM: &str = "no room was left in this round, the next check asks again";

/// The row of a check that got what `row` says and found no room for it: this installation held it back, so the last
/// result of the relay stays its last one.
pub(crate) fn no_room(row: &CheckRow) -> CheckRow {
    let subject = Subject {
        relay: RelayId(row.relay),
        host: row.host,
        at_ms: row.at_ms,
    };
    CheckRow {
        port: row.port,
        reason_text: NO_ROOM.to_owned(),
        ..Check::Paused(row.kind).row(subject)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_core::doc::CheckStatus;
    use bigbrotr_core::relay_state::CheckReason;
    use bigbrotr_store::writer::CheckKind;

    use super::*;
    use crate::documents::Documents;

    /// The document of `relay`, `bytes` long.
    fn document(relay: u32, bytes: usize) -> Content {
        let row = CheckRow::new(CheckKind::Nip11, relay, relay, 0, CheckStatus::Ok);
        Content::Document(Documents::default().found(row, [0; 32], "x".repeat(bytes)))
    }

    /// The relays whose document a round keeps of `asked`, each with its bytes, and those that wait after it.
    fn round(most: usize, waited: &mut Waited, asked: &[(u32, usize)]) -> (Vec<u32>, Vec<u32>) {
        let hold = Hold::new(most, waited);
        for (relay, bytes) in asked {
            hold.take(document(*relay, *bytes));
            assert!(hold.state().bytes <= most);
        }
        let Ended { kept, out } = hold.end();
        let kept: Vec<u32> = kept.iter().map(|c| c.row().relay).collect();
        for relay in &kept {
            waited.remove(&Periodic::Nip11(*relay));
        }
        let mut waits = Vec::new();
        for (what, row) in out {
            assert_eq!(what, Some(Periodic::Nip11(row.relay)));
            // Never a failure, and never "no document": the check did not run.
            let says = (row.status, row.reason, row.doc);
            assert_eq!(says, (CheckStatus::Skip, Some(CheckReason::Monitor), None));
            assert_eq!(row.reason_text, NO_ROOM);
            assert_eq!(Periodic::of(&row), None, "the check is still due");
            *waited.entry(what.unwrap()).or_insert(0) += 1;
            waits.push(row.relay);
        }
        (kept, waits)
    }

    // Property: a round holds what fits its bound to the byte; with one byte more the heaviest waits, which can be one that
    // came before. Source of truth: docs/spec/census.md#round-memory; the sizes, added by hand.
    #[test]
    fn to_the_byte() {
        let waited = &mut Waited::new();
        let fits = [(1, 500), (2, 300), (3, 200)];
        assert_eq!(round(1_000, waited, &fits), (vec![1, 2, 3], vec![]));
        let over = [(1, 500), (2, 300), (3, 201)];
        assert_eq!(round(1_000, waited, &over), (vec![2, 3], vec![1]));
        assert_eq!(waited.len(), 1);
        // It waited once, so it weighs as 250 bytes and goes first now.
        assert_eq!(round(1_000, waited, &over), (vec![1, 3], vec![2]));
        assert_eq!(*waited, Waited::from([(Periodic::Nip11(2), 1)]));
    }

    // Property: a stranger brings 40 new relays with the largest document in every round, 8 more than a round holds, and each
    // that found no room comes back in the next one. An honest relay that is always asked last has its document stored in
    // the first round when it is a small one (99 of 100 have less than 8 KB), and in the second one when it is as large as
    // theirs. Source of truth: docs/spec/census.md#round-memory; the rounds, counted by hand.
    #[test]
    fn who_comes_first_decides_nothing() {
        // A thousandth of the real sizes: a document has 256 at most, a round holds 32 of those.
        const LARGEST: usize = 256;
        const HONEST: u32 = 1_000_000;
        for (bytes, first_kept) in [(8, 0), (LARGEST, 1)] {
            let mut waited = Waited::new();
            let (mut next, mut back) = (0, Vec::new());
            let stored = (0..10).find(|_| {
                let new: Vec<u32> = (next..next + 40).collect();
                next += 40;
                let strangers = new.iter().chain(back.iter().filter(|r| **r != HONEST));
                let mut asked: Vec<(u32, usize)> = strangers.map(|r| (*r, LARGEST)).collect();
                asked.push((HONEST, bytes));
                let (kept, waits) = round(32 * LARGEST, &mut waited, &asked);
                back = waits;
                kept.contains(&HONEST)
            });
            assert_eq!(stored, Some(first_kept), "{bytes} bytes");
        }
    }

    // Property: a certificate weighs what its row holds, the names in their list too. Source of truth: the lengths, added by
    // hand.
    #[test]
    fn certificates_weigh_their_names() {
        let cert = CertRow {
            fingerprint: [1; 32],
            der: vec![0; 60_000],
            subject_cn: "a.test".to_owned(),
            san: (0..1_000).map(|n| format!("{n:03}")).collect(),
            issuer_org: String::new(),
            issuer_cn: String::new(),
            not_before: 0,
            not_after: 0,
            key_type: String::new(),
        };
        let row = CheckRow::new(CheckKind::Ssl, 7, 0, 0, CheckStatus::Fail);
        let of = Content::Certificate(CheckRow { port: 443, ..row }, cert);
        assert_eq!(of.bytes(), 60_000 + 6 + 1_000 * (24 + 32));
        let none = Waited::new();
        let hold = Hold::new(of.bytes() - 1, &none);
        hold.take(of);
        let [(what, row)] = &hold.end().out[..] else {
            panic!("it is over the bound")
        };
        assert_eq!(*what, Some(Periodic::Ssl(7, 443)));
        assert_eq!((row.kind, row.port, row.cert), (CheckKind::Ssl, 443, None));
        assert_eq!(Periodic::of(row), None, "the check is still due");
    }
}
