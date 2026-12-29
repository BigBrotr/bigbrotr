//! One event (docs/spec/api.md#presence, #res-event, #res-event-relays): its document and the page of its relays. The
//! lookups of the store give the body, the sightings and the presence words of `bb.presence_of`; the core adds what the
//! document has beside them from v0.4: the marks of the event with the requests that set them, and the counts of the
//! stored events that cite it.

use bigbrotr_core::EventId;
use bigbrotr_core::doc::{
    Cost, Costed, EventDoc, EventItem, EventRelaysDoc, Missing, MissingWord, Presence,
    PresenceWord, References, Sought,
};
use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::time::Time;
use bigbrotr_store::Error;
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::lookup::{self, EventRelayFilter, FirstRelays, Head, LookupError, Seen};
use bigbrotr_store::periods::{Of, PeriodRow, Periods};
use bigbrotr_store::pg::rows::marked_day::Locator;

use crate::cost::costed;
use crate::doors::{Rest, USE_SQL, refused, rows};
use crate::walk::Asked;
use crate::{Budget, Query, ReadError};

/// The kind of a deletion request (NIP-09).
pub(crate) const DELETION: u16 = 5;
/// The kind of a request to vanish (NIP-62).
pub(crate) const VANISH: u16 = 62;
/// The kinds that `references` counts: notes, reposts, reactions, reposts of other kinds and zaps.
const CITING: [u16; 5] = [1, 6, 7, 16, 9735];

/// `CITING` as the values of a list in SQL.
fn citing() -> String {
    CITING.map(|kind| kind.to_string()).join(", ")
}

/// An event that `Query::event_found` found. The other parts of its document are two reads for a caller that puts them
/// side by side, both in the time of its one request: `Query::event_seen` and `Query::event_marked`. Its relays are the
/// pages of `Query::event_relays`.
pub struct FoundEvent {
    head: Head,
    rest: Rest,
    /// What it took to find it.
    cost: Cost,
}

impl Costed for FoundEvent {
    fn cost_mut(&mut self) -> &mut Cost {
        &mut self.cost
    }
}

/// What `input` names, for the problem of an event that is not found.
fn sought(input: &Input) -> Sought {
    match input {
        Input::Address(_) => Sought::Coordinate,
        _ => Sought::Event,
    }
}

impl FoundEvent {
    /// The document without the parts of `Query::event_marked` and of `Query::event_seen`.
    pub fn doc(&self) -> &EventDoc {
        self.head.doc()
    }

    /// The same, for a caller that keeps it.
    pub fn into_doc(self) -> EventDoc {
        self.head.into_doc()
    }

    fn refused(&self, e: LookupError) -> ReadError {
        let fix = vec![USE_SQL.to_owned()];
        refused(e, Sought::Event, Some(self.rest.budget), fix)
    }
}

/// Where an event was seen: the parts of its document that say so, and its first relays.
pub struct SeenEvent {
    parts: Seen,
    pub relays: FirstRelays,
}

impl SeenEvent {
    /// The whole document, from `doc`, that of `Query::event_marked`, and the first relays.
    pub fn complete(self, mut doc: EventDoc) -> (EventDoc, FirstRelays) {
        self.parts.fill(&mut doc);
        (doc, self.relays)
    }
}

impl Query {
    /// The event that `input` names, by its id or its address (`bigbrotr event`, `GET /v1/events/{id}`), before its parts
    /// are read. `at_ms` is the instant of its presence, by default `as_of`. An id that is not found is `404` with
    /// `id_index` complete, else `503 index-incomplete`; an unknown address is always `404`, as its body comes from the
    /// key of `events`.
    pub async fn event_found(
        &self,
        input: &Input,
        at_ms: Option<i64>,
        budget: Budget,
    ) -> Result<FoundEvent, ReadError> {
        self.is_open(input)?;
        costed(self, budget, async {
            let rest = Rest::of(budget);
            let head = lookup::event_head(self.door(rest), input, at_ms, Wall.now_ms()).await;
            let refused = |e| refused(e, sought(input), Some(budget), vec![USE_SQL.to_owned()]);
            let head = head.map_err(|e| self.of_id(refused(e)))?;
            let cost = Cost::default();
            Ok(FoundEvent { head, rest, cost })
        })
        .await
    }

