//! One event (docs/spec/api.md#presence, #res-event, #res-sightings): its document and the page of its relays. The
//! lookups of the store give the body, the sightings and the presence words of `bb.presence_of`; the core adds what the
//! document has beside them from v0.4: the marks of the event, and the counts of the stored events that cite it.

use bigbrotr_core::doc::{
    EventDoc, EventItem, Missing, MissingWord, References, SightingsDoc, Sought,
};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::{EventId, Kind, KindPolicy, Level};
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::config_log::policy;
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

/// The levels of each period of `config_log`, a row of it for each start of collect. A raise from `meta` leaves the
/// stored rows of the kind with no tags (docs/spec/config.md#change-level), so the level of today does not say that the
/// record has them.
pub(crate) struct Periods(Vec<Option<KindPolicy>>);

impl Periods {
    /// From the values of `config_log.levels`.
    pub(crate) fn of(levels: &[String]) -> Periods {
        Periods(levels.iter().map(|text| policy(text)).collect())
    }

    /// Whether a period stored `kind` with no tags, or has levels that this build does not read.
    fn left_out_tags(&self, kind: u16) -> bool {
        let is_meta = |p: &KindPolicy| p.level(Kind(kind)) == Level::Meta;
        self.0.iter().any(|p| p.as_ref().is_none_or(is_meta))
    }
}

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
        let mut doc = lookup::event(self.door(rest), input, at_ms, Wall.now_ms())
            .await
            .map_err(refused)?
            .doc;
        // An address finds its event by the key of `events`, also while `id_index` lacks it.
        let by_key = matches!(input, Input::Address(_));
        let whole = self.complete(&mut doc, by_key, rest).await;
        whole.map_err(refused)?;
        Ok(doc)
    }

    /// Fills what the lookup leaves out of its document: the marks, read by the key of `events` or by `id_index`, and the
    /// references.
    pub(crate) async fn complete(
        &self,
        doc: &mut EventDoc,
        by_key: bool,
        rest: Rest,
    ) -> Result<(), LookupError> {
        let periods = rest
            .within(async {
                let levels = "SELECT DISTINCT levels FROM bigbrotr.config_log";
                let levels = self.read(levels, "levels of the periods", rest).await?;
                let periods = Periods::of(&levels);
                self.mark(doc, by_key, &periods, rest).await?;
                Ok(periods)
            })
            .await?;
        match CITING.iter().find(|k| !self.has_tags(**k, &periods)) {
            Some(kind) => {
                let word = self.not_known(*kind);
                doc.missing.0.push(("references".to_owned(), word));
            }
            None => doc.references = self.references(&doc.event.id, rest).await?,
        }
        Ok(())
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
        let (door, now_ms) = (self.door(Rest::of(budget)), Wall.now_ms());
        lookup::sightings(door, id, at_ms, now_ms, word, limit, after)
            .await
            .map_err(|e| refused(e, Sought::Event, Some(budget), vec![USE_SQL.to_owned()]))
    }

    /// Fills the marks that the lookup leaves out: `expired` from the tags of the event, the other two from the
    /// requests that the statistics job has read (`deletion`). One of these that is not known is `null`, with its word
    /// in `missing`.
    async fn mark(
        &self,
        doc: &mut EventDoc,
        by_key: bool,
        periods: &Periods,
        rest: Rest,
    ) -> Result<(), LookupError> {
        let event = &doc.event;
        let view = if by_key {
            format!(
                "bb.events_of(author = '{}', kinds = [{}])",
                event.pubkey, event.kind
            )
        } else {
            format!("bb.event_by_id(id = '{}')", event.id)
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
            *mark = self.requested(found, kind, periods);
            if mark.is_none() {
                let word = self.not_known(kind);
                doc.missing.0.push((field.to_owned(), word));
            }
        }
        Ok(())
    }

    /// A mark by a request of the kind `kind`, from what the statistics job has: `None` before its first closed day. No
    /// request found is an answer only where the record has the tags of each stored one
    /// (docs/spec/data.md#current-state, "Levels").
    pub(crate) fn requested(
        &self,
        found: Option<bool>,
        kind: u16,
        periods: &Periods,
    ) -> Option<bool> {
        found.filter(|is_requested| *is_requested || self.has_tags(kind, periods))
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
            if is_null {
                missing.0.push((field.to_owned(), self.not_known(kind)));
            }
        }
        missing
    }

    /// Whether the installation stores the events of this kind and the record has the tags of each.
    pub(crate) fn has_tags(&self, kind: u16, periods: &Periods) -> bool {
        let is_kept = matches!(self.kinds.level(Kind(kind)), Level::Lean | Level::Full);
        is_kept && !periods.left_out_tags(kind)
    }

    /// Why an answer over the tags of the events of this kind is not known.
    pub(crate) fn not_known(&self, kind: u16) -> MissingWord {
        match self.kinds.level(Kind(kind)) {
            Level::Skip => MissingWord::NotCollected,
            _ => MissingWord::NotMeasured,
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

    use bigbrotr_core::doc::Source;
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
            Source {
                name: None,
                npub: None,
            },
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
