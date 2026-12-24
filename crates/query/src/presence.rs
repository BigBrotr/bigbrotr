//! One event (docs/spec/api.md#presence, #res-event, #res-event-relays): its document and the page of its relays. The
//! lookups of the store give the body, the sightings and the presence words of `bb.presence_of`; the core adds what the
//! document has beside them from v0.4: the marks of the event with the requests that set them, and the counts of the
//! stored events that cite it.

use bigbrotr_core::doc::{
    EventBody, EventDoc, EventItem, EventRelaysDoc, EventRequest, Missing, MissingWord, References,
    Sought,
};
use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::time::Time;
use bigbrotr_core::{EventId, Kind, KindPolicy, Level};
use bigbrotr_store::Error;
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::config_log::policy;
use bigbrotr_store::lookup::{self, EventRelayFilter, FirstRelays, Head, LookupError, Plan, Seen};
use bigbrotr_store::pg::rows::job::Raises;
use bigbrotr_store::pg::rows::marked_day::Locator;

use crate::doors::{Rest, USE_SQL, refused, rows};
use crate::{Budget, Query, ReadError};

/// The kind of a deletion request (NIP-09).
pub(crate) const DELETION: u16 = 5;
/// The kind of a request to vanish (NIP-62).
pub(crate) const VANISH: u16 = 62;
/// The end of a writer that has not ended, in the rows of `Periods::sql`.
const NEVER: u64 = u64::MAX;
/// The kinds that `references` counts: notes, reposts, reactions, reposts of other kinds and zaps.
const CITING: [u16; 5] = [1, 6, 7, 16, 9735];
/// The kinds whose tags a count of a document reads: those of `CITING`, and the follow lists, the reports and the mute
/// lists of an author.
const TAGGED: [u16; 8] = [1, 3, 6, 7, 16, 1984, 9735, 10_000];

/// What wrote rows into the record, each with the levels that it wrote them at: a period of `config_log`, from one
/// start of collect to the next, an import, and a prune. A raise from `meta` leaves the stored rows of the kind with no
/// tags (docs/spec/config.md#change-level), so the level of today does not say that the record has them.
pub(crate) struct Periods {
    writers: Vec<Writer>,
    raises: Raises,
}

struct Writer {
    /// `None`: they are not known.
    levels: Option<KindPolicy>,
    end: End,
}

/// The time after which the writer wrote no more, in Unix milliseconds, or the import run that has it. `Rebuild`: every
/// event has its tags, and `deletion` lacks some until its next rebuild.
enum End {
    At(i64),
    Import(u16),
    Rebuild,
}

/// A row of `Periods::sql`: `until` and a time in Unix milliseconds, `import` and the number of a run, or `unread` and 0,
/// about the levels between them.
pub(crate) type PeriodRow = (String, String, u64);

impl Periods {
    /// The rows of the writers, the levels in the form of `config_log.levels`. The kinds at `meta` of an import are in
    /// its `imports` row (docs/spec/data.md#import-meta-kinds); those that the imports removed by a prune left are in
    /// the last `prune_log` row that names them, and a prune to `meta` names its kinds. The prune of the marked events is
    /// none of them: it took the tags of events that their authors deleted or let expire, and the counts are those of
    /// the others. A list that is not known gives an empty text, which has no level.
    pub(crate) fn sql() -> String {
        let tagged = tagged();
        format!(
            "SELECT source, levels, max(n) FROM (\
               SELECT 'until' AS source, levels, leadInFrame(toUInt64(toUnixTimestamp64Milli(at)), 1, {NEVER}) \
                 OVER (ORDER BY at ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS n \
               FROM bigbrotr.config_log \
               UNION ALL SELECT source, if(has(meta, NULL), '', concat('{{', arrayStringConcat(arrayMap( \
                 k -> concat('\"', toString(k), '\":\"meta\",'), meta)), '\"default\":\"full\"}}')) AS levels, n \
               FROM (SELECT source, n, \
                 arrayFilter(k -> k IS NULL OR k IN ({tagged}, {DELETION}, {VANISH}), kinds) AS meta FROM (\
                 SELECT 'import' AS source, meta_kinds AS kinds, toUInt64(id) AS n FROM bigbrotr.imports FINAL \
                 UNION ALL SELECT 'until', {left}, until FROM (\
                   SELECT arg, toUInt64(toUnixTimestamp64Milli(updated)) AS until FROM bigbrotr.prune_log FINAL \
                   WHERE what = 'import' AND (state = 'done' OR JSONHas(arg, 'meta')) ORDER BY id DESC LIMIT 1) \
                 UNION ALL SELECT 'unread', JSONExtract(arg, 'unread', 'Array(Nullable(UInt16))'), 0 \
                 FROM bigbrotr.prune_log FINAL WHERE what = 'import' \
                 UNION ALL SELECT 'until', {lowered}, \
                   if(state = 'done', toUInt64(toUnixTimestamp64Milli(updated)), {NEVER}) \
                 FROM bigbrotr.prune_log FINAL \
                 WHERE what = 'level' AND JSONExtractString(arg, 'to') = 'meta' AND NOT JSONHas(arg, 'marked'))) \
               WHERE notEmpty(meta)) \
             GROUP BY source, levels, if(source = 'import', n, 0)",
            left = kinds_of("meta"),
            lowered = kinds_of("kinds"),
        )
    }

