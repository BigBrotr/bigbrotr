//! The state of an event on one relay, from what was noticed of the copy and from the last time that the relay was asked
//! for all events of its time.

use bigbrotr_pages::event::{Check, Method, State};

/// A row of `copy_changes`.
#[derive(Clone, Copy, Debug)]
pub(super) struct Change {
    pub(super) at_ms: i64,
    /// 0: found, 1: not found, 2: found again, and so on.
    pub(super) number: u16,
    pub(super) method: Method,
    /// The relay showed it after a login.
    pub(super) with_login: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Copy {
    pub(super) state: State,
    pub(super) first_seen_ms: Option<i64>,
    pub(super) last_seen_ms: Option<i64>,
    pub(super) checks: Vec<Check>,
}

impl Copy {
    /// `asked_ms`: when a reading began that got all events of its time and would have noticed a change; 0: none did.
    pub(super) fn of(changes: &[Change], asked_ms: i64) -> Copy {
        let mut changes = changes.to_vec();
        // what an import says counts where this installation noticed nothing
        if changes.iter().any(|change| change.method != Method::Import) {
            changes.retain(|change| change.method != Method::Import);
        }
        changes.sort_by_key(|change| (change.at_ms, change.number));
        let found = |change: &&Change| change.number.is_multiple_of(2);
        let first_seen_ms = changes.iter().find(found).map(|change| change.at_ms);
        let last_found = changes.iter().rfind(found);
        // a reading without the login does not say that the copy is still there
        let is_open = last_found.is_some_and(|change| !change.with_login);
        let last_found = last_found.map(|change| change.at_ms);
        let now: Vec<&Change> = changes.iter().rev().take_while(found).collect();
        let state = match (changes.is_empty(), now.is_empty()) {
            (true, _) if asked_ms > 0 => State::NotFound,
            (true, _) => State::NotChecked,
            (false, true) => State::NoLongerFound,
            (false, false) if now.iter().all(|change| change.method == Method::Ids) => {
                State::IdOnly
            }
            (false, false) => State::Found,
        };
        let mut checks: Vec<Check> = changes
            .iter()
            .map(|change| Check {
                at_ms: change.at_ms,
                method: change.method,
                found: found(&change),
            })
            .collect();
        checks.dedup_by_key(|check| check.found);
        if state == State::NotFound {
            checks.push(Check {
                at_ms: asked_ms,
                method: Method::Past,
                found: false,
            });
        }
        Copy {
            state,
            first_seen_ms,
            last_seen_ms: match state {
                State::Found if is_open => last_found.max(Some(asked_ms)),
                _ => last_found,
            },
            checks,
        }
    }

    pub(super) fn is_there(&self) -> bool {
        matches!(self.state, State::Found | State::IdOnly)
    }
}
