//! One pubkey: the answer of `bigbrotr-pages` from the events that it signed (`rows.rs`), their copies (`copies.rs`), the
//! follow lists and the ranking. What an event list says is of now; what the day job counts is of its last day. Each part
//! but the events is an extra, and one that is not read is `None`.

mod copies;
pub(crate) mod rows;

use std::collections::{BTreeMap, HashMap};

use bigbrotr_core::doc::{RelayState as Life, Sought, declared};
use bigbrotr_core::filter::Filter;
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::time::Date;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Kind, Level, PubKey, clock, num};
use bigbrotr_pages::list::List;
use bigbrotr_pages::pubkey::{
    DeletionRequests, Followed, Followers, Follows, Metadata, OnRelay, Pubkey, Rank, RelayList,
    Traffic, Vanish,
};
use bigbrotr_pages::shape::{Count, Counts, EVENTS, Hours, OverTime, Thing, Value};
use bigbrotr_pages::things::{Names, RelayState, Standing};
use bigbrotr_store::lookup::Registered;
use bigbrotr_store::periods::Of;

use self::copies::{Copied, Here};
use self::rows::{Follower, Key, Newest, OfKind};
use crate::counted::{self, Number, Sum, kinds_of, over_months, summed};
use crate::reader::{Pages, Reader, whole};
use crate::relay::standing::{seconds, standing};
use crate::relay::{answered, day_of, last_days};
use crate::{Budget, Query, ReadError, RowCount};

pub(crate) const PROFILE: u16 = 0;
const NOTE: u16 = 1;
const FOLLOWS: u16 = 3;
const DIRECT: u16 = 4;
const DELETION: u16 = 5;
const REACTION: u16 = 7;
const VANISH: u16 = 62;
const REPORT: u16 = 1984;
const ZAP: u16 = 9735;
const MUTES: u16 = 10_000;
pub(crate) const RELAY_LIST: u16 = 10_002;
/// The copies of the events of a pubkey are looked up one by one, for a pubkey with so many events or fewer (start value).
const LOOKED_UP: u64 = 20_000;
const MONTH_DAYS: u16 = 30;
const MONTH: u64 = 30 * 86_400;
const LATEST: usize = 10;
/// The characters of a text that a stranger wrote.
const LONG: usize = 2_000;
const RANK: Count = Count::new("rank", "Rank");

/// What a reader asks of a pubkey beside its name.
#[derive(Clone, Debug)]
pub struct PubkeyAsked {
    /// The `next` of a list: its name and the number of the rows before, `relays-50`.
    pub after: Option<String>,
    /// The rows of each list.
    pub limit: u16,
    /// The pubkey from which its place is asked too. The answer has the name of this one: the walk is of the caller, who
    /// holds the graph.
    pub seen_from: Option<PubKey>,
}

/// The relays of this installation, and the addresses that lead to each.
pub(crate) struct Relays {
    all: Vec<(Registered, Standing)>,
    by_url: HashMap<String, u32>,
}

impl Relays {
    /// How the relay of an address is now; `None` for one that the registry does not have.
    pub(crate) fn state(&self, url: &str) -> Option<RelayState> {
        let id = self.by_url.get(url)?;
        let at = self.all.binary_search_by_key(id, |(relay, _)| relay.id);
        self.all.get(at.ok()?).map(|(_, now)| now.state)
    }
}

impl Query {
    /// What the record has of `pubkey`. One that signed nothing here has a page too: others can name it.
    pub async fn pubkey(
        &self,
        pubkey: &PubKey,
        asked: &PubkeyAsked,
        budget: Budget,
    ) -> Result<Pubkey, ReadError> {
        let lists = ["relays", "followers.list", "follows.list"];
        let pages = Pages::of(asked.after.as_deref(), asked.limit, &lists)?;
        let db = Reader::new(self, Sought::Author, budget);
        let read = Box::pin(self.pubkey_in(pubkey, asked.seen_from, &pages, db));
        RowCount::measured(budget.max_rows_to_read, read).await.0
    }

