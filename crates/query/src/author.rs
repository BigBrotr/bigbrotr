//! One author (docs/spec/api.md#res-author): the profile, the counts, the relays that the author declares with the
//! outbox check, and the relays where the events are. The profile, the follows and the list of relays are read from the
//! events of the key, so one of a minute ago is there. The numbers of the statistics tables are of one insert day, the
//! last that is whole in all of them. The outbox check is one statement (`sql/outbox.sql`), so a day that closes beside
//! it changes no part of it alone.

mod graph;
mod holders;
mod written;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use bigbrotr_core::doc::{
    AuthorDoc, AuthorEvents, AuthorFormat, AuthorMarked, CHECKED_EVENTS, DeclaredRelay, FoundOn,
    KindEvents, Link, Marker, Missing, MissingWord, OutboxReason, Profile, Sought, Stored, share,
};
use bigbrotr_core::nip19::Coordinate;
use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_core::time::Partition;
use bigbrotr_core::{Kind, Level, PubKey, url};
use bigbrotr_store::locator::{Locator, Look};
use bigbrotr_store::lookup::{LookupError, RelayPlace};
use clickhouse::Row;
use serde::Deserialize;
use tokio::sync::OnceCell;

use crate::author::holders::restricted;
use crate::author::written::Written;
use crate::doors::{Rest, USE_SQL, refused};
use crate::error::date;
use crate::presence::{DELETION, VANISH};
use crate::provenance::{Days, is_in};
use crate::{Budget, Query, ReadError};

const PROFILE: u16 = 0;
pub(crate) const FOLLOWS: u16 = 3;
const RELAY_LIST: u16 = 10_002;
/// The statistics tables of the document, all of the day job.
const TABLES: [&str; 8] = [
    "author_counts",
    "author_kind",
    "author_relay",
    "current",
    "deletion",
    "list_span",
    "relay_declared",
    "write_relay_span",
];

/// One row of `outbox.sql`: the events of the 90 days that pass each test and every one before it.
#[derive(Debug, Row, Deserialize)]
struct Checked {
    url: String,
    marker: String,
    collected: bool,
    declared: u64,
    recorded: u64,
    kept: u64,
    covered: u64,
    expected: u64,
    seen: u64,
    declared_since: Option<u64>,
}

/// A relay where events of the author are.
#[derive(Debug, Row, Deserialize)]
struct Held {
    id: u32,
    url: String,
    events: u64,
    declared: Option<bool>,
    declared_share: Option<f64>,
    /// The first insert day.
    first: u16,
}

/// The kinds that a key has stored events of, each with the level of the newest one up to the last closed day.
type StoredKinds = BTreeMap<u16, Option<Stored>>;

/// The kinds of an author whose newest event is in one month, `OF_MONTH` at most.
type OfMonth = Vec<KindRow>;

/// The months of one statement for the levels (start value): `events` is opened for each, so the time of the request ends
/// between two statements with the levels of those before.
const STEP: usize = 4;

/// The kinds of one month in a statement for the levels: each takes at most 106 bytes of its text, which the engine takes up
/// to 262,144 bytes long (`max_query_size`), and an author can sign events of every kind in one month.
const OF_MONTH: usize = 500;

/// The most events of an author whose marks are counted (start value): the count reads the tags of each, so of more of them
/// it would only take the time of the parts that come after it.
const MARKED: u64 = 500_000;

/// The current version of a kind of the author.
#[derive(Debug, Row, Deserialize)]
struct Winner {
    kind: u16,
    id: String,
    created_at: u64,
    level: String,
    content: String,
    /// The stored versions of the profile.
    versions: u64,
    follows: u64,
    /// The value and the marker of each `r` tag.
    relays: Vec<(String, String)>,
}

/// The reads of one author inside one request.
struct Author<'a> {
    q: &'a Query,
    pubkey: PubKey,
    /// The key as SQL.
    key: String,
    /// Its first 8 bytes, the author of `by_author` and `author_relay`, as SQL.
    pk8: String,
    rest: Rest,
    by_kind: OnceCell<Vec<KindRow>>,
    written: OnceCell<Written>,
}

