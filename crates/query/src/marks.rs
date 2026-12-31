//! The marks of one event (docs/spec/api.md#res-event), read from the record as it is now: its expiration, and the requests
//! of its author that cover it, a kind 5 through `tags` and a kind 62 by the key of `events`. `deletion` tells of those
//! that the statistics job read and the record holds no more. The items of a list have their marks by requests from
//! `deletion` alone (`walk/marks.rs`).

use bigbrotr_core::Kind;
use bigbrotr_core::doc::{EventBody, EventDoc, EventRequest, MissingWord};
use bigbrotr_core::policy::KindClass;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::periods::{Of, Periods};

use crate::Query;
use crate::doors::Rest;
use crate::presence::{DELETION, VANISH};
use crate::walk::now_s;

/// The most times of requests that one statement takes: their text is far under the 256 KiB of `max_query_size`. An event
/// has more only when a stranger made keys that begin alike.
const TIMES: usize = 5_000;

/// A row of a read here: `expired`, `deletion` or `vanish`; the id of the request, empty for one of `deletion`; its
/// `created_at`, or for `expired` whether it is true.
type Row = (String, String, u64);

/// The newest valid request in the record, and whether `deletion` has one. The word: why the record tells nothing.
struct Requested {
    now: Result<Option<EventRequest>, MissingWord>,
    was: bool,
}

/// The coordinate of `event` in SQL, `''` for a kind that has none. It stays inside the engine: its `d` is a text of the
/// event, of any length.
fn coordinate(event: &EventBody) -> String {
    let (kind, author) = (event.kind, &event.pubkey);
    match Kind(kind).class() {
        Some(KindClass::Replaceable) => format!("'{kind}:{author}:'"),
        Some(KindClass::Addressable) => format!(
            "(SELECT concat('{kind}:{author}:', arrayFirst(t -> t[1] = 'd', tags)[2]) FROM bigbrotr.events \
              WHERE {} LIMIT 1)",
            key(event)
        ),
        _ => "''".to_owned(),
    }
}

/// The condition on the key of `events` that finds `event` alone.
fn key(event: &EventBody) -> String {
    format!(
        "kind = {} AND pubkey = unhex('{}') AND created_at = {} AND id = unhex('{}')",
        event.kind, event.pubkey, event.created_at, event.id
    )
}

/// The expiration, what `deletion` has of the event, and the newest kind 62 of the author that covers it. No row
/// `expired`: the record holds the event no more.
fn stored(event: &EventBody) -> String {
    let (id, author, at) = (&event.id, &event.pubkey, event.created_at);
    // a request to delete a request has no effect
    let deletion = if event.kind == DELETION {
        String::new()
    } else {
        format!(
            " OR tk = 'e' AND target = unhex('{id}') \
              OR tk = 'a' AND coordinate != '' AND target = coordinate AND del_ca >= {at}"
        )
    };
    format!(
        "WITH {coordinate} AS coordinate \
         SELECT 'expired', '', toUInt64(match(arrayFirst(t -> t[1] = 'expiration', tags)[2] AS expiration, \
                                              '^0*[1-9][0-9]{{0,18}}$') \
                                        AND toUInt64OrZero(expiration) <= {now}) \
         FROM bigbrotr.events WHERE {key} LIMIT 1 \
         UNION ALL SELECT if(tk = 'v', 'vanish', 'deletion'), '', max(del_ca) FROM bigbrotr.deletion \
         WHERE author = unhex('{author}') AND scope = '' \
           AND (tk = 'v' AND target = unhex('{author}') AND del_ca >= {at}{deletion}) GROUP BY 1 \
         UNION ALL SELECT * FROM (\
           SELECT 'vanish', lower(hex(id)), created_at FROM bigbrotr.events \
           WHERE kind = {VANISH} AND pubkey = unhex('{author}') AND created_at >= {at} \
             AND arrayExists(t -> t[1] = 'relay' AND t[2] = 'ALL_RELAYS', tags) \
           ORDER BY created_at DESC, id LIMIT 1)",
        coordinate = coordinate(event),
        key = key(event),
        now = now_s(),
    )
}

/// The times of the kind 5 whose tags name the event, by `tags`; `pk4` is the start of an author and not one, so another
/// author can have one of them.
fn times(event: &EventBody) -> String {
    let (id, author, at) = (&event.id, &event.pubkey, event.created_at);
    let of_author = format!("kind = {DELETION} AND pk4 = substring(unhex('{author}'), 1, 4)");
    format!(
        "WITH {coordinate} AS coordinate \
         SELECT DISTINCT created_at FROM (\
           SELECT created_at FROM bigbrotr.tags WHERE name = 'e' AND value = '{id}' AND {of_author} \
           UNION ALL SELECT created_at FROM bigbrotr.tags \
           WHERE name = 'a' AND coordinate != '' AND value = coordinate AND created_at >= {at} AND {of_author}) \
         LIMIT {limit}",
        coordinate = coordinate(event),
        limit = TIMES + 1,
    )
}

