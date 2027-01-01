//! What changed in the last days: the relays that came and went, by the registry and the days on which each answered, and the
//! copies that are gone, by the counts.

use std::sync::Arc;

use bigbrotr_core::clock;
use bigbrotr_core::doc::{ProblemField, RelayState as Life, Sought};
use bigbrotr_core::time::Date;
use bigbrotr_pages::changes::Changes;
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::shape::{COPIES, Count, Counts, Thing, Value};
use bigbrotr_pages::things::{Names, RelayState, Standing};

use crate::filter::invalid;
use crate::reader::{Reader, whole};
use crate::relay::{DAYS, day_of, last_days, standing::seconds, standing::standing};
use crate::{Budget, Query, ReadError};

pub(crate) const WEEK: u16 = 7;
const MONTH: u16 = 30;
const SINCE: Count = Count::new("since", "Since");

/// A relay, and what can have changed of it.
struct One {
    id: u32,
    url: String,
    known_since: u64,
    now: Standing,
    /// For each of the last days whether it answered.
    days: Vec<Option<bool>>,
}

impl Query {
    /// What changed in the time that `asked` names, with `limit` rows of each list.
    pub async fn changes(
        &self,
        asked: Asked,
        limit: u16,
        budget: Budget,
    ) -> Result<Changes, ReadError> {
        let now_ms = clock::now_ms();
        let (mut days, mut end) = (WEEK, None);
        for (name, value) in &asked.0 {
            let reason = match (*name, value.as_str()) {
                ("period", "month") => {
                    days = MONTH;
                    continue;
                }
                ("as_of", day) => match past_day(day, day_of(now_ms)) {
                    Ok(day) => {
                        end = day;
                        continue;
                    }
                    Err(reason) => reason,
                },
                ("period", _) => "month; a week when it is left out",
                _ => "it is no `next` of a list of this answer",
            };
            return Err(invalid(vec![ProblemField::new(name, reason.to_owned())]));
        }
        let db = Reader::new(self, Sought::Relay, budget);
        let changes = self.changed((days, end), limit, now_ms, db).await?;
        Ok(Changes { asked, ..changes })
    }

    /// What changed in `days` up to now, or up to the end of a day before today, with `limit` rows of each list. How a relay stood
    /// on a past day is what its checks of each day say; that it refused us, and did not only give no answer, they do not say.
    pub(crate) async fn changed(
        &self,
        (days, end): (u16, Option<u16>),
        limit: u16,
        now_ms: i64,
        db: Reader<'_>,
    ) -> Result<Changes, ReadError> {
        let today = day_of(now_ms);
        let last = end.unwrap_or(today);
        let first = last.saturating_sub(DAYS - 1);
        let all = self.registry(db, now_ms).await?;
        // without the last checks nobody knows how a relay stands
        let latest = db.latest(None, today).await?;
        let answered = db.part(|db| db.days(None, first, today)).await;
        let all = all.iter().filter(|relay| relay.state != Life::Alias);
        let all: Vec<One> = all
            .map(|relay| One {
                id: relay.id,
                url: self.shown(&relay.url),
                known_since: seconds(relay.discovered_ms),
                now: standing(relay, latest.get(&relay.id)),
                days: last_days(answered.as_ref().and_then(|all| all.get(&relay.id)), first),
            })
            .collect();
        let night = db.part(Reader::night).await.flatten();
        let night = match end {
            Some(day) => {
                night.and_then(|night| night.at(Date::from_days(day.into())).map(Arc::new))
            }
            None => night,
        };
        let lost = match &night {
            Some(night) => db.part(|db| night.lost(days, db)).await.flatten(),
            None => None,
        };
        let now = seconds(now_ms);
        let until = end.map_or(now, |day| (u64::from(day) + 1) * 86_400);
        let from = until.saturating_sub(u64::from(days) * 86_400);
        let limit = usize::from(limit);
        let since = |state| {
            let of = |one: &One| one.now.since.filter(|_| one.now.state == state);
            Some(list(
                &all,
                SINCE,
                limit,
                |one| of(one).filter(|at| *at >= from),
                Value::At,
            ))
        };
        let was_checked = all.iter().any(|one| one.days.iter().any(Option::is_some));
        let answered = answered.filter(|_| end.is_none() || was_checked);
        let silent = || {
            let of = |one: &One| silent_since(&one.days, days.into());
            let at = |ago: u64| (u64::from(last) - ago) * 86_400;
            let all = list(&all, SINCE, limit, |one| of(one).map(at), Value::At);
            answered.is_some().then_some(all)
        };
        let to = Date::from_days(last.into());
        Ok(Changes {
            as_of: now,
            asked: Asked::default(),
            from: to.days_ago(days.into()),
            to,
            names: Names::new(),
            new: Some(list(
                &all,
                SINCE,
                limit,
                |one| Some(one.known_since).filter(|at| (from..=until).contains(at)),
                Value::At,
            )),
            no_answer: match end {
                None => since(RelayState::NoAnswer),
                Some(_) => silent(),
            },
            refuse_us: match end {
                None => since(RelayState::Refuses),
                Some(_) => None,
            },
            online_again: answered.is_some().then(|| {
                let count = Count::new("days", "Days with no answer");
                let again = |one: &One| again(&one.days, days.into());
                list(
                    &all,
                    count,
                    limit,
                    |one| again(one).filter(|_| end.is_some() || is_online(one.now.state)),
                    Value::from,
                )
            }),
            // these need the counts of a day
            events_by_day: None,
            unusual_days: None,
            more: None,
            less: None,
            no_longer_found: lost.map(|lost| no_longer_found(&all, &lost, limit)),
            on_no_relay: None,
        })
    }
}