impl Query {
    /// The author `pubkey` (`bigbrotr author`, `GET /v1/authors/{pubkey}`). A key with no stored event is `404
    /// not-found` when `by_author` is complete, else `503 index-incomplete`.
    pub async fn author(&self, pubkey: &PubKey, budget: Budget) -> Result<AuthorDoc, ReadError> {
        let rest = Rest::of(budget);
        let as_of_ms = self.as_of().await?;
        let author = Author::of(self, pubkey, rest);
        let refused = |e| refused(e, Sought::Author, Some(budget), vec![USE_SQL.to_owned()]);
        let doc = rest.within(author.document(hex::encode(pubkey.0), as_of_ms));
        let (mut doc, day, unread) = doc.await.map_err(refused)?;
        let place = author.place(day, &doc, refused).await?;
        place.into_document(&mut doc);
        match author.months(doc.one_time_key).await.map_err(refused)? {
            Ok(months) => doc.months = Some(months),
            Err(word) => doc.missing.0.push(("months".to_owned(), word)),
        }
        let counted = day.zip(doc.events.as_ref().map(|events| events.total));
        let day = counted.map(|(day, _)| day);
        let marked = author.marked(counted, doc.one_time_key).await;
        let (marked, words) = marked.map_err(refused)?;
        doc.marked = marked;
        let words = words.into_iter().map(|(field, w)| (field.to_owned(), w));
        doc.missing.0.extend(words);
        let no_list = doc.missing.0.iter().find(|(of, _)| of == "relay_list");
        let no_list = no_list.map(|(_, word)| *word);
        let mut absent = |field: &str, word| doc.missing.0.push((field.to_owned(), word));
        let held = author.relays_per_event(day, doc.one_time_key).await;
        let held = held.map_err(refused)?;
        doc.relays_per_event = held.map_err(|word| absent("relays_per_event", word)).ok();
        // what an earlier list declares stands
        let none = doc.relays_per_event.as_mut();
        if let Some((held, word)) = none.filter(|held| held.declared == Some(0)).zip(no_list) {
            (held.declared, held.on_no_declared) = (None, None);
            for field in ["declared", "on_no_declared"] {
                absent(&format!("relays_per_event.{field}"), word);
            }
        }
        let asked = author.deletions().await.map_err(refused)?;
        doc.deletions = asked.map_err(|word| absent("deletions", word)).ok();
        author
            .add_levels(&unread, &mut doc)
            .await
            .map_err(refused)?;
        Ok(self.give(doc))
    }

    /// The field `profile` of the document of `pubkey`, alone: the name beside an event.
    pub async fn profile(
        &self,
        pubkey: &PubKey,
        budget: Budget,
    ) -> Result<Option<Profile>, ReadError> {
        let rest = Rest::of(budget);
        let author = Author::of(self, pubkey, rest);
        let one = async {
            let (mut winners, _) = author.winners(&[PROFILE]).await?;
            winners.remove(&PROFILE).map(profile).transpose()
        };
        let fix = vec![USE_SQL.to_owned()];
        rest.within(one)
            .await
            .map_err(|e| refused(e, Sought::Author, Some(budget), fix))
    }

    /// Whether an event of `pubkey` is stored; `503 index-incomplete` when a miss would prove nothing.
    pub(crate) async fn has_author(&self, pubkey: &PubKey, rest: Rest) -> Result<bool, ReadError> {
        let author = Author::of(self, pubkey, rest);
        match rest.within(Box::pin(author.stored())).await {
            Ok(_) => Ok(true),
            Err(LookupError::NotFound) => Ok(false),
            Err(e) => Err(refused(
                e,
                Sought::Author,
                Some(rest.budget),
                vec![USE_SQL.to_owned()],
            )),
        }
    }
}

/// The `created_at`, the kind and the first eight bytes of the id of an event, in hex.
type Oldest = (u64, u16, String);

/// The oldest of the newest events that the outbox check counts and the one after it, where there is one.
#[derive(Debug, Row, Deserialize)]
struct Newest {
    oldest: Vec<Oldest>,
    /// Whether the author has events that this read did not look at.
    has_more: bool,
}

/// The events of one kind of the author, as the daily job counted them.
#[derive(Clone, Copy, Debug, Row, Deserialize)]
struct KindRow {
    kind: u16,
    events: u64,
    /// The first and the last `created_at`.
    first: u64,
    last: u64,
    is_one_time: bool,
}

/// The kinds of `by_kind` by the month of their newest event, the newest month first, a month of many in pieces.
fn newest_first(by_kind: &[KindRow]) -> Vec<OfMonth> {
    let mut kinds = by_kind.to_vec();
    kinds.sort_unstable_by_key(|k| Reverse(k.last));
    let months = kinds.chunk_by(|a, b| Partition::of(a.last) == Partition::of(b.last));
    let pieces = months.flat_map(|month| month.chunks(OF_MONTH));
    pieces.map(<[KindRow]>::to_vec).collect()
}

