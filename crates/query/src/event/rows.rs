//! The statements of one event. Each reads by a key, with what a stranger wrote as a parameter.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use bigbrotr_core::doc::{Sought, declared};
use bigbrotr_core::policy::{KindClass, STANDING};
use bigbrotr_core::url::canonical;
use bigbrotr_core::{EventId, Kind};
use bigbrotr_pages::event::{Method, Signed};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::partition::{any_of, only, partition};
use bigbrotr_store::versions::can_be_newest;
use clickhouse::{Row, RowOwned, RowRead};
use serde::Deserialize;

use super::copies::Change;
use super::thread::{self, Post, REPLIES};
use super::{Copies, FOLLOWS, MOST, Relay, START};
use crate::doors::{Rest, USE_SQL, refused};
use crate::presence::{DELETION, VANISH};
use crate::{Budget, Query, ReadError};

/// `ids` has the first 16 characters of an id.
const ID8: usize = 16;

/// `created_at`, id and number of tags.
pub(super) type Version = (u64, String, u64);
/// A deletion request: its id, `created_at` and reason.
pub(super) type Requested = (String, u64, String);

pub(super) struct Versions {
    /// The newest first, `MOST` of them.
    pub(super) rows: Vec<Version>,
    pub(super) total: u64,
    /// When the first one was written.
    pub(super) since: u64,
}

#[derive(Row, Deserialize)]
struct Found {
    kind: u16,
    author: String,
    created_at: u64,
    tags: Vec<Vec<String>>,
    text: Option<String>,
    signature: String,
    insert_day: u16,
}

/// The record, for the time that is left of one request.
#[derive(Clone, Copy)]
pub(super) struct Reader<'q> {
    query: &'q Query,
    rest: Rest,
}

/// The number of the relay whose URL a copy has.
const RELAY_OF: &str = "toUInt32(dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(relay_url_id), relay_url_id))";

fn ids<'i>(ids: impl IntoIterator<Item = &'i str>) -> String {
    let ids = ids.into_iter().map(|id| format!("unhex('{id}')"));
    ids.collect::<Vec<String>>().join(", ")
}

fn in_tags(tag: &str, value: &str) -> String {
    format!("arrayExists(t -> t[1] = '{tag}' AND t[2] = {value}, tags)")
}

/// The rows of `events` and `copy_changes` of some events, each by its kind and its time: with the partition named, no
/// part of another one is opened.
fn at_times(events: impl IntoIterator<Item = (u16, u64)>) -> String {
    let (partitions, times): (Vec<u32>, BTreeSet<String>) = events
        .into_iter()
        .map(|(kind, at)| (partition(Kind(kind), at), at.to_string()))
        .unzip();
    format!(
        "{} AND created_at IN ({})",
        any_of(partitions),
        Vec::from_iter(times).join(", ")
    )
}

/// The newest version of an address that a relay still has, and how many versions it ever had.
pub(super) struct Held {
    /// Its `created_at` and its id; `None` when the relay has none any more.
    pub(super) newest: Option<(u64, String)>,
    pub(super) versions: u64,
}

/// The value of the `d` tag, for the coordinate of `event`.
fn d(event: &Signed) -> &str {
    let d = event
        .tags
        .iter()
        .find(|tag| tag.first().is_some_and(|name| name == "d"));
    d.and_then(|tag| tag.get(1)).map_or("", String::as_str)
}

/// The rows of `events` of each version of `event`, with the parameter `d`.
fn address(event: &Signed) -> String {
    format!(
        "kind = {} AND pk4 = unhex('{}') AND pubkey = unhex('{}') AND (kind < 30000 OR arrayFirst(t -> t[1] = 'd', tags)[2] = {{d:String}})",
        event.kind,
        event.pubkey.get(..8).unwrap_or_default(),
        event.pubkey
    )
}

