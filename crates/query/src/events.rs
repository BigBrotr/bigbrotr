//! The events that a reader asks for: a list, or how many they are by a part of their time or by kind.

use std::collections::BTreeSet;

use bigbrotr_core::doc::Sought;
use bigbrotr_core::filter::Filter;
use bigbrotr_core::policy::STANDING;
use bigbrotr_core::time::{self, Axis, Date, End};
use bigbrotr_core::{Kind, Level, clock};
use bigbrotr_pages::events::{Events, NotKept, Row, Without};
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::list::List;
use bigbrotr_pages::shape::{Count, Counts, Thing};
use bigbrotr_pages::things::Names;
use bigbrotr_store::door;

use crate::error::{invalid, refused};
use crate::event::copies::Copy;
use crate::follow::{Batches, Came};
use crate::lists::{By, Found, Page, Place};
use crate::reader::{Reader, whole};
use crate::stored::{Kept, Stored};
use crate::{Budget, Query, ReadError, RowCount};

const ZAP: u16 = 9735;
/// The most bytes of the texts of one page.
const PAGE_BYTES: u64 = 8 << 20;

/// What a reader chose, as the core reads it.
struct Choices {
    filter: Filter,
    /// The rows before the ones that they get, as the cursor says.
    before: u64,
    after: After,
    by: Option<(By, Count)>,
    with_relays: bool,
}

enum After {
    /// The newest first, by the time that the author wrote.
    Written(Option<Place>),
    /// As they came here, the oldest first: behind a place, up to a millisecond.
    Came(Option<Came>, Option<u64>),
}

/// The names that are no field of the filter.
const OTHERS: [&str; 6] = [
    "after",
    "order",
    "by",
    "with",
    "arrived_since",
    "arrived_until",
];

/// The filter of `asked`, without the choice `less`.
fn filter(asked: &Asked, less: Option<&str>) -> Result<Filter, ReadError> {
    let given = asked.0.iter().map(|(name, value)| (*name, value.as_str()));
    let given = given
        .filter(|(name, value)| !OTHERS.contains(name) && Some(*name) != less && !value.is_empty());
    Filter::asked(given, clock::now_ms()).map_err(invalid)
}

impl Choices {
    /// `whole`: the filter of a program, in place of the names of `asked`, beside which it can name a relay.
    fn of(asked: &Asked, whole: Option<Filter>) -> Result<Choices, ReadError> {
        let get = |name: &str| {
            let value = asked
                .0
                .iter()
                .find(|(asked, value)| *asked == name && !value.is_empty());
            value.map(|(_, value)| value.as_str())
        };
        let (before, place) = match get("after").map(|after| after.split_once('-')) {
            None => (0, None),
            Some(after) => {
                let after = after.and_then(|(n, place)| Some((n.parse().ok()?, place)));
                let (n, place) = after.ok_or_else(not_a_next)?;
                (n, Some(place))
            }
        };
        let now = clock::now_ms();
        // in milliseconds, as the numbers of the batches are
        let instant = |name: &str, end| -> Result<Option<u64>, ReadError> {
            let time = get(name).map(|text| time::parse(text, Axis::Clock, end));
            let time = time.transpose().map_err(|reason| refused(name, &reason))?;
            Ok(time.map(|time| time.resolve(Axis::Clock, now)))
        };
        let after = match get("order") {
            None | Some("newest") => {
                let place = place.map(str::parse).transpose();
                After::Written(place.map_err(|()| not_a_next())?)
            }
            Some("arrival") => {
                let place = place.map(str::parse).transpose();
                let place = place.map_err(|()| not_a_next())?;
                let since = instant("arrived_since", End::First)?;
                let since = since.map(|since| Came::whole(since.saturating_sub(1)));
                let until = instant("arrived_until", End::Last)?;
                After::Came(place.or(since), until)
            }
            Some(_) => return Err(refused("order", "not newest or arrival")),
        };
        for name in ["arrived_since", "arrived_until"] {
            if get(name).is_some() && matches!(after, After::Written(_)) {
                return Err(refused(name, "it goes with order=arrival"));
            }
        }
        let mut filter = filter(asked, None)?;
        if let Some(whole) = whole {
            let relay = filter.relay.take();
            if !filter.is_all() {
                return Err(refused(
                    "",
                    "the whole filter stands in the body, not in the address",
                ));
            }
            filter = Filter { relay, ..whole };
        }
        if matches!(after, After::Came(..)) && filter.words.is_some() {
            return Err(refused("order", "what came is not asked by words"));
        }
        let by = match get("by") {
            None => None,
            Some(word) => {
                let by = match word {
                    "day" => By::Day,
                    "month" => By::Month,
                    "kind" => By::Kind,
                    _ => return Err(refused("by", "not day, month or kind")),
                };
                Some((by, Count::new("events", "Events")))
            }
        };
        let with_relays = match get("with") {
            None => false,
            Some("relays") => true,
            Some(_) => return Err(refused("with", "not relays")),
        };
        Ok(Choices {
            filter,
            before,
            after,
            by,
            with_relays,
        })
    }
}