    /// Refuses a limit or a cursor that no page of `event_relays` takes, for a door that has not looked for the event yet: a
    /// wrong question has one answer, whether the event is here or not.
    pub fn check_relays(
        &self,
        input: &Input,
        at: Option<Time>,
        filter: &EventRelayFilter,
        limit: u16,
        after: Option<&str>,
    ) -> Result<(), ReadError> {
        rows(limit)?;
        let asked = lookup::relays_cursor(input, at, Wall.now_ms(), filter, after);
        asked.map_err(|e| refused(e, sought(input), None, Vec::new()))
    }

    /// Where the event was seen, and with `first` its first relays too: those that have one of these words, that many, as
    /// `event_relays` gives them.
    pub async fn event_seen(
        &self,
        found: &FoundEvent,
        first: Option<(&[PresenceWord], u16)>,
    ) -> Result<SeenEvent, ReadError> {
        let first = first.map(|(words, limit)| rows(limit).map(|limit| (words, limit)));
        let seen = lookup::event_seen(self.door(found.rest), &found.head, first.transpose()?);
        let seen = seen.await;
        let (mut parts, relays) = seen.map_err(|e| self.of_id(found.refused(e)))?;
        let word = self.lacks_requests(parts.presence(), found.rest).await;
        if let Some(word) = word.map_err(|e| self.of_id(found.refused(e)))? {
            parts = parts.without_requests(word);
        }
        Ok(SeenEvent {
            parts,
            relays: self.give(relays),
        })
    }

    /// The document of the event with its versions, its marks and its references, without the parts of `event_seen`.
    /// `references` is `null`, and `missing` says `over_budget`, when its count does not fit the budget.
    pub async fn event_marked(&self, found: &FoundEvent) -> Result<EventDoc, ReadError> {
        let mut doc = found.doc().clone();
        let versions = lookup::event_versions(self.door(found.rest), &found.head).await;
        (doc.versions, doc.marks.replaced) = versions.map_err(|e| self.of_id(found.refused(e)))?;
        let whole = Box::pin(self.complete(&mut doc, found.rest)).await;
        whole.map_err(|e| self.of_id(found.refused(e)))?;
        Ok(doc)
    }

    /// The id of the event that `input` names: for a coordinate, that of its current version.
    pub async fn id_of(&self, input: &Input, budget: Budget) -> Result<EventId, ReadError> {
        match input {
            Input::Event(id) | Input::Hex(id) => Ok(*id),
            Input::Address(coordinate) => self.current(coordinate, Rest::of(budget)).await,
            Input::Author(_) => Err(ReadError::NotFound {
                what: Sought::Event,
            }),
        }
    }

    /// The id of the current version of `coordinate`.
    pub(crate) async fn current(
        &self,
        coordinate: &Coordinate,
        rest: Rest,
    ) -> Result<EventId, ReadError> {
        if self.hides(coordinate.kind) {
            return Err(ReadError::RestrictedKind);
        }
        let found = lookup::current(self.door(rest), coordinate).await;
        let fix = || vec![USE_SQL.to_owned()];
        found.map_err(|e| refused(e, Sought::Coordinate, Some(rest.budget), fix()))
    }

    /// Fills what the lookup leaves out of its document: the marks, then the references. In turn, as a request has one
    /// slot (`reading::in_a_slot`).
    pub(crate) async fn complete(&self, doc: &mut EventDoc, rest: Rest) -> Result<(), LookupError> {
        let periods = rest.within(self.periods(rest)).await?;
        rest.within(self.mark(doc, &periods, rest)).await?;
        let references = match self.can_count(&periods) {
            Err(word) => Err(word),
            Ok(()) => self.references(&doc.event.id, rest).await?,
        };
        match references {
            Ok(found) => doc.references = Some(found),
            Err(word) => doc.missing.0.push(("references".to_owned(), word)),
        }
        Ok(())
    }

    pub(crate) async fn periods(&self, rest: Rest) -> Result<Periods, LookupError> {
        let rows = self
            .read(Periods::SQL, "levels of the periods", rest)
            .await?;
        self.periods_of(rows).await.map_err(LookupError::Store)
    }