impl<'q> Reader<'q> {
    pub(super) fn new(query: &'q Query, budget: Budget) -> Reader<'q> {
        Reader {
            query,
            rest: Rest::of(budget),
        }
    }

    /// What `reads` gives in a share of the time that is left. A fault takes no other part with it.
    pub(super) async fn part<T, F>(self, reads: impl FnOnce(Reader<'q>) -> F) -> Option<T>
    where
        F: Future<Output = Result<T, ReadError>>,
    {
        let query = self.query;
        let read = self
            .rest
            .extra(async |rest| reads(Reader { query, rest }).await);
        match read.await {
            Ok(read) => read.ok(),
            Err(error) => {
                tracing::warn!(%error, "a part of an event is not read; the answer says so");
                None
            }
        }
    }

    async fn rows<T: RowOwned + RowRead>(
        self,
        what: &str,
        sql: &str,
        params: &[(&str, &str)],
    ) -> Result<Vec<T>, ReadError> {
        let rows = self.query.read_with(sql, params, what, self.rest).await;
        let fix = || vec![USE_SQL.to_owned()];
        rows.map_err(|e| refused(e, Sought::Event, Some(self.rest.budget), fix()))
    }

    /// The event, and the insert day on which the record got it.
    pub(super) async fn event(self, id: &EventId) -> Result<(Signed, u16), ReadError> {
        let id = hex::encode(id.0);
        let before = self.query.look(Locator::Ids).await?;
        let of = format!("id8 = unhex('{}')", id.get(..ID8).unwrap_or_default());
        // ids that begin alike are few: eight of them is the work of somebody
        let sql = format!(
            "SELECT DISTINCT kind, created_at, lower(hex(pk4)) FROM bigbrotr.ids WHERE {of} LIMIT 8"
        );
        let keys: Vec<(u16, u64, String)> = self.rows("place of the event", &sql, &[]).await?;
        let mut found: Vec<Found> = Vec::new();
        if !keys.is_empty() {
            let starts = keys
                .iter()
                .map(|(.., pk4)| format!("startsWith(pubkey, unhex('{pk4}'))"));
            let sql = format!(
                "SELECT kind, lower(hex(e.pubkey)) AS author, created_at, tags, if(level = 'full', content, NULL) AS text, \
                        lower(hex(sig)) AS signature, insert_day FROM bigbrotr.events AS e FINAL \
                 PREWHERE {} AND ({}) AND id = unhex('{id}')",
                at_times(keys.iter().map(|(kind, at, _)| (*kind, *at))),
                Vec::from_iter(starts).join(" OR ")
            );
            found = self.rows("the event", &sql, &[]).await?;
        }
        let Some(found) = found.into_iter().next() else {
            let lacks = self.query.lacks(&before, &of, self.rest).await;
            lacks.map_err(|e| refused(e, Sought::Event, Some(self.rest.budget), Vec::new()))?;
            return Err(ReadError::NotFound {
                what: Sought::Event,
            });
        };
        let event = Signed {
            id,
            pubkey: found.author,
            created_at: found.created_at,
            kind: found.kind,
            tags: found.tags,
            content: found.text,
            sig: found.signature,
        };
        Ok((event, found.insert_day))
    }

    /// Of each relay that had a version of the address of `event` until `at_ms`, the newest one that it still has: of all
    /// versions, however many there are. As in NIP-01 the lower id is the newer one of two with the same time. One that is
    /// dated ahead is not the newest (`can_be_newest`), but where it is `event`: then the relay has what is asked.
    pub(super) async fn held(
        self,
        event: &Signed,
        at_ms: i64,
    ) -> Result<HashMap<u32, Held>, ReadError> {
        // the versions of an address of another kind are in the partitions of many months
        let partition = match STANDING.contains(&Kind(event.kind)) {
            true => only(partition(Kind(event.kind), event.created_at)),
            false => "1".to_owned(),
        };
        let sql = format!(
            "WITH argMaxIf((created_at, lower(hex(id))), (created_at, bitNot(id)), is_there AND can_be_newest) AS newest \
             SELECT relay, newest.1, newest.2, count() FROM (\
               SELECT {RELAY_OF} AS relay, created_at, id, \
                      (created_at, id) IN (SELECT created_at, id FROM bigbrotr.events \
                        WHERE {ADDRESS} AND ({CAN} OR id = unhex('{}'))) AS can_be_newest, \
                      argMax(change_number % 2 = 0, (method != 'import', at, change_number)) AS is_there \
               FROM (SELECT created_at, id, relay_url_id, change_number, method, min(first).noticed_at AS at \
                     FROM bigbrotr.copy_changes WHERE {partition} AND (created_at, id) IN (\
                       SELECT created_at, id FROM bigbrotr.events WHERE {ADDRESS}) \
                     GROUP BY created_at, id, relay_url_id, change_number, method \
                     HAVING toUnixTimestamp64Milli(at) <= {at_ms}) \
               GROUP BY relay, created_at, id) GROUP BY relay",
            event.id,
            ADDRESS = address(event),
            CAN = can_be_newest("created_at", "insert_day")
        );
        let of = [("d", d(event))];
        let rows: Vec<(u32, u64, String, u64)> = self
            .rows("versions that the relays have", &sql, &of)
            .await?;
        let held = |(relay, at, id, versions): (u32, u64, String, u64)| {
            let newest = (!id.is_empty()).then_some((at, id));
            (relay, Held { newest, versions })
        };
        Ok(rows.into_iter().map(held).collect())
    }

    /// The stored versions of a replaceable or addressable event, itself among them.
    pub(super) async fn versions(self, event: &Signed) -> Result<Versions, ReadError> {
        let sql = format!(
            "SELECT created_at, lower(hex(id)), length(argMax(tags, ver)), count() OVER (), min(created_at) OVER () \
             FROM bigbrotr.events WHERE {} GROUP BY created_at, id ORDER BY created_at DESC, id LIMIT {MOST}",
            address(event)
        );
        let of = [("d", d(event))];
        let rows: Vec<(u64, String, u64, u64, u64)> = self.rows("versions", &sql, &of).await?;
        let (total, since) = rows.first().map_or((0, 0), |row| (row.3, row.4));
        let rows = rows.into_iter().map(|(at, id, tags, ..)| (at, id, tags));
        Ok(Versions {
            rows: rows.collect(),
            total,
            since,
        })
    }

    /// The characters of each of `versions` whose content is kept.
    pub(super) async fn characters(
        self,
        event: &Signed,
        versions: &[Version],
    ) -> Result<HashMap<String, u64>, ReadError> {
        if versions.is_empty() {
            return Ok(HashMap::new());
        }
        let sql = format!(
            "SELECT lower(hex(id)), lengthUTF8(argMax(content, ver)) FROM bigbrotr.events \
             WHERE kind = {} AND pubkey = unhex('{}') AND {} AND id IN ({}) \
             GROUP BY id HAVING argMax(level, ver) = 'full'",
            event.kind,
            event.pubkey,
            at_times(versions.iter().map(|(at, ..)| (event.kind, *at))),
            ids(versions.iter().map(|(_, id, _)| id.as_str())),
        );
        let rows: Vec<(String, u64)> = self.rows("sizes of the versions", &sql, &[]).await?;
        Ok(rows.into_iter().collect())
    }

    /// The requests of the author to delete `event`: a kind 5 that names it, and a kind 62 to all relays for everything
    /// until then. A request to delete a request has no effect (NIP-09).
    pub(super) async fn requests(self, event: &Signed) -> Result<Vec<Requested>, ReadError> {
        let Signed {
            id,
            pubkey,
            created_at,
            kind,
            ..
        } = event;
        let coordinate = match Kind(*kind).class() {
            Some(KindClass::Replaceable) => format!("{kind}:{pubkey}:"),
            Some(KindClass::Addressable) => format!("{kind}:{pubkey}:{}", d(event)),
            _ => String::new(),
        };
        let start = ids(pubkey.get(..ID8));
        let keys = format!(
            "SELECT created_at FROM bigbrotr.tags WHERE kind = {DELETION} AND {kind} != {DELETION} \
               AND startsWith({start}, pk4) \
               AND (name = 'e' AND value = '{id}' OR name = 'a' AND {{a:String}} != '' AND value = {{a:String}}) \
             UNION DISTINCT SELECT created_at FROM bigbrotr.by_author \
             WHERE pk8 = {start} AND kind = {VANISH} AND created_at >= {created_at}"
        );
        let of = [("a", coordinate.as_str())];
        let before = self.query.look(Locator::Tags).await?;
        let times: Vec<u64> = self.rows("times of the requests", &keys, &of).await?;
        self.query.missed(&before).await?;
        if times.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT lower(hex(id)), created_at, substringUTF8(content, 1, {START}) FROM bigbrotr.events FINAL \
             WHERE {} AND pubkey = unhex('{pubkey}') AND (\
               kind = {DELETION} AND ({} OR {{a:String}} != '' AND created_at >= {created_at} AND {}) \
               OR kind = {VANISH} AND created_at >= {created_at} AND {}) ORDER BY created_at, id LIMIT {MOST}",
            at_times(times.iter().map(|at| (DELETION, *at))),
            in_tags("e", &format!("'{id}'")),
            in_tags("a", "{a:String}"),
            in_tags("relay", "'ALL_RELAYS'"),
        );
        self.rows("requests to delete", &sql, &of).await
    }

    /// The relays that the newest list of `pubkey` names for writing (NIP-65), in canonical form.
    pub(super) async fn write_relays(self, pubkey: &str) -> Result<BTreeSet<String>, ReadError> {
        let sql = format!(
            "SELECT tags FROM bigbrotr.events WHERE kind = 10002 AND pubkey = unhex('{pubkey}') \
             ORDER BY created_at DESC, id, ver DESC LIMIT 1"
        );
        let lists: Vec<Vec<Vec<String>>> = self.rows("relay list", &sql, &[]).await?;
        let url = |tag: Vec<String>| match tag.as_slice() {
            [name, url, ..] if name == "r" && tag.get(2).is_none_or(|mark| mark != "read") => {
                Some(canonical(url).ok()?.as_str().to_owned())
            }
            _ => None,
        };
        Ok(lists.into_iter().flatten().filter_map(url).collect())
    }

    /// What was noticed until `at_ms` of the copies of `events`, each with its kind and its `created_at`.
    pub(super) async fn copies(
        self,
        events: &BTreeSet<(u16, u64, &str)>,
        at_ms: i64,
    ) -> Result<Copies, ReadError> {
        let keys = events
            .iter()
            .map(|(_, at, id)| format!("({at}, unhex('{id}'))"));
        let sql = format!(
            "SELECT lower(hex(id)), {RELAY_OF}, \
                    toUnixTimestamp64Milli(min(first).noticed_at) AS at_ms, change_number, \
                    toString(method), with_auth \
             FROM bigbrotr.copy_changes WHERE {} AND (created_at, id) IN ({}) \
             GROUP BY id, relay_url_id, change_number, method, with_auth, import_id HAVING at_ms <= {at_ms}",
            at_times(events.iter().map(|(kind, at, _)| (*kind, *at))),
            keys.collect::<Vec<String>>().join(", ")
        );
        let rows: Vec<(String, u32, i64, u16, String, bool)> =
            self.rows("copies", &sql, &[]).await?;
        let mut copies = Copies::new();
        for (id, relay, at_ms, number, method, with_auth) in rows {
            let method = match method.as_str() {
                "live" => Method::Live,
                "neg" => Method::Ids,
                "import" => Method::Import,
                _ => Method::Past,
            };
            let of = copies.entry(id).or_default().entry(relay).or_default();
            of.push(Change {
                at_ms,
                number,
                method,
                with_auth,
            });
        }
        Ok(copies)
    }

    /// The relays that were read, those `with_copy`, and those of `list`. `asked_ms` is of the newest reading until `at_ms`
    /// that got everything of the second of `event`, and that began when the record had the copies it compares with.
    pub(super) async fn relays(
        self,
        event: &Signed,
        insert_day: u16,
        at_ms: i64,
        with_copy: &BTreeSet<u32>,
        list: &[&str],
    ) -> Result<Vec<Relay>, ReadError> {
        let Signed {
            created_at: at,
            kind,
            ..
        } = event;
        let with_copy: Vec<String> = with_copy.iter().map(u32::to_string).collect();
        let sql = format!(
            "WITH x -> dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(x), x) AS relay_of, \
               (SELECT max(if(state = 'running', toDateTime64('2299-12-31 00:00:00', 3, 'UTC'), updated)) \
                FROM bigbrotr.prune_log FINAL WHERE what IN ('months', 'provenance', 'keep') \
                  AND has(JSONExtract(arg, 'Array(UInt32)'), {partition})) AS removed \
             SELECT toUInt32(n.relay) AS number, argMaxIf(n.url, n.discovered_at, n.id = n.relay), any(r.asked_ms), \
                    countIf(has(splitByChar('\\n', {{list:String}}), n.url)) AS listed \
             FROM (SELECT relay_of(id) AS relay, id, url, discovered_at FROM bigbrotr.relay_urls FINAL \
                   WHERE network != 'import') AS n \
             LEFT JOIN (\
               SELECT relay_of(relay_url_id) AS relay, 1 AS is_read, maxIf(toUnixTimestamp64Milli(started_at), \
                 greatest(created_from, read_back_to) <= {at} AND {at} < created_to AND {at} <= toUnixTimestamp(started_at) \
                 AND arrayExists(run -> {kind} BETWEEN run.1 AND run.2, kinds) AND NOT has(incomplete_created_at, {at}) \
                 AND (ids_not_given = 0 OR {insert_day} < toUInt16(toDate(started_at, 'UTC'))) \
                 AND toUnixTimestamp64Milli(started_at) <= {at_ms} AND started_at > removed \
                 AND insert_day NOT IN (SELECT off FROM bigbrotr.off_days)) AS asked_ms \
               FROM bigbrotr.readings FINAL WHERE looks_at = 'past' GROUP BY relay) AS r ON r.relay = n.relay \
             GROUP BY n.relay HAVING any(r.is_read) = 1 OR listed > 0 OR has([{with_copy}]::Array(UInt32), number) \
             ORDER BY number",
            // the kinds that stay when their month goes: no removal of a month is one of them
            partition = partition(Kind(*kind), *at),
            with_copy = with_copy.join(", "),
        );
        let list = list.join("\n");
        let of = [("list", list.as_str())];
        let rows: Vec<(u32, String, i64, u64)> =
            self.rows("relays of the event", &sql, &of).await?;
        let relay = |(number, url, asked_ms, listed)| Relay {
            number,
            url,
            asked_ms,
            listed,
        };
        Ok(rows.into_iter().map(relay).collect())
    }

    /// What `event` replies to, and the oldest `MOST` posts that name it, with the number of all of them.
    pub(super) async fn posts(self, event: &Signed) -> Result<(Vec<Post>, u64), ReadError> {
        let id = &event.id;
        let above = thread::answers(event.kind, &event.tags);
        let above: BTreeSet<&str> = above
            .into_iter()
            .flat_map(|(root, parent)| [root, parent])
            .collect();
        let kinds = REPLIES.map(|kind| kind.to_string()).join(", ");
        let start = ids(above.iter().filter_map(|id| id.get(..ID8)));
        let above_keys = match above.is_empty() {
            true => String::new(),
            false => format!(
                " UNION ALL SELECT DISTINCT kind, created_at, lower(hex(pk4)), toUInt64(0) FROM bigbrotr.ids \
                 WHERE id8 IN ({start})"
            ),
        };
        let sql = format!(
            "SELECT * FROM (SELECT kind, created_at, lower(hex(pk4)) AS start, count() OVER () FROM (\
               SELECT DISTINCT kind, created_at, pk4, id4 FROM bigbrotr.tags \
               WHERE name IN ('e', 'E') AND value = '{id}' AND kind IN ({kinds})) \
             ORDER BY created_at, pk4, id4 LIMIT {MOST}){above_keys}"
        );
        let before = self.query.look(Locator::Tags).await?;
        let keys: Vec<(u16, u64, String, u64)> = self.rows("replies", &sql, &[]).await?;
        self.query.missed(&before).await?;
        let total = keys.iter().map(|(.., total)| *total).max().unwrap_or(0);
        if keys.is_empty() {
            return Ok((Vec::new(), total));
        }
        let term = |(kind, at, start, _): &(u16, u64, String, u64)| {
            format!("kind = {kind} AND created_at = {at} AND startsWith(pubkey, unhex('{start}'))")
        };
        let terms: BTreeSet<String> = keys.iter().map(term).collect();
        let is_above = match above.is_empty() {
            true => String::new(),
            false => format!(" OR id IN ({})", ids(above.iter().copied())),
        };
        let sql = format!(
            "SELECT lower(hex(p.id)) AS id, lower(hex(p.pubkey)) AS pubkey, created_at, kind, \
                    arrayFilter(t -> t[1] IN ('e', 'E'), p.tags) AS tags, substringUTF8(content, 1, {START}) AS text \
             FROM (SELECT * FROM bigbrotr.events FINAL PREWHERE {} AND ({}) \
                   WHERE arrayExists(t -> t[1] IN ('e', 'E') AND t[2] = '{id}', tags){is_above}) AS p",
            at_times(keys.iter().map(|(kind, at, ..)| (*kind, *at))),
            Vec::from_iter(terms).join(" OR ")
        );
        Ok((self.rows("posts of the thread", &sql, &[]).await?, total))
    }

    /// When each of `keys` wrote last, until `now`: an author can sign any time.
    pub(super) async fn last_events(
        self,
        keys: &[&str],
        now: u64,
    ) -> Result<HashMap<String, u64>, ReadError> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let sql = format!(
            "SELECT lower(hex(pk8)), max(created_at) FROM bigbrotr.by_author \
             WHERE pk8 IN ({}) AND created_at <= {now} GROUP BY pk8",
            ids(keys.iter().filter_map(|key| key.get(..ID8)))
        );
        let rows: Vec<(String, u64)> = self.rows("last events", &sql, &[]).await?;
        let last: HashMap<String, u64> = rows.into_iter().collect();
        let of = |key: &&str| Some(((*key).to_owned(), *last.get(key.get(..ID8)?)?));
        Ok(keys.iter().filter_map(of).collect())
    }

    /// Whether the newest follow list of each of `keys` names `author`; none for a key whose list was not found.
    pub(super) async fn follows_back(
        self,
        keys: &[&str],
        author: &str,
    ) -> Result<HashMap<String, bool>, ReadError> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let keys = ids(keys.iter().copied());
        let sql = format!(
            "SELECT lower(hex(pubkey)), {} FROM bigbrotr.events \
             WHERE kind = {FOLLOWS} AND pubkey IN ({keys}) AND (pubkey, created_at) IN (\
               SELECT pubkey, max(created_at) FROM bigbrotr.events WHERE kind = {FOLLOWS} AND pubkey IN ({keys}) \
               GROUP BY pubkey) \
             ORDER BY pubkey, id, ver DESC LIMIT 1 BY pubkey",
            in_tags("p", &format!("'{author}'"))
        );
        let rows: Vec<(String, bool)> = self.rows("lists that follow back", &sql, &[]).await?;
        Ok(rows.into_iter().collect())
    }