pub(crate) fn is_online(state: RelayState) -> bool {
    matches!(state, RelayState::Online | RelayState::AuthRequired)
}

/// How many of the relays are online, from how many are in each state. `None` while none of them was checked: that is no zero.
pub(crate) fn online(states: impl IntoIterator<Item = (RelayState, u64)>) -> Option<u64> {
    let checked = states
        .into_iter()
        .filter(|(state, n)| *state != RelayState::NotChecked && *n > 0);
    checked.fold(None, |sum, (state, n)| {
        Some(sum.unwrap_or(0) + if is_online(state) { n } else { 0 })
    })
}

/// The relays of which `number` knows something, the highest first.
fn list(
    all: &[One],
    count: Count,
    limit: usize,
    number: impl Fn(&One) -> Option<u64>,
    value: impl Fn(u64) -> Value,
) -> Counts {
    let of = |one| Some((number(one)?, one));
    let mut rows: Vec<(u64, &One)> = all.iter().filter_map(of).collect();
    rows.sort_by(|(a, one), (b, other)| b.cmp(a).then_with(|| one.url.cmp(&other.url)));
    let total = whole(rows.len());
    let row = |(n, one): &(u64, &One)| (Thing::Relay(one.url.clone()), vec![value(*n)]);
    Counts::first(
        vec![count],
        rows.iter().take(limit).map(row).collect(),
        total,
    )
}

/// The day before `today` that a reader wrote; `None` for today itself.
fn past_day(text: &str, today: u16) -> Result<Option<u16>, &'static str> {
    let day = Date::parse_day(text).and_then(|day| u16::try_from(day.days()).ok());
    match day {
        None => Err("a day, as 2026-11-30"),
        Some(day) if day > today => Err("a day that is not over yet"),
        Some(day) => Ok((day < today).then_some(day)),
    }
}

/// How many days before the last of `days` the relay began to give no answer, when that was one of the last `within` and it
/// answered before.
fn silent_since(days: &[Option<bool>], within: usize) -> Option<u64> {
    let checked = days.iter().rev().enumerate();
    let checked: Vec<(usize, bool)> = checked
        .filter_map(|(ago, day)| Some((ago, (*day)?)))
        .collect();
    let silent = checked.iter().take_while(|(_, answered)| !answered);
    let silent: Vec<usize> = silent.map(|(ago, _)| *ago).collect();
    let first = *silent.last()?;
    (first < within && checked.len() > silent.len()).then(|| whole(first))
}

