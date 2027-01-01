//! The statements for one pubkey. Its events are found in its list (`lists`, '.'), what names it in the lists of the tag `p`,
//! and the pubkeys whose newest list names it in `list_span`, which the day job keeps.

use std::collections::{HashMap, HashSet};

use bigbrotr_core::{PubKey, clock};
use bigbrotr_pages::shape::{Counts, EVENTS, Thing};
use bigbrotr_store::locator::short_key;
use bigbrotr_store::versions::can_be_newest;
use clickhouse::Row;
use serde::Deserialize;

use super::copies::Held;
use super::{DIRECT, FOLLOWS, REPORT, Request, VANISH, ZAP};
use crate::ReadError;
use crate::reader::Reader;
use crate::relay::standing::seconds;

/// So many hashtags, and so many clients.
const TAGS: u64 = 10;
/// The characters of a value of a tag.
const VALUE: usize = 100;
/// The end of a span that is not over.
const OPEN: u64 = u64::MAX;
const DAY: u64 = 86_400;

/// A pubkey, as the statements name it.
pub(crate) struct Key {
    pub(crate) hex: String,
    /// Its rows of `lists`, each event once.
    list: String,
    /// The condition of its rows in `events`, beside their kinds.
    events: String,
}

impl Key {
    pub(crate) fn new(pubkey: &PubKey) -> Key {
        let hex = hex::encode(pubkey.0);
        let (pk4, pk8) = (hex.split_at(8).0, hex.split_at(16).0);
        Key {
            list: format!(
                "SELECT DISTINCT created_at, kind, id4 FROM bigbrotr.lists WHERE name = '.' AND value = unhex('{pk8}')"
            ),
            events: format!("pk4 = unhex('{pk4}') AND pubkey = unhex('{hex}')"),
            hex,
        }
    }

    fn bytes(&self) -> String {
        format!("unhex('{}')", self.hex)
    }
}

/// The events of a kind that say one month, a partition value, as their time.
#[derive(Clone, Copy, Debug, Row, Deserialize)]
pub(super) struct OfKind {
    pub(super) kind: u16,
    pub(super) month: u32,
    pub(super) events: u64,
    /// The first and the last `created_at`.
    pub(super) first: u64,
    pub(super) last: u64,
}

#[derive(Clone, Copy, Debug, Row, Deserialize)]
pub(super) struct Follower {
    pub(super) author: [u8; 32],
    /// In the ranking; 0: it has none.
    pub(super) place: u32,
    /// Of all.
    total: u64,
}

/// An event of the pubkey that says something of itself.
#[derive(Clone, Debug, Row, Deserialize)]
pub(crate) struct Newest {
    pub(crate) pubkey: String,
    pub(crate) kind: u16,
    pub(crate) id: String,
    pub(crate) created_at: u64,
    pub(crate) tags: Vec<Vec<String>>,
    /// `None`: the record does not have it.
    pub(crate) content: Option<String>,
    pub(crate) has_tags: bool,
}

/// The events of one pubkey of some that say one month as their time.
#[derive(Clone, Debug, Row, Deserialize)]
pub(crate) struct OfPubkey {
    pub(crate) pubkey: String,
    pub(crate) month: u32,
    pub(crate) events: u64,
    pub(crate) in_30_days: u64,
}

impl Newest {
    /// The pubkeys that its `p` tags name, each once and in their order.
    pub(super) fn pubkeys(&self) -> Vec<String> {
        let is_hex = |key: &str| {
            let is_digit = |c: u8| c.is_ascii_digit() || (b'a'..=b'f').contains(&c);
            key.len() == 64 && key.bytes().all(is_digit)
        };
        let mut seen = HashSet::new();
        let named = self
            .tags
            .iter()
            .filter(|tag| tag.first().is_some_and(|name| name == "p"));
        named
            .filter_map(|tag| tag.get(1))
            .filter(|key| is_hex(key) && seen.insert(key.as_str()))
            .cloned()
            .collect()
    }
}

/// The columns of `Newest`.
const NEWEST: &str = "lower(hex(e.pubkey)) AS pubkey, kind, lower(hex(e.id)) AS id, created_at, tags, if(level = 'full', content, NULL) AS content, \
                      toBool(level != 'meta') AS has_tags";