    /// Whether what a value of `kind` reads can lack the tags of a row, as at levels that this build does not read: no
    /// raise that is served started after the end of each writer of such rows. The marks read `deletion`, which has the
    /// tags of a raised request only from its next rebuild on (docs/spec/statistics.md#level-raise).
    fn left_out_tags(&self, kind: u16) -> bool {
        let is_read = TAGGED.contains(&kind) || self.raises.in_deletion.contains(&kind);
        let served = self.raises.served.get(&kind).filter(|_| is_read);
        self.writers.iter().any(|writer| {
            let is_after = |end: &i64| served.is_some_and(|served| served > end);
            let is_over = match &writer.end {
                End::At(ms) => is_after(ms),
                End::Import(run) => self.raises.ended.get(run).is_some_and(is_after),
                End::Rebuild => self.raises.is_rebuilt,
            };
            let levels = writer.levels.as_ref();
            levels.is_none_or(|levels| levels.level(Kind(kind)) == Level::Meta) && !is_over
        })
    }
}

/// `CITING` as the values of a list in SQL.
fn citing() -> String {
    CITING.map(|kind| kind.to_string()).join(", ")
}

/// `TAGGED` in the same form.
fn tagged() -> String {
    TAGGED.map(|kind| kind.to_string()).join(", ")
}

/// The kinds under `key` of the `arg` of a `prune_log` row; `[NULL]` where it does not name them.
fn kinds_of(key: &str) -> String {
    format!(
        "if(JSONHas(arg, '{key}'), JSONExtract(arg, '{key}', 'Array(Nullable(UInt16))'), [NULL])"
    )
}

/// An event that `Query::event_found` found. Its parts are two reads for a caller that puts them side by side, both in the
/// time of its one request: `Query::event_seen` and `Query::event_marked`.
pub struct FoundEvent {
    head: Head,
    rest: Rest,
}

/// What `input` names, for the problem of an event that is not found.
fn sought(input: &Input) -> Sought {
    match input {
        Input::Address(_) => Sought::Coordinate,
        _ => Sought::Event,
    }
}

impl FoundEvent {
    fn refused(&self, e: LookupError) -> ReadError {
        let fix = vec![USE_SQL.to_owned()];
        refused(e, Sought::Event, Some(self.rest.budget), fix)
    }

    /// The key of the author, in hex.
    pub fn pubkey(&self) -> &str {
        &self.head.doc().event.pubkey
    }
}

/// Where an event was seen: the parts of its document that say so, and its first relays.
pub struct SeenEvent {
    parts: Seen,
    pub relays: FirstRelays,
}

impl SeenEvent {
    /// The document of `Query::event`, from `doc`, that of `Query::event_marked`, and the first relays.
    pub fn complete(self, mut doc: EventDoc) -> (EventDoc, FirstRelays) {
        self.parts.fill(&mut doc);
        (doc, self.relays)
    }
}

