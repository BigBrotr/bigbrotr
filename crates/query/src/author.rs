//! One author (docs/spec/api.md#res-author): the profile, the counts, the relays that the author declares with the
//! outbox check, and the relays where the events are. The profile, the follows and the list of relays are read from the
//! events of the key, so one of a minute ago is there. The numbers of the statistics tables are of one insert day, the
//! last that is whole in all of them. The outbox check is one statement (`sql/outbox.sql`), so a day that closes beside
//! it changes no part of it alone.

mod graph;
mod holders;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use bigbrotr_core::doc::{
    AuthorDoc, AuthorEvents, AuthorFormat, AuthorMarked, CHECKED_EVENTS, DeclaredRelay,
    DeclaredRelayFields, FoundOn, KindEvents, Link, Marker, Missing, MissingWord, MonthEvents,
    OutboxReason, Profile, Sought, Stored, share,
};
use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_core::{Kind, Level, PubKey, url};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::locator::Look;
use bigbrotr_store::lookup::{LookupError, RelayPlace};
use clickhouse::Row;
use serde::Deserialize;

use crate::denominator::month_name;
use crate::doors::{Rest, USE_SQL, refused};
use crate::error::date;
use crate::presence::{DELETION, VANISH};
use crate::provenance::{Days, is_in};
use crate::walk::competes;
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

/// The kinds that a key has stored events of, each with the level of the newest one up to the last closed day.
type StoredKinds = BTreeMap<u16, Option<Stored>>;

/// So many versions of a kind are looked at together for the current one: the newest one is, but for a version that is
/// dated ahead.
const VERSIONS: usize = 64;

/// The current version of a kind of the author.
#[derive(Debug, Row, Deserialize)]
struct Winner {
    kind: u16,
    id: String,
    created_at: u64,
    level: String,
    content: String,
    /// The stored versions of the kind.
    versions: u64,
    follows: u64,
    /// The value and the marker of each `r` tag.
    relays: Vec<(String, String)>,
}

