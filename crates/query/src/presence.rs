//! One event (docs/spec/api.md#presence, #res-event, #res-event-relays): its document and the page of its relays. The
//! lookups of the store give the body, the sightings and the presence words of `bb.presence_of`; the core adds what the
//! document has beside them from v0.4: the marks of the event with the requests that set them, and the counts of the
//! stored events that cite it.

use std::collections::HashMap;

use bigbrotr_core::doc::{
    Cost, Costed, EventDoc, EventItem, EventRelaysDoc, Missing, MissingWord, PresenceWord,
    References, Sought,
};
use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::time::Time;
use bigbrotr_core::{EventId, Kind, Level};
use bigbrotr_store::Error;
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::config_log::policy;
use bigbrotr_store::lookup::{self, EventRelayFilter, FirstRelays, Head, LookupError, Seen};
use bigbrotr_store::pg::rows::job::Raises;
use bigbrotr_store::pg::rows::marked_day::Locator;
use serde::Deserialize;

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
/// The kinds whose tags a count of a document reads: those of `CITING`, and the follow lists, the reports and the mute
/// lists of an author.
const TAGGED: [u16; 8] = [1, 3, 6, 7, 16, 1984, 9735, 10_000];

/// What wrote rows into the record and left kinds of `TAGGED`, or the two of a request, at `meta`: a period of
/// `config_log`, from one start of collect to the next, an import, and a prune. A raise from `meta` leaves the stored rows
/// of the kind with no tags (docs/spec/config.md#change-level), so the level of today does not say that the record has
/// them.
pub(crate) struct Periods {
    writers: Vec<Writer>,
    raises: Raises,
    /// When the last removal of an import ended, or its last step so far, in Unix milliseconds; 0: none was removed.
    import_removed: i64,
}

struct Writer {
    /// The kinds that it left at `meta`: every one where that is not known.
    meta: Vec<u16>,
    end: End,
}

/// The time after which the writer wrote no more, in Unix milliseconds, or the import run that has it. `Rebuild`: every
/// event has its tags, and `deletion` lacks some until its next rebuild.
enum End {
    At(i64),
    Import(u16),
    Rebuild,
}

/// A list of kinds as `imports` and `prune_log` name them: a null says that they are not known.
type Named = Vec<Option<u16>>;

/// The `arg` of a prune (docs/spec/data.md#small-record).
#[derive(Default, Deserialize)]
struct Pruned {
    meta: Option<Named>,
    unread: Option<Named>,
    kinds: Option<Named>,
    to: Option<String>,
    marked: Option<bool>,
}

/// A row of `Periods::SQL`: what it is, its text, its number and a time in Unix milliseconds.
pub(crate) type PeriodRow = (String, String, u64, u64);

/// The kinds whose tags an answer can ask for.
fn asked() -> impl Iterator<Item = u16> {
    TAGGED.into_iter().chain([DELETION, VANISH])
}

/// Those of `named`; every one with a null in it.
fn at_meta(named: &Named) -> Vec<u16> {
    let is_named = |kind: &u16| named.iter().any(|n| n.is_none_or(|n| n == *kind));
    asked().filter(is_named).collect()
}