    async fn pubkey_in(
        &self,
        pubkey: &PubKey,
        seen_from: Option<PubKey>,
        pages: &Pages,
        db: Reader<'_>,
    ) -> Result<Pubkey, ReadError> {
        let now_ms = clock::now_ms();
        let now = seconds(now_ms);
        let keys = [Key::new(pubkey)];
        let [key] = &keys;
        // without these two the answer would say "none" of what was not read
        let kinds = &db.kinds_of(key).await?;
        let newest = db.newest_of(&keys, &[PROFILE, FOLLOWS, RELAY_LIST]).await?;
        let newest: HashMap<u16, Newest> = newest.into_iter().map(|one| (one.kind, one)).collect();
        let events: u64 = kinds.iter().map(|one| one.events).sum();
        let own = |kind: u16| {
            let found: u64 = kinds
                .iter()
                .filter(|one| one.kind == kind)
                .map(|one| one.events)
                .sum();
            let is_kept = self.kinds.level(Kind(kind)) != Level::Skip;
            (is_kept || found > 0).then_some(found)
        };
        let metadata = newest.get(&PROFILE).map(metadata);
        let list = newest.get(&RELAY_LIST);
        let named = list.filter(|list| list.has_tags).map(named);

        let (relays, hours, tags, vanish) = (
            db.part(|db| self.relays_now(now_ms, db)).await,
            db.part(|db| db.hours_of(key)).await,
            db.part(|db| db.tags_of(key, kinds)).await,
            db.part(|db| async move {
                match own(VANISH) {
                    Some(1..) => db.vanish_of(key).await.map(Some),
                    Some(0) => Ok(Some(Vec::new())),
                    None => Ok(None),
                }
            })
            .await,
        );
        let copied = db.part(|db| async move {
            match events {
                ..=LOOKED_UP => Ok(Some(Copied::of(events, &db.copies_of(key).await?))),
                _ => Ok(None),
            }
        });
        let copied = copied.await.flatten();
        let (followers, follows, traffic, rank) = (
            db.part(|db| self.followers(key, pages, db)).await,
            db.part(|db| self.followed(key, newest.get(&FOLLOWS), pages, db))
                .await,
            db.part(|db| self.traffic(key, own, db)).await,
            db.part(|db| self.rank_of(key, db)).await,
        );
        let (followers, mut names) = followers.flatten().unzip();
        let (follows, others) = follows.flatten().unzip();
        names
            .get_or_insert_default()
            .extend(others.unwrap_or_default());
        let mut names = names.unwrap_or_default();
        names.extend(metadata.as_ref().and_then(|of| {
            let name = of.name.clone()?;
            Some((hex::encode(pubkey.0), name))
        }));
        if let Some(other) = seen_from {
            names.extend(db.names_beside([other.0].into_iter()).await);
        }

        let of = Filter {
            authors: vec![*pubkey],
            ..Filter::default()
        };
        let latest = self.newest_events(&of, LATEST, &mut names, db).await;

        let has = copied.as_ref().zip(relays.as_ref());
        let on = has.map(|(copied, relays)| {
            let named = named.as_deref().unwrap_or_default();
            pages.cut("relays", self.on_relays(copied, relays, named))
        });
        let days = match &on {
            Some(_) => {
                let first = day_of(now_ms).saturating_sub(MONTH_DAYS - 1);
                let days = db.part(|db| db.days(None, first)).await;
                days.map(|days| (days, first))
            }
            None => None,
        };
        let on = on.map(|list| List {
            approximate: false,
            rows: list
                .rows
                .into_iter()
                .map(|(id, row)| OnRelay {
                    answered: days
                        .as_ref()
                        .and_then(|(days, first)| answered(&last_days(days.get(&id?), *first))),
                    ..row
                })
                .collect(),
            total: list.total,
            first: list.first,
            next: list.next,
        });
        let sum = copied.as_ref().map(|copied| copied.sum);
        let [hashtags, clients] = match tags {
            Some([hashtags, clients]) => [Some(hashtags), Some(clients)],
            None => [None, None],
        };
        Ok(Pubkey {
            as_of: now,
            pubkey: hex::encode(pubkey.0),
            metadata,
            names,
            first_event: kinds.iter().map(|one| one.first).min(),
            last_event: kinds.iter().map(|one| one.last).max(),
            events: Some(events),
            on_relays: has.map(|(copied, relays)| {
                let share = |(relay, _): &(Registered, Standing)| copied.share(relay.id);
                relays.all.iter().map(share).collect()
            }),
            on_one_relay_only: sum.map(|sum| sum.on_one),
            on_no_relay: sum.map(|sum| sum.events - sum.found),
            copies_per_event: sum.and_then(|sum| sum.average()),
            relay_list: relay_list(
                list,
                named.as_deref(),
                relays.as_ref(),
                copied.as_ref(),
                now,
            ),
            relays: on,
            latest,
            over_time: (events > 0).then(|| over_time(kinds, now_ms)),
            hours: hours.map(Hours),
            kinds: (events > 0).then(|| kinds_of(&by_kind(kinds))),
            hashtags,
            clients,
            traffic,
            copies: copied.as_ref().map(|all| counted::copies(&all.by_relays)),
            followers,
            follows,
            versions: Some(versions(kinds)),
            deletion_requests: own(DELETION).map(|requests| DeletionRequests {
                requests,
                // where the events are that they name is not counted yet
                events: None,
            }),
            vanish_requests: vanish
                .flatten()
                .map(|all| all.iter().map(|one| one.request(has)).collect()),
            rank: rank.flatten(),
            signed: None,
        })
    }

