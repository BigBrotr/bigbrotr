//! What a reader without a token does not get: the events of the restricted kinds (docs/spec/security.md#public-mode).
//! The engine hides their rows from `reader_public`, whatever is asked; here an answer says which kinds it left out.

use bigbrotr_core::Kind;
use bigbrotr_core::doc::Sought;
use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_core::nip19::Input;

use crate::{Filter, Query, ReadError};

impl Query {
    /// The kinds that an answer about events of `kinds`, all for none, leaves out for this caller.
    pub(crate) fn left_out(&self, kinds: &[u16]) -> Vec<u16> {
        if self.whole.is_none() {
            return Vec::new();
        }
        let is_asked = |kind: &u16| kinds.is_empty() || kinds.contains(kind);
        RESTRICTED
            .map(|k| k.0)
            .into_iter()
            .filter(is_asked)
            .collect()
    }

    /// `f` for a number over its events: without the kinds that are hidden from this caller, also where the number comes
    /// from a table that has them.
    pub(crate) fn open_part(&self, f: &Filter) -> Filter {
        let mut f = f.clone();
        if self.whole.is_some() {
            f.without_restricted = f.kinds.is_empty();
            f.kinds.retain(|kind| !Kind(*kind).is_restricted());
        }
        f
    }

    /// Whether an answer tells this caller how many rows it took. The rows are counted before the policy hides some of them:
    /// the id of a hidden event that starts a granule takes one more than the ids beside it that nothing has.
    pub(crate) fn is_told_rows(&self) -> bool {
        self.whole.is_none()
    }

    /// Whether this caller gets no event of `kind`.
    pub(crate) fn hides(&self, kind: Kind) -> bool {
        self.whole.is_some() && kind.is_restricted()
    }

    /// Refuses a coordinate of a kind that is hidden from this caller: its kind stands in it, so the refusal tells nothing.
    pub(crate) fn is_open(&self, input: &Input) -> Result<(), ReadError> {
        match input {
            Input::Address(coordinate) if self.hides(coordinate.kind) => {
                Err(ReadError::RestrictedKind)
            }
            _ => Ok(()),
        }
    }

    /// `e`, the answer for an id, as this caller gets it: without a token an id that nothing has and the id of a hidden
    /// event have one answer. An id stands in the deletion that names it, so another word would tell a stranger that the
    /// event was a private message.
    pub(crate) fn of_id(&self, e: ReadError) -> ReadError {
        let is_missing = matches!(
            e,
            ReadError::NotFound {
                what: Sought::Event
            }
        );
        match self.whole.is_some() && is_missing {
            true => ReadError::NotShown,
            false => e,
        }
    }

    /// The names of `not_found`, less the coordinates that are hidden from this caller, and these: the kind stands in a
    /// coordinate.
    pub(crate) fn split_hidden(&self, not_found: Vec<String>) -> (Vec<String>, Vec<String>) {
        not_found.into_iter().partition(|name| {
            let kind = name.split_once(':').and_then(|(kind, _)| kind.parse().ok());
            !kind.is_some_and(|kind| self.hides(Kind(kind)))
        })
    }
}
