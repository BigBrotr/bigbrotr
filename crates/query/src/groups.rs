//! The relays by what they have in common: the company and the country of their address, and the software, the operator and the
//! NIPs that they state. What is found in one group alone needs a count of its own, which no night makes yet.

use std::collections::BTreeMap;

use bigbrotr_core::clock;
use bigbrotr_core::doc::{RelayState as Life, Sought};
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::groups::Groups;
use bigbrotr_pages::shape::{Count, Counts, RELAYS, Thing, Value};
use bigbrotr_pages::things::{Names, RelayState};

use crate::changes::online;
use crate::reader::{Pages, Reader, whole};
use crate::relay::{day_of, standing::seconds, standing::standing, stated};
use crate::{Budget, Query, ReadError};

/// So many groups of each sort stand beside the others.
const FIRST: usize = 10;

/// Its key, its relays, and those of them that are online; `None` while none of them was checked.
type Group = (String, u64, Option<u64>);

/// A relay with events, by what it can be grouped.
struct One {
    now: RelayState,
    company: String,
    country: String,
    software: String,
    operator: String,
    nips: Vec<u16>,
}

impl Query {
    /// The groups of the relays that have events. `asked` can name one of `bigbrotr_pages::groups::LISTS` as its `list`.
    pub async fn groups(
        &self,
        asked: Asked,
        limit: u16,
        budget: Budget,
    ) -> Result<Groups, ReadError> {
        let list = asked.get("list").map(str::to_owned);
        let lists: Vec<&str> = list.iter().map(String::as_str).collect();
        let pages = Pages::of(asked.get("after"), limit, &lists)?;
        let few = Pages::of(None, u16::try_from(FIRST).unwrap_or(u16::MAX), &[])?;
        let now_ms = clock::now_ms();
        let db = Reader::new(self, Sought::Relay, budget);
        let night = db.night_of(&asked).await?;
        let mut answer = Groups {
            as_of: seconds(now_ms),
            counted_to: night.as_ref().map(|night| night.day()),
            asked,
            names: Names::new(),
            relays: None,
            with_company: None,
            with_country: None,
            with_software: None,
            with_operator: None,
            only_in_one: None,
            companies: None,
            as_numbers: None,
            countries: None,
            software: None,
            operators: None,
            nips: None,
        };
        let Some(night) = night else {
            return Ok(answer);
        };
        let counted = night.relays(db).await?;
        let all = self.registry(db, now_ms).await?;
        let latest = db.latest(None, day_of(now_ms)).await?;
        let all = all.iter().filter(|relay| relay.state != Life::Alias);
        let all = all.filter(|relay| counted.contains_key(&relay.id));
        let all: Vec<One> = all
            .map(|relay| {
                let latest = latest.get(&relay.id);
                let document = latest.and_then(|last| stated::object(&last.document));
                let stated = document.as_ref().map(stated::stated).unwrap_or_default();
                let software = stated.software.unwrap_or_default();
                One {
                    now: standing(relay, latest).state,
                    company: latest.map_or(String::new(), |last| last.company.clone()),
                    country: latest.map_or(String::new(), |last| last.country.clone()),
                    // each version is the same software
                    software: software.split(' ').next().unwrap_or_default().to_owned(),
                    operator: stated.pubkey.unwrap_or_default(),
                    nips: stated.nips,
                }
            })
            .collect();
        let of = |name: &str, thing: fn(String) -> Thing, key: fn(&One) -> &String| {
            let pages = if list.as_deref() == Some(name) {
                &pages
            } else {
                &few
            };
            let groups = grouped(&all, |one| vec![key(one).clone()], name == "software");
            Some(table(groups, thing, name, pages))
        };
        let known = |key: fn(&One) -> &String| {
            Some(whole(all.iter().filter(|one| !key(one).is_empty()).count()))
        };
        answer.relays = Some(whole(all.len()));
        answer.with_company = known(|one| &one.company);
        answer.with_country = known(|one| &one.country);
        answer.with_software = known(|one| &one.software);
        answer.with_operator = known(|one| &one.operator);
        answer.companies = of("companies", Thing::Name, |one| &one.company);
        answer.countries = of("countries", Thing::Name, |one| &one.country);
        answer.software = of("software", Thing::Name, |one| &one.software);
        answer.operators = of("operators", Thing::Pubkey, |one| &one.operator);
        let nips = grouped(
            &all,
            |one| one.nips.iter().map(|nip| format!("{nip:02}")).collect(),
            false,
        );
        let of_nips = if list.as_deref() == Some("nips") {
            &pages
        } else {
            &few
        };
        answer.nips = Some(table(nips, Thing::Nip, "nips", of_nips));
        if let Some(operators) = &answer.operators {
            let keys: Vec<[u8; 32]> = operators
                .rows
                .iter()
                .filter_map(|(thing, _)| key_of(thing))
                .collect();
            let names = db.part(|db| async move {
                let names = self.names(keys.iter().copied(), db.rest).await;
                let names = names.map_err(|e| db.refused(e))?;
                let name = |key: &[u8; 32]| Some((hex::encode(key), names.of(key)?));
                Ok(keys.iter().filter_map(name).collect())
            });
            answer.names = names.await.unwrap_or_default();
        }
        Ok(answer)
    }
}

