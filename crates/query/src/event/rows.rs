//! The statements of one event. Each reads by a key.

use std::collections::{BTreeSet, HashMap};

use bigbrotr_core::policy::{KindClass, STANDING};
use bigbrotr_core::url::canonical;
use bigbrotr_core::{EventId, Kind, PubKey};
use bigbrotr_pages::event::{Method, Signed};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::partition::{only, partition};
use bigbrotr_store::versions::can_be_newest;
use clickhouse::Row;
use serde::Deserialize;

use super::copies::Change;
use super::thread::{self, Post, REPLIES};
use super::{Copies, DELETION, FOLLOWS, MOST, Relay, START, VANISH};
use crate::ReadError;
use crate::lists::Key;
use crate::reader::Reader;
use crate::stored::{Stored, among, at_keys, at_times};

const RELAY_LIST: u16 = 10_002;

/// A post that names an event, and how many do.
#[derive(Row, Deserialize)]
struct Answer {
    created_at: u64,
    kind: u16,
    pk4: [u8; 4],
    id4: [u8; 4],
    total: u64,
}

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

/// The number of the relay whose URL a copy has.
const RELAY_OF: &str = "toUInt32(dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(relay_url_id), relay_url_id))";

fn ids<'i>(ids: impl IntoIterator<Item = &'i str>) -> String {
    among(ids.into_iter().map(|id| format!("unhex('{id}')")))
}

/// What a stranger wrote, as a value of a statement.
fn text(value: &str) -> String {
    format!("unhex('{}')", hex::encode(value))
}

fn in_tags(tag: &str, value: &str) -> String {
    format!("arrayExists(t -> t[1] = '{tag}' AND t[2] = {value}, tags)")
}

/// The start of the key of `events` for the pubkey `key`, in hex.
fn of_key(kind: u16, key: &str) -> String {
    let start = key.get(..8).unwrap_or_default();
    format!("kind = {kind} AND pk4 = unhex('{start}') AND pubkey = unhex('{key}')")
}