fn not_a_next() -> ReadError {
    refused("after", "it is no `next` of this list")
}

fn thing(by: By, n: u64) -> Thing {
    let narrow = i32::try_from(n).unwrap_or(i32::MAX);
    match by {
        By::Kind => Thing::Kind(u16::try_from(n).unwrap_or(u16::MAX)),
        By::Month => {
            let month = Date::new(narrow / 100, u32::try_from(n % 100).unwrap_or(1), 1);
            Thing::Month(month.unwrap_or(Date::from_days(0)))
        }
        By::Day | By::All => Thing::Day(Date::from_days(i64::from(narrow))),
    }
}

/// How many events `f` has, where a part of the time of the request is enough to say it.
async fn number(db: Reader<'_>, f: &Filter) -> Option<(u64, bool)> {
    let counts = db.part(|db| async move { db.count(f, By::All).await });
    let counts = counts.await?;
    Some((counts.sum(), counts.is_about))
}

impl Query {
    /// The events that `asked` chooses, by the names of `bigbrotr_pages::events`, and for programs `order=arrival`,
    /// `by` and `with=relays`. `whole`: the filter itself, from a program that sends one.
    pub async fn all_events(
        &self,
        asked: Asked,
        whole: Option<Filter>,
        limit: u16,
        budget: Budget,
    ) -> Result<Events, ReadError> {
        let choices = Choices::of(&asked, whole)?;
        let read = Box::pin(self.events_in(asked, choices, limit.max(1).into(), budget));
        RowCount::measured(budget.max_rows_to_read, read).await.0
    }

    async fn events_in(
        &self,
        asked: Asked,
        choices: Choices,
        limit: usize,
        budget: Budget,
    ) -> Result<Events, ReadError> {
        let db = Reader::new(self, Sought::Event, budget);
        let Choices {
            filter: f,
            before,
            after,
            by,
            with_relays,
        } = choices;
        let now = u64::try_from(clock::now_ms() / 1_000).unwrap_or(0);
        let mut counted = None;
        let (mut events, mut next) = (Vec::new(), None);
        let mut is_first = false;
        match (by, after) {
            (Some((by, count)), _) => {
                let counts = db.count(&f, by).await?;
                let (all, approximate) = (counts.sum(), counts.is_about);
                let rows = counts
                    .each
                    .into_iter()
                    .map(|(of, n)| (thing(by, of), n))
                    .collect();
                counted = Some(Counts {
                    approximate,
                    ..Counts::parts(count, rows, all)
                });
            }
            (None, After::Written(after)) => {
                is_first = after.is_none();
                let page = Page {
                    after,
                    limit,
                    bytes: PAGE_BYTES,
                };
                let found: Found = db.list(&f, Kept::Any, page).await?;
                next = found.next.map(|place| place.to_string());
                events = found.events;
            }
            (None, After::Came(after, until)) => {
                let came = self.came(db, &f, after, until, limit).await?;
                next = came.1.map(|place| place.to_string());
                events = came.0;
            }
        }
        let n = before + whole(events.len());
        let total = match &counted {
            Some(counted) => counted.whole.map(|whole| (whole, counted.approximate)),
            // the end of a list says it too
            None if next.is_none() => Some((n, false)),
            // no list has them: a reader who wants this number asks for the count
            None if f.words.is_some() || f.relay.is_some() || !f.ids.is_empty() => None,
            // rows of events that wait for the end of a removal
            None => number(db, &f)
                .await
                .map(|(all, is_about)| (all.max(n), is_about)),
        };
        let without = match is_first && events.is_empty() && next.is_none() {
            true => self.without(db, &asked).await,
            false => Vec::new(),
        };
        let keys: BTreeSet<_> = events.iter().map(|event| event.pubkey).collect();
        let keys: Vec<_> = keys.into_iter().collect();
        let names = db.part(|db| async move { db.names(&keys).await }).await;
        let known = number(db, &Filter::default()).await;
        let newest_ms = self.store.newest_epoch().await?;
        Ok(Events {
            as_of: now,
            asked,
            names: names.unwrap_or_else(Names::new),
            known: known.map(|(all, _)| all),
            known_approximate: known.is_some_and(|(_, is_about)| is_about),
            newest_ms: newest_ms.and_then(|ms| i64::try_from(ms).ok()),
            events: List {
                total: total.map(|(all, _)| all),
                approximate: total.is_some_and(|(_, is_about)| is_about),
                first: before + 1,
                rows: self.event_rows(db, events, with_relays).await,
                next: next.map(|next| format!("{n}-{next}")),
            },
            not_kept: self.not_kept(&f).await?,
            without,
            counted,
        })
    }

