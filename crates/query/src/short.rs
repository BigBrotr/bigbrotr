//! An event by a part of its id (docs/spec/cli.md#query): the short form of every table names it while no other stored
//! event has the same ends.

use bigbrotr_core::EventId;
use bigbrotr_core::doc::{ProblemField, Sought};
use bigbrotr_core::nip19::ShortId;
use bigbrotr_store::locator::Locator;

use crate::doors::{Rest, USE_SQL, refused};
use crate::filter::invalid;
use crate::{Budget, Query, ReadError};

/// The most events that begin alike which the read looks at.
const LIKE: usize = 100;
/// The most ids that an answer names.
const NAMED: usize = 3;

impl Query {
    /// The one stored event that `short` names. `404` or `503 index-incomplete` for none, and `400 invalid-filter` with
    /// their ids for more.
    pub async fn event_of(&self, short: &ShortId, budget: Budget) -> Result<EventId, ReadError> {
        let ShortId { head, tail } = short;
        let rest = Rest::of(budget);
        let refused = |e| refused(e, Sought::Event, Some(budget), vec![USE_SQL.to_owned()]);
        let before = self.look(Locator::IdIndex).await?;
        // `id_index` has the first 16 characters of an id
        let start = &head[..head.len().min(16)];
        let of = format!("id8 BETWEEN unhex('{start:0<16}') AND unhex('{start:f<16}')");
        let sql = format!(
            "SELECT DISTINCT concat('kind = ', toString(kind), ' AND startsWith(pubkey, unhex(\\'', hex(pk4), \
                                    '\\')) AND created_at = ', toString(created_at)) \
             FROM bigbrotr.id_index WHERE {of} LIMIT {}",
            LIKE + 1
        );
        let keys: Vec<String> = self
            .read(&sql, "events of a short id", rest)
            .await
            .map_err(refused)?;
        let named = |reason: String| invalid(vec![ProblemField::new("id", reason)]);
        if keys.len() > LIKE {
            return Err(named(format!(
                "more than {LIKE} events begin with {head}: give more of the id"
            )));
        }
        let mut ids: Vec<String> = Vec::new();
        if !keys.is_empty() {
            let sql = format!(
                "SELECT DISTINCT lower(hex(id)) AS hex FROM bigbrotr.events WHERE ({}) \
                 AND startsWith(hex, '{head}') AND endsWith(hex, '{tail}') ORDER BY hex",
                keys.join(" OR ")
            );
            ids = self
                .read(&sql, "ids of a short id", rest)
                .await
                .map_err(refused)?;
        }
        let mut bytes = [0; 32];
        match ids.as_slice() {
            [] => {
                self.lacks(&before, &of, rest).await.map_err(refused)?;
                Err(ReadError::NotFound {
                    what: Sought::Event,
                })
            }
            [id] if hex::decode_to_slice(id, &mut bytes).is_ok() => Ok(EventId(bytes)),
            ids => {
                let some = ids.iter().take(NAMED).map(String::as_str);
                let some = some.collect::<Vec<_>>().join(", ");
                let more = if ids.len() > NAMED { ", …" } else { "" };
                Err(named(format!(
                    "{} stored events have it: {some}{more}",
                    ids.len()
                )))
            }
        }
    }
}
