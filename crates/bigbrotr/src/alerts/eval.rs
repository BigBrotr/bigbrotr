//! One evaluation of every rule at one tick of maintain (docs/spec/flow.md#alerts): pure over the inputs, what the
//! ticks before left (`Previous`) and the clock, so a test drives it over any span of injected time. It gives the
//! `alert_state` row of each rule (kept in `Previous`), the rules that started or ended at this tick and the verdict.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{Pending, Verdict};
use bigbrotr_query::status::roles::COLLECTION_PAUSED;
use bigbrotr_query::status::verdict;
use bigbrotr_store::pg::rows::alert_state::{self, Alert, State};
use bigbrotr_store::pg::rows::role_status::RESTARTS_MS;

use super::{INSERT_REJECTED, Inputs, NOTHING_LIVE, REFUSED_MS, RULES, Rule, Severity, rule, said};

/// What the evaluation keeps from one tick to the next: per rule the onset of its condition and its row, the last
/// reading of the engine counter of rejected inserts, the refusals that have not ended their alert, and the starts of the
/// engines.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Previous {
    rules: BTreeMap<&'static str, Held>,
    /// The column `rejected` of the `governor` row at the last reading that had one.
    rejected: Option<u64>,
    /// The refusals with less than `REFUSED_MS` between one and the next, and the time of the last.
    refused: Option<(u64, i64)>,
    starts: Starts,
}

/// The starts of the two engines as the ticks of this process saw them. Those of a role stand in PostgreSQL.
#[derive(Clone, Debug, Default, PartialEq)]
struct Starts {
    /// The first evaluation, Unix ms: no start before it is here.
    first_ms: Option<i64>,
    /// Per engine: its start at the last reading, and when each start of the last 10 min was seen.
    seen: BTreeMap<&'static str, (i64, VecDeque<i64>)>,
}