    /// The periods of `rows`, those of `Periods::SQL`, with what the raises say of them.
    pub(crate) async fn periods_of(&self, rows: Vec<PeriodRow>) -> Result<Periods, Error> {
        let periods = Periods::of(rows);
        let Some(runs) = periods.undecided() else {
            return Ok(periods);
        };
        let raises = self.coordination.lock().await.raises(&runs).await?;
        Ok(periods.raised(raises))
    }

    /// The word of `references` where the record can hold an event of a kind that it counts with no tags.
    fn can_count(&self, periods: &Periods) -> Result<(), MissingWord> {
        let mut kinds = CITING.iter();
        kinds.try_for_each(|kind| periods.known(&self.kinds, *kind, Of::Events))
    }

    /// The page of the relays of the event at `at` that `filter` names, with the summary of all of them, after the
    /// cursor `after`, a `next` of this event, filter and `at`. Its cost is also that of `event_found`.
    pub async fn event_relays(
        &self,
        found: &FoundEvent,
        at: Option<Time>,
        filter: &EventRelayFilter,
        limit: u16,
        after: Option<&str>,
    ) -> Result<EventRelaysDoc, ReadError> {
        let FoundEvent { head, rest, cost } = found;
        let page = costed(self, rest.budget, async {
            let limit = rows(limit)?;
            let (door, now_ms) = (self.door(*rest), Wall.now_ms());
            let read = lookup::event_relays(door, head, at, now_ms, filter, limit, after).await;
            if let (Err(LookupError::NoRelay), EventRelayFilter::Relay(url)) = (&read, filter)
                && self.waits(url).await?
            {
                return Err(ReadError::RelayWaits { url: url.clone() });
            }
            let mut doc = read.map_err(|e| self.of_id(found.refused(e)))?;
            let word = self.lacks_requests(doc.presence.as_ref(), *rest).await;
            if let Some(word) = word.map_err(|e| self.of_id(found.refused(e)))? {
                doc.presence = doc.presence.map(Presence::without_requests);
                let field = "presence.gone_by_cause.deleted".to_owned();
                doc.missing.0.push((field, word));
            }
            Ok(self.give(doc))
        });
        let mut page = page.await?;
        page.cost.rows = page
            .cost
            .rows
            .zip(cost.rows)
            .map(|(rows, found)| rows + found);
        page.cost.ms += cost.ms;
        Ok(page)
    }

    /// A mark by a request of the kind `kind`, from what the statistics job has: `None` before its first closed day. No
    /// request found is an answer only where `deletion` can have each stored one (docs/spec/data.md#current-state,
    /// "Levels").
    pub(crate) fn requested(
        &self,
        found: Option<bool>,
        kind: u16,
        periods: &Periods,
    ) -> Option<bool> {
        found.filter(|is_requested| *is_requested || self.knows_requests(kind, periods).is_ok())
    }

    /// The marks that are `null` in some item of a page, with the reason that they share: the installation does not have
    /// each request, or the job has not closed the day on which the item arrived.
    pub(crate) fn unknown_of(&self, items: &[EventItem], asked: Asked) -> Missing {
        let mut missing = Missing::default();
        let [deletions, vanishes] = asked.requests;
        for (field, known, is_null) in [
            (
                "items.marks.deletion_requested",
                deletions,
                items.iter().any(|i| i.marks.deletion_requested.is_none()),
            ),
            (
                "items.marks.vanish_requested",
                vanishes,
                items.iter().any(|i| i.marks.vanish_requested.is_none()),
            ),
        ] {
            if is_null {
                let word = known.err().unwrap_or(MissingWord::NotYet);
                missing.0.push((field.to_owned(), word));
            }
        }
        if items.iter().any(|i| i.relays == Some(None)) {
            let field = "items.relays".to_owned();
            missing.0.push((field, MissingWord::NotRecorded));
        }
        missing
    }

    /// Why the removals of `presence` have no number of `deleted`: some can rest on a request, and `deletion` does not have
    /// the targets of each one.
    async fn lacks_requests(
        &self,
        presence: Option<&Presence>,
        rest: Rest,
    ) -> Result<Option<MissingWord>, LookupError> {
        if !presence.is_some_and(|p| p.gone_by_cause.can_be_deleted()) {
            return Ok(None);
        }
        let periods = rest.within(self.periods(rest)).await?;
        let mut kinds = [DELETION, VANISH].into_iter();
        Ok(kinds.find_map(|kind| self.knows_requests(kind, &periods).err()))
    }