    /// The names that `keys` give themselves in their newest profile (kind 0).
    pub(super) async fn names(
        self,
        keys: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, String>, ReadError> {
        let sql = format!(
            "SELECT lower(hex(pubkey)), argMax(content, (created_at, bitNot(id), ver)) FROM bigbrotr.events \
             WHERE kind = 0 AND pubkey IN ({}) GROUP BY pubkey",
            ids(keys.iter().map(String::as_str))
        );
        let rows: Vec<(String, String)> = self.rows("names", &sql, &[]).await?;
        let name = |(key, profile): (String, String)| Some((key, declared(&profile, "name")?));
        Ok(rows.into_iter().filter_map(name).collect())
    }

    /// The relays whose NIP-11 document states a limit of a message below `size`.
    pub(super) async fn lower_limits(self, size: u64) -> Result<u64, ReadError> {
        let sql = format!(
            "SELECT uniqExact(relay_url_id) FROM bigbrotr.nip11_facts \
             WHERE JSONExtractUInt(facts, 'limitation', 'max_message_length') BETWEEN 1 AND {}",
            size.saturating_sub(1)
        );
        let rows: Vec<u64> = self.rows("limits of the relays", &sql, &[]).await?;
        Ok(rows.first().copied().unwrap_or(0))
    }
}