    pub(crate) async fn relays_now(
        &self,
        now_ms: i64,
        db: Reader<'_>,
    ) -> Result<Relays, ReadError> {
        let all = self.registry(db, now_ms).await?;
        let ids: HashMap<&str, u32> = all.iter().map(|one| (one.url.as_str(), one.id)).collect();
        let main = |one: &Registered| {
            let of = one.alias_of.as_deref().and_then(|url| ids.get(url));
            (one.url.clone(), of.copied().unwrap_or(one.id))
        };
        let by_url = all.iter().map(main).collect();
        let mut all: Vec<(Registered, Standing)> = all
            .into_iter()
            .filter(|relay| relay.state != Life::Alias)
            .map(|relay| {
                let now = standing(&relay, now_ms);
                (relay, now)
            })
            .collect();
        all.sort_by_key(|(relay, _)| relay.id);
        Ok(Relays { all, by_url })
    }

    /// The relays of its relay list, and then those with its events, the most first; each with its number.
    fn on_relays(
        &self,
        copied: &Copied,
        relays: &Relays,
        named: &[(String, bool, bool)],
    ) -> Vec<(Option<u32>, OnRelay)> {
        let states: HashMap<u32, &(Registered, Standing)> =
            relays.all.iter().map(|one| (one.0.id, one)).collect();
        let row = |id: Option<u32>, url: &str, (write, read): (bool, bool)| {
            let state = id.and_then(|id| states.get(&id));
            let here = id.and_then(|id| copied.relays.get(&id));
            let url = state.map_or(url, |(relay, _)| relay.url.as_str());
            let not_checked = Standing {
                state: RelayState::NotChecked,
                since: None,
            };
            let row = OnRelay {
                relay: self.shown(url),
                now: state.map_or(not_checked, |(_, now)| *now),
                write,
                read,
                answered: None,
                events: here.map(|here| here.events),
                on_no_other_relay: here.map(|here| here.alone),
                last_seen: here.map(|here| here.last_seen).filter(|at| *at > 0),
            };
            (id, row)
        };
        let id = |url: &str| relays.by_url.get(url).copied();
        let mut all: Vec<_> = named
            .iter()
            .map(|(url, write, read)| row(id(url), url, (*write, *read)))
            .collect();
        let listed: Vec<Option<u32>> = all.iter().map(|(id, _)| *id).collect();
        let mut others: Vec<(&u32, &Here)> = copied
            .relays
            .iter()
            .filter(|(id, here)| {
                here.events > 0 && states.contains_key(id) && !listed.contains(&Some(**id))
            })
            .collect();
        others.sort_by_key(|(id, here)| (std::cmp::Reverse(here.events), **id));
        all.extend(
            others
                .into_iter()
                .map(|(id, _)| row(Some(*id), "", (false, false))),
        );
        all
    }

    /// The pubkeys whose newest follow list names `key`, the first of the ranking first, with their names.
    async fn followers(
        &self,
        key: &Key,
        pages: &Pages,
        db: Reader<'_>,
    ) -> Result<Option<(Followers, Names)>, ReadError> {
        let Some(day) = self.lists_known(FOLLOWS, db).await? else {
            return Ok(None);
        };
        let run = self.newest_run(db).await?.map_or(0, |run| run.run);
        let (rows, total) = db
            .followers_of(key, run, pages.part("followers.list"))
            .await?;
        let moved = db.part(|db| db.moved(key, day, MONTH_DAYS)).await;
        let names = db.names_beside(rows.iter().map(|one| one.author)).await;
        let row = |one: &Follower| {
            let place = match one.place {
                0 => Value::NoData,
                place => u64::from(place).into(),
            };
            (Thing::Pubkey(hex::encode(one.author)), vec![place])
        };
        let list = pages.list("followers.list", rows.iter().map(row).collect(), total);
        let list = Counts {
            first: list.first,
            next: list.next,
            ..Counts::first(vec![RANK], list.rows, total)
        };
        let followers = Followers {
            new_in_30_days: moved.map(|(new, _)| new),
            lost_in_30_days: moved.map(|(_, lost)| lost),
            list,
        };
        Ok(Some((followers, names)))
    }