/// The days with no answer of a relay that answered again in the last `within` days; the last of `days` is today.
fn again(days: &[Option<bool>], within: usize) -> Option<u64> {
    let checked: Vec<(usize, bool)> = days
        .iter()
        .rev()
        .enumerate()
        .filter_map(|(ago, day)| Some((ago, (*day)?)))
        .collect();
    let answers = checked.iter().take_while(|(_, answered)| *answered);
    let (first, _) = answers.last()?;
    let before = checked.iter().skip_while(|(_, answered)| *answered);
    let silent = before.take_while(|(_, answered)| !answered).count();
    (*first < within && silent > 0).then(|| whole(silent))
}

fn no_longer_found(all: &[One], lost: &[(u32, u64)], limit: usize) -> Counts {
    let url = |id: u32| all.iter().find(|one| one.id == id);
    let row = |(id, n): &(u32, u64)| Some((Thing::Relay(url(*id)?.url.clone()), vec![(*n).into()]));
    let rows = lost.iter().filter_map(row).take(limit).collect();
    let sum = lost.iter().map(|(_, n)| n).sum();
    Counts::first(vec![COPIES], rows, whole(lost.len())).of(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a number of online relays is there only when one of them was checked. Source of truth: the rule of the
    // product that what was not checked is never a zero.
    #[test]
    fn nobody_is_offline_before_a_check() {
        let online = |states: &[(RelayState, u64)]| online(states.iter().copied());
        assert_eq!(online(&[]), None);
        let unchecked = (RelayState::NotChecked, 5);
        assert_eq!(online(&[unchecked, (RelayState::Online, 0)]), None);
        assert_eq!(online(&[unchecked, (RelayState::NoAnswer, 1)]), Some(0));
        let answer = [(RelayState::AuthRequired, 2), (RelayState::Online, 3)];
        assert_eq!(online(&answer), Some(5));
    }

    #[test]
    fn a_relay_began_to_give_no_answer() {
        for (days, within, said) in [
            ("++--", 7, Some(1)),
            ("++.-.-.", 7, Some(3)),
            ("+---", 3, Some(2)),
            ("+---", 2, None),
            // nobody knows when it began, or whether it ever answered
            ("----", 7, None),
            ("+--+", 7, None),
            ("", 7, None),
        ] {
            let list: Vec<Option<bool>> = days
                .chars()
                .map(|day| (day != '.').then_some(day == '+'))
                .collect();
            assert_eq!(silent_since(&list, within), said, "{days} {within}");
        }
    }

    #[test]
    fn a_day_before_today_is_a_past_day() {
        for (text, is) in [
            ("2026-11-30", Ok(Some(20_787))),
            ("2026-12-01", Ok(None)),
            ("2026-12-02", Err("a day that is not over yet")),
            ("yesterday", Err("a day, as 2026-11-30")),
        ] {
            assert_eq!(past_day(text, 20_788), is, "{text}");
        }
    }

    #[test]
    fn a_relay_is_online_again_after_days_with_no_answer() {
        // `+` answered, `-` no answer, `.` not checked; the last is today
        for (days, within, said) in [
            ("++++", 7, None),
            ("+--+", 7, Some(2)),
            ("+-.-+", 7, Some(2)),
            ("+--+.", 7, Some(2)),
            ("---", 7, None),
            ("-+++", 3, Some(1)),
            ("-++++", 3, None),
            // of two such times the last one
            ("---+-+", 7, Some(1)),
            ("", 7, None),
        ] {
            let list: Vec<Option<bool>> = days
                .chars()
                .map(|day| (day != '.').then_some(day == '+'))
                .collect();
            assert_eq!(again(&list, within), said, "{days} {within}");
        }
    }
}