/// The rows of `events` of each version of `event`.
fn versions_of(event: &Signed) -> String {
    let of = of_key(event.kind, &event.pubkey);
    if Kind(event.kind).class() != Some(KindClass::Addressable) {
        return of;
    }
    let (d, start) = (text(d(event)), event.pubkey.get(..8).unwrap_or_default());
    format!(
        "{of} AND created_at IN (SELECT created_at FROM bigbrotr.lists WHERE name = 'd' AND value = {d} \
                                 AND kind = {} AND pk4 = unhex('{start}')) \
         AND arrayFirst(t -> t[1] = 'd', tags)[2] = {d}",
        event.kind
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

impl Reader<'_> {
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
                        WHERE {VERSIONS} GROUP BY kind, pubkey, created_at, id \
                        HAVING {CAN} OR id = unhex('{}')) AS can_be_newest, \
                      argMax(change_number % 2 = 0, (method != 'import', at, change_number)) AS is_there \
               FROM (SELECT created_at, id, relay_url_id, change_number, method, min(first).noticed_at AS at \
                     FROM bigbrotr.copy_changes WHERE {partition} AND (created_at, id) IN (\
                       SELECT created_at, id FROM bigbrotr.events WHERE {VERSIONS}) \
                     GROUP BY created_at, id, relay_url_id, change_number, method \
                     HAVING toUnixTimestamp64Milli(at) <= {at_ms}) \
               GROUP BY relay, created_at, id) GROUP BY relay",
            event.id,
            VERSIONS = versions_of(event),
            CAN = can_be_newest("created_at", "argMax(insert_day, ver)")
        );
        let rows: Vec<(u32, u64, String, u64)> =
            self.rows("versions that the relays have", &sql).await?;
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
             FROM bigbrotr.events WHERE {} \
             GROUP BY kind, pubkey, created_at, id ORDER BY created_at DESC, id LIMIT {MOST}",
            versions_of(event)
        );
        let rows: Vec<(u64, String, u64, u64, u64)> = self.rows("versions", &sql).await?;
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
             WHERE {} AND {} AND id IN ({}) GROUP BY id HAVING argMax(level, ver) = 'full'",
            of_key(event.kind, &event.pubkey),
            at_times(versions.iter().map(|(at, ..)| (event.kind, *at))),
            ids(versions.iter().map(|(_, id, _)| id.as_str())),
        );
        let rows: Vec<(String, u64)> = self.rows("sizes of the versions", &sql).await?;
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
            Some(KindClass::Replaceable) => Some(format!("{kind}:{pubkey}:")),
            Some(KindClass::Addressable) => Some(format!("{kind}:{pubkey}:{}", d(event))),
            _ => None,
        };
        let coordinate = coordinate.as_deref().map(text);
        let in_list = |name: &str, value: &str, kind: u16| {
            format!("name = '{name}' AND value = {value} AND kind = {kind}")
        };
        let mut lists = vec![format!(
            "{} AND created_at >= {created_at}",
            in_list(".", &ids(pubkey.get(..16)), VANISH)
        )];
        let mut says = vec![format!(
            "kind = {VANISH} AND {}",
            in_tags("relay", "'ALL_RELAYS'")
        )];
        if *kind != DELETION {
            lists.push(in_list("e", &format!("'{id}'"), DELETION));
            says.push(format!(
                "kind = {DELETION} AND {}",
                in_tags("e", &format!("'{id}'"))
            ));
            if let Some(coordinate) = &coordinate {
                lists.push(format!(
                    "{} AND created_at >= {created_at}",
                    in_list("a", coordinate, DELETION)
                ));
                says.push(format!(
                    "kind = {DELETION} AND created_at >= {created_at} AND {}",
                    in_tags("a", coordinate)
                ));
            }
        }
        // the whole pubkey stands before the limit, so nobody else can fill it
        let sql = format!(
            "SELECT lower(hex(id)), created_at, substringUTF8(content, 1, {START}) FROM (\
               SELECT id, kind, created_at, tags, content FROM bigbrotr.events \
               WHERE {} AND (({}) OR ({})) AND (created_at, toFixedString(substring(id, 1, 4), 4)) IN (\
                 SELECT created_at, id4 FROM bigbrotr.lists WHERE pk4 = unhex('{}') AND ({})) \
               ORDER BY ver DESC LIMIT 1 BY id) \
             WHERE {} ORDER BY created_at, id LIMIT {MOST}",
            only(partition(Kind(DELETION), 0)),
            of_key(DELETION, pubkey),
            of_key(VANISH, pubkey),
            pubkey.get(..8).unwrap_or_default(),
            lists.join(" OR "),
            says.join(" OR "),
        );
        let before = self.query.look(Locator::Lists).await?;
        let requests = self.rows("requests to delete", &sql).await?;
        self.query.missed(&before).await?;
        Ok(requests)
    }

    /// The relays that the newest list of `pubkey` names for writing (NIP-65), in canonical form.
    pub(super) async fn write_relays(self, pubkey: PubKey) -> Result<BTreeSet<String>, ReadError> {
        let lists = self.standing(RELAY_LIST, &[pubkey]).await?;
        let url = |tag: Vec<String>| match tag.as_slice() {
            [name, url, ..] if name == "r" && tag.get(2).is_none_or(|mark| mark != "read") => {
                Some(canonical(url).ok()?.as_str().to_owned())
            }
            _ => None,
        };
        let tags = lists.into_values().flat_map(|list: Stored| list.tags);
        Ok(tags.filter_map(url).collect())
    }

    /// What was noticed until `at_ms` of the copies of `events`, each with its kind and its `created_at`.
    pub(crate) async fn copies(
        self,
        events: &BTreeSet<(u16, u64, &str)>,
        at_ms: i64,
    ) -> Result<Copies, ReadError> {
        if events.is_empty() {
            return Ok(Copies::new());
        }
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
            among(keys)
        );
        let rows: Vec<(String, u32, i64, u16, String, bool)> = self.rows("copies", &sql).await?;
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
        let list = among(list.iter().map(|url| text(url)));
        let sql = format!(
            "WITH x -> dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(x), x) AS relay_of, \
               (SELECT max(if(state = 'running', toDateTime64('2299-12-31 00:00:00', 3, 'UTC'), updated)) \
                FROM bigbrotr.prune_log FINAL WHERE what IN ('months', 'keep') \
                  AND has(JSONExtract(arg, 'Array(UInt32)'), {partition})) AS removed \
             SELECT toUInt32(n.relay) AS number, argMaxIf(n.url, n.discovered_at, n.id = n.relay), any(r.asked_ms), \
                    countIf(has([{list}]::Array(String), n.url)) AS listed \
             FROM (SELECT relay_of(id) AS relay, id, url, discovered_at FROM bigbrotr.relay_urls FINAL \
                   WHERE network != 'import') AS n \
             LEFT JOIN (\
               SELECT relay_of(relay_url_id) AS relay, 1 AS is_read, maxIf(toUnixTimestamp64Milli(started_at), \
                 greatest(created_from, read_back_to) <= {at} AND {at} < created_to AND {at} <= toUnixTimestamp(started_at) \
                 AND arrayExists(run -> {kind} BETWEEN run.1 AND run.2, kinds) AND NOT has(incomplete_created_at, {at}) \
                 AND (ids_not_given = 0 OR {insert_day} < toUInt16(toDate(started_at, 'UTC'))) \
                 AND toUnixTimestamp64Milli(started_at) <= {at_ms} AND started_at > removed) AS asked_ms \
               FROM bigbrotr.readings FINAL WHERE looks_at = 'past' GROUP BY relay) AS r ON r.relay = n.relay \
             GROUP BY n.relay HAVING any(r.is_read) = 1 OR listed > 0 OR has([{with_copy}]::Array(UInt32), number) \
             ORDER BY number",
            // the kinds that stay when their month goes: no removal of a month is one of them
            partition = partition(Kind(*kind), *at),
            with_copy = with_copy.join(", "),
        );
        let rows: Vec<(u32, String, i64, u64)> = self.rows("relays of the event", &sql).await?;
        let relay = |(number, url, asked_ms, listed)| Relay {
            number,
            url,
            asked_ms,
            listed,
        };
        Ok(rows.into_iter().map(relay).collect())
    }

    /// The URLs of some relays, by their numbers.
    pub(crate) async fn urls(
        self,
        relays: &BTreeSet<u32>,
    ) -> Result<HashMap<u32, String>, ReadError> {
        let sql = format!(
            "SELECT id, argMax(url, discovered_at) FROM bigbrotr.relay_urls WHERE id IN ({}) GROUP BY id",
            among(relays.iter())
        );
        let rows: Vec<(u32, String)> = self.rows("URLs of the relays", &sql).await?;
        Ok(rows.into_iter().collect())
    }

    /// What `event` replies to, and the oldest `MOST` posts that name it, with the number of all of them.
    pub(super) async fn posts(self, event: &Signed) -> Result<(Vec<Post>, u64), ReadError> {
        let id = &event.id;
        let above = thread::answers(event.kind, &event.tags);
        let above: BTreeSet<&str> = above
            .into_iter()
            .flat_map(|(root, parent)| [root, parent])
            .collect();
        let sql = format!(
            "SELECT created_at, kind, pk4, id4, count() OVER () AS total FROM (\
               SELECT DISTINCT created_at, kind, pk4, id4 FROM bigbrotr.lists \
               WHERE name IN ('e', 'E') AND value = '{id}' AND kind IN ({})) \
             ORDER BY created_at, pk4, id4 LIMIT {MOST}",
            among(REPLIES.iter())
        );
        let before = self.query.look(Locator::Lists).await?;
        let replies: Vec<Answer> = self.rows("replies", &sql).await?;
        self.query.missed(&before).await?;
        let total = replies.first().map_or(0, |reply| reply.total);
        let whole_id = |id: &&str| Some(EventId(hex::decode(id).ok()?.try_into().ok()?));
        let above_ids: Vec<EventId> = above.iter().filter_map(whole_id).collect();
        let before = self.query.look(Locator::Ids).await?;
        let mut keys = self.keys_of(&above_ids).await?;
        self.query.missed(&before).await?;
        keys.extend(replies.iter().map(|reply| Key {
            created_at: reply.created_at,
            kind: reply.kind,
            pk4: reply.pk4,
            id4: reply.id4,
        }));
        if keys.is_empty() {
            return Ok((Vec::new(), total));
        }
        let is_above = match above.is_empty() {
            true => String::new(),
            false => format!(" OR id IN ({})", ids(above.iter().copied())),
        };
        let sql = format!(
            "SELECT lower(hex(p.id)) AS id, lower(hex(p.pubkey)) AS pubkey, created_at, kind, \
                    arrayFilter(t -> t[1] IN ('e', 'E'), p.tags) AS tags, substringUTF8(content, 1, {START}) AS text \
             FROM (SELECT id, pubkey, created_at, kind, tags, content FROM bigbrotr.events WHERE {} \
                   ORDER BY ver DESC LIMIT 1 BY id) AS p \
             WHERE arrayExists(t -> t[1] IN ('e', 'E') AND t[2] = '{id}', p.tags){is_above}",
            at_keys(&keys)
        );
        Ok((self.rows("posts of the thread", &sql).await?, total))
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
            "SELECT lower(hex(value)), max(created_at) FROM bigbrotr.lists \
             WHERE name = '.' AND value IN ({}) AND created_at <= {now} GROUP BY value",
            ids(keys.iter().filter_map(|key| key.get(..16)))
        );
        let rows: Vec<(String, u64)> = self.rows("last events", &sql).await?;
        let last: HashMap<String, u64> = rows.into_iter().collect();
        let of = |key: &&str| Some(((*key).to_owned(), *last.get(key.get(..16)?)?));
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
        let keys = keys.iter().filter_map(|key| Some((key.get(..8)?, key)));
        let keys = among(keys.map(|(start, key)| format!("(unhex('{start}'), unhex('{key}'))")));
        let lists = format!("kind = {FOLLOWS} AND (pk4, pubkey) IN ({keys})");
        // a list is large: the tags of the newest one alone
        let sql = format!(
            "SELECT lower(hex(pubkey)), {} FROM bigbrotr.events WHERE {lists} AND (pubkey, created_at) IN (\
               SELECT pubkey, created_at FROM bigbrotr.events WHERE {lists} GROUP BY kind, pubkey, created_at, id \
               HAVING {} ORDER BY created_at DESC LIMIT 1 BY pubkey) \
             ORDER BY pubkey, id, ver DESC LIMIT 1 BY pubkey",
            in_tags("p", &format!("'{author}'")),
            can_be_newest("created_at", "argMax(insert_day, ver)")
        );
        let rows: Vec<(String, bool)> = self.rows("lists that follow back", &sql).await?;
        Ok(rows.into_iter().collect())
    }

    /// The relays whose NIP-11 document states a limit of a message below `size`.
    pub(super) async fn lower_limits(self, size: u64) -> Result<u64, ReadError> {
        let sql = format!(
            "SELECT uniqExact(relay_url_id) FROM bigbrotr.nip11_facts \
             WHERE JSONExtractUInt(facts, 'limitation', 'max_message_length') BETWEEN 1 AND {}",
            size.saturating_sub(1)
        );
        let rows: Vec<u64> = self.rows("limits of the relays", &sql).await?;
        Ok(rows.first().copied().unwrap_or(0))
    }
}
