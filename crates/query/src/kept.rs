//! The answers that `serve` gives a second time (docs/spec/api.md#kept). What rests on closed insert days alone is the
//! same until the job of the statistics writes, so the readers of one question share one read of it.

use std::any::{Any, type_name};
use std::collections::HashMap;
use std::fmt::Debug;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bigbrotr_core::doc::MissingWord;
use serde::Serialize;
use tokio::sync::OnceCell;

use crate::{Budget, Query, ReadError, Rest};

/// The JSON of all answers that one memory holds, with their questions (start value). In memory an answer takes about
/// twice that, and `serve` has one memory for each class of callers (docs/spec/config.md#shares).
const BYTES: usize = 4 << 20;
/// How long an answer is given again at most (start value): what the state of no table says, as a change of the file or
/// the name of a relay, shows after it.
const LONGEST: Duration = Duration::from_secs(600);
/// How old the look at the state of the tables is at most (start value): the numbers of a new day show after it.
pub const LOOK: Duration = Duration::from_secs(10);

type Answer = Arc<dyn Any + Send + Sync>;

/// The answers of one `Query`, so of one class of callers.
pub(crate) struct Kept {
    /// How old a look is at most.
    good_for: Duration,
    answers: Mutex<HashMap<String, Entry>>,
    /// When the state of the tables was read, and its hash.
    look: tokio::sync::Mutex<Option<(Instant, u64)>>,
}

struct Entry {
    /// The state of the tables before its read.
    state: u64,
    since: Instant,
    used: Instant,
    /// 0 until its read has ended.
    bytes: usize,
    answer: Arc<OnceCell<Answer>>,
}

impl Kept {
    pub(crate) fn new(good_for: Duration) -> Kept {
        Kept {
            good_for,
            answers: Mutex::default(),
            look: tokio::sync::Mutex::default(),
        }
    }

    /// An empty memory for another class of callers.
    pub(crate) fn beside(&self) -> Kept {
        Kept::new(self.good_for)
    }

    fn answers(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.answers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The place of the answer to `question` with the tables in `state`: the one that is there, with its answer or with
    /// the read of another caller on its way, or a new one.
    fn place(&self, question: &str, state: u64, now: Instant) -> Arc<OnceCell<Answer>> {
        let mut answers = self.answers();
        let is_good =
            |e: &Entry| e.state == state && now.saturating_duration_since(e.since) < LONGEST;
        if let Some(entry) = answers.get_mut(question).filter(|e| is_good(e)) {
            entry.used = now;
            return Arc::clone(&entry.answer);
        }
        // a read that failed, or whose client went away, left its place empty
        let is_read = |e: &Entry| e.answer.initialized() || Arc::strong_count(&e.answer) > 1;
        answers.retain(|_, e| is_good(e) && is_read(e));
        let answer = Arc::default();
        let entry = Entry {
            state,
            since: now,
            used: now,
            bytes: 0,
            answer: Arc::clone(&answer),
        };
        answers.insert(question.to_owned(), entry);
        answer
    }

    /// Keeps the answer of `place`, of `bytes`, and lets those go that nobody asked for the longest; `None`: it goes.
    fn keep(&self, question: &str, place: &Arc<OnceCell<Answer>>, bytes: Option<usize>) {
        let mut answers = self.answers();
        let is_its = |e: &&mut Entry| Arc::ptr_eq(&e.answer, place);
        let Some(entry) = answers.get_mut(question).filter(is_its) else {
            return;
        };
        match bytes {
            // one answer never takes the place of all the others
            Some(bytes) if bytes <= BYTES / 4 => entry.bytes = bytes,
            _ => {
                answers.remove(question);
                return;
            }
        }
        while answers.values().map(|e| e.bytes).sum::<usize>() > BYTES {
            let oldest = answers.iter().filter(|(_, e)| e.bytes > 0);
            let oldest = oldest.min_by_key(|(_, e)| e.used);
            let Some(oldest) = oldest.map(|(question, _)| question.clone()) else {
                return;
            };
            answers.remove(&oldest);
        }
    }
}

/// The bytes of `answer` with its question; `None` when this read left a part out for its budget, which another one can
/// have.
fn bytes(question: &str, answer: &impl Serialize) -> Option<usize> {
    let json = serde_json::to_vec(answer).ok()?;
    let word = serde_json::to_vec(&MissingWord::OverBudget).ok()?;
    let is_whole = !json.windows(word.len()).any(|part| part == word);
    is_whole.then_some(question.len() + json.len())
}

impl Query {
    /// What `read` gives for `question`, its name and all that it depends on, which rests on closed insert days alone. A
    /// core that keeps answers (`Query::keeping`) reads it once while the state of the tables stays, and two equal
    /// questions at one time share one read. An error is kept for nobody.
    pub(crate) async fn kept<T>(
        &self,
        question: impl Debug,
        budget: Budget,
        read: impl Future<Output = Result<T, ReadError>>,
    ) -> Result<T, ReadError>
    where
        T: Clone + Serialize + Send + Sync + 'static,
    {
        let Some(kept) = &self.kept else {
            return read.await;
        };
        // a state that cannot be read keeps nothing: the read of the answer says what is wrong
        let Some(state) = self.state_of_tables(kept, budget).await else {
            return read.await;
        };
        let question = format!("{question:?} {}", type_name::<T>());
        let place = kept.place(&question, state, Instant::now());
        let answer = place.get_or_try_init(|| async {
            let answer = read.await?;
            kept.keep(&question, &place, bytes(&question, &answer));
            Ok::<Answer, ReadError>(Arc::new(answer))
        });
        let answer = Arc::clone(answer.await?);
        // the question names the type of its answer
        let answer = answer.downcast::<T>().map_err(|_| ReadError::Row {
            view: "kept answers",
            detail: "two questions with one name".to_owned(),
        })?;
        Ok(T::clone(&answer))
    }

    /// A hash of the state of every table of the statistics, at most `Kept::good_for` old. The job of a table writes its state after
    /// its rows, so an answer that was read after a state has at least the rows of that state.
    async fn state_of_tables(&self, kept: &Kept, budget: Budget) -> Option<u64> {
        let mut look = kept.look.lock().await;
        if let Some((_, state)) = look.filter(|(at, _)| at.elapsed() < kept.good_for) {
            return Some(state);
        }
        let sql = "SELECT sipHash64(arraySort(groupArray((toString(tbl), done_ins, epoch, canon, \
                   ifNull(canon_removed, 0), kept_months, toString(state), toUnixTimestamp64Milli(updated))))) \
                   FROM bigbrotr.derived_state FINAL";
        let at = Instant::now();
        let read = self.read::<u64>(sql, "state of every table", Rest::of(budget));
        let state = read.await.ok()?.pop()?;
        *look = Some((at, state));
        Some(state)
    }
}