    /// What came behind `after`, and the place behind it: `None` when all until `until` was given, else there is always one,
    /// to ask again later. With no place the reader gets the one of now, to follow from.
    async fn came(
        &self,
        db: Reader<'_>,
        f: &Filter,
        after: Option<Came>,
        until: Option<u64>,
        limit: usize,
    ) -> Result<(Vec<Stored>, Option<Came>), ReadError> {
        let now = self.end_of_walk().await?.unwrap_or(0);
        let end = until.map_or(now, |until| until.min(now));
        let Some(after) = after else {
            return Ok((Vec::new(), Some(Came::whole(end))));
        };
        let before = self
            .look(bigbrotr_store::locator::Locator::ByArrival)
            .await?;
        before.complete()?;
        if let Some(from) = before.first_kept().filter(|from| after.batch < *from) {
            return Err(ReadError::ArrivalNotKept { from });
        }
        let batches = Batches::UpTo(end);
        let page = db.came(f, Kept::Any, after, &batches, limit, PAGE_BYTES);
        let page = page.await?;
        self.missed(&before).await?;
        let events = page.events.into_iter().map(|(_, event)| event);
        let is_all = page.is_end && until.is_some_and(|until| until < now);
        Ok((events.collect(), (!is_all).then_some(page.at)))
    }

    /// What the rule in force leaves out of `f`. A `[keep]` of the file that waits for its yes leaves out nothing yet.
    pub(crate) async fn not_kept(&self, f: &Filter) -> Result<NotKept, ReadError> {
        let (rule, _) = door::rule(&self.store).await?;
        let is_kept = |kind: &u16| rule.kinds().level(Kind(*kind)) != Level::Skip;
        let (kept, kinds): (Vec<u16>, Vec<u16>) = f.kinds.iter().copied().partition(is_kept);
        let has_age =
            f.kinds.is_empty() || kept.iter().any(|kind| !STANDING.contains(&Kind(*kind)));
        let before = rule.events_from();
        let is_asked = has_age && f.since.unwrap_or(0) < before;
        Ok(NotKept {
            kinds,
            before: is_asked.then_some(before),
        })
    }

    /// `404` for an event that the record does not have: it can be one that the rule in force does not keep.
    pub(crate) async fn no_event(&self, what: Sought) -> ReadError {
        match self.not_kept(&Filter::default()).await {
            Ok(not_kept) => match not_kept.before {
                Some(before) => ReadError::NotKept { what, before },
                None => ReadError::NotFound { what },
            },
            Err(e) => e,
        }
    }

    /// For each choice of a filter that has no event: how many it has without that one.
    async fn without(&self, db: Reader<'_>, asked: &Asked) -> Vec<Without> {
        let mut without = Vec::new();
        for choice in asked
            .0
            .iter()
            .map(|(name, _)| *name)
            .collect::<BTreeSet<_>>()
        {
            if OTHERS.contains(&choice)
                || asked
                    .0
                    .iter()
                    .all(|(name, _)| OTHERS.contains(name) || *name == choice)
            {
                continue;
            }
            let Ok(f) = filter(asked, Some(choice)) else {
                continue;
            };
            if let Some((events @ 1.., approximate)) = number(db, &f).await {
                without.push(Without {
                    choice,
                    events,
                    approximate,
                });
            }
        }
        without
    }