impl Reader<'_> {
    pub(super) async fn kinds_of(self, key: &Key) -> Result<Vec<OfKind>, ReadError> {
        let sql = format!(
            "SELECT kind, toUInt32(toYYYYMM(toDateTime(least(created_at, 4294967295), 'UTC'))) AS month, count() AS events, \
                    min(created_at) AS first, max(created_at) AS last FROM ({}) GROUP BY kind, month",
            key.list
        );
        self.rows("kinds of the pubkey", &sql).await
    }

    /// Its events by the hour of the week, from Monday on, UTC.
    pub(super) async fn hours_of(self, key: &Key) -> Result<Vec<u64>, ReadError> {
        let sql = format!(
            "WITH toDateTime(least(created_at, 4294967295), 'UTC') AS at \
             SELECT toUInt32(24 * (toDayOfWeek(at) - 1) + toHour(at)) AS hour, count() FROM ({}) GROUP BY hour",
            key.list
        );
        let rows: Vec<(u32, u64)> = self.rows("hours of the pubkey", &sql).await?;
        let by_hour: HashMap<u32, u64> = rows.into_iter().collect();
        let hours = (0..7 * 24).map(|hour| by_hour.get(&hour).copied().unwrap_or(0));
        Ok(hours.collect())
    }

    /// The newest event of each of `kinds`, replaceable ones, of each of `keys` that has one.
    pub(crate) async fn newest_of(
        self,
        keys: &[Key],
        kinds: &[u16],
    ) -> Result<Vec<Newest>, ReadError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let of = keys.iter().map(|key| {
            let pk4 = key.hex.split_at(8).0;
            format!("(unhex('{pk4}'), unhex('{}'))", key.hex)
        });
        let kinds: Vec<String> = kinds.iter().map(u16::to_string).collect();
        // of two of one second the one with the lower id stands (NIP-01); of one event its last row
        let sql = format!(
            "SELECT {NEWEST} FROM (\
               SELECT kind, pubkey, created_at, id, tags, content, level, insert_day FROM bigbrotr.events \
               WHERE kind IN ({}) AND (pk4, pubkey) IN ({}) \
               ORDER BY ver DESC LIMIT 1 BY kind, pubkey, created_at, id) AS e \
             WHERE {} ORDER BY e.pubkey, kind, created_at DESC, e.id LIMIT 1 BY e.pubkey, kind",
            kinds.join(", "),
            Vec::from_iter(of).join(", "),
            can_be_newest("created_at", "insert_day")
        );
        self.rows("what pubkeys say of themselves", &sql).await
    }

    /// The events of each of `keys` by month.
    pub(crate) async fn months_of(self, keys: &[Key]) -> Result<Vec<OfPubkey>, ReadError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let now = seconds(clock::now_ms());
        let of = keys
            .iter()
            .map(|key| format!("unhex('{}')", key.hex.split_at(16).0));
        let sql = format!(
            "SELECT lower(hex(value)) AS pubkey, \
                    toUInt32(toYYYYMM(toDateTime(least(created_at, 4294967295), 'UTC'))) AS month, count() AS events, \
                    countIf(created_at > {now} - 30 * {DAY} AND created_at <= {now}) AS in_30_days \
             FROM (SELECT DISTINCT value, created_at, kind, id4 FROM bigbrotr.lists \
                   WHERE name = '.' AND value IN ({})) GROUP BY value, month",
            Vec::from_iter(of).join(", ")
        );
        let mut rows: Vec<OfPubkey> = self.rows("events of pubkeys by month", &sql).await?;
        // the list knows the start of a pubkey
        for row in &mut rows {
            if let Some(key) = keys.iter().find(|key| key.hex.starts_with(&row.pubkey)) {
                row.pubkey.clone_from(&key.hex);
            }
        }
        Ok(rows)
    }

    /// Its requests to vanish, the newest first.
    pub(super) async fn vanish_of(self, key: &Key) -> Result<Vec<Request>, ReadError> {
        let sql = format!(
            "SELECT {NEWEST} FROM bigbrotr.events AS e WHERE kind = {VANISH} AND {} \
             ORDER BY created_at DESC, e.id, ver DESC LIMIT 1 BY e.id LIMIT 20",
            key.events
        );
        let rows: Vec<Newest> = self.rows("requests to vanish", &sql).await?;
        Ok(rows.iter().map(Request::of).collect())
    }

    /// The hashtags and the clients that its events name, the most used first.
    pub(super) async fn tags_of(
        self,
        key: &Key,
        kinds: &[OfKind],
    ) -> Result<[Counts; 2], ReadError> {
        let all = kinds.iter().map(|one| one.events).sum();
        let mut of: Vec<String> = kinds.iter().map(|one| one.kind.to_string()).collect();
        of.sort_unstable();
        of.dedup();
        let rows: Vec<(String, String, u64, u64)> = match of.is_empty() {
            true => Vec::new(),
            false => {
                let sql = format!(
                    "SELECT name, value, events, count() OVER (PARTITION BY name) AS total FROM (\
                       SELECT t[1] AS name, substringUTF8(t[2], 1, {VALUE}) AS value, uniqExact(id) AS events \
                       FROM bigbrotr.events ARRAY JOIN tags AS t \
                       WHERE kind IN ({}) AND {} AND t[1] IN ('t', 'client') AND t[2] != '' GROUP BY name, value) \
                     ORDER BY events DESC, value LIMIT {TAGS} BY name",
                    of.join(", "),
                    key.events
                );
                self.rows("tags of the pubkey", &sql).await?
            }
        };
        Ok(["t", "client"].map(|name| {
            let of: Vec<_> = rows.iter().filter(|(of, ..)| of == name).collect();
            let total = of.first().map_or(0, |(.., total)| *total);
            let value = |(name, value, events, _): &&(String, String, u64, u64)| {
                let value = self.query.shown_cut(value, VALUE);
                (Thing::Value(name.clone(), value), *events)
            };
            Counts {
                total: Some(total),
                ..Counts::parts(EVENTS, of.iter().map(value).collect(), all)
            }
        }))
    }

    /// Each of its events that a relay gave, with its relays. What an import says counts where this installation noticed
    /// nothing.
    pub(super) async fn copies_of(self, key: &Key) -> Result<Vec<Held>, ReadError> {
        let (list, id4) = (&key.list, short_key("id", 4));
        let sql = format!(
            "WITH x -> dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(x), x) AS relay_of \
             SELECT created_at, groupArray((relay, is_there, last_seen)) AS relays FROM (\
               SELECT created_at, id, relay_of(relay_url_id) AS relay, max(has) AS is_there, max(at) AS last_seen FROM (\
                 SELECT created_at, id, relay_url_id, \
                        toBool(max((method != 'import', change_number)).2 % 2 = 0) AS has, \
                        toUInt64(toUnixTimestamp(maxIf(noticed, change_number % 2 = 0))) AS at \
                 FROM (SELECT created_at, id, relay_url_id, change_number, method, min(first).2 AS noticed \
                       FROM bigbrotr.copy_changes \
                       WHERE created_at IN (SELECT created_at FROM ({list})) \
                         AND (created_at, {id4}) IN (SELECT created_at, id4 FROM ({list})) \
                       GROUP BY created_at, id, relay_url_id, change_number, method) \
                 GROUP BY created_at, id, relay_url_id) \
               GROUP BY created_at, id, relay) \
             GROUP BY created_at, id"
        );
        self.rows("copies of the events of the pubkey", &sql).await
    }

    /// The pubkeys whose newest follow list names it, a part of them, and how many they all are.
    pub(super) async fn followers_of(
        self,
        key: &Key,
        run: u32,
        (before, limit): (usize, usize),
    ) -> Result<(Vec<Follower>, u64), ReadError> {
        let of = format!(
            "FROM bigbrotr.list_span FINAL WHERE kind = {FOLLOWS} AND target = {} AND valid_to = {OPEN}",
            key.bytes()
        );
        let sql = format!(
            "SELECT f.author AS author, r.position AS place, count() OVER () AS total FROM (SELECT DISTINCT author {of}) AS f \
             LEFT JOIN (SELECT pubkey, position FROM bigbrotr.rank WHERE run = {run} AND pubkey IN (SELECT author {of})) AS r \
               ON r.pubkey = f.author \
             ORDER BY r.position = 0, r.position, f.author LIMIT {limit} OFFSET {before}"
        );
        let rows: Vec<Follower> = self.rows("followers", &sql).await?;
        let total = match rows.first() {
            Some(one) => one.total,
            // behind the last one
            None if before > 0 => self.named_in_lists(key, FOLLOWS).await?,
            None => 0,
        };
        Ok((rows, total))
    }

    /// The pubkeys whose newest list of `kind` names it.
    pub(super) async fn named_in_lists(self, key: &Key, kind: u16) -> Result<u64, ReadError> {
        let sql = format!(
            "SELECT uniqExact(author) FROM bigbrotr.list_span FINAL \
             WHERE kind = {kind} AND target = {} AND valid_to = {OPEN}",
            key.bytes()
        );
        let rows: Vec<u64> = self.rows("lists with the pubkey", &sql).await?;
        Ok(rows.first().copied().unwrap_or(0))
    }

    /// The followers that came and those that left in the `days` up to the end of `day`. A first list that names it is a new
    /// follower only when the version before it is known.
    pub(super) async fn moved(
        self,
        key: &Key,
        day: u16,
        days: u16,
    ) -> Result<(u64, u64), ReadError> {
        let end = |day: u16| (u64::from(day) + 1) * DAY;
        let (from, to) = (end(day.saturating_sub(days)), end(day));
        let sql = format!(
            "WITH s AS (SELECT author, valid_from, valid_to FROM bigbrotr.list_span FINAL \
                        WHERE kind = {FOLLOWS} AND target = {key} AND valid_from < valid_to \
                          AND (valid_from >= {from} AND valid_from < {to} OR valid_to >= {from} AND valid_to < {to})), \
                  v AS (SELECT author, valid_from, valid_to FROM bigbrotr.list_span FINAL \
                        WHERE kind = {FOLLOWS} AND target = toFixedString('', 32) AND valid_from < valid_to AND tags_known = 1 \
                          AND author IN (SELECT author FROM s)) \
             SELECT assumeNotNull((SELECT count() FROM s WHERE valid_from >= {from} AND valid_from < {to} \
                                     AND (author, valid_from) IN (SELECT author, valid_to FROM v))), \
                    assumeNotNull((SELECT count() FROM s WHERE valid_to >= {from} AND valid_to < {to} \
                                     AND (author, valid_to) IN (SELECT author, valid_from FROM v)))",
            key = key.bytes()
        );
        let rows: Vec<(u64, u64)> = self.rows("followers gained and lost", &sql).await?;
        Ok(rows.first().copied().unwrap_or_default())
    }

    /// Those of its follow list `(created_at, id)` whose newest list names it too.
    pub(super) async fn follow_back(
        self,
        key: &Key,
        (created_at, id): (u64, &str),
    ) -> Result<HashSet<String>, ReadError> {
        let sql = format!(
            "SELECT DISTINCT lower(hex(author)) FROM bigbrotr.list_span FINAL \
             WHERE kind = {FOLLOWS} AND target = {} AND valid_to = {OPEN} AND author IN (\
               SELECT toFixedString(unhex(t[2]), 32) FROM bigbrotr.events ARRAY JOIN tags AS t \
               WHERE kind = {FOLLOWS} AND {} AND created_at = {created_at} AND id = unhex('{id}') \
                 AND t[1] = 'p' AND match(t[2], '^[0-9a-f]{{64}}$'))",
            key.bytes(),
            key.events
        );
        let rows: Vec<String> = self.rows("who follows back", &sql).await?;
        Ok(rows.into_iter().collect())
    }

    /// The events that name it in a `p` tag, by kind: how many, and of how many pubkeys.
    pub(super) async fn named_by(self, key: &Key) -> Result<Vec<(u16, u64, u64)>, ReadError> {
        let sql = format!(
            "SELECT kind, count(), uniqExact(pk4) FROM (SELECT DISTINCT created_at, kind, pk4, id4 FROM bigbrotr.lists \
               WHERE name = 'p' AND value = '{}' AND kind IN ({DIRECT}, {REPORT}, {ZAP})) GROUP BY kind",
            key.hex
        );
        self.rows("events that name the pubkey", &sql).await
    }

    /// Its short text notes that are replies, and the reactions to its events by others.
    pub(super) async fn day_counts(self, key: &Key) -> Result<(u64, u64), ReadError> {
        let sql = format!(
            "SELECT sum(replies), sum(reactions_recd) FROM bigbrotr.author_counts FINAL WHERE pubkey = {}",
            key.bytes()
        );
        let rows: Vec<(u64, u64)> = self.rows("counts of the pubkey", &sql).await?;
        Ok(rows.first().copied().unwrap_or_default())
    }

    /// Its place in the ranking `run`, and its rank from 0 to 100.
    pub(super) async fn place_of(
        self,
        key: &Key,
        run: u32,
    ) -> Result<Option<(u32, u8)>, ReadError> {
        let sql = format!(
            "SELECT position, rank FROM bigbrotr.rank WHERE run = {run} AND pubkey = {}",
            key.bytes()
        );
        let rows: Vec<(u32, u8)> = self.rows("rank of the pubkey", &sql).await?;
        Ok(rows.into_iter().next())
    }
}