/// The newest kind 5 of the author at one of `times` whose tags name the event, by the key of `events`.
fn deletion(event: &EventBody, times: &[u64]) -> String {
    let (id, author, at) = (&event.id, &event.pubkey, event.created_at);
    let times: Vec<String> = times.iter().map(u64::to_string).collect();
    format!(
        "WITH {coordinate} AS coordinate \
         SELECT 'deletion', lower(hex(id)), created_at FROM bigbrotr.events \
         WHERE kind = {DELETION} AND pubkey = unhex('{author}') AND created_at IN ({times}) \
           AND arrayExists(t -> t[1] = 'e' AND t[2] = '{id}' \
                                OR t[1] = 'a' AND coordinate != '' AND t[2] = coordinate AND created_at >= {at}, tags) \
         ORDER BY created_at DESC, id LIMIT 1",
        coordinate = coordinate(event),
        times = times.join(", "),
    )
}

/// The request of the kind `what` in `rows`.
fn request(rows: &[Row], what: &str) -> Option<EventRequest> {
    let of = rows.iter().find(|(w, id, _)| w == what && !id.is_empty());
    of.map(|(_, id, created_at)| EventRequest {
        id: id.clone(),
        created_at: *created_at,
    })
}

impl Query {
    /// Fills the marks that the lookup leaves out, the request that sets each of the two by a request, and the time up to
    /// which no request found is none. What is not known is `null`, with its word in `missing`.
    pub(crate) async fn mark(
        &self,
        doc: &mut EventDoc,
        periods: &Periods,
        rest: Rest,
    ) -> Result<(), LookupError> {
        // before the reads: they have every request of the epochs up to there
        let as_of = self.store.as_of_ms().await.map_err(LookupError::Store)?;
        let stored = stored(&doc.event);
        let rows: Vec<Row> = self.read(&stored, "marks of the event", rest).await?;
        let now = self.deletion(&doc.event, rest).await?;
        let was = |what: &str| rows.iter().any(|(w, id, _)| w == what && id.is_empty());
        let Some((_, _, expired)) = rows.iter().find(|(what, ..)| what == "expired") else {
            // a prune took the event after the lookup, and nothing is known of its marks
            return Ok(());
        };
        doc.marks.expired = Some(*expired > 0);
        doc.marks_as_of_ms = as_of;
        let deletion = Requested {
            now,
            was: was("deletion"),
        };
        let vanish = Requested {
            now: Ok(request(&rows, "vanish")),
            was: was("vanish"),
        };
        let deletion = self.told(deletion, DELETION, periods);
        let vanish = self.told(vanish, VANISH, periods);
        doc.marks.deletion_requested = deletion.0;
        doc.marks.vanish_requested = vanish.0;
        for (field, word) in [
            (
                "marks.deletion_requested",
                deletion.0.is_none().then_some(&deletion.1),
            ),
            (
                "marks.vanish_requested",
                vanish.0.is_none().then_some(&vanish.1),
            ),
            ("deletion_request", Some(&deletion.1)),
            ("vanish_request", Some(&vanish.1)),
        ] {
            if let Some(Err(word)) = word {
                doc.missing.0.push((field.to_owned(), *word));
            }
        }
        doc.deletion_request = deletion.1.ok().flatten();
        doc.vanish_request = vanish.1.ok().flatten();
        Ok(())
    }

    /// The mark by the requests of `kind`, and the request, `Ok(None)` where the mark is `false`. No request found is an
    /// answer only where the record has the tags of each stored one (docs/spec/data.md#current-state, "Levels").
    fn told(
        &self,
        Requested { now, was }: Requested,
        kind: u16,
        periods: &Periods,
    ) -> (Option<bool>, Result<Option<EventRequest>, MissingWord>) {
        match now {
            Ok(Some(request)) => (Some(true), Ok(Some(request))),
            // the job has read it, and the record has it no more, or without its tags
            Ok(None) if was => (Some(true), Err(MissingWord::NotMeasured)),
            Err(word) if was => (Some(true), Err(word)),
            now => match periods.known(&self.kinds, kind, Of::Events).and(now) {
                Ok(_) => (Some(false), Ok(None)),
                Err(word) => (None, Err(word)),
            },
        }
    }

    /// The request to delete `event` that the record has. The word where the read does not tell: it does not fit `rest`, or
    /// `tags` can lack rows (docs/spec/api.md#read-paths).
    async fn deletion(
        &self,
        event: &EventBody,
        rest: Rest,
    ) -> Result<Result<Option<EventRequest>, MissingWord>, LookupError> {
        if event.kind == DELETION {
            return Ok(Ok(None));
        }
        let look = async || {
            let look = self.coordination.lock().await.look(Locator::Tags).await;
            look.map_err(LookupError::Store)
        };
        let before = look().await?;
        let reads = async {
            let times: Vec<u64> = self.read(&times(event), "times of a request", rest).await?;
            if times.len() > TIMES {
                return Ok(Err(MissingWord::OverBudget));
            }
            if times.is_empty() {
                return Ok(Ok(None));
            }
            let sql = deletion(event, &times);
            let rows: Vec<Row> = self.read(&sql, "request to delete", rest).await?;
            Ok(Ok(request(&rows, "deletion")))
        };
        let found = match reads.await {
            Err(e) if LookupError::limit(&e).is_some() => return Ok(Err(MissingWord::OverBudget)),
            Err(e) => return Err(e),
            Ok(Err(word)) => return Ok(Err(word)),
            Ok(Ok(found)) => found,
        };
        if found.is_none() && before.proves_miss(&look().await?).is_err() {
            return Ok(Err(MissingWord::NotMeasured));
        }
        Ok(Ok(found))
    }
}