    /// The pubkeys of its follow list, with their names; `None` where the record has the list without its tags.
    async fn followed(
        &self,
        key: &Key,
        list: Option<&Newest>,
        pages: &Pages,
        db: Reader<'_>,
    ) -> Result<Option<(Follows, Names)>, ReadError> {
        let named = match list {
            Some(list) if !list.has_tags => return Ok(None),
            Some(list) => list.pubkeys(),
            None => Vec::new(),
        };
        let back = match list {
            Some(list) if self.lists_known(FOLLOWS, db).await?.is_some() => {
                let list = (list.created_at, list.id.as_str());
                db.part(|db| db.follow_back(key, list)).await
            }
            _ => None,
        };
        let rows = pages.cut("follows.list", named.clone());
        let keys = rows.rows.iter().filter_map(|key| bytes(key));
        let names = db.names_beside(keys).await;
        let row = |pubkey: String| Followed {
            follows_back: back.as_ref().map(|back| back.contains(&pubkey)),
            pubkey,
        };
        let follows = Follows {
            follow_back: back
                .as_ref()
                .map(|back| whole(named.iter().filter(|key| back.contains(*key)).count())),
            list: List {
                approximate: false,
                total: rows.total,
                first: rows.first,
                next: rows.next,
                rows: rows.rows.into_iter().map(row).collect(),
            },
        };
        Ok(Some((follows, names)))
    }

    /// The last day of the lists of `kind` that the day job read, when it knows what each of them names.
    async fn lists_known(&self, kind: u16, db: Reader<'_>) -> Result<Option<u16>, ReadError> {
        self.counted_to("list_span", kind, db).await
    }

    /// The last day of `table`, when its numbers over the tags of `kind` are whole.
    async fn counted_to(
        &self,
        table: &'static str,
        kind: u16,
        db: Reader<'_>,
    ) -> Result<Option<u16>, ReadError> {
        let day = self.last_day(&[table], db.rest).await;
        let Ok(day) = day.map_err(|e| db.refused(e))? else {
            return Ok(None);
        };
        let periods = self.periods(db.rest).await.map_err(|e| db.refused(e))?;
        let is_known = periods.known(&self.kinds, kind, Of::Table(table)).is_ok();
        Ok(is_known.then_some(day))
    }

    async fn traffic(
        &self,
        key: &Key,
        own: impl Fn(u16) -> Option<u64>,
        db: Reader<'_>,
    ) -> Result<Traffic, ReadError> {
        let periods = self.periods(db.rest).await.map_err(|e| db.refused(e))?;
        let named = db.part(|db| db.named_by(key)).await;
        // a kind without its tags names nobody, and 0 would be false
        let of = |kind: u16| {
            periods.known(&self.kinds, kind, Of::Events).ok()?;
            let found = named.as_ref()?.iter().find(|(of, ..)| *of == kind);
            Some(found.map_or((0, 0), |(_, events, pubkeys)| (*events, *pubkeys)))
        };
        let counted = async |kind, db| self.counted_to("author_counts", kind, db).await;
        let day_counts = db.part(|db| async move {
            let (replies, reactions) = db.day_counts(key).await?;
            let is_known = (
                counted(NOTE, db).await?.is_some(),
                counted(REACTION, db).await?.is_some(),
            );
            Ok((
                is_known.0.then_some(replies),
                is_known.1.then_some(reactions),
            ))
        });
        let (replies, reactions_received) = day_counts.await.unwrap_or_default();
        let muted_by = db.part(|db| async move {
            match self.lists_known(MUTES, db).await? {
                Some(_) => db.named_in_lists(key, MUTES).await.map(Some),
                None => Ok(None),
            }
        });
        let night = db.part(Reader::night).await.flatten();
        let zaps_sent = match &night {
            Some(night) => db.part(|db| night.zaps_paid(&key.hex, db)).await,
            None => None,
        };
        Ok(Traffic {
            reactions_received,
            reactions_sent: own(REACTION),
            zaps_received: of(ZAP).map(|(events, _)| events),
            zaps_sent,
            encrypted_direct_messages_received: of(DIRECT).map(|(events, _)| events),
            encrypted_direct_messages_sent: own(DIRECT),
            short_text_notes: own(NOTE),
            replies,
            reported_by: of(REPORT).map(|(_, pubkeys)| pubkeys),
            reports_sent: own(REPORT),
            muted_by: muted_by.await.flatten(),
        })
    }

