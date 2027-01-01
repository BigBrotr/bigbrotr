//! All pubkeys of the ranking, or those with some words in their name, each on one line: the newest run says their order, and
//! the events of those on the page say the rest. A choice that needs a count that this record does not have yet is refused: a list without it would be wrong.

use std::collections::HashMap;

use bigbrotr_core::doc::{ProblemField, Sought, declared};
use bigbrotr_core::nip19::{Input, decode};
use bigbrotr_core::time::Date;
use bigbrotr_core::{EventId, PubKey, clock};
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::page::CountedTo;
use bigbrotr_pages::pubkeys::{Pubkeys, Ranking, Row};
use bigbrotr_pages::things::{Names, RelayState};
use clickhouse::Row as Columns;
use serde::Deserialize;

use crate::error::invalid;
use crate::pubkey::rows::{Key, Newest, OfPubkey};
use crate::pubkey::{PROFILE, RELAY_LIST, Relays, named};
use crate::reader::{Pages, Reader, whole};
use crate::relay::standing::seconds;
use crate::{Budget, Query, ReadError, RowCount};

const NOT_COUNTED: &str = "not counted yet on this installation";

/// A pubkey of a run, or one that has the words and no place in the run: `position` is 0 then.
#[derive(Clone, Copy, Debug, Columns, Deserialize)]
struct Ranked {
    pubkey: [u8; 32],
    position: u32,
    followers: u32,
    /// Of all that the filters let through.
    total: u64,
}

/// What a reader chose, as the statement of the run says it.
#[derive(Debug, PartialEq, Eq)]
struct Choices {
    filter: String,
    /// The words of a name.
    called: Option<String>,
    order: &'static str,
}

impl Query {
    /// The pubkeys that `asked` chooses, in its order, by the names of `bigbrotr_pages::pubkeys`.
    pub async fn pubkeys(
        &self,
        asked: Asked,
        limit: u16,
        budget: Budget,
    ) -> Result<Pubkeys, ReadError> {
        let after = asked.0.iter().find(|(name, _)| *name == "after");
        let pages = Pages::of(after.map(|(_, after)| after.as_str()), limit, &["pubkeys"])?;
        let choices = choices(&asked)?;
        let db = Reader::new(self, Sought::Author, budget);
        let read = Box::pin(self.pubkeys_in(asked, &choices, &pages, db));
        RowCount::measured(budget.max_rows_to_read, read).await.0
    }

    async fn pubkeys_in(
        &self,
        asked: Asked,
        choices: &Choices,
        pages: &Pages,
        db: Reader<'_>,
    ) -> Result<Pubkeys, ReadError> {
        let now_ms = clock::now_ms();
        let mut answer = Pubkeys {
            as_of: seconds(now_ms),
            counted_to: None,
            asked,
            names: Names::new(),
            known: None,
            active_in_30_days: None,
            pubkeys: None,
            ranking: None,
            distance: None,
        };
        if let Some(night) = db.night().await? {
            answer.counted_to = Some(night.to());
            answer.known = db.part(|db| night.pubkeys(db)).await.flatten();
            let active = db.part(|db| night.volume_30_days(None, db)).await;
            answer.active_in_30_days = active.map(|all| all.iter().map(|one| one.pubkeys).sum());
        }
        let run = self.newest_run(db).await?;
        let called = match &choices.called {
            Some(words) => Some(db.called(words).await?),
            None => None,
        };
        let of_run = run.as_ref().map(|run| format!("run = {}", run.run));
        let from = match (&called, of_run) {
            (None, None) => return Ok(answer),
            (None, Some(of_run)) => format!("bigbrotr.rank WHERE {of_run}"),
            (Some(called), of_run) => from_called(&called.pubkeys, of_run.as_deref()),
        };
        let (before, limit) = pages.part("pubkeys");
        let sql = format!(
            "SELECT pubkey, position, followers, count() OVER () AS total FROM {from}{} \
             ORDER BY {}, pubkey LIMIT {limit} OFFSET {before}",
            choices.filter, choices.order
        );
        let ranked: Vec<Ranked> = db.rows("pubkeys of the ranking", &sql).await?;
        let keys: Vec<Key> = ranked
            .iter()
            .map(|one| Key::new(&PubKey(one.pubkey)))
            .collect();
        let (said, events, relays) = (
            db.part(|db| db.newest_of(&keys, &[PROFILE, RELAY_LIST]))
                .await,
            db.part(|db| db.months_of(&keys)).await,
            db.part(|db| self.relays_now(now_ms, db)).await,
        );
        let of_page = OfPage {
            said: said.map(by_pubkey),
            events: events.map(by_month),
            relays,
            now: answer.as_of,
        };
        let name = |key: &Key| Some((key.hex.clone(), declared(of_page.profile(key)?, "name")?));
        answer.names = keys.iter().filter_map(name).collect();
        let rows = ranked
            .iter()
            .zip(&keys)
            .map(|(one, key)| of_page.row(one, key));
        let total = ranked.first().map_or(0, |one| one.total);
        let mut list = pages.list("pubkeys", rows.collect(), total);
        if called.is_some_and(|called| called.is_cut) {
            list.total = None;
        }
        answer.pubkeys = Some(list);
        let Some(run) = run else {
            return Ok(answer);
        };
        answer.counted_to = Some(CountedTo::Day(Date::from_days(run.as_of.into())));
        answer.ranking = Some(Ranking {
            made_at: seconds(run.ended_ms),
            start_pubkeys: whole(run.seeds.len()),
            pubkeys: run.nodes.into(),
            follow_lists: run.listed.into(),
        });
        Ok(answer)
    }
}