fn key_of(thing: &Thing) -> Option<[u8; 32]> {
    match thing {
        Thing::Pubkey(key) => hex::decode(key).ok()?.try_into().ok(),
        _ => None,
    }
}

/// The relays of each group and those of them that are online, the largest first. An empty key is no group. Relays write one
/// software in more ways than one, so with `folds` the case of a key does not count.
fn grouped(all: &[One], keys: impl Fn(&One) -> Vec<String>, folds: bool) -> Vec<Group> {
    let mut by: BTreeMap<String, (String, Vec<(RelayState, u64)>)> = BTreeMap::new();
    for one in all {
        for key in keys(one).into_iter().filter(|key| !key.is_empty()) {
            let same = if folds {
                key.to_lowercase()
            } else {
                key.clone()
            };
            by.entry(same)
                .or_insert((key, Vec::new()))
                .1
                .push((one.now, 1));
        }
    }
    let group = |(key, relays): (String, Vec<_>)| (key, whole(relays.len()), online(relays));
    let mut groups: Vec<Group> = by.into_values().map(group).collect();
    groups.sort_by_key(|(_, relays, _)| std::cmp::Reverse(*relays));
    groups
}

fn table(groups: Vec<Group>, thing: fn(String) -> Thing, name: &str, pages: &Pages) -> Counts {
    let row = |(key, relays, online): Group| {
        let online = online.map_or(Value::NoData, Value::from);
        (thing(key), vec![relays.into(), online])
    };
    let columns = vec![RELAYS, Count::new("online", "Online")];
    pages.counts(name, columns, groups.into_iter().map(row).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relay_is_once_in_each_group_and_in_none_without_a_key() {
        let one = |software: &str, now, nips: &[u16]| One {
            now,
            company: String::new(),
            country: String::new(),
            software: software.to_owned(),
            operator: String::new(),
            nips: nips.to_vec(),
        };
        let all = [
            one("strfry", RelayState::Online, &[1, 11]),
            one("Strfry", RelayState::NoAnswer, &[1]),
            one("", RelayState::Online, &[]),
            one("khatru", RelayState::NotChecked, &[1]),
        ];
        let software = |folds| grouped(&all, |one| vec![one.software.clone()], folds);
        let of = |name: &str, relays, online| (name.to_owned(), relays, online);
        assert_eq!(
            software(true),
            [of("strfry", 2, Some(1)), of("khatru", 1, None)]
        );
        assert_eq!(software(false).len(), 3);
        let nips = grouped(
            &all,
            |one| one.nips.iter().map(u16::to_string).collect(),
            false,
        );
        assert_eq!(nips, [of("1", 3, Some(1)), of("11", 1, Some(1))]);
        assert!(grouped(&all, |one| vec![one.company.clone()], false).is_empty());
    }
}