impl<'a> Author<'a> {
    fn of(q: &'a Query, pubkey: &PubKey, rest: Rest) -> Author<'a> {
        let hex = hex::encode(pubkey.0);
        Author {
            q,
            pubkey: *pubkey,
            key: format!("unhex('{hex}')"),
            pk8: format!("unhex('{}')", hex.get(..16).unwrap_or_default()),
            rest,
            by_kind: OnceCell::new(),
            written: OnceCell::new(),
        }
    }

    /// The document without `months`, `marked`, the parts of the graph (`place`) and those of `holders`, its last closed
    /// insert day, and the kinds whose level it does not have yet.
    async fn document(
        &self,
        pubkey: String,
        as_of_ms: i64,
    ) -> Result<(AuthorDoc, Option<u16>, Vec<OfMonth>), LookupError> {
        let by_kind = self.kinds().await?;
        let (mut winners, seen) = self.winners(&[PROFILE, FOLLOWS, RELAY_LIST]).await?;
        // a version of these is stored, so the key is none with one-time events alone
        let (stored, unread) = match seen.is_empty() {
            true => self.stored().await?,
            false => (StoredKinds::new(), newest_first(by_kind)),
        };
        let one_time_key =
            seen.is_empty() && stored.keys().all(|kind| Kind(*kind).has_one_time_key());
        let day = self.q.last_day(&TABLES, self.rest).await?.ok();
        let off = self.q.unrecorded_days(self.rest).await?;
        let mut missing = Vec::new();

        // a key that has other kinds is counted without its events of the one-time kinds (docs/spec/README.md#vocabulary)
        let kinds = by_kind.iter().filter(|k| one_time_key || !k.is_one_time);
        let kinds = kinds.map(|k| {
            let of = KindEvents {
                kind: k.kind,
                events: k.events,
                level: stored.get(&k.kind).copied().flatten(),
            };
            (of, k.first, k.last)
        });
        let kinds: Vec<(KindEvents, u64, u64)> = kinds.collect();
        let events = kinds.iter().map(|(k, first, last)| AuthorEvents {
            total: k.events,
            first_created_at: *first,
            last_created_at: *last,
        });
        let events = events.reduce(|a, b| AuthorEvents {
            total: a.total + b.total,
            first_created_at: a.first_created_at.min(b.first_created_at),
            last_created_at: a.last_created_at.max(b.last_created_at),
        });
        if events.is_none() {
            missing.push(("events", MissingWord::NotYet));
            missing.push(("kinds", MissingWord::NotYet));
        }

        let profile = match winners.remove(&PROFILE) {
            Some(w) => Some(profile(w)?),
            None => {
                missing.extend(self.absent("profile", PROFILE, &seen));
                None
            }
        };
        let mut with_tags = |field, kind| match winners.remove(&kind) {
            Some(w) if w.level != "meta" => Some(w),
            Some(_) => {
                missing.push((field, MissingWord::NotMeasured));
                None
            }
            None => {
                missing.extend(self.absent(field, kind, &seen));
                None
            }
        };
        let follows = with_tags("follows", FOLLOWS).map(|w| w.follows);
        let mut checked_from = None;
        let relay_list = match with_tags("relay_list", RELAY_LIST) {
            Some(list) => {
                let (checked, why) = match day {
                    Some(day) => match self.outbox(day, &off, by_kind).await? {
                        Some((checked, from)) => {
                            checked_from = from;
                            (checked, OutboxReason::NotYet)
                        }
                        None => (Vec::new(), OutboxReason::OverBudget),
                    },
                    None => (Vec::new(), OutboxReason::NotYet),
                };
                Some(declared_relays(list.relays, checked, why))
            }
            None => None,
        };

        let found_on = match day {
            // the job has none by its rule: `[]` would read as "found nowhere"
            _ if one_time_key => Err(MissingWord::NotMeasured),
            Some(day) if events.is_some() => {
                if self.has_unrecorded(day, &off).await? {
                    Err(MissingWord::NotRecorded)
                } else {
                    Ok(self.found_on(day).await?)
                }
            }
            _ => Err(MissingWord::NotYet),
        };
        let found_on = found_on
            .map_err(|word| missing.push(("found_on", word)))
            .ok();
        if found_on.iter().flatten().any(|f| f.declared.is_none()) {
            let of_list = missing.iter().find(|(field, _)| *field == "relay_list");
            let word = match of_list {
                Some((_, word)) => Some(*word),
                // a list that came after the last closed day
                None => relay_list.as_ref().map(|_| MissingWord::NotYet),
            };
            missing.extend(word.map(|word| ("found_on.declared", word)));
        }

        let link = Link::to(format!("/v1/authors/{pubkey}"));
        let doc = AuthorDoc {
            format: AuthorFormat::V1,
            pubkey,
            profile,
            kinds: events.map(|_| kinds.into_iter().map(|(k, ..)| k).collect()),
            events,
            marked: None,
            follows,
            restricted_kinds: self.q.left_out(&[]),
            one_time_key,
            last: "90d".to_owned(),
            checked_from,
            relay_list,
            found_on,
            relays_per_event: None,
            deletions: None,
            months: None,
            rank: None,
            rank_state: None,
            counts: None,
            follows_change: None,
            complete_to: day.map(|day| date(day.into())),
            missing: Missing(
                missing
                    .into_iter()
                    .map(|(field, word)| (field.to_owned(), word))
                    .collect(),
            ),
            as_of_ms,
            links: link.into(),
        };
        Ok((doc, day, unread))
    }

    /// Why no current version of `kind` is known, for `missing`; none when the author has none.
    fn absent(
        &self,
        field: &'static str,
        kind: u16,
        seen: &BTreeSet<u16>,
    ) -> Option<(&'static str, MissingWord)> {
        let is_skipped = self.q.kinds.level(Kind(kind)) == Level::Skip;
        (is_skipped && !seen.contains(&kind)).then_some((field, MissingWord::NotCollected))
    }

    async fn look(&self) -> Result<Look, LookupError> {
        let look = self
            .q
            .coordination
            .lock()
            .await
            .look(Locator::ByAuthor)
            .await;
        look.map_err(LookupError::Store)
    }

    /// Kinds of the stored events, by the full key: of those up to the last closed day, and of the later ones enough to tell
    /// a one-time key from every other one, with the levels that this read has; and the kinds that it did not come to.
    /// `NotFound` for a key with no stored event.
    async fn stored(&self) -> Result<(StoredKinds, Vec<OfMonth>), LookupError> {
        let (key, pk8) = (&self.key, &self.pk8);
        let mut stored = StoredKinds::new();
        let mut unread = newest_first(self.kinds().await?);
        while !unread.is_empty() {
            let step = unread.drain(..unread.len().min(STEP));
            stored.extend(self.levels(step.as_slice()).await?);
            drop(step);
            if stored.keys().any(|kind| !Kind(*kind).has_one_time_key()) {
                return Ok((stored, unread));
            }
        }
        // Nothing yet, or events of one-time keys alone: every event of the key decides.
        let before = self.look().await?;
        let every = format!(
            "SELECT DISTINCT kind FROM bigbrotr.events WHERE pubkey = {key} AND kind IN ( \
               SELECT kind FROM bigbrotr.by_author WHERE pk8 = {pk8} \
               UNION DISTINCT SELECT kind FROM bigbrotr.author_kind WHERE pubkey = {key}){}",
            self.written().await?.in_months()
        );
        let kinds: Vec<u16> = self
            .q
            .read(&every, "stored kinds of the author", self.rest)
            .await?;
        if kinds.is_empty() {
            let of = format!("pk4 = substring({pk8}, 1, 4)");
            self.q.lacks(&before, &of, self.rest).await?;
            return Err(LookupError::NotFound);
        }
        for kind in kinds {
            stored.entry(kind).or_default();
        }
        Ok((stored, unread))
    }

    /// The level of the newest event of each kind of `months` that is stored. A part of any month is read for each kind that
    /// is asked with those of the month, as the key of `events` has the time after the author: so each kind is asked in
    /// its own month alone.
    async fn levels(&self, months: &[OfMonth]) -> Result<StoredKinds, LookupError> {
        let months = months.iter().map(|month| {
            let keys = month.iter();
            let keys = keys.map(|k| format!("({}, {}, {})", k.kind, self.key, k.last));
            format!(
                "SELECT kind, ver, id, level FROM bigbrotr.events WHERE (kind, pubkey, created_at) IN ({})",
                Vec::from_iter(keys).join(", ")
            )
        });
        let sql = format!(
            "SELECT kind, toString(argMax(level, (ver, id))) AS level FROM ({}) GROUP BY kind",
            Vec::from_iter(months).join(" UNION ALL ")
        );
        let what = "newest kinds of the author";
        let rows: Vec<(u16, String)> = self.q.read(&sql, what, self.rest).await?;
        let rows = rows.into_iter();
        let levels = rows.map(|(kind, level)| Ok((kind, Some(level_of(&level)?))));
        levels.collect()
    }

    /// Adds the levels of the kinds of `unread` to `doc`, in the time that all its other parts left.
    async fn add_levels(&self, unread: &[OfMonth], doc: &mut AuthorDoc) -> Result<(), LookupError> {
        let kinds = &mut doc.kinds;
        let read = async {
            for step in unread.chunks(STEP) {
                let levels = self.levels(step).await?;
                for of in kinds.iter_mut().flatten() {
                    of.level = levels.get(&of.kind).copied().unwrap_or(of.level);
                }
            }
            Ok(())
        };
        match self.rest.within(read).await {
            Err(e) if e.limit().is_some() => {
                let word = ("kinds.level".to_owned(), MissingWord::OverBudget);
                doc.missing.0.push(word);
                Ok(())
            }
            read => read,
        }
    }

    /// The events per kind up to the last closed day, the most first.
    async fn kinds(&self) -> Result<&[KindRow], LookupError> {
        let kinds = self.by_kind.get_or_try_init(|| self.kinds_read()).await?;
        Ok(kinds)
    }

    async fn kinds_read(&self) -> Result<Vec<KindRow>, LookupError> {
        let sql = format!(
            "SELECT kind, sum(n) AS events, min(first_ca) AS first, max(last_ca) AS last, \
                    toBool(kind IN bigbrotr.one_time_kinds) AS is_one_time \
             FROM bigbrotr.author_kind WHERE pubkey = {} \
             GROUP BY kind HAVING events > 0 ORDER BY events DESC, kind",
            self.key
        );
        self.q.read(&sql, "kinds of the author", self.rest).await
    }

    /// The current version of each of `kinds`, replaceable ones, by the rule of docs/spec/data.md#current-state, with the
    /// parts of it that the document reads, and which of them have a version at all: one that is dated ahead is not the
    /// current one. A follow is a `p` tag that `follows` takes (docs/spec/statistics.md#follows).
    async fn winners(
        &self,
        kinds: &[u16],
    ) -> Result<(BTreeMap<u16, Winner>, BTreeSet<u16>), LookupError> {
        let of = kinds.iter().map(|kind| Coordinate {
            kind: Kind(*kind),
            pubkey: self.pubkey,
            d: String::new(),
        });
        let of: Vec<Coordinate> = of.collect();
        let (versions, _) = self.q.door(self.rest).versions(&of).await?;
        let (mut keys, mut seen, mut profiles) = (Vec::new(), BTreeSet::new(), 0);
        for (kind, of) in kinds.iter().zip(versions) {
            if of.stored > 0 {
                seen.insert(*kind);
            }
            if let Some(v) = of.current {
                let id = hex::encode(v.id.0);
                keys.push(format!("({kind}, {}, unhex('{id}'))", v.created_at));
            }
            if *kind == PROFILE {
                profiles = of.stored;
            }
        }
        if keys.is_empty() {
            return Ok((BTreeMap::new(), seen));
        }
        let key = &self.key;
        let sql = format!(
            "SELECT kind, lower(hex(e.id)) AS id, created_at, toString(e.level) AS level, \
                    if(kind = {PROFILE}, e.content, '') AS content, \
                    toUInt64({profiles}) AS versions, \
                    toUInt64(length(arrayDistinct(arrayMap(t -> t[2], arrayFilter( \
                      t -> t[1] = 'p' AND length(t) >= 2 AND match(t[2], '^[0-9a-f]{{64}}$') \
                           AND t[2] != repeat('0', 64) AND t[2] != lower(hex(pubkey)), tags))))) AS follows, \
                    arrayMap(t -> (t[2], t[3]), arrayFilter(t -> t[1] = 'r' AND length(t) >= 2, tags)) AS relays \
             FROM bigbrotr.events AS e FINAL \
             PREWHERE pubkey = {key} AND (kind, created_at, e.id) IN ({})",
            keys.join(", ")
        );
        let rows: Vec<Winner> = self
            .q
            .read(&sql, "current versions of the author", self.rest)
            .await?;
        Ok((rows.into_iter().map(|w| (w.kind, w)).collect(), seen))
    }

    /// The relays of the current list, each with its outbox check at the end of the insert day `day`, and the `created_at`
    /// of the oldest event of the check when it leaves out older ones of the 90 days; `off`: the days without provenance.
    /// `None` when the check does not fit half of the time that is left, or another limit: the document stands without it.
    async fn outbox(
        &self,
        day: u16,
        off: &[Days],
        kinds: &[KindRow],
    ) -> Result<Option<(Vec<DeclaredRelay>, Option<u64>)>, LookupError> {
        let check = async {
            let oldest = self.oldest_checked(day, kinds).await?;
            let checked = self.checked(day, off, oldest.as_ref()).await?;
            Ok((checked, oldest.map(|(created_at, ..)| created_at)))
        };
        match self.rest.half().within(check).await {
            Err(e) if e.limit().is_some() => Ok(None),
            check => check.map(Some),
        }
    }

    /// The oldest of the newest `CHECKED_EVENTS` events that the check of the insert day `day` counts, or `None` when there
    /// are no more: of `events`, with those that arrived up to `day`, for `by_author` has the later ones too, and until
    /// its rebuild those of a prune. `kinds`: the events of the author by kind (`author_kind`), which end most authors
    /// here. `by_author` has the order of the bound over all kinds, so its limit ends the read; where it can lack rows the
    /// check takes every event. The restricted kinds are no part of it, so what a reader without a token gets says nothing
    /// of them.
    async fn oldest_checked(
        &self,
        day: u16,
        kinds: &[KindRow],
    ) -> Result<Option<Oldest>, LookupError> {
        let bound = u64::from(CHECKED_EVENTS);
        let to = (u64::from(day) + 1) * 86_400;
        let from = to.saturating_sub(90 * 86_400);
        let counts = |k: &&KindRow| {
            k.last >= from && k.kind != VANISH && !RESTRICTED.iter().any(|r| r.0 == k.kind)
        };
        let events: u64 = kinds.iter().filter(counts).map(|k| k.events).sum();
        if events <= bound || self.look().await?.complete().is_err() {
            return Ok(None);
        }
        // room for some that do not count; where more of the newest do not, the next read takes more
        let mut most = 2 * (bound + 1);
        loop {
            let sql = format!(
                "WITH (SELECT groupArray((kind, created_at)) FROM ( \
                         SELECT kind, created_at FROM bigbrotr.by_author \
                         WHERE pk8 = {} AND created_at >= {from} AND created_at < {to} AND kind != {VANISH} \
                           AND kind NOT IN {} \
                         ORDER BY created_at DESC, kind DESC, id8 DESC LIMIT {most})) AS newest \
                 SELECT groupArray((created_at, kind, id8)) AS oldest, length(newest) = {most} AS has_more FROM ( \
                   SELECT created_at, kind, lower(hex(substring(id, 1, 8))) AS id8 FROM bigbrotr.events \
                   WHERE (kind, pubkey, created_at) IN ( \
                           SELECT k.1, toFixedString({}, 32), k.2 FROM (SELECT arrayJoin(newest) AS k)) \
                     AND ins <= {day} \
                   ORDER BY created_at DESC, kind DESC, id DESC LIMIT 1 BY created_at, kind, id LIMIT 2 OFFSET {})",
                self.pk8,
                restricted(),
                self.key,
                bound - 1
            );
            let read = self.q.read(&sql, "newest events of the author", self.rest);
            let rows: Vec<Newest> = read.await?;
            match rows.into_iter().next() {
                Some(of) if of.oldest.len() > 1 => return Ok(of.oldest.into_iter().next()),
                Some(of) if of.has_more => most *= 10,
                _ => return Ok(None),
            }
        }
    }

    async fn checked(
        &self,
        day: u16,
        off: &[Days],
        oldest: Option<&Oldest>,
    ) -> Result<Vec<DeclaredRelay>, LookupError> {
        let (from, kind, id) = oldest.map_or((0, 0, ""), |(from, kind, id)| (*from, *kind, id));
        let off_to = off.last().map_or(0, |(_, last)| *last);
        let sql = include_str!("../sql/outbox.sql")
            .replace("{P}", &self.key)
            .replace("{T}", &day.to_string())
            .replace("{OFF_TO}", &off_to.to_string())
            .replace("{FROM}", &from.to_string())
            .replace("{OLDEST}", &format!("({from}, {kind}, unhex('{id}'))"))
            .replace("{RESTRICTED}", &restricted());
        let rows: Vec<Checked> = self
            .q
            .read(&sql, "outbox check of the author", self.rest)
            .await?;
        Ok(rows.into_iter().map(declared_relay).collect())
    }

    /// The relays where the events are, the most first, then by place (`RelayPlace`). `write_relay_span` has a row of each
    /// list itself, also of one that names no relay.
    async fn found_on(&self, day: u16) -> Result<Vec<FoundOn>, LookupError> {
        let sql = format!(
            "WITH listed AS ( \
               SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) FROM bigbrotr.relays FINAL \
               WHERE url IN (SELECT url FROM bigbrotr.relay_list WHERE pubkey = {})) \
             SELECT a.relay AS id, r.url AS url, a.events AS events, \
                    if((SELECT max(tags_known) FROM bigbrotr.write_relay_span FINAL \
                        WHERE pubkey = {} AND t_to = 18446744073709551615) = 1, id IN (SELECT * FROM listed), NULL) AS declared, \
                    if(d.events > 0, d.declared / d.events, NULL) AS declared_share, a.first AS first \
             FROM (SELECT relay, sum(n) AS events, min(ins) AS first FROM bigbrotr.author_relay FINAL \
                   WHERE pk8 = {} AND ins <= {day} GROUP BY relay HAVING events > 0) AS a \
             INNER JOIN (SELECT id, url FROM bigbrotr.relays FINAL) AS r ON r.id = a.relay \
             LEFT JOIN bigbrotr.relay_declared AS d ON d.relay = a.relay",
            self.key, self.key, self.pk8
        );
        let mut rows: Vec<Held> = self.q.read(&sql, "relays of the author", self.rest).await?;
        rows.sort_by_cached_key(|held| (Reverse(held.events), RelayPlace::of(&held.url, held.id)));
        let rows = rows.into_iter().map(|held| FoundOn {
            relay: held.url,
            events: held.events,
            declared: held.declared,
            declared_share: held.declared_share,
            first_insert_day: date(held.first.into()),
        });
        Ok(rows.collect())
    }

    /// Whether an event that `found_on` counts up to the insert day `day` was first written on a day of `off`: then no
    /// row says which relays held it, and the counts would be too low. An event that is stored again keeps its first day.
    async fn has_unrecorded(&self, day: u16, off: &[Days]) -> Result<bool, LookupError> {
        if off.is_empty() {
            return Ok(false);
        }
        let sql = format!(
            "SELECT kind FROM bigbrotr.events WHERE (kind, pubkey, created_at, id) IN ( \
               SELECT kind, pubkey, created_at, id FROM bigbrotr.events \
               WHERE kind IN (SELECT kind FROM bigbrotr.author_kind WHERE pubkey = {key} AND kind NOT IN bigbrotr.one_time_kinds) \
                 AND pubkey = {key} AND ins <= {day} AND {}{}) \
             GROUP BY kind, created_at, id HAVING {} LIMIT 1",
            is_in("ins", off),
            self.written().await?.in_months(),
            is_in("min(ins)", off),
            key = self.key
        );
        let found: Vec<u16> = self
            .q
            .read(&sql, "events of the author not recorded", self.rest)
            .await?;
        Ok(!found.is_empty())
    }

    /// How many events up to `day` carry each mark, and the word of each number that is not known: with no closed day, over
    /// the budget of the request, or where the requests of a kind were stored with no tags.
    async fn marked(
        &self,
        counted: Option<(u16, u64)>,
        one_time_key: bool,
    ) -> Result<(Option<AuthorMarked>, Vec<(&'static str, MissingWord)>), LookupError> {
        let day = match counted {
            None => return Ok((None, vec![("marked", MissingWord::NotYet)])),
            Some((_, events)) if events > MARKED => {
                return Ok((None, vec![("marked", MissingWord::OverBudget)]));
            }
            Some((day, _)) => day,
        };
        let written = self.written().await?;
        let sql = include_str!("../sql/author_marks.sql")
            .replace("{MONTHS}", &written.in_months())
            .replace("{REQUESTS}", &written.with_deletions())
            .replace("{P}", &self.key)
            .replace("{T}", &day.to_string())
            .replace("{W}", if one_time_key { "1" } else { "0" });
        let rest = self.rest.half();
        let reads = async {
            let rows: Vec<(u64, u64, u64, u64)> =
                self.q.read(&sql, "marks of the author", rest).await?;
            Ok((rows, self.q.periods(rest).await?))
        };
        let (rows, periods) = match rest.within(reads).await {
            Err(e) if e.limit().is_some() => {
                return Ok((None, vec![("marked", MissingWord::OverBudget)]));
            }
            reads => reads?,
        };
        let (deleted, vanished, expired, replaced) = rows.first().copied().unwrap_or_default();
        let mut words = Vec::new();
        // One request without its tags can name any of the events, so the count would be too low.
        let mut known = |field, kind, n| {
            let is_known = self.q.knows_requests(kind, &periods);
            is_known.map_err(|word| words.push((field, word))).ok()?;
            Some(n)
        };
        let marked = AuthorMarked {
            deletion_requested: known("marked.deletion_requested", DELETION, deleted),
            vanish_requested: known("marked.vanish_requested", VANISH, vanished),
            expired,
            replaced,
        };
        Ok((Some(marked), words))
    }
}

fn profile(w: Winner) -> Result<Profile, LookupError> {
    let level = level_of(&w.level)?;
    Ok(Profile {
        id: w.id,
        created_at: w.created_at,
        versions: NonZeroU64::new(w.versions).unwrap_or(NonZeroU64::MIN),
        content: (level == Stored::Full).then_some(w.content),
        level,
    })
}

/// The item of a relay, with the first reason of docs/spec/api.md#res-author that holds.
fn declared_relay(c: Checked) -> DeclaredRelay {
    let marker = marker(&c.marker);
    let reason = match c {
        _ if marker == Marker::Read => Some(OutboxReason::NotDeclaredForWrites),
        Checked {
            collected: false, ..
        } => Some(OutboxReason::NotCollected),
        Checked { expected: 1.., .. } => None,
        Checked { declared: 0, .. } => Some(OutboxReason::NoEvents),
        Checked { recorded: 0, .. } => Some(OutboxReason::NotRecorded),
        Checked { kept: 0, .. } => Some(OutboxReason::Removed),
        Checked { covered: 0, .. } => Some(OutboxReason::NotCovered),
        _ => Some(OutboxReason::BelowRetention),
    };
    let is_counted = !matches!(
        reason,
        Some(OutboxReason::NotDeclaredForWrites | OutboxReason::NotCollected)
    );
    DeclaredRelay {
        relay: c.url,
        marker,
        seen: is_counted.then_some(c.seen),
        expected: is_counted.then_some(c.expected),
        share: reason
            .is_none()
            .then(|| share(c.seen, c.expected))
            .flatten(),
        reason,
        declared_since: c.declared_since.filter(|_| marker != Marker::Read),
    }
}

/// The relays of the current list, `(url, marker)` of each `r` tag, by URL, with the outbox check that the last closed
/// day has of each: `checked` is of the list of that day, which can be an older one. `why`: the reason of a write relay
/// that it lacks.
fn declared_relays(
    list: Vec<(String, String)>,
    checked: Vec<DeclaredRelay>,
    why: OutboxReason,
) -> Vec<DeclaredRelay> {
    // as `write_relay_span` has them (docs/spec/statistics.md#write-relay-span)
    let relays: BTreeSet<(String, &str)> = list
        .iter()
        .filter_map(|(url, marker)| {
            let marker = match marker.as_str() {
                "read" | "write" => marker.as_str(),
                _ => "",
            };
            Some((url::canonical(url).ok()?.as_str().to_owned(), marker))
        })
        .collect();
    let mut checked: BTreeMap<(String, Marker), DeclaredRelay> = checked
        .into_iter()
        .map(|relay| ((relay.relay.clone(), relay.marker), relay))
        .collect();
    let of = |(relay, word): (String, &str)| {
        let marker = marker(word);
        if let Some(checked) = checked.remove(&(relay.clone(), marker)) {
            return checked;
        }
        let reason = match marker {
            Marker::Read => OutboxReason::NotDeclaredForWrites,
            _ => why,
        };
        DeclaredRelay {
            relay,
            marker,
            seen: None,
            expected: None,
            share: None,
            reason: Some(reason),
            declared_since: None,
        }
    };
    relays.into_iter().map(of).collect()
}

fn marker(word: &str) -> Marker {
    match word {
        "read" => Marker::Read,
        "write" => Marker::Write,
        _ => Marker::None,
    }
}

fn level_of(level: &str) -> Result<Stored, LookupError> {
    match level {
        "full" => Ok(Stored::Full),
        "lean" => Ok(Stored::Lean),
        "meta" => Ok(Stored::Meta),
        other => Err(LookupError::Row {
            view: "events",
            detail: format!("the level {other}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::Duration;

    use bigbrotr_core::doc::{MonthEvents, Source};
    use bigbrotr_core::policy::KindPolicy;
    use bigbrotr_store::coordination::Coordination;
    use bigbrotr_store::testkit::TempDb;

    use super::*;
    use crate::{Collect, Relays};

    // Property: `months` and the levels of the kinds, the last reads of the document, are `over_budget` where they have no
    // time left, and there where they have. The reads before them take part of the same time, so the test calls these
    // two; the rows are in `months_over_the_budget`. Source of truth: the rows written here.
    #[tokio::test]
    async fn parts_with_no_time() {
        let db = TempDb::new().await;
        for insert in [
            "INSERT INTO by_author SELECT repeat('a', 8), 1796083200 + number, 1, toString(number) FROM numbers(12)",
            "INSERT INTO events (kind, pubkey, created_at, id, level, ins) VALUES \
             (1, repeat('a', 32), 1796083211, repeat('e', 32), 'lean', 20800)",
        ] {
            db.clickhouse().query(insert).execute().await.unwrap();
        }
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
        let whole = MonthEvents {
            month: "2026-12".to_owned(),
            events: 12,
        };
        let doc = q.author(&PubKey([b'a'; 32]), Budget::OPERATOR).await;
        let mut doc = doc.unwrap();
        doc.kinds = Some(vec![KindEvents {
            kind: 1,
            events: 12,
            level: None,
        }]);
        let unread = newest_first(&[KindRow {
            kind: 1,
            events: 12,
            first: 1_796_083_200,
            last: 1_796_083_211,
            is_one_time: false,
        }]);
        let over = Some(MissingWord::OverBudget);
        for (seconds, want, level, word) in [
            (0, Err(MissingWord::OverBudget), None, over),
            (3_600, Ok(vec![whole]), Some(Stored::Lean), None),
        ] {
            let rest = Rest::of(Budget {
                max_time: Duration::from_secs(seconds),
                ..Budget::OPERATOR
            });
            let author = Author::of(&q, &PubKey([b'a'; 32]), rest);
            let months = author.months(false).await.unwrap();
            assert_eq!(months, want, "{seconds} s");
            let mut doc = doc.clone();
            author.add_levels(&unread, &mut doc).await.unwrap();
            assert_eq!(doc.kinds.unwrap()[0].level, level, "{seconds} s");
            let words = doc.missing.0.into_iter();
            let mut of_levels = words.filter(|(field, _)| field == "kinds.level");
            assert_eq!(of_levels.next().map(|(_, word)| word), word, "{seconds} s");
        }
    }
}
