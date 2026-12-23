//! One event (docs/spec/api.md#presence, #res-event, #res-sightings): its document and the page of its relays. The
//! lookups of the store give the body, the sightings and the presence words, which `bb.presence_of` reads from
//! `coverage_span`; the core adds what the document has beside them from v0.4: the marks of the event, and the counts
//! of the stored events that cite it.

use bigbrotr_core::doc::{
    EventDoc, EventItem, Missing, MissingWord, References, SightingsDoc, Sought,
};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::{EventId, Kind, Level};
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::lookup::{self, LookupError, Word};
use bigbrotr_store::pg::rows::marked_day::Locator;

use crate::doors::{Rest, USE_SQL, refused, rows};
use crate::{Budget, Query, ReadError};

/// The kind of a deletion request (NIP-09).
pub(crate) const DELETION: u16 = 5;
/// The kind of a request to vanish (NIP-62).
pub(crate) const VANISH: u16 = 62;
/// The kinds that `references` counts: notes, reposts, reactions, reposts of other kinds and zaps.
const CITING: [u16; 5] = [1, 6, 7, 16, 9735];

impl Query {
    /// One event by id or address (`bigbrotr event`, `GET /v1/events/{id}`), with its presence at `at_ms`, by default
    /// `as_of`. An id that is not found is `404` with `id_index` complete, else `503 index-incomplete`; an unknown
    /// address is always `404`, as its body comes from the key of `events`. `references` is `null` when its count does
    /// not fit `budget`, whose time the whole document shares.
    pub async fn event(
        &self,
        input: &Input,
        at_ms: Option<i64>,
        budget: Budget,
    ) -> Result<EventDoc, ReadError> {
        let rest = Rest::of(budget);
        let what = match input {
            Input::Address(_) => Sought::Coordinate,
            _ => Sought::Event,
        };
        let refused = |e| refused(e, what, Some(budget), vec![USE_SQL.to_owned()]);
        let mut doc = lookup::event(self.door(budget), input, at_ms, Wall.now_ms())
            .await
            .map_err(refused)?
            .doc;
        rest.within(self.mark(&mut doc, input, rest))
            .await
            .map_err(refused)?;
        match CITING.iter().find_map(|k| self.not_kept(*k)) {
            Some(word) => doc.missing.0.push(("references".to_owned(), word)),
            None => {
                let count = self.references(&doc.event.id, rest).await;
                doc.references = count.map_err(refused)?;
            }
        }
        Ok(doc)
    }

    /// The page of the collected relays of the event `id` whose word at `at_ms` is `word`, with the summary of all of
    /// them, after the cursor `after`, a `next` of this event, word and `at_ms`.
    pub async fn sightings(
        &self,
        id: &EventId,
        at_ms: Option<i64>,
        word: Word,
        limit: u16,
        after: Option<&str>,
        budget: Budget,
    ) -> Result<SightingsDoc, ReadError> {
        let limit = rows(limit)?;
        let page = lookup::sightings(&self.store, id, at_ms, Wall.now_ms(), word, limit, after);
        Rest::of(budget)
            .within(page)
            .await
            .map_err(|e| refused(e, Sought::Event, Some(budget), vec![USE_SQL.to_owned()]))
    }

    /// Fills the marks that the lookup leaves out: `expired` from the tags of the event, the other two from the
    /// requests that the statistics job has read (`deletion`). One of these that is not known is `null`, with its word
    /// in `missing`.
    async fn mark(&self, doc: &mut EventDoc, input: &Input, rest: Rest) -> Result<(), LookupError> {
        let event = &doc.event;
        let view = match input {
            // An address finds its event by the key of `events`, also while `id_index` lacks it.
            Input::Address(_) => format!(
                "bb.events_of(author = '{}', kinds = [{}])",
                event.pubkey, event.kind
            ),
            _ => format!("bb.event_by_id(id = '{}')", event.id),
        };
        let sql = format!(
            "SELECT deletion_requested, expired, vanish_requested FROM {view} WHERE id = '{}'",
            event.id
        );
        let rows: Vec<(Option<bool>, bool, Option<bool>)> =
            self.read(&sql, "marks of the event", rest).await?;
        // no row: a prune took the event after the lookup, and nothing is known of its marks
        let Some(&(deletion, expired, vanish)) = rows.first() else {
            return Ok(());
        };
        let marks = &mut doc.marks;
        marks.expired = Some(expired);
        for (field, mark, found, kind) in [
            (
                "marks.deletion_requested",
                &mut marks.deletion_requested,
                deletion,
                DELETION,
            ),
            (
                "marks.vanish_requested",
                &mut marks.vanish_requested,
                vanish,
                VANISH,
            ),
        ] {
            match self.requested(found, kind) {
                Ok(is_requested) => *mark = Some(is_requested),
                Err(word) => doc.missing.0.push((field.to_owned(), word)),
            }
        }
        Ok(())
    }