    pub(crate) async fn newest_run(
        &self,
        db: Reader<'_>,
    ) -> Result<Option<crate::rank::Run>, ReadError> {
        if !self.ranks {
            return Ok(None);
        }
        let runs = self.kept_runs(db.rest).await;
        Ok(runs.map_err(|e| db.refused(e))?.into_iter().next())
    }

    async fn rank_of(&self, key: &Key, db: Reader<'_>) -> Result<Option<Rank>, ReadError> {
        let Some(run) = self.newest_run(db).await? else {
            return Ok(None);
        };
        let of = db.place_of(key, run.run).await?;
        Ok(Some(Rank {
            place: of.map(|(place, _)| place.into()),
            of: run.nodes.into(),
            made_at: seconds(run.ended_ms),
            scale_of_100: of.map(|(_, scale)| scale.into()),
            // not counted yet
            distance: None,
            start_pubkeys: whole(run.seeds.len()),
            seen_from: None,
        }))
    }
}

impl Reader<'_> {
    /// The names that `keys` give themselves; a help beside the answer.
    pub(crate) async fn names_beside(self, keys: impl Iterator<Item = [u8; 32]>) -> Names {
        let keys: Vec<PubKey> = keys.map(PubKey).collect();
        let read = self.part(|db| async move { db.names(&keys).await });
        read.await.unwrap_or_default()
    }
}

pub(crate) fn bytes(key: &str) -> Option<[u8; 32]> {
    hex::decode(key).ok()?.try_into().ok()
}

fn metadata(newest: &Newest) -> Metadata {
    let content = newest.content.as_deref().unwrap_or_default();
    let one = |field| declared(content, field);
    let about = serde_json::from_str::<serde_json::Value>(content).ok();
    let about = about.and_then(|all| {
        let text = all.get("about")?.as_str()?.trim();
        (!text.is_empty()).then(|| text.chars().take(LONG).collect())
    });
    Metadata {
        name: one("name"),
        about,
        nip05: one("nip05"),
        picture: one("picture"),
        website: one("website"),
        lightning_address: one("lud16"),
    }
}

/// The relays of a relay list (NIP-65), each once: for writing, for reading.
pub(crate) fn named(list: &Newest) -> Vec<(String, bool, bool)> {
    let mut all: Vec<(String, bool, bool)> = Vec::new();
    for tag in list
        .tags
        .iter()
        .filter(|tag| tag.first().is_some_and(|name| name == "r"))
    {
        let Some(url) = tag.get(1).and_then(|url| canonical(url).ok()) else {
            continue;
        };
        let (write, read) = match tag.get(2).map(String::as_str) {
            Some("write") => (true, false),
            Some("read") => (false, true),
            None | Some("") => (true, true),
            // a word that the NIP does not know says nothing
            Some(_) => continue,
        };
        let url = url.as_str().to_owned();
        match all.iter_mut().find(|(known, ..)| *known == url) {
            Some(known) => (known.1, known.2) = (known.1 || write, known.2 || read),
            None => all.push((url, write, read)),
        }
    }
    all
}

/// `None` where its relays are not known; without an id when none was found.
fn relay_list(
    list: Option<&Newest>,
    named: Option<&[(String, bool, bool)]>,
    relays: Option<&Relays>,
    copied: Option<&Copied>,
    now: u64,
) -> Option<RelayList> {
    let Some(list) = list else {
        return Some(RelayList {
            id: None,
            created_at: None,
            relays: 0,
            no_answer: 0,
            events_found: None,
        });
    };
    let (named, relays) = (named?, relays?);
    let id = |url: &String| relays.by_url.get(url).copied();
    let silent = named
        .iter()
        .filter(|(url, ..)| relays.state(url) == Some(RelayState::NoAnswer));
    let writes: Vec<u32> = named
        .iter()
        .filter(|(_, write, _)| *write)
        .filter_map(|(url, ..)| id(url))
        .collect();
    Some(RelayList {
        id: Some(list.id.clone()),
        created_at: Some(list.created_at),
        relays: whole(named.len()),
        no_answer: whole(silent.count()),
        events_found: copied
            .and_then(|all| all.found_on_one_of(&writes, now.saturating_sub(MONTH))),
    })
}