    /// The rows of a list of `events`, with the relays where each is now.
    pub(crate) async fn event_rows(
        &self,
        db: Reader<'_>,
        events: Vec<Stored>,
        with_relays: bool,
    ) -> Vec<Row> {
        let of: Vec<(u16, u64, String)> = events
            .iter()
            .map(|event| (event.kind, event.created_at, hex::encode(event.id.0)))
            .collect();
        let copies = db
            .part(|db| async move {
                let all = of
                    .iter()
                    .map(|(kind, at, id)| (*kind, *at, id.as_str()))
                    .collect();
                db.copies(&all, i64::MAX).await
            })
            .await;
        let there: BTreeSet<u32> = match (&copies, with_relays) {
            (Some(copies), true) => copies.values().flat_map(|of| of.keys().copied()).collect(),
            _ => BTreeSet::new(),
        };
        let urls = match there.is_empty() {
            true => None,
            false => db.part(|db| async move { db.urls(&there).await }).await,
        };
        let row = |event: Stored| {
            let of = copies.as_ref().map(|copies| {
                let of = copies.get(&hex::encode(event.id.0)).into_iter().flatten();
                let of = of.map(|(relay, changes)| (*relay, Copy::of(changes, 0)));
                of.collect::<Vec<_>>()
            });
            let now = of
                .as_ref()
                .map(|of| of.iter().filter(|(_, copy)| copy.is_there()));
            let first = of
                .iter()
                .flatten()
                .filter_map(|(_, copy)| copy.first_seen_ms)
                .min();
            let relays = now.clone().zip(urls.as_ref()).map(|(now, urls)| {
                let mut relays: Vec<String> = now
                    .filter_map(|(relay, _)| urls.get(relay))
                    .map(|url| self.shown(url))
                    .collect();
                relays.sort();
                relays
            });
            Row {
                found_on: now.map(|now| whole(now.count())),
                relays,
                first_seen_ms: first,
                cited_by_pubkeys: None,
                cited_by_events: None,
                sats: (event.kind == ZAP).then(|| sats(&event.tags)).flatten(),
                event: event.signed(),
            }
        };
        events.into_iter().map(row).collect()
    }
}

/// The amount of the invoice of a zap (NIP-57), as its text says it (BOLT 11): `lnbc210n1…` is 21 sats.
fn sats(tags: &[Vec<String>]) -> Option<u64> {
    let invoice = tags
        .iter()
        .find(|tag| tag.first().is_some_and(|name| name == "bolt11"))?;
    let text = invoice.get(1)?.to_ascii_lowercase();
    // the last 1 stands before the data
    let amount = text.rsplit_once('1')?.0.strip_prefix("lnbc")?;
    let digits = amount
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(amount.len());
    let (number, part) = amount.split_at(digits);
    let number: u64 = number.parse().ok()?;
    // a bitcoin is 10^8 sats; the letter divides it by 10^3, 10^6, 10^9 or 10^12
    match part {
        "" => number.checked_mul(100_000_000),
        "m" => number.checked_mul(100_000),
        "u" => number.checked_mul(100),
        "n" => Some(number / 10),
        "p" => Some(number / 10_000),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::sats;

    // Property: the amount of an invoice in sats, a part of one left out; none where the invoice names no amount. Source of
    // truth: the multipliers of BOLT 11.
    #[test]
    fn sats_of_an_invoice() {
        for (invoice, is) in [
            ("lnbc2500u1pvjluez", Some(250_000)),
            ("lnbc20m1pvjluez", Some(2_000_000)),
            ("LNBC210N1PVJLUEZ", Some(21)),
            ("lnbc9678785340p1pwm", Some(967_878)),
            ("lnbc11pvjluez", Some(100_000_000)),
            ("lnbc1pvjluez", None),
            ("lnbcrt1pvjluez", None),
            ("", None),
        ] {
            let tags = [vec!["bolt11".to_owned(), invoice.to_owned()]];
            assert_eq!(sats(&tags), is, "{invoice}");
        }
    }
}