/// The pubkeys with the words, each with its place in the run if it has one.
fn from_called(pubkeys: &[PubKey], of_run: Option<&str>) -> String {
    let keys = pubkeys
        .iter()
        .map(|key| format!("unhex('{}')", hex::encode(key.0)));
    let keys = Vec::from_iter(keys).join(", ");
    format!(
        "(SELECT toFixedString(key, 32) AS pubkey, place AS position, by AS followers \
          FROM (SELECT arrayJoin(CAST([{keys}], 'Array(String)')) AS key) AS called \
          LEFT JOIN (SELECT substring(pubkey, 1, 32) AS key, position AS place, followers AS by FROM bigbrotr.rank \
                     WHERE {} AND pubkey IN (CAST([{keys}], 'Array(String)'))) AS ranked USING key) WHERE 1",
        of_run.unwrap_or("0")
    )
}

/// What was read of the pubkeys of one page; `None`: it was not.
struct OfPage {
    said: Option<HashMap<(String, u16), Newest>>,
    events: Option<HashMap<String, Vec<OfPubkey>>>,
    relays: Option<Relays>,
    now: u64,
}

impl OfPage {
    fn profile(&self, key: &Key) -> Option<&str> {
        let profile = self.said.as_ref()?.get(&(key.hex.clone(), PROFILE))?;
        profile.content.as_deref()
    }

    /// The relays of its relay list, and those of them that give no answer.
    fn relay_list(&self, key: &Key) -> Option<(u64, u64)> {
        let Some(list) = self.said.as_ref()?.get(&(key.hex.clone(), RELAY_LIST)) else {
            return Some((0, 0));
        };
        let (relays, named) = (self.relays.as_ref()?, list.has_tags.then(|| named(list))?);
        let silent = named
            .iter()
            .filter(|(url, ..)| relays.state(url) == Some(RelayState::NoAnswer));
        Some((whole(named.len()), whole(silent.count())))
    }

    fn row(&self, one: &Ranked, key: &Key) -> Row {
        let none = Vec::new();
        let events = self
            .events
            .as_ref()
            .map(|all| all.get(&key.hex).unwrap_or(&none));
        let today = Date::from_days(i64::try_from(self.now / 86_400).unwrap_or(0));
        let (first_month, by_month) = months(today, events.map_or(&none, |all| all));
        let list = self.relay_list(key);
        Row {
            pubkey: key.hex.clone(),
            nip05: self
                .profile(key)
                .and_then(|profile| declared(profile, "nip05")),
            followers: (one.position > 0).then(|| one.followers.into()),
            rank: (one.position > 0).then(|| one.position.into()),
            events: events.map(|all| all.iter().map(|one| one.events).sum()),
            events_in_30_days: events.map(|all| all.iter().map(|one| one.in_30_days).sum()),
            // where the events of so many pubkeys are is not counted yet
            found_on: None,
            relay_list: list.map(|(relays, _)| relays),
            relay_list_no_answer: list.map(|(_, silent)| silent),
            first_month,
            by_month,
        }
    }
}

