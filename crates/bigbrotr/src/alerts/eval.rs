//! One evaluation of every rule at one tick of maintain (docs/spec/flow.md#alerts): pure over the inputs, what the
//! ticks before left (`Previous`) and the clock, so a test drives it over any span of injected time. It gives the
//! `alert_state` row of each rule (kept in `Previous`), the rules that started or ended at this tick and the verdict.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{Pending, Verdict, VerdictState};
use bigbrotr_store::pg::rows::alert_state::{self, Alert, State};

use super::{
    Inputs, MAINTAIN, NOTHING_LIVE, RESTARTS_MS, RULES, RoleRow, Rule, Severity, fix, rule,
};

/// The rule that compares an engine counter with its last reading, which its row keeps.
const COUNTED: &str = "InsertRejected";

/// What the evaluation keeps from one tick to the next: per rule the onset of its condition and its row, the last
/// reading of the engine counter of rejected inserts, and the starts of each role.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Previous {
    rules: BTreeMap<&'static str, Held>,
    /// The column `rejected` of the `governor` row at the last reading that had one.
    rejected: Option<u64>,
    starts: Starts,
}

/// The starts of the roles as the ticks of this process saw them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Starts {
    /// The first reading, Unix ms: no start before it is here.
    first_ms: Option<i64>,
    /// Per role: the start of its run at the last reading, and when each start of the last 10 min was seen.
    roles: BTreeMap<&'static str, (i64, VecDeque<i64>)>,
}

impl Starts {
    /// The first reading; `now_ms` is it when there is none.
    pub(super) fn first(&mut self, now_ms: i64) -> i64 {
        *self.first_ms.get_or_insert(now_ms)
    }

    /// Takes the starts of `roles` as read at `now_ms`, and gives each its starts of the last 10 min. The first
    /// reading of a role is no start: nothing tells whether it is one.
    pub(super) fn count<'a>(
        &mut self,
        roles: impl IntoIterator<Item = &'a mut RoleRow>,
        now_ms: i64,
    ) {
        let first = self.first(now_ms);
        for r in roles {
            let (since, seen) = self
                .roles
                .entry(r.role)
                .or_insert_with(|| (r.since_ms, VecDeque::new()));
            if *since != r.since_ms {
                *since = r.since_ms;
                seen.push_back(now_ms);
            }
            while seen.front().is_some_and(|t| now_ms - t > RESTARTS_MS) {
                seen.pop_front();
            }
            r.restarts = seen.len();
            r.restarts_known |= now_ms - first > RESTARTS_MS;
        }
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
            if r.name == COUNTED {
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
    /// last reading (a value below it is a server restart: the new value), and the starts of each role but maintain in
    /// the last 10 min: this process sees one start of maintain, its own.
    fn count(&self, i: &Inputs, now_ms: i64) -> (Inputs, Previous) {
        let mut next = self.clone();
        let mut counted = i.clone();
        counted.rejected_inserts = match (self.rejected, i.rejected_total) {
            (Some(last), Some(now)) if now < last => Some(now),
            (Some(last), Some(now)) => Some(now - last),
            _ => None,
        };
        next.rejected = i.rejected_total.or(self.rejected);
        // The first row of a role is no restart.
        let others = counted
            .roles
            .iter_mut()
            .filter(|r| r.role != MAINTAIN && !r.no_row);
        next.starts.count(others, now_ms);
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
/// that fires goes on, with its row as it was, at a tick that did not read its input (`Rule::read`). The verdict:
/// `fail` when a row that fires is `critical` (a stale role is `RoleDown`), `warn` when any other rule or warning fires,
/// else `ok`; its reason is the first firing `critical` row in the order of `RULES`, else the first firing one.
pub(crate) fn evaluate(i: &Inputs, prev: &Previous, now_ms: i64) -> Evaluation {
    let (i, mut next) = prev.count(i, now_ms);
    let mut changes = Vec::new();
    for r in RULES {
        let held = next.rules.remove(r.name).unwrap_or_default();
        let exists = (r.exists)(&i);
        let holds = if exists { (r.condition)(&i) } else { None };
        let onset = holds.as_ref().map(|_| held.onset.unwrap_or(now_ms));
        let firing = held.row.as_ref().is_some_and(|w| w.state == State::Firing);
        let value = exists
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
                .filter(|_| r.name == COUNTED)
                .and_then(|n| i64::try_from(n).ok()),
            ..w
        });
        next.rules.insert(r.name, Held { onset, row });
    }
    let verdict = verdict(&next.rows());
    Evaluation {
        changes,
        verdict,
        next,
    }
}

/// The verdict of the firing rows (docs/spec/flow.md#alerts, "Severity and verdict"), in the order of `RULES`.
pub(crate) fn verdict(rows: &[&Alert]) -> Verdict {
    let fires = |r: &'static Rule| {
        let row = rows
            .iter()
            .find(|w| w.state == State::Firing && w.alert == r.name)?;
        Some((r, *row))
    };
    let firing: Vec<(&Rule, &Alert)> = RULES.iter().filter_map(fires).collect();
    let critical = |w: &Alert| w.severity == alert_state::Severity::Critical;
    let first = firing
        .iter()
        .find(|(_, w)| critical(w))
        .or_else(|| firing.first());
    match first {
        None => Verdict {
            state: VerdictState::Ok,
            reason: None,
            value: None,
            fix: Vec::new(),
        },
        Some((r, w)) => Verdict {
            state: if critical(w) {
                VerdictState::Fail
            } else {
                VerdictState::Warn
            },
            reason: Some(r.name.to_owned()),
            value: w.value.clone(),
            fix: fix(r, w),
        },
    }
}

#[cfg(test)]
mod tests;