impl Query {
    /// The event of `event` before its parts are read (`FoundEvent`).
    pub async fn event_found(
        &self,
        input: &Input,
        at_ms: Option<i64>,
        budget: Budget,
    ) -> Result<FoundEvent, ReadError> {
        self.is_open(input)?;
        let rest = Rest::of(budget);
        let head = lookup::event_head(self.door(rest), input, at_ms, Wall.now_ms()).await;
        let refused = |e| refused(e, sought(input), Some(budget), vec![USE_SQL.to_owned()]);
        let head = head.map_err(|e| self.of_id(refused(e)))?;
        Ok(FoundEvent { head, rest })
    }

    /// Where the event was seen, with its first `limit` relays, whatever their word, as `event_relays` gives them.
    pub async fn event_seen(&self, found: &FoundEvent, limit: u16) -> Result<SeenEvent, ReadError> {
        let FoundEvent { head, rest } = found;
        let seen = lookup::event_seen(self.door(*rest), head, rows(limit)?).await;
        let (parts, relays) = seen.map_err(|e| self.of_id(found.refused(e)))?;
        Ok(SeenEvent {
            parts,
            relays: self.give(relays),
        })
    }

    /// The document of the event with its marks and its references, without the parts of `event_seen`.
    pub async fn event_marked(&self, found: &FoundEvent) -> Result<EventDoc, ReadError> {
        let mut doc = found.head.doc().clone();
        let by_key = found.head.plan() == Plan::Address;
        let whole = self.complete(&mut doc, by_key, found.rest).await;
        whole.map_err(|e| self.of_id(found.refused(e)))?;
        Ok(doc)
    }