/// The reads of one author inside one request.
struct Author<'a> {
    q: &'a Query,
    /// The key as SQL.
    key: String,
    /// Its first 8 bytes, the author of `by_author` and `author_relay`, as SQL.
    pk8: String,
    rest: Rest,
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
        let (mut doc, day) = doc.await.map_err(refused)?;
        let place = author.place(day, &doc, refused).await?;
        place.into_document(&mut doc);
        // Last, so that a count that takes the time of the request takes it from no other part.
        match author.months(doc.one_time_key).await.map_err(refused)? {
            Ok(months) => doc.months = Some(months),
            Err(word) => doc.missing.0.push(("months".to_owned(), word)),
        }
        let day = day.filter(|_| doc.events.is_some());
        let marked = author.marked(day, doc.one_time_key).await;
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
            let mut winners = author.winners(&[PROFILE]).await?;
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
        match rest.within(author.stored()).await {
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

/// The events of one kind of the author, as the daily job counted them.
#[derive(Debug, Row, Deserialize)]
struct KindRow {
    kind: u16,
    events: u64,
    /// The first and the last `created_at`.
    first: u64,
    last: u64,
    /// A key that has other kinds is counted without its events of the one-time kinds (docs/spec/README.md#vocabulary).
    is_of_others: bool,
}

impl<'a> Author<'a> {
    fn of(q: &'a Query, pubkey: &PubKey, rest: Rest) -> Author<'a> {
        let hex = hex::encode(pubkey.0);
        Author {
            q,
            key: format!("unhex('{hex}')"),
            pk8: format!("unhex('{}')", hex.get(..16).unwrap_or_default()),
            rest,
        }
    }

    /// The document without `months`, `marked`, the parts of the graph (`place`) and those of `holders`, and its last closed
    /// insert day.
    async fn document(
        &self,
        pubkey: String,
        as_of_ms: i64,
    ) -> Result<(AuthorDoc, Option<u16>), LookupError> {
        let stored = self.stored().await?;
        let one_time_key = stored.keys().all(|kind| Kind(*kind).has_one_time_key());
        let day = self.q.last_day(&TABLES, self.rest).await?.ok();
        let off = self.q.unrecorded_days(self.rest).await?;
        let mut missing = Vec::new();

        let by_kind = self.kinds(one_time_key).await?;
        let kinds = by_kind.iter().filter(|k| !k.is_of_others).map(|k| {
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

        let mut winners = self.winners(&[PROFILE, FOLLOWS, RELAY_LIST]).await?;
        let profile = match winners.remove(&PROFILE) {
            Some(w) => Some(profile(w)?),
            None => {
                missing.extend(self.absent("profile", PROFILE, &stored));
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
                missing.extend(self.absent(field, kind, &stored));
                None
            }
        };
        let follows = with_tags("follows", FOLLOWS).map(|w| w.follows);
        let mut checked_from = None;
        let relay_list = match with_tags("relay_list", RELAY_LIST) {
            Some(list) => {
                let (checked, why) = match day {
                    Some(day) => match self.outbox(day, &off, &by_kind).await? {
                        Some((checked, from)) => {
                            checked_from = from;
                            (checked, OutboxReason::NotYet)
                        }
                        None => (Vec::new(), OutboxReason::OverBudget),
                    },
                    None => (Vec::new(), OutboxReason::NotYet),
                };
                Some(declared_relays(list.relays, checked, why)?)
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
        Ok((doc, day))
    }

    /// Why no current version of `kind` is known, for `missing`; none when the author has none.
    fn absent(
        &self,
        field: &'static str,
        kind: u16,
        stored: &StoredKinds,
    ) -> Option<(&'static str, MissingWord)> {
        // with a stored one, each is dated ahead, and such a version is not the current one
        let is_skipped = self.q.kinds.level(Kind(kind)) == Level::Skip;
        (is_skipped && !stored.contains_key(&kind)).then_some((field, MissingWord::NotCollected))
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

    /// Kinds of the stored events, by the full key: 0, 3 and 10002 whenever one is stored, and enough of the others to
    /// tell a one-time key from every other one. `NotFound` for a key with no stored event. The newest event of a kind is
    /// read here and nowhere else: each read of its granule is a granule more or less by where a merge ended one.
    async fn stored(&self) -> Result<StoredKinds, LookupError> {
        let (key, pk8) = (&self.key, &self.pk8);
        // The newest event of each kind up to the last closed day: few rows, however many events the author has.
        let newest = format!(
            "SELECT DISTINCT kind, '' AS level FROM bigbrotr.events \
             WHERE pubkey = {key} AND kind IN ({PROFILE}, {FOLLOWS}, {RELAY_LIST}) \
             UNION ALL SELECT kind, toString(argMax(level, (ver, id))) AS level FROM bigbrotr.events \
             WHERE pubkey = {key} AND (kind, created_at) IN ( \
               SELECT kind, max(last_ca) FROM bigbrotr.author_kind WHERE pubkey = {key} GROUP BY kind) \
             GROUP BY kind"
        );
        let rows: Vec<(u16, String)> = self
            .q
            .read(&newest, "newest kinds of the author", self.rest)
            .await?;
        let mut stored = StoredKinds::new();
        for (kind, level) in rows {
            let known = stored.entry(kind).or_default();
            if !level.is_empty() {
                *known = Some(level_of(&level)?);
            }
        }
        if stored.keys().any(|kind| !Kind(*kind).has_one_time_key()) {
            return Ok(stored);
        }
        // Nothing yet, or events of one-time keys alone: every event of the key decides.
        let before = self.look().await?;
        let every = format!(
            "SELECT DISTINCT kind FROM bigbrotr.events WHERE pubkey = {key} AND kind IN ( \
               SELECT kind FROM bigbrotr.by_author WHERE pk8 = {pk8} \
               UNION DISTINCT SELECT kind FROM bigbrotr.author_kind WHERE pubkey = {key})"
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
        Ok(stored)
    }

    /// The events per kind, the most first.
    async fn kinds(&self, one_time_key: bool) -> Result<Vec<KindRow>, LookupError> {
        let sql = format!(
            "SELECT kind, sum(n) AS events, min(first_ca) AS first, max(last_ca) AS last, \
                    toBool(kind IN bigbrotr.one_time_kinds AND NOT {one_time_key}) AS is_of_others \
             FROM bigbrotr.author_kind WHERE pubkey = {} \
             GROUP BY kind HAVING events > 0 ORDER BY events DESC, kind",
            self.key
        );
        self.q.read(&sql, "kinds of the author", self.rest).await
    }

    /// The current version of each of `kinds`, replaceable ones, by the rule of docs/spec/data.md#current-state, with the
    /// parts of it that the document reads. A follow is a `p` tag that `follows` takes (docs/spec/statistics.md#follows).
    async fn winners(&self, kinds: &[u16]) -> Result<BTreeMap<u16, Winner>, LookupError> {
        let keys = self.current(kinds).await?;
        if keys.is_empty() {
            return Ok(BTreeMap::new());
        }
        let key = &self.key;
        let sql = format!(
            "SELECT kind, lower(hex(e.id)) AS id, created_at, toString(e.level) AS level, \
                    if(kind = {PROFILE}, e.content, '') AS content, \
                    assumeNotNull((SELECT uniqExact(created_at, id) FROM bigbrotr.events \
                     WHERE kind = {PROFILE} AND pubkey = {key})) AS versions, \
                    toUInt64(length(arrayDistinct(arrayMap(t -> t[2], arrayFilter( \
                      t -> t[1] = 'p' AND length(t) >= 2 AND match(t[2], '^[0-9a-f]{{64}}$') \
                           AND t[2] != repeat('0', 64) AND t[2] != lower(hex(pubkey)), tags))))) AS follows, \
                    arrayMap(t -> (t[2], t[3]), arrayFilter(t -> t[1] = 'r' AND length(t) >= 2, tags)) AS relays \
             FROM bigbrotr.events AS e FINAL \
             WHERE pubkey = {key} AND (kind, created_at, e.id) IN ({})",
            keys.join(", ")
        );
        let rows: Vec<Winner> = self
            .q
            .read(&sql, "current versions of the author", self.rest)
            .await?;
        Ok(rows.into_iter().map(|w| (w.kind, w)).collect())
    }

    /// The key (`kind`, `created_at`, `id`) of the current version of each of `kinds`, as SQL. It reads the short columns
    /// of the versions of these kinds alone, whatever else the author wrote, and the arrivals of the newest ones.
    async fn current(&self, kinds: &[u16]) -> Result<Vec<String>, LookupError> {
        let mut open = kinds.to_vec();
        let mut found = Vec::new();
        // An author can write any number of versions dated ahead, which do not count: each step reads more of them.
        let (mut from, mut take) = (0, VERSIONS);
        while !open.is_empty() {
            let of: Vec<String> = open.iter().map(u16::to_string).collect();
            let sql = format!(
                "WITH newest AS ( \
                   SELECT kind, created_at, id, min(ins) AS ins FROM bigbrotr.events \
                   WHERE kind IN ({}) AND pubkey = {} GROUP BY kind, created_at, id \
                   ORDER BY kind, created_at DESC, id LIMIT {from}, {take} BY kind) \
                 SELECT n.kind, n.created_at, lower(hex(n.id)), n.ins, s.arrival FROM newest AS n \
                 LEFT JOIN ( \
                   SELECT created_at, id, toUnixTimestamp64Milli(min(first_seen)) AS arrival FROM bigbrotr.sightings \
                   WHERE (created_at, id) IN (SELECT created_at, id FROM newest) GROUP BY created_at, id) AS s \
                   ON s.created_at = n.created_at AND s.id = n.id \
                 ORDER BY n.kind, n.created_at DESC, n.id",
                of.join(", "),
                self.key
            );
            let rows: Vec<(u16, u64, String, u16, i64)> = self
                .q
                .read(&sql, "versions of the author", self.rest)
                .await?;
            open.retain(|kind| {
                let versions = rows.iter().filter(|(of, ..)| of == kind);
                let current = versions.clone().find(|(_, created_at, _, ins, arrival)| {
                    // the join writes 0 for a version with no sighting
                    competes(*created_at, *ins, Some(*arrival).filter(|at| *at != 0))
                });
                if let Some((_, created_at, id, ..)) = current {
                    found.push(format!("({kind}, {created_at}, unhex('{id}'))"));
                }
                current.is_none() && versions.count() == take
            });
            from += take;
            take *= 16;
        }
        Ok(found)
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
    /// here. A kind with more than the bound is read in the order of the key, and its limit ends that read, with room for a
    /// second row of each event until a merge; with more of them the check takes every event. The other kinds are read
    /// together. The restricted kinds are no part of it, so what a reader without a token gets says nothing of them.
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
        let kinds = kinds.iter().filter(counts);
        let (many, few): (Vec<&KindRow>, Vec<_>) = kinds.partition(|k| k.events > bound);
        if many.is_empty() && few.iter().map(|k| k.events).sum::<u64>() <= bound {
            return Ok(None);
        }
        let mut parts: Vec<String> = many.iter().map(|k| format!("= {}", k.kind)).collect();
        if !few.is_empty() {
            let few: Vec<String> = few.iter().map(|k| k.kind.to_string()).collect();
            parts.push(format!("IN ({})", few.join(", ")));
        }
        // the order of the whole in each part, or a second with more events than its limit would lose the wrong ones
        const ORDER: &str = "ORDER BY created_at DESC, kind DESC, id DESC";
        let parts: Vec<String> = parts
            .iter()
            .map(|of| {
                format!(
                    "(SELECT created_at, kind, id FROM bigbrotr.events \
                      WHERE kind {of} AND pubkey = {} AND created_at >= {from} AND created_at < {to} \
                        AND ins <= {day} {ORDER} LIMIT {})",
                    self.key,
                    2 * (bound + 1)
                )
            })
            .collect();
        let sql = format!(
            "SELECT created_at, kind, lower(hex(substring(id, 1, 8))) AS id8 FROM ({}) \
             {ORDER} LIMIT 1 BY created_at, kind, id LIMIT 2 OFFSET {}",
            parts.join(" UNION ALL "),
            bound - 1
        );
        let rows: Vec<Oldest> = self
            .q
            .read(&sql, "newest events of the author", self.rest)
            .await?;
        Ok((rows.len() > 1).then(|| rows.into_iter().next()).flatten())
    }

    async fn checked(
        &self,
        day: u16,
        off: &[Days],
        oldest: Option<&Oldest>,
    ) -> Result<Vec<DeclaredRelay>, LookupError> {
        let (from, kind, id) = oldest.map_or((0, 0, ""), |(from, kind, id)| (*from, *kind, id));
        let off_to = off.last().map_or(0, |(_, last)| *last);
        let restricted: Vec<String> = RESTRICTED.iter().map(|k| k.0.to_string()).collect();
        let sql = include_str!("../sql/outbox.sql")
            .replace("{P}", &self.key)
            .replace("{T}", &day.to_string())
            .replace("{OFF_TO}", &off_to.to_string())
            .replace("{FROM}", &from.to_string())
            .replace("{OLDEST}", &format!("({from}, {kind}, unhex('{id}'))"))
            .replace("{RESTRICTED}", &format!("({})", restricted.join(", ")));
        let rows: Vec<Checked> = self
            .q
            .read(&sql, "outbox check of the author", self.rest)
            .await?;
        rows.into_iter().map(declared_relay).collect()
    }

    /// The relays where the events are, the most first, then by place (`RelayPlace`).
    async fn found_on(&self, day: u16) -> Result<Vec<FoundOn>, LookupError> {
        let sql = format!(
            "WITH listed AS ( \
               SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) FROM bigbrotr.relays FINAL \
               WHERE url IN (SELECT url FROM bigbrotr.relay_list WHERE pubkey = {})) \
             SELECT a.relay, r.url, a.events, a.relay IN (SELECT * FROM listed), \
                    if(d.events > 0, d.declared / d.events, NULL), a.first \
             FROM (SELECT relay, sum(n) AS events, min(ins) AS first FROM bigbrotr.author_relay FINAL \
                   WHERE pk8 = {} AND ins <= {day} GROUP BY relay HAVING events > 0) AS a \
             INNER JOIN (SELECT id, url FROM bigbrotr.relays FINAL) AS r ON r.id = a.relay \
             LEFT JOIN bigbrotr.relay_declared AS d ON d.relay = a.relay",
            self.key, self.pk8
        );
        let mut rows: Vec<(u32, String, u64, bool, Option<f64>, u16)> =
            self.q.read(&sql, "relays of the author", self.rest).await?;
        rows.sort_by_cached_key(|(id, url, events, ..)| {
            (Reverse(*events), RelayPlace::of(url, *id))
        });
        let rows =
            rows.into_iter().map(
                |(_, relay, events, declared, declared_share, first)| FoundOn {
                    relay,
                    events,
                    declared,
                    declared_share,
                    first_insert_day: date(first.into()),
                },
            );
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
                 AND pubkey = {key} AND ins <= {day} AND {}) \
             GROUP BY kind, created_at, id HAVING {} LIMIT 1",
            is_in("ins", off),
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
        day: Option<u16>,
        one_time_key: bool,
    ) -> Result<(Option<AuthorMarked>, Vec<(&'static str, MissingWord)>), LookupError> {
        let Some(day) = day else {
            return Ok((None, vec![("marked", MissingWord::NotYet)]));
        };
        let sql = include_str!("../sql/author_marks.sql")
            .replace("{P}", &self.key)
            .replace("{T}", &day.to_string())
            .replace("{W}", if one_time_key { "1" } else { "0" });
        let reads = async {
            let rows: Vec<(u64, u64, u64, u64)> =
                self.q.read(&sql, "marks of the author", self.rest).await?;
            Ok((rows, self.q.periods(self.rest).await?))
        };
        let (rows, periods) = match self.rest.within(reads).await {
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

    /// The events per month of `created_at`, or why no count would be exact: it does not fit the request, or
    /// `by_author` can lack rows (docs/spec/api.md#read-paths).
    async fn months(
        &self,
        one_time_key: bool,
    ) -> Result<Result<Vec<MonthEvents>, MissingWord>, LookupError> {
        let sql = format!(
            "SELECT toYYYYMM(toDateTime(least(created_at, 4294967295), 'UTC')) AS month, uniqExact(created_at, kind, id8) \
             FROM bigbrotr.by_author WHERE pk8 = {} AND (kind NOT IN bigbrotr.one_time_kinds OR {one_time_key}) \
             GROUP BY month ORDER BY month",
            self.pk8
        );
        let month = |(month, events): (u32, u64)| MonthEvents {
            month: month_name(month),
            events,
        };
        let count = async {
            let before = self.look().await?;
            let rows: Vec<(u32, u64)> =
                self.q.read(&sql, "months of the author", self.rest).await?;
            if before.proves_miss(&self.look().await?).is_err() {
                return Ok(Err(MissingWord::NotMeasured));
            }
            Ok(Ok(rows.into_iter().map(month).collect()))
        };
        match self.rest.within(count).await {
            Err(e) if e.limit().is_some() => Ok(Err(MissingWord::OverBudget)),
            count => count,
        }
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
fn declared_relay(c: Checked) -> Result<DeclaredRelay, LookupError> {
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
    item(DeclaredRelayFields {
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
    })
}

/// The relays of the current list, `(url, marker)` of each `r` tag, by URL, with the outbox check that the last closed
/// day has of each: `checked` is of the list of that day, which can be an older one. `why`: the reason of a write relay
/// that it lacks.
fn declared_relays(
    list: Vec<(String, String)>,
    checked: Vec<DeclaredRelay>,
    why: OutboxReason,
) -> Result<Vec<DeclaredRelay>, LookupError> {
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
            return Ok(checked);
        }
        let reason = match marker {
            Marker::Read => OutboxReason::NotDeclaredForWrites,
            _ => why,
        };
        item(DeclaredRelayFields {
            relay,
            marker,
            seen: None,
            expected: None,
            share: None,
            reason: Some(reason),
            declared_since: None,
        })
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

fn item(fields: DeclaredRelayFields) -> Result<DeclaredRelay, LookupError> {
    DeclaredRelay::try_from(fields).map_err(|e| LookupError::Row {
        view: "relay_list",
        detail: e.to_string(),
    })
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

    use bigbrotr_core::doc::Source;
    use bigbrotr_core::policy::KindPolicy;
    use bigbrotr_store::coordination::Coordination;
    use bigbrotr_store::testkit::TempDb;

    use super::*;
    use crate::{Collect, Relays};

    // Property: `months` is `over_budget` where its count has no time left, and the count where it has. The reads before it
    // take part of the same time, so the test calls the count itself; the rows are in `months_over_the_budget`. Source
    // of truth: the rows of `by_author` written here.
    #[tokio::test]
    async fn months_with_no_time() {
        let db = TempDb::new().await;
        let insert = "INSERT INTO by_author SELECT repeat('a', 8), 1796083200 + number, 1, toString(number) FROM numbers(12)";
        db.clickhouse().query(insert).execute().await.unwrap();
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
        for (seconds, want) in [(0, Err(MissingWord::OverBudget)), (3_600, Ok(vec![whole]))] {
            let rest = Rest::of(Budget {
                max_time: Duration::from_secs(seconds),
                ..Budget::OPERATOR
            });
            let author = Author::of(&q, &PubKey([b'a'; 32]), rest);
            assert_eq!(author.months(false).await.unwrap(), want, "{seconds} s");
        }
    }
}