    /// Whether `deletion` has the targets of each stored request of `kind`; else the word.
    pub(crate) fn knows_requests(&self, kind: u16, periods: &Periods) -> Result<(), MissingWord> {
        periods.known(&self.kinds, kind, Of::Table("deletion"))
    }

    /// The stored events that cite `id` (lower-case hex) with an `e` tag, by their rows in `tags`. The word where the
    /// count would not be exact: it does not fit `rest`, or `tags` can lack rows (docs/spec/api.md#read-paths).
    async fn references(
        &self,
        id: &str,
        rest: Rest,
    ) -> Result<Result<References, MissingWord>, LookupError> {
        let look = async || {
            let look = self.coordination.lock().await.look(Locator::Tags).await;
            look.map_err(LookupError::Store)
        };
        // the key of `tags` less the value: an event with two such tags, or with rows not merged yet, counts once
        let sql = format!(
            "SELECT kind, uniqExact(created_at, pk4, id4) FROM bigbrotr.tags \
             WHERE name = 'e' AND value = '{id}' AND kind IN ({}) GROUP BY kind",
            citing()
        );
        let count = async {
            let before = look().await?;
            let counts: Vec<(u16, u64)> = self.read(&sql, "references of the event", rest).await?;
            if before.proves_miss(&look().await?).is_err() {
                return Ok(Err(MissingWord::NotMeasured));
            }
            // An import, or a collect that starts, names a kind at `meta` before its first row: what the count has seen
            // of a writer beside it is whole only if no kind has a name by now.
            if let Err(word) = self.can_count(&self.periods(rest).await?) {
                return Ok(Err(word));
            }
            let of = |kinds: &[u16]| {
                let of = counts.iter().filter(|(kind, _)| kinds.contains(kind));
                of.map(|(_, n)| n).sum()
            };
            Ok(Ok(References {
                cited_by_notes: of(&[1]),
                reactions: of(&[7]),
                reposts: of(&[6, 16]),
                zaps: of(&[9735]),
            }))
        };
        match rest.within(count).await {
            Err(e) if e.limit().is_some() => Ok(Err(MissingWord::OverBudget)),
            count => count,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::Duration;

    use bigbrotr_core::Level;
    use bigbrotr_core::doc::Source;
    use bigbrotr_core::policy::KindPolicy;
    use bigbrotr_store::coordination::Coordination;
    use bigbrotr_store::testkit::TempDb;

    use super::*;
    use crate::{Collect, Relays};

    // Property: `references` is `over_budget` with a budget of one row and with no time left, and the direct count
    // where all of the rows fit. The lookup before it reads more than one row of any event, and refuses such a budget
    // for the whole document (`doors_have_the_budget`), so the test calls the read itself. It is `not_measured`, too,
    // when an import has named a kind at `meta` since the levels were read, before the count: the read looks again
    // after it. Source of truth: the rows of `tags` written here, docs/spec/data.md#import-meta-kinds.
    #[tokio::test]
    async fn references_over_the_budget() {
        let db = TempDb::new().await;
        let id = "ab".repeat(32);
        db.clickhouse()
            .query(&format!(
                "INSERT INTO tags SELECT 'e', '{id}', number, [1, 6, 7, 7, 16, 9735][1 + number % 6], 'aaaa', 'bbbb' \
                 FROM numbers(12)"
            ))
            .execute()
            .await
            .unwrap();
        let reader = db.reader().await;
        let q = Query::new(
            db.store_as(&reader).await,
            Coordination::connect(&db.postgres_url()).await.unwrap(),
            Collect {
                runs: true,
                networks: bigbrotr_core::url::Network::ALL.to_vec(),
                own_hosts: Default::default(),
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
            (budget(1, 3_600), Err(MissingWord::OverBudget)),
            (budget(1_000, 0), Err(MissingWord::OverBudget)),
            (budget(1_000, 3_600), Ok(whole)),
        ] {
            assert_eq!(q.references(&id, rest).await.unwrap(), want);
        }

        db.clickhouse()
            .query("INSERT INTO imports (id, meta_kinds) VALUES (1, [16])")
            .execute()
            .await
            .unwrap();
        let count = q.references(&id, budget(1_000, 3_600)).await.unwrap();
        assert_eq!(count, Err(MissingWord::NotMeasured));
    }
}