    /// One event by id or address (`bigbrotr event`, `GET /v1/events/{id}`), with its presence at `at_ms`, by default
    /// `as_of`. An id that is not found is `404` with `id_index` complete, else `503 index-incomplete`; an unknown
    /// address is always `404`, as its body comes from the key of `events`. `references` is `null`, and
    /// `missing` says `over_budget`, when its count does not fit `budget`, whose time the whole document shares.
    pub async fn event(
        &self,
        input: &Input,
        at_ms: Option<i64>,
        budget: Budget,
    ) -> Result<EventDoc, ReadError> {
        let rest = Rest::of(budget);
        self.is_open(input)?;
        let refused = |e| {
            self.of_id(refused(
                e,
                sought(input),
                Some(budget),
                vec![USE_SQL.to_owned()],
            ))
        };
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
                let periods = self.periods(rest).await?;
                self.mark(doc, by_key, &periods, rest).await?;
                Ok(periods)
            })
            .await?;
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
        let sql = Periods::sql();
        let rows = self.read(&sql, "levels of the periods", rest).await?;
        self.periods_of(rows).await.map_err(LookupError::Store)
    }

    /// The writers of `rows`, those of `Periods::sql`. Where one can have left rows with no tags of a kind that the
    /// installation stores with them today, with the raises that brought them back since.
    pub(crate) async fn periods_of(&self, rows: Vec<PeriodRow>) -> Result<Periods, Error> {
        let writer = |(source, levels, n): PeriodRow| Writer {
            levels: policy(&levels),
            end: match &*source {
                "import" => End::Import(u16::try_from(n).unwrap_or(0)),
                "unread" => End::Rebuild,
                _ => End::At(i64::try_from(n).unwrap_or(i64::MAX)),
            },
        };
        let mut periods = Periods {
            writers: rows.into_iter().map(writer).collect(),
            raises: Raises::default(),
        };
        let kinds = TAGGED.iter().chain(&[DELETION, VANISH]).copied();
        let kinds: Vec<u16> = kinds
            .filter(|kind| self.keeps_tags(*kind) && periods.left_out_tags(*kind))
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

    /// The page of the collected relays of the event `id` at `at` that `filter` names, with the summary of all of them,
    /// after the cursor `after`, a `next` of this event, filter and `at`.
    pub async fn event_relays(
        &self,
        id: &EventId,
        at: Option<Time>,
        filter: &EventRelayFilter,
        limit: u16,
        after: Option<&str>,
        budget: Budget,
    ) -> Result<EventRelaysDoc, ReadError> {
        let limit = rows(limit)?;
        let rest = Rest::of(budget);
        let (door, now_ms) = (self.door(rest), Wall.now_ms());
        let found = lookup::event_relays(door, id, at, now_ms, filter, limit, after).await;
        let fix = || vec![USE_SQL.to_owned()];
        found
            .map(|doc| self.give(doc))
            .map_err(|e| self.of_id(refused(e, Sought::Event, Some(budget), fix())))
    }

    /// Fills the marks that the lookup leaves out: `expired` from the tags of the event, the other two from the
    /// requests that the statistics job has read (`deletion`), and the request that sets each of these. What is not
    /// known is `null`, with its word in `missing`.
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
                doc.missing
                    .0
                    .push((field.to_owned(), self.unmarked(found, kind)));
            }
        }
        for (field, mark, found, kind) in [
            (
                "deletion_request",
                marks.deletion_requested,
                deletion,
                DELETION,
            ),
            ("vanish_request", marks.vanish_requested, vanish, VANISH),
        ] {
            let request = match mark {
                Some(true) => self.request(&doc.event, kind, rest).await?,
                Some(false) => continue,
                None => None,
            };
            if request.is_none() {
                let word = match mark {
                    // the job has read it, and the record has it no more, or without its tags
                    Some(_) => MissingWord::NotMeasured,
                    None => self.unmarked(found, kind),
                };
                doc.missing.0.push((field.to_owned(), word));
            } else if kind == DELETION {
                doc.deletion_request = request;
            } else {
                doc.vanish_request = request;
            }
        }
        Ok(())
    }

    /// The newest valid request of the kind `kind` of the author that marks `event`, by the time that `deletion` keeps
    /// of it, then the lowest id. `None` when the record does not hold it with its tags.
    async fn request(
        &self,
        event: &EventBody,
        kind: u16,
        rest: Rest,
    ) -> Result<Option<EventRequest>, LookupError> {
        let (id, author, at) = (&event.id, &event.pubkey, event.created_at);
        // The coordinate stays inside the engine: its `d` is a text of the event, of any length.
        let (tag, named) = if kind == VANISH {
            (
                "t[1] = 'relay' AND t[2] = 'ALL_RELAYS'".to_owned(),
                "tk = 'v' AND scope = '' AND target = author".to_owned(),
            )
        } else {
            (
                format!(
                    "t[1] = 'e' AND t[2] = '{id}' \
                     OR t[1] = 'a' AND coordinate != '' AND t[2] = coordinate AND created_at >= {at}"
                ),
                format!(
                    "(tk = 'e' AND target = unhex('{id}') \
                      OR tk = 'a' AND coordinate != '' AND target = coordinate AND del_ca >= {at})"
                ),
            )
        };
        let class = Kind(event.kind).class();
        let coordinate = match class {
            Some(KindClass::Replaceable) => format!("'{}:{author}:'", event.kind),
            Some(KindClass::Addressable) => format!(
                "(SELECT concat('{}:{author}:', arrayFirst(t -> t[1] = 'd', tags)[2]) FROM bigbrotr.events \
                  WHERE kind = {0} AND pubkey = unhex('{author}') AND created_at = {at} AND id = unhex('{id}') LIMIT 1)",
                event.kind
            ),
            _ => "''".to_owned(),
        };
        let sql = format!(
            "WITH {coordinate} AS coordinate \
             SELECT lower(hex(id)), created_at FROM bigbrotr.events \
             WHERE kind = {kind} AND pubkey = unhex('{author}') \
               AND created_at = (SELECT max(del_ca) FROM bigbrotr.deletion WHERE author = unhex('{author}') AND {named}) \
               AND arrayExists(t -> {tag}, tags) \
             ORDER BY id LIMIT 1"
        );
        let found: Vec<(String, u64)> = self.read(&sql, "request of a mark", rest).await?;
        let of = |(id, created_at)| EventRequest { id, created_at };
        Ok(found.into_iter().next().map(of))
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

    /// Why the mark by a request of the kind `kind` is not known, with what the statistics job has: it has not closed a
    /// day, or some request has no tags.
    fn unmarked(&self, found: Option<bool>, kind: u16) -> MissingWord {
        if found.is_none() && self.keeps_tags(kind) {
            MissingWord::NotYet
        } else {
            self.not_known(kind)
        }
    }

    /// The marks that are `null` in some item of a page, with the reason that they share.
    pub(crate) fn unknown_of(&self, items: &[EventItem]) -> Missing {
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
