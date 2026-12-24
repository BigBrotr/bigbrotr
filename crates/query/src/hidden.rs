//! What a reader without a token does not get: the events of the restricted kinds (docs/spec/security.md#public-mode).
//! The engine hides their rows from `reader_public`, whatever is asked; here an answer says that it left them out, and
//! an id of one is no id that nothing has.

use std::collections::HashSet;

use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_core::{EventId, Kind};
use bigbrotr_store::lookup::LookupError;

use crate::doors::Rest;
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

    /// Whether this caller gets no event of `kind`.
    pub(crate) fn hides(&self, kind: Kind) -> bool {
        self.whole.is_some() && kind.is_restricted()
    }

    /// Those of `ids`, by their first 8 bytes in lower-case hex, whose event is hidden from this caller.
    async fn hidden(&self, ids: &[String], rest: Rest) -> Result<HashSet<String>, LookupError> {
        if self.whole.is_none() || ids.is_empty() {
            return Ok(HashSet::new());
        }
        let ids: Vec<String> = ids.iter().map(|id| format!("unhex('{id}')")).collect();
        let kinds = RESTRICTED.map(|k| k.0.to_string());
        let sql = format!(
            "SELECT DISTINCT lower(hex(id8)) FROM bigbrotr.id_index WHERE id8 IN ({}) AND kind IN ({})",
            ids.join(", "),
            kinds.join(", ")
        );
        let found = self.whole().read(&sql, "kinds of the ids", rest).await?;
        Ok(found.into_iter().collect())
    }

    /// The word for `id`, which was not found, when its event is hidden from this caller.
    pub(crate) async fn unless_hidden(&self, id: &EventId, rest: Rest) -> Result<(), ReadError> {
        let id = hex::encode(&id.0[..8]);
        let hidden = self.hidden(std::slice::from_ref(&id), rest).await;
        match hidden {
            Ok(hidden) if hidden.contains(&id) => Err(ReadError::RestrictedKind),
            // the first answer stands when this one does not come
            _ => Ok(()),
        }
    }

    /// The ids and the coordinates of `not_found`, less those of a hidden event, and these.
    pub(crate) async fn split_hidden(
        &self,
        not_found: Vec<String>,
        rest: Rest,
    ) -> Result<(Vec<String>, Vec<String>), LookupError> {
        let prefix = |id: &String| {
            id.get(..16)
                .filter(|_| !id.contains(':'))
                .map(str::to_owned)
        };
        let ids: Vec<String> = not_found.iter().filter_map(prefix).collect();
        let hidden = self.hidden(&ids, rest).await?;
        Ok(not_found.into_iter().partition(|name| match prefix(name) {
            Some(id) => !hidden.contains(&id),
            None => {
                let kind = name.split_once(':').and_then(|(kind, _)| kind.parse().ok());
                !kind.is_some_and(|kind| self.hides(Kind(kind)))
            }
        }))
    }
}
