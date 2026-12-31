//! What one answer of a relay proves of the time that was asked, and which question follows it (docs/spec/collect.md#proof):
//! the same for a page of a walk and for the pages that follow a set. No socket and no clock is in it.

#[cfg(test)]
mod tests;

/// An answer with fewer events is one that no relay cut (start value): the lowest cut that was seen is 30 (54 relays, 30
/// December 2026).
pub const FEW: usize = 20;
/// The time that an empty answer proves at a relay that leaves events out of its answers.
const DAY_S: u64 = 86_400;

/// What the relay was seen to do with questions without ids: an answer to one by ids says nothing of its cut.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// The events of its largest answer; `None`: it is not known to answer such a question, so an empty answer says nothing.
    pub largest: Option<usize>,
    /// It leaves events out of its answers after it took its `limit`: one with fewer events than another had more below it.
    pub leaves_out: bool,
}

/// A question for the events of `from..=until`, at most `limit` of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asked {
    pub from: u64,
    pub until: u64,
    pub limit: usize,
    /// The `limit` of a usual page of this relay.
    pub usual: usize,
    /// The relay is known to have an event there: its set names one, or its last answer gave one of the second `until`.
    pub held: bool,
    /// The events of that answer, when it had fewer than asked.
    pub above: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Came {
    /// The answer has its `EOSE`.
    pub ended: bool,
    /// All events that came, also those that the record does not keep.
    pub events: usize,
    /// The least time inside the question that one of them states.
    pub oldest: Option<u64>,
    /// After a set: one that the record keeps, in the time of the set, that the set does not name.
    pub unnamed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proof {
    Nothing,
    SetIsCut,
    Unclaimed,
    All,
    Above(u64),
    Second,
    InDoubt,
}

/// The first row that fits says what the answer proves:
///
/// | | What came | `Proof` | The next question |
/// |---|---|---|---|
/// | 1 | no `EOSE`: silence, a `CLOSED`, no credit, a lost socket | `Nothing` | the same, in the next session |
/// | 2 | after a set: an event that it does not name | `SetIsCut`: the set claims nothing | pages, from the top of this set |
/// | 3 | nothing inside the question, to less than a usual page | `Nothing` | the usual page |
/// | 4 | nothing inside, but the relay has an event there, or is not known to answer, or gave `FEW` or more of another time or too large to read | `Unclaimed`: the place is named | none; history goes on below, and asks it once more after the next probe |
/// | 5 | nothing inside, any other | `All` that was asked; one day of it at a relay that leaves events out | none; or up to a day before |
/// | 6 | the oldest in a second below `until` | `Above` that second, up to `until` | up to that second |
/// | 7 | all in the second `until`, fewer than asked, and few or fewer than its largest answer at a relay that leaves none out | `Second` | up to the second before |
/// | 8 | all in the second `until`, any other number | `InDoubt`: that one second is named, and is a gap | up to the second before |
///
/// From row 5 on each question settles a second, and rows 2 and 4 end the session, so no relay decides how many there are.
pub fn proves(asked: &Asked, seen: Seen, came: &Came) -> Proof {
    let few = came.events < FEW;
    let uncut = !seen.leaves_out && came.events < seen.largest.unwrap_or(0);
    match came.oldest {
        _ if !came.ended => Proof::Nothing,
        _ if came.unnamed => Proof::SetIsCut,
        None if asked.limit < asked.usual => Proof::Nothing,
        None if asked.held || seen.largest.is_none() || !few => Proof::Unclaimed,
        None => match asked.until.checked_sub(DAY_S) {
            Some(day) if seen.leaves_out && day >= asked.from => Proof::Above(day),
            _ => Proof::All,
        },
        Some(oldest) if oldest < asked.until => Proof::Above(oldest),
        Some(_) if came.events < asked.limit && (few || uncut) => Proof::Second,
        Some(_) => Proof::InDoubt,
    }
}

impl Asked {
    /// The question that follows `came` in the same session (the last column of `proves`); `None`: no other one does.
    pub fn next(&self, proof: Proof, came: &Came) -> Option<Asked> {
        let (until, held) = match proof {
            Proof::Above(second) => (second, came.oldest.is_some()),
            Proof::Second | Proof::InDoubt => (self.until.checked_sub(1)?, false),
            Proof::Nothing if came.ended => {
                return Some(Asked {
                    limit: self.usual,
                    ..*self
                });
            }
            Proof::Nothing | Proof::SetIsCut | Proof::Unclaimed | Proof::All => return None,
        };
        let above = Some(came.events).filter(|n| held && *n < self.limit);
        (until >= self.from).then_some(Asked {
            until,
            held,
            above,
            ..*self
        })
    }
}

impl Seen {
    /// After the answer `came` to `asked`.
    pub fn learns(&mut self, asked: &Asked, came: &Came) {
        let Some(oldest) = came.oldest else { return };
        let largest = self.largest.unwrap_or(0).max(came.events);
        self.largest = Some(largest);
        // The answer above had more below it. One that the relay cut has as many events as its largest one.
        self.leaves_out |= oldest < asked.until && asked.above.is_some_and(|n| n < largest);
    }
}