impl Writer {
    /// The writers of `rows`, those of `Periods::SQL`. The kinds at `meta` of an import are in its `imports` row
    /// (docs/spec/data.md#import-meta-kinds); those that the imports removed by a prune left are in the last `prune_log`
    /// row that names them, and a prune to `meta` names its kinds. The prune of the marked events is none of them: it took
    /// the tags of events that their authors deleted or let expire, and the counts are those of the others.
    fn of(rows: Vec<PeriodRow>) -> Vec<Writer> {
        let millis = |ms: u64| i64::try_from(ms).unwrap_or(i64::MAX);
        let (mut starts, mut writers) = (Vec::new(), Vec::new());
        let mut left: Option<(u64, Writer)> = None;
        for (source, text, n, ms) in rows {
            let is_done = source.ends_with(" done");
            match source.split(' ').next().unwrap_or_default() {
                "config" => starts.push((ms, text)),
                "run" => writers.push(Writer {
                    meta: at_meta(&serde_json::from_str(&text).unwrap_or(vec![None])),
                    end: End::Import(u16::try_from(n).unwrap_or(0)),
                }),
                "import" => {
                    let arg: Pruned = serde_json::from_str(&text).unwrap_or_default();
                    writers.push(Writer {
                        meta: at_meta(&arg.unread.unwrap_or_default()),
                        end: End::Rebuild,
                    });
                    let is_last = left.as_ref().is_none_or(|(id, _)| *id < n);
                    if is_last && (is_done || arg.meta.is_some()) {
                        let meta = at_meta(&arg.meta.unwrap_or(vec![None]));
                        let end = End::At(millis(ms));
                        left = Some((n, Writer { meta, end }));
                    }
                }
                _ => {
                    let arg: Pruned = serde_json::from_str(&text).unwrap_or_default();
                    if arg.to.as_deref() == Some("meta") && arg.marked.is_none() {
                        writers.push(Writer {
                            meta: at_meta(&arg.kinds.unwrap_or(vec![None])),
                            end: End::At(if is_done { millis(ms) } else { i64::MAX }),
                        });
                    }
                }
            }
        }
        starts.sort();
        let ends = starts.iter().skip(1).map(|(ms, _)| millis(*ms));
        let ends = ends.chain([i64::MAX]).collect::<Vec<_>>();
        // the levels of a hundred starts are mostly the same, so each is read once, with its last end
        let levels: HashMap<String, i64> = starts.into_iter().map(|(_, l)| l).zip(ends).collect();
        writers.extend(levels.into_iter().map(|(levels, end)| {
            let levels = policy(&levels);
            let is_meta = |kind: &u16| {
                let levels = levels.as_ref();
                levels.is_none_or(|levels| levels.level(Kind(*kind)) == Level::Meta)
            };
            Writer {
                meta: asked().filter(is_meta).collect(),
                end: End::At(end),
            }
        }));
        writers.extend(left.map(|(_, writer)| writer));
        writers.retain(|writer| !writer.meta.is_empty());
        writers
    }
}

impl Periods {
    /// The rows of the writers as they stand: three plain reads, because a rule in SQL costs its plan at each request
    /// (`Writer::of`).
    pub(crate) const SQL: &str = "\
        SELECT 'config', levels, 0, toUInt64(toUnixTimestamp64Milli(at)) FROM bigbrotr.config_log \
        UNION ALL SELECT 'run', toJSONString(meta_kinds), toUInt64(id), 0 FROM bigbrotr.imports FINAL \
        UNION ALL SELECT concat(toString(what), ' ', toString(state)), arg, id, toUInt64(toUnixTimestamp64Milli(updated)) \
        FROM bigbrotr.prune_log FINAL WHERE what IN ('import', 'level')";

    /// Whether the record can lack the tags of a row of `kind`, as at levels that this build does not read: no raise that
    /// is served started after the end of each writer of such rows.
    fn left_out_tags(&self, kind: u16) -> bool {
        self.lacks(kind, false)
    }

    /// The same of `deletion`, which has the tags of a raised request only from its next rebuild on
    /// (docs/spec/statistics.md#level-raise).
    fn left_out_requests(&self, kind: u16) -> bool {
        self.lacks(kind, true)
    }

    /// The time, in Unix milliseconds, before which a count of the requests can lack tags that `deletion` has now, or can
    /// have the requests of an import that was removed: the start of its last rebuild where a writer left a request with
    /// none, or the end of the removal; 0: every count stands.
    pub(crate) fn requests_from(&self) -> i64 {
        let is_request = |kind: &u16| matches!(*kind, DELETION | VANISH);
        let mut writers = self.writers.iter();
        let was_left_out = writers.any(|writer| writer.meta.iter().any(is_request));
        let raised = self.raises.rebuilt.filter(|_| was_left_out).unwrap_or(0);
        raised.max(self.import_removed)
    }