impl Starts {
    /// The starts of `name` in the last 10 min, with the one at `since_ms` when it is more than `same_ms` from the last
    /// that was read. The first reading is no start: nothing tells whether it is one.
    fn of(&mut self, name: &'static str, since_ms: i64, same_ms: i64, now_ms: i64) -> usize {
        let none = || (since_ms, VecDeque::new());
        let (since, seen) = self.seen.entry(name).or_insert_with(none);
        if (since_ms - *since).abs() > same_ms {
            *since = since_ms;
            seen.push_back(now_ms);
        }
        while seen.front().is_some_and(|t| now_ms - t > RESTARTS_MS) {
            seen.pop_front();
        }
        seen.len()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Held {
    /// Since when the condition holds, Unix ms; `None` while it does not.
    onset: Option<i64>,
    /// The row of the rule as the last evaluation gave it; `None` for a rule with no row yet.
    row: Option<Alert>,
}

/// A rule that started (`Firing`) or ended (`Resolved`) at this tick, with its row: what goes to `notify_url`.
#[derive(Clone, Debug)]
pub(crate) struct Change {
    pub(crate) rule: &'static Rule,
    pub(crate) row: Alert,
}

impl Change {
    /// Whether a person must act on it (`Rule::sends`). A `critical` rule whose row is `warn` asks for nothing: the one
    /// relay of an installation is down, and comes back or not without its operator.
    pub(crate) fn asks_to_act(&self) -> bool {
        let is_critical = self.row.severity == alert_state::Severity::Critical;
        self.rule.sends && (is_critical || self.rule.severity != Severity::Critical)
    }

    /// When the change happened, Unix ms: the end of a resolved row, else its `since`.
    pub(crate) fn at_ms(&self) -> i64 {
        change_ms(&self.row)
    }
}

/// When the last change of `row` happened, Unix ms: its end when resolved, else its `since`; 0 for none.
fn change_ms(row: &Alert) -> i64 {
    row.resolved_at
        .or(row.since)
        .map_or(0, crate::date::unix_ms)
}

/// The result of one evaluation.
#[derive(Clone, Debug)]
pub(crate) struct Evaluation {
    /// The rules that started or ended at this tick, in the order of `RULES`.
    pub(crate) changes: Vec<Change>,
    pub(crate) verdict: Verdict,
    /// What the next evaluation reads as its `Previous`, with the row of each rule.
    pub(crate) next: Previous,
}

impl Previous {
    /// What an earlier process left in the `alert_state` rows `stored`: the row of each rule, and the reading of
    /// `InsertRejected`. The row of a name that is no rule of this build is not taken. A condition that had not fired
    /// yet has no onset in its row, so its hold time starts again.
    pub(crate) fn restore(stored: Vec<Alert>) -> Previous {
        let mut previous = Previous::default();
        for row in stored {
            let Some(r) = rule(&row.alert) else { continue };
            if r.name == INSERT_REJECTED {
                previous.rejected = row.reading.and_then(|n| u64::try_from(n).ok());
            }
            previous.rules.insert(
                r.name,
                Held {
                    onset: None,
                    row: Some(row),
                },
            );
        }
        previous
    }

    /// The changes whose post an earlier process did not deliver, for the posts of the first tick after a start: a
    /// rule that fires and whose `firing` post got no 2xx answer, and a rule that ended when a post went out for its
    /// start and none was answered for its end. A rule that ended with no post for its start (`notify_url` was off)
    /// needs none.
    pub(crate) fn undelivered(&self) -> Vec<Change> {
        RULES
            .iter()
            .filter_map(|r| {
                let row = self.rules.get(r.name)?.row.as_ref()?;
                let delivered = row.notify_error.is_none()
                    && row
                        .notified_at
                        .is_some_and(|t| crate::date::unix_ms(t) >= change_ms(row));
                let told = row.state == State::Firing
                    || row
                        .since
                        .zip(row.notified_at)
                        .is_some_and(|(since, sent)| sent >= since);
                (told && !delivered).then(|| Change {
                    rule: r,
                    row: row.clone(),
                })
            })
            .collect()
    }

    /// The `alert_state` row of each rule that exists here or fired here, in the order of `RULES`: what maintain
    /// writes at each tick.
    pub(crate) fn rows(&self) -> Vec<&Alert> {
        RULES
            .iter()
            .filter_map(|r| self.rules.get(r.name)?.row.as_ref())
            .collect()
    }

    /// The rules whose condition holds and has not fired them, in the order of `RULES`.
    pub(crate) fn pending(&self) -> Vec<Pending> {
        let firing = self.firing();
        RULES
            .iter()
            .filter(|r| !firing.contains(&r.name))
            .filter_map(|r| {
                let since_ms = self.rules.get(r.name)?.onset?;
                Some(Pending {
                    name: r.name.to_owned(),
                    since_ms,
                    fires_ms: since_ms.saturating_add(hold_ms(r)),
                })
            })
            .collect()
    }

    /// The names of the rules that fire, in the order of `RULES`.
    pub(crate) fn firing(&self) -> Vec<&'static str> {
        RULES
            .iter()
            .filter(|r| {
                let row = self.rules.get(r.name).and_then(|held| held.row.as_ref());
                row.is_some_and(|row| row.state == State::Firing)
            })
            .map(|r| r.name)
            .collect()
    }

    /// The answer of the post of the change of `alert` at `change_ms`, sent at `at_ms`: `notified_at` and
    /// `notify_error` of its row, the last delivery to `notify_url` (docs/spec/flow.md#alerts, the alert state). The
    /// post of the start of a rule that has ended since counts too: its time is before the end, so the end still
    /// counts as not delivered. The post of an earlier firing of the rule does not.
    pub(crate) fn delivered(
        &mut self,
        alert: &str,
        change_ms: i64,
        at_ms: i64,
        error: Option<String>,
    ) {
        if let Some(row) = self
            .rules
            .get_mut(alert)
            .and_then(|held| held.row.as_mut())
            .filter(|row| {
                let start = row.since.map(crate::date::unix_ms);
                self::change_ms(row) == change_ms || start == Some(change_ms)
            })
        {
            row.notified_at = Some(at(at_ms));
            row.notify_error = error;
        }
    }

    /// The inputs with what only the ticks before tell, and the memory of this tick: the rejected inserts since the
    /// last reading (a value below it is a server restart: the new value), with those of the 10 min before it, and the
    /// starts of each engine in the last 10 min. A process that finds the alert firing saw no refusal: the 10 min count
    /// from its first tick.
    fn count(&self, i: &Inputs, now_ms: i64) -> (Inputs, Previous) {
        let mut next = self.clone();
        let mut counted = i.clone();
        let new = match (self.rejected, i.rejected_total) {
            (Some(last), Some(now)) if now < last => now,
            (Some(last), Some(now)) => now - last,
            _ => 0,
        };
        let told = || {
            let row = self.rules.get(INSERT_REJECTED)?.row.as_ref()?;
            let n = row.value.as_deref()?.split(' ').next()?.parse().ok();
            (row.state == State::Firing).then_some((n.unwrap_or(1), now_ms))
        };
        let before = self.refused.or_else(told);
        let before = before.filter(|(_, last)| now_ms - last < REFUSED_MS);
        next.refused = match (new, before) {
            (0, before) => before,
            (n, before) => Some((before.map_or(0, |(n, _)| n).saturating_add(n), now_ms)),
        };
        counted.refused = next.refused.map(|(inserts, _)| inserts);
        next.rejected = i.rejected_total.or(self.rejected);
        // Until this process has seen the last 10 min, a count that fires nothing ends no alert of the one before it.
        let first_ms = *next.starts.first_ms.get_or_insert(now_ms);
        let is_new = now_ms - first_ms <= RESTARTS_MS;
        let mut engine = |name, started: Option<i64>, same_ms| {
            let n = next.starts.of(name, started?, same_ms, now_ms);
            (n > 1 || !is_new).then_some(n)
        };
        // ClickHouse gives its start to the second.
        counted.postgres_restarts = engine("postgres", i.postgres_started_ms, 0);
        counted.clickhouse_restarts = engine("clickhouse", i.clickhouse_started_ms, 2_000);
        (counted, next)
    }
}

/// The instant of `alert_state` at Unix ms `ms`.
pub(super) fn at(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

/// The severity of `r` on `i`: with one relay to ask, a relay that is down is no fault of the installation.
fn severity(r: &Rule, i: &Inputs) -> alert_state::Severity {
    let one = r.name == NOTHING_LIVE && i.live.is_some_and(|(_, asked)| asked == 1);
    match r.severity {
        Severity::Critical if !one => alert_state::Severity::Critical,
        _ => alert_state::Severity::Warn,
    }
}

fn hold_ms(r: &Rule) -> i64 {
    i64::try_from(r.hold_s.saturating_mul(1000)).unwrap_or(i64::MAX)
}

/// Every rule on `i` at `now_ms` after `prev` (docs/spec/flow.md#alerts). A condition fires its rule once it has held
/// for the hold time of the rule, a clause `at_once` at once; a firing rule ends at the first tick its condition does
/// not hold. `since` is the instant the rule fired and never moves while it fires; `resolved_at` the instant it ended.
/// A rule that does not exist here (a backup rule with no target) has no row, and ends when it fired before. A rule
/// goes on as it was, firing or not, at a tick that did not read its input (`Rule::read`): a value that was not read is
/// not a good one. While a rule holds that explains it (`Rule::because`) it does not start: one fault wakes a person
/// once, with its cause. The verdict: `fail` when a row that fires is `critical` (a stale role is `RoleDown`), `warn`
/// when any other rule or warning fires, else `ok`; its reason is the first firing `critical` row in the order of
/// `RULES`, else the first firing one.
pub(crate) fn evaluate(i: &Inputs, prev: &Previous, now_ms: i64) -> Evaluation {
    let (i, mut next) = prev.count(i, now_ms);
    let mut changes = Vec::new();
    // The rules that hold at this tick; a cause stands before what it explains.
    let mut hold: Vec<&str> = Vec::new();
    for r in RULES {
        let held = next.rules.remove(r.name).unwrap_or_default();
        let firing = held.row.as_ref().is_some_and(|w| w.state == State::Firing);
        // Without the rows a tick knows of the free space alone.
        if !i.rows && r.name != COLLECTION_PAUSED {
            next.rules.insert(r.name, held);
            continue;
        }
        let exists = (r.exists)(&i);
        let explained = !firing && r.because.iter().any(|cause| hold.contains(cause));
        if explained && r.name == INSERT_REJECTED {
            // The refusals are of the cause: none starts this rule when the cause has ended.
            (next.refused, next.rejected) = (None, i.rejected_total);
        }
        let holds = if exists && !explained {
            (r.condition)(&i)
        } else {
            None
        };
        let unread = |w: &Alert| exists && !explained && !(r.read)(&i, w);
        let onset = if holds.is_some() {
            Some(held.onset.unwrap_or(now_ms))
        } else {
            held.onset.filter(|_| held.row.as_ref().is_some_and(unread))
        };
        let value = (exists && !explained)
            .then(|| r.at_once.and_then(|f| f(&i)))
            .flatten()
            .or_else(|| {
                holds.filter(|_| firing || onset.is_some_and(|o| now_ms - o >= hold_ms(r)))
            });
        let kept = |w: &Alert| (w.notified_at, w.notify_error.clone());
        let (notified_at, notify_error) = held.row.as_ref().map(kept).unwrap_or_default();
        let row = match (value, held.row) {
            (Some(value), Some(w)) if firing => Some(Alert {
                severity: severity(r, &i),
                value: Some(value),
                ..w
            }),
            (Some(value), _) => {
                let row = Alert {
                    alert: r.name.to_owned(),
                    severity: severity(r, &i),
                    state: State::Firing,
                    since: Some(at(now_ms)),
                    value: Some(value),
                    resolved_at: None,
                    notified_at,
                    notify_error,
                    reading: None,
                };
                changes.push(Change {
                    rule: r,
                    row: row.clone(),
                });
                Some(row)
            }
            (None, Some(w)) if firing && (!exists || (r.read)(&i, &w)) => {
                let row = Alert {
                    state: State::Resolved,
                    resolved_at: Some(at(now_ms)),
                    ..w
                };
                changes.push(Change {
                    rule: r,
                    row: row.clone(),
                });
                Some(row)
            }
            (None, Some(w)) => Some(w),
            (None, None) => exists.then(|| Alert {
                alert: r.name.to_owned(),
                severity: severity(r, &i),
                state: State::Resolved,
                since: None,
                value: None,
                resolved_at: None,
                notified_at: None,
                notify_error: None,
                reading: None,
            }),
        };
        let row = row.map(|w| Alert {
            reading: next
                .rejected
                .filter(|_| r.name == INSERT_REJECTED)
                .and_then(|n| i64::try_from(n).ok()),
            ..w
        });
        if row.as_ref().is_some_and(|w| w.state == State::Firing) {
            hold.push(r.name);
        }
        next.rules.insert(r.name, Held { onset, row });
    }
    let verdict = verdict(said(), &next.rows());
    Evaluation {
        changes,
        verdict,
        next,
    }
}

#[cfg(test)]
mod tests;