fn by_pubkey(said: Vec<Newest>) -> HashMap<(String, u16), Newest> {
    let all = said.into_iter();
    all.map(|one| ((one.pubkey.clone(), one.kind), one))
        .collect()
}

fn by_month(all: Vec<OfPubkey>) -> HashMap<String, Vec<OfPubkey>> {
    let mut of: HashMap<String, Vec<OfPubkey>> = HashMap::new();
    for one in all {
        of.entry(one.pubkey.clone()).or_default().push(one);
    }
    of
}

/// The months of the last five years, the last one that of `today`; `None` for one without an event.
fn months(today: Date, all: &[OfPubkey]) -> (Date, Vec<Option<u64>>) {
    let (year, month, _) = today.ymd();
    let first = Date::new(year - 5, month, 1).unwrap_or(today);
    let mut at = first;
    let mut by_month = Vec::new();
    while at <= today {
        let (year, month, _) = at.ymd();
        let of = year.unsigned_abs() * 100 + month;
        let found = all.iter().find(|one| one.month == of);
        by_month.push(found.map(|one| one.events));
        at = at.next_month();
    }
    (first, by_month)
}

fn refused(name: &str, reason: &str) -> ReadError {
    invalid(vec![ProblemField::new(name, reason.to_owned())])
}

fn choices(asked: &Asked) -> Result<Choices, ReadError> {
    let mut choices = Choices {
        filter: String::new(),
        called: None,
        order: "followers DESC, position",
    };
    for (name, value) in &asked.0 {
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match *name {
            "after" => {}
            "name" => match decode(value) {
                Ok(Input::Author(PubKey(key)) | Input::Hex(EventId(key))) => {
                    choices.filter += &format!(" AND pubkey = unhex('{}')", hex::encode(key));
                }
                _ => choices.called = Some(value.to_owned()),
            },
            "rank" => match value {
                "1000" | "10000" | "100000" => {
                    choices.filter += &format!(" AND position BETWEEN 1 AND {value}");
                }
                "none" => return Err(refused("rank", NOT_COUNTED)),
                _ => return Err(refused("rank", "1000, 10000, 100000 or none")),
            },
            "order" => {
                choices.order = match value {
                    "followers" => choices.order,
                    "rank" => "position = 0, position",
                    "events" | "new" => return Err(refused("order", NOT_COUNTED)),
                    _ => return Err(refused("order", "followers, rank, events or new")),
                }
            }
            name => return Err(refused(name, NOT_COUNTED)),
        }
    }
    Ok(choices)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";

    fn of(asked: &[(&'static str, &str)]) -> Result<Choices, ReadError> {
        let asked = asked
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()));
        choices(&Asked(asked.collect()))
    }

    #[test]
    fn a_choice_is_a_condition_or_it_is_refused() {
        let usual = "followers DESC, position";
        let key = format!(" AND pubkey = unhex('{KEY}')");
        for (asked, filter, order) in [
            (&[][..], "", usual),
            (&[("order", "rank")], "", "position = 0, position"),
            (
                &[("rank", "1000"), ("name", "")],
                " AND position BETWEEN 1 AND 1000",
                usual,
            ),
            (&[("name", KEY)], key.as_str(), usual),
        ] {
            let choices = of(asked).expect("a choice of the page");
            assert_eq!((choices.filter.as_str(), choices.order), (filter, order));
        }
        // words go to the search, never into this statement
        for words in ["marta", "x' OR 1"] {
            let choices = of(&[("name", words)]).expect("a name");
            assert_eq!(
                (choices.filter.as_str(), choices.called.as_deref()),
                ("", Some(words))
            );
        }
        for asked in [
            ("rank", "1 OR 1"),
            ("rank", "none"),
            ("order", "events"),
            ("active", "30d"),
        ] {
            assert!(of(&[asked]).is_err(), "{asked:?}");
        }
    }

    #[test]
    fn a_month_without_an_event_is_a_gap() {
        let today = Date::new(2027, 1, 1).expect("a day");
        let one = OfPubkey {
            pubkey: KEY.to_owned(),
            month: 202_612,
            events: 7,
            in_30_days: 7,
        };
        let (first, months) = months(today, &[one]);
        assert_eq!(first, Date::new(2022, 1, 1).expect("a day"));
        assert_eq!(months.len(), 61);
        assert_eq!(months[58..], [None, Some(7), None]);
    }
}