    fn lacks(&self, kind: u16, in_deletion: bool) -> bool {
        let is_read = !in_deletion || self.raises.in_deletion.contains(&kind);
        let served = self.raises.served.get(&kind).filter(|_| is_read);
        self.writers.iter().any(|writer| {
            let is_after = |end: &i64| served.is_some_and(|served| served > end);
            let is_over = match &writer.end {
                End::At(ms) => is_after(ms),
                End::Import(run) => self.raises.ended.get(run).is_some_and(is_after),
                End::Rebuild => !in_deletion || self.raises.is_rebuilt,
            };
            writer.meta.contains(&kind) && !is_over
        })
    }
}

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
        let (parts, relays) = seen.map_err(|e| self.of_id(found.refused(e)))?;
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

    /// The periods of `rows`, those of `Periods::SQL`. Where a writer can have left rows with no tags of a kind that the
    /// installation stores with them today, with the raises that brought them back since.
    pub(crate) async fn periods_of(&self, rows: Vec<PeriodRow>) -> Result<Periods, Error> {
        let removed = rows.iter().filter(|row| row.0.starts_with("import "));
        let removed = removed.map(|row| row.3).max().unwrap_or(0);
        let mut periods = Periods {
            import_removed: i64::try_from(removed).unwrap_or(i64::MAX),
            writers: Writer::of(rows),
            raises: Raises::default(),
        };
        let kinds: Vec<u16> = asked()
            .filter(|kind| self.keeps_tags(*kind) && periods.left_out_requests(*kind))
            .collect();
        if !kinds.is_empty() {
            let runs = periods
                .writers
                .iter()
                .filter_map(|writer| match writer.end {
                    End::Import(run) => Some(run),
                    End::At(_) | End::Rebuild => None,
                });
            let runs: Vec<u16> = runs.collect();
            periods.raises = self.coordination.lock().await.raises(&kinds, &runs).await?;
        }
        Ok(periods)
    }

    /// The word of `references` where the record can hold an event of a kind that it counts with no tags.
    fn can_count(&self, periods: &Periods) -> Result<(), MissingWord> {
        let unknown = CITING.iter().find(|kind| !self.has_tags(**kind, periods));
        unknown.map_or(Ok(()), |kind| Err(self.not_known(*kind)))
    }

    /// The page of the collected relays of the event at `at` that `filter` names, with the summary of all of them, after the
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
            read.map(|doc| self.give(doc))
                .map_err(|e| self.of_id(found.refused(e)))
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
        found.filter(|is_requested| *is_requested || self.has_requests(kind, periods))
    }

    /// The marks that are `null` in some item of a page, with the reason that they share: the installation does not have
    /// each request, or the job has not closed the day on which the item arrived.
    pub(crate) fn unknown_of(&self, items: &[EventItem], asked: Asked) -> Missing {
        let mut missing = Missing::default();
        let [has_deletions, has_vanishes] = asked.has;
        for (field, kind, has, is_null) in [
            (
                "items.marks.deletion_requested",
                DELETION,
                has_deletions,
                items.iter().any(|i| i.marks.deletion_requested.is_none()),
            ),
            (
                "items.marks.vanish_requested",
                VANISH,
                has_vanishes,
                items.iter().any(|i| i.marks.vanish_requested.is_none()),
            ),
        ] {
            if is_null {
                let word = if has {
                    MissingWord::NotYet
                } else {
                    self.not_known(kind)
                };
                missing.0.push((field.to_owned(), word));
            }
        }
        if items.iter().any(|i| i.relays == Some(None)) {
            let field = "items.relays".to_owned();
            missing.0.push((field, MissingWord::NotRecorded));
        }
        missing
    }

    /// Whether the installation stores the events of this kind and the record has the tags of each.
    pub(crate) fn has_tags(&self, kind: u16, periods: &Periods) -> bool {
        self.keeps_tags(kind) && !periods.left_out_tags(kind)
    }

    /// The same for a kind of request and the table `deletion`.
    pub(crate) fn has_requests(&self, kind: u16, periods: &Periods) -> bool {
        self.keeps_tags(kind) && !periods.left_out_requests(kind)
    }

    fn keeps_tags(&self, kind: u16) -> bool {
        matches!(self.kinds.level(Kind(kind)), Level::Lean | Level::Full)
    }

    /// Why an answer over the tags of the events of this kind is not known.
    pub(crate) fn not_known(&self, kind: u16) -> MissingWord {
        match self.kinds.level(Kind(kind)) {
            Level::Skip => MissingWord::NotCollected,
            _ => MissingWord::NotMeasured,
        }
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
