//! What a role knows of its two engines (docs/spec/deploy.md#ready): it looks at them once in each tick, and `/readyz`
//! answers from its last look, so a health check asks no engine.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use crate::Error;
use crate::governor::ROW_FRESH;

/// The last look of a role at its engines. Clones share it.
#[derive(Clone, Debug, Default)]
pub struct LastLook(Arc<Mutex<Option<Look>>>);

#[derive(Debug)]
struct Look {
    at: Instant,
    /// Why one of the two did not answer; `None`: both did.
    why: Option<String>,
}

impl LastLook {
    /// The role looked now: both engines answered it, or why one did not.
    pub fn looked<T>(&self, answered: Result<T, String>) {
        self.looked_at(Instant::now(), answered.err());
    }

    fn looked_at(&self, at: Instant, why: Option<String>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Look { at, why });
    }

    /// Why the role is not ready. A look holds for three ticks of 10 s, as the row of a role.
    pub fn answer(&self) -> Result<(), String> {
        self.answer_at(Instant::now())
    }

    fn answer_at(&self, now: Instant) -> Result<(), String> {
        match &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            None => Err("it starts, and has not looked at its engines yet".to_owned()),
            Some(Look { why: Some(why), .. }) => Err(why.clone()),
            Some(Look { at, .. }) => match now.saturating_duration_since(*at) {
                age if age <= ROW_FRESH => Ok(()),
                age => Err(format!(
                    "its last look at its engines was {} s ago",
                    age.as_secs()
                )),
            },
        }
    }
}

impl Error {
    /// The error on one line: its title, then its text with each cause under it that the text does not hold yet.
    /// "error connecting to server" alone does not say that the port is closed.
    pub fn line(&self) -> String {
        format!("{}: {}", self.problem().title, self.cause())
    }

    /// `line` with no title.
    pub fn cause(&self) -> String {
        let mut text = self.to_string();
        let mut next = std::error::Error::source(self);
        while let Some(source) = next {
            let more = source.to_string();
            if !text.contains(more.rsplit(": ").next().unwrap_or(&more)) {
                text = format!("{text}: {more}");
            }
            next = source.source();
        }
        text.replace('\n', " ")
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    // Property: a role is not ready before its first look; ready up to 30 s after a look that both engines answered, and
    // not a moment later; not ready, with the reason, after a look that one did not answer; and ready with the next good
    // one. Every clone gives the same answer. Source of truth: docs/spec/deploy.md#ready.
    #[test]
    fn a_look_holds_for_three_ticks() {
        let (role, asked) = {
            let engines = LastLook::default();
            (engines.clone(), engines)
        };
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let starts = "it starts, and has not looked at its engines yet";
        assert_eq!(asked.answer_at(start), Err(starts.to_owned()));
        role.looked_at(start, None);
        assert_eq!(asked.answer_at(at(30)), Ok(()));
        let old = "its last look at its engines was 31 s ago";
        assert_eq!(asked.answer_at(at(31)), Err(old.to_owned()));
        let down = "ClickHouse does not answer: refused";
        role.looked_at(at(40), Some(down.to_owned()));
        assert_eq!(asked.answer_at(at(41)), Err(down.to_owned()));
        role.looked_at(at(50), None);
        assert_eq!(asked.answer_at(at(51)), Ok(()));
    }
}