fn by_kind(kinds: &[OfKind]) -> Vec<Sum> {
    let mut all = summed(kinds.iter().map(|one| (one.kind.into(), one.events)));
    all.sort_by_key(|sum| std::cmp::Reverse(sum.events));
    all
}

/// Its events of each month from its first one on, as their dates say. A month without one has 0: every event of the record
/// was looked at.
fn over_time(kinds: &[OfKind], now_ms: i64) -> OverTime {
    let today = Date::from_days(now_ms / 86_400_000);
    let first = kinds.iter().map(|one| one.month).min().unwrap_or(0);
    let mut month = Date::new(2020, 1, 1).unwrap_or(today);
    let mut all: Vec<(u32, u64)> = kinds.iter().map(|one| (one.month, one.events)).collect();
    while month <= today {
        let (year, of, _) = month.ymd();
        let of = year.unsigned_abs() * 100 + of;
        all.extend((of >= first).then_some((of, 0)));
        month = month.next_month();
    }
    let months = summed(all.into_iter());
    let events: Number = |sum| Some(num::float(sum.events));
    over_months(today, &months, &[(EVENTS, events)])
}

/// Its events that a newer one replaces, by kind.
fn versions(kinds: &[OfKind]) -> Counts {
    let columns = vec![
        Count::new("versions", "Versions"),
        Count::new("newest", "Newest"),
    ];
    let mut all: BTreeMap<u16, (u64, u64)> = BTreeMap::new();
    for one in kinds {
        if Kind(one.kind).class() == Some(KindClass::Replaceable) {
            let of = all.entry(one.kind).or_default();
            *of = (of.0 + one.events, of.1.max(one.last));
        }
    }
    let mut all: Vec<(u16, (u64, u64))> = all.into_iter().collect();
    all.sort_by_key(|(kind, (n, _))| (std::cmp::Reverse(*n), *kind));
    let total = whole(all.len());
    let row = |(kind, (n, newest))| (Thing::Kind(kind), vec![Value::from(n), Value::At(newest)]);
    Counts::first(columns, all.into_iter().map(row).collect(), total)
}

/// A request to vanish (NIP-62), as it came.
struct Request {
    id: String,
    created_at: u64,
    reason: String,
    /// The relays that it asks; `None` for all.
    relays: Option<Vec<String>>,
}

impl Request {
    fn of(event: &Newest) -> Request {
        let asked = event
            .tags
            .iter()
            .filter(|tag| tag.first().is_some_and(|name| name == "relay"));
        let asked: Vec<&String> = asked.filter_map(|tag| tag.get(1)).collect();
        let url =
            |text: &&String| canonical(text).map_or((*text).clone(), |url| url.as_str().to_owned());
        let all = asked.iter().any(|url| *url == "ALL_RELAYS");
        let text = event.content.as_deref().unwrap_or_default().trim();
        Request {
            id: event.id.clone(),
            created_at: event.created_at,
            reason: text.chars().take(LONG).collect(),
            relays: (!all).then(|| asked.iter().map(url).collect()),
        }
    }

    fn request(&self, has: Option<(&Copied, &Relays)>) -> Vanish {
        let still = has.map(|(copied, relays)| {
            let of = copied.with_events_until(self.created_at);
            match &self.relays {
                None => whole(of.len()),
                Some(urls) => {
                    let ids = urls.iter().filter_map(|url| relays.by_url.get(url));
                    let ids: std::collections::BTreeSet<&u32> = ids.collect();
                    whole(ids.into_iter().filter(|id| of.contains(id)).count())
                }
            }
        });
        Vanish {
            id: self.id.clone(),
            created_at: self.created_at,
            reason: self.reason.clone(),
            relays: self.relays.as_ref().map(|urls| whole(urls.len())),
            still_found_on: still,
        }
    }
}

#[cfg(test)]
mod tests;