    /// A mark by a request of the kind `kind`, from what the statistics job has: `None` before its first closed day. No
    /// request found is an answer only where the installation keeps the tags of such a request
    /// (docs/spec/data.md#current-state, "Levels").
    pub(crate) fn requested(&self, found: Option<bool>, kind: u16) -> Result<bool, MissingWord> {
        match (found, self.not_kept(kind)) {
            (Some(true), _) => Ok(true),
            (_, Some(word)) => Err(word),
            (None, None) => Err(MissingWord::NotMeasured),
            (Some(false), None) => Ok(false),
        }
    }

    /// The marks that are `null` in some item of a page, with the reason that they share.
    pub(crate) fn unknown_marks(&self, items: &[EventItem]) -> Missing {
        let mut missing = Missing::default();
        for (field, kind, is_null) in [
            (
                "items.marks.deletion_requested",
                DELETION,
                items.iter().any(|i| i.marks.deletion_requested.is_none()),
            ),
            (
                "items.marks.vanish_requested",
                VANISH,
                items.iter().any(|i| i.marks.vanish_requested.is_none()),
            ),
        ] {
            if is_null && let Err(word) = self.requested(None, kind) {
                missing.0.push((field.to_owned(), word));
            }
        }
        missing
    }

    /// Why an answer over the tags of the events of this kind would lack some; `None` when the installation keeps them.
    fn not_kept(&self, kind: u16) -> Option<MissingWord> {
        match self.kinds.level(Kind(kind)) {
            Level::Skip => Some(MissingWord::NotCollected),
            Level::Meta => Some(MissingWord::NotMeasured),
            Level::Lean | Level::Full => None,
        }
    }

    /// The stored events that cite `id` (lower-case hex) with an `e` tag, by their rows in `tags`. `None` where the
    /// count would not be exact: it does not fit `rest`, or `tags` can lack rows (docs/spec/api.md#read-paths).
    async fn references(&self, id: &str, rest: Rest) -> Result<Option<References>, LookupError> {
        let look = async || {
            let look = self.coordination.lock().await.look(Locator::Tags).await;
            look.map_err(LookupError::Store)
        };
        let kinds: Vec<String> = CITING.iter().map(u16::to_string).collect();
        // the key of `tags` less the value: an event with two such tags, or with rows not merged yet, counts once
        let sql = format!(
            "SELECT kind, uniqExact(created_at, pk4, id4) FROM bigbrotr.tags \
             WHERE name = 'e' AND value = '{id}' AND kind IN ({}) GROUP BY kind",
            kinds.join(", ")
        );
        let count = async {
            let before = look().await?;
            let counts: Vec<(u16, u64)> = self.read(&sql, "references of the event", rest).await?;
            if before.proves_miss(&look().await?).is_err() {
                return Ok(None);
            }
            let of = |kinds: &[u16]| {
                let of = counts.iter().filter(|(kind, _)| kinds.contains(kind));
                of.map(|(_, n)| n).sum()
            };
            Ok(Some(References {
                cited_by_notes: of(&[1]),
                reactions: of(&[7]),
                reposts: of(&[6, 16]),
                zaps: of(&[9735]),
            }))
        };
        match rest.within(count).await {
            Err(e) if e.limit().is_some() => Ok(None),
            count => count,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::Duration;

    use bigbrotr_core::policy::KindPolicy;
    use bigbrotr_store::coordination::Coordination;
    use bigbrotr_store::testkit::TempDb;

    use super::*;
    use crate::{Collect, Relays};

    // Property: `references` is `null` with a budget of one row and with no time left, and the direct count where all of
    // the rows fit. The lookup before it reads more than one row of any event, and refuses such a budget for the whole
    // document (`doors_have_the_budget`), so the test calls the read itself. Source of truth: the rows of `tags`
    // written here.
    #[tokio::test]
    async fn references_over_the_budget() {
        let db = TempDb::new().await;
        let id = "ab".repeat(32);
        db.clickhouse()
            .query(&format!(
                "INSERT INTO tags SELECT 'e', '{id}', number, [1, 6, 7, 7, 16, 9735][1 + number % 6], 'aaaa', 'bbbb', 1 \
                 FROM numbers(12)"
            ))
            .execute()
            .await
            .unwrap();
        let reader = db.reader().await;
        let q = Query::new(
            db.store_as(&reader).await,
            db.clickhouse_as(&reader),
            Coordination::connect(&db.postgres_url()).await.unwrap(),
            Collect {
                runs: true,
                relays: Relays::Discovered,
            },
            KindPolicy::all(Level::Full),
        )
        .await
        .unwrap();
        let budget = |max_rows_to_read, seconds| {
            Rest::of(Budget {
                max_rows_to_read,
                max_time: Duration::from_secs(seconds),
            })
        };
        let whole = References {
            cited_by_notes: 2,
            reactions: 4,
            reposts: 4,
            zaps: 2,
        };
        for (rest, want) in [
            (budget(1, 3_600), None),
            (budget(1_000, 0), None),
            (budget(1_000, 3_600), Some(whole)),
        ] {
            assert_eq!(q.references(&id, rest).await.unwrap(), want);
        }
    }
}
