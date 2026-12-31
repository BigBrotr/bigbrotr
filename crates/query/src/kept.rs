//! The answers that `serve` gives a second time (docs/spec/api.md#kept). What rests on closed insert days alone is the
//! same until the job of the statistics writes, and how far history is until collect ticks, so the readers of one question
//! share one read of it.

use std::any::{Any, type_name};
use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt::Debug;
use std::future::pending;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bigbrotr_core::doc::{MissingWord, Sought};
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::coverage::CoverageAt;
use bigbrotr_store::lookup::LookupError;
use serde::Serialize;
use tokio::sync::OnceCell;

use crate::doors::{USE_SQL, refused};
use crate::walk::now_s;
use crate::{Budget, Query, ReadError, Rest, RowCount};

/// The JSON of all answers that one memory holds, with their questions (start value). In memory an answer takes about
/// twice that, and `serve` has one memory for each class of callers (docs/spec/config.md#shares).
const BYTES: usize = 4 << 20;
/// How old the look at a state is at most (start value): the numbers of a new day show after it, and a new tick of collect.
pub const LOOK: Duration = Duration::from_secs(10);

/// How long an answer is given again at most (start value): what the state of no table says, as another name of a relay or
/// a kind that the file leaves out from now on, shows after it.
const LONGEST: Duration = Duration::from_secs(600);

/// The windows of the history (`CoverageAt`) that one memory holds, in bytes (start value): about 9,000 relays.
const WINDOWS: usize = 4 << 20;
/// How long they are given again at most (start value).
const MINUTE: Duration = Duration::from_secs(60);

/// What an answer rests on, which says how long it is given again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rests {
    /// On closed insert days: while the state of the tables stays.
    OnClosedDays,
    /// On what collect did up to its last tick: until the next one, or until the ticks end.
    UntilTick,
    /// On what is so now: only the callers who ask while it is read share it.
    OnNow,
}

type Answer = Arc<dyn Any + Send + Sync>;

/// When a state was read, and its hash.
type Look = tokio::sync::Mutex<Option<(Instant, u64)>>;

/// The answers of one `Query`, so of one class of callers.
pub(crate) struct Kept {
    /// How old a look is at most.
    good_for: Duration,
    answers: Places<Answer>,
    /// What says how complete the history of any time is (docs/spec/api.md#count-windows); `None`: over `WINDOWS`.
    windows: Places<Option<Arc<CoverageAt>>>,
    /// Of the tables, and of collect.
    tables: Look,
    tick: Look,
}

/// The answers of one kind.
struct Places<A> {
    /// The bytes of all together, and of one.
    most: (usize, usize),
    /// How long one is given again.
    longest: Duration,
    held: Mutex<HashMap<String, Entry<A>>>,
}

struct Entry<A> {
    rests: Rests,
    /// The state of what it rests on before its read; `None` for an answer of now.
    state: Option<u64>,
    since: Instant,
    used: Instant,
    /// 0 until its read has ended.
    bytes: usize,
    answer: Arc<OnceCell<A>>,
}

impl Kept {
    pub(crate) fn new(good_for: Duration) -> Kept {
        Kept {
            good_for,
            answers: Places::new((BYTES, BYTES / 4), LONGEST),
            windows: Places::new((WINDOWS, WINDOWS), MINUTE),
            tables: Look::default(),
            tick: Look::default(),
        }
    }

    /// An empty memory for another class of callers.
    pub(crate) fn beside(&self) -> Kept {
        Kept::new(self.good_for)
    }

    /// The windows of the whole history while the record is in `state`: the ones that are here, or those that `read` gives
    /// with this most bytes. Two callers at one time share one read; one that fails is kept for nobody. `None`: they take
    /// more.
    pub(crate) async fn windows<E, F>(
        &self,
        state: u64,
        read: impl FnOnce(usize) -> F,
    ) -> Result<Option<Arc<CoverageAt>>, E>
    where
        F: Future<Output = Result<Option<CoverageAt>, E>>,
    {
        let place = self
            .windows
            .place("", Rests::OnClosedDays, Some(state), Instant::now());
        let windows = place.get_or_try_init(|| async {
            let windows = read(WINDOWS).await?;
            let bytes = windows.as_ref().map_or(0, CoverageAt::bytes);
            self.windows.keep("", &place, Some(bytes));
            Ok(windows.map(Arc::new))
        });
        windows.await.cloned()
    }
}

impl<A> Places<A> {
    fn new(most: (usize, usize), longest: Duration) -> Places<A> {
        Places {
            most,
            longest,
            held: Mutex::default(),
        }
    }

    fn held(&self) -> MutexGuard<'_, HashMap<String, Entry<A>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The place of the answer to `question` with what it rests on in `state`: the one that is there, with its answer or
    /// with the read of another caller on its way, or a new one.
    fn place(
        &self,
        question: &str,
        rests: Rests,
        state: Option<u64>,
        now: Instant,
    ) -> Arc<OnceCell<A>> {
        let mut answers = self.held();
        let is_good = |e: &Entry<A>| {
            let is_new = now.saturating_duration_since(e.since) < self.longest;
            // a read that failed, or whose client went away, left its place empty
            let is_on_its_way = !e.answer.initialized() && Arc::strong_count(&e.answer) > 1;
            is_new && (is_on_its_way || e.answer.initialized() && e.state.is_some())
        };
        let same = answers.get_mut(question);
        if let Some(entry) = same.filter(|e| e.state == state && is_good(e)) {
            entry.used = now;
            return Arc::clone(&entry.answer);
        }
        let is_of_now = |e: &Entry<A>| e.rests != rests || e.state == state;
        answers.retain(|_, e| is_good(e) && is_of_now(e));
        let answer = Arc::default();
        let entry = Entry {
            rests,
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
    fn keep(&self, question: &str, place: &Arc<OnceCell<A>>, bytes: Option<usize>) {
        let mut answers = self.held();
        let is_its = |e: &&mut Entry<A>| Arc::ptr_eq(&e.answer, place);
        let Some(entry) = answers.get_mut(question).filter(is_its) else {
            return;
        };
        match bytes {
            // one answer never takes the place of all the others
            Some(bytes) if bytes <= self.most.1 => entry.bytes = bytes,
            _ => {
                answers.remove(question);
                return;
            }
        }
        while answers.values().map(|e| e.bytes).sum::<usize>() > self.most.0 {
            let oldest = answers.iter().filter(|(_, e)| e.bytes > 0);
            let oldest = oldest.min_by_key(|(_, e)| e.used);
            let Some(oldest) = oldest.map(|(question, _)| question.clone()) else {
                return;
            };
            answers.remove(&oldest);
        }
    }
}

/// The bytes of `answer` with its question; `None` when this read left out a part that the next one can have: it did not
/// fit the budget, or PostgreSQL did not answer.
fn bytes(question: &str, answer: &impl Serialize) -> Option<usize> {
    let json = serde_json::to_string(answer).ok()?;
    for word in [MissingWord::OverBudget, MissingWord::NotRead] {
        if json.contains(&serde_json::to_string(&word).ok()?) {
            return None;
        }
    }
    Some(question.len() + json.len())
}

/// What `answer` gives, or the refusal at the end of the time of `budget` while it still waits for another caller: a read
/// that fails gives its place to the next one in the row, which would wait for all before it. `reads`: its own read has
/// begun, which keeps its time itself.
async fn in_time<T>(
    budget: Budget,
    reads: &AtomicBool,
    answer: impl Future<Output = Result<T, ReadError>>,
) -> Result<T, ReadError> {
    let waited = async {
        let end = pending::<Result<Infallible, LookupError>>();
        let Err(end) = Rest::of(budget).within(end).await;
        if reads.load(Ordering::Relaxed) {
            pending::<()>().await;
        }
        refused(end, Sought::Relay, Some(budget), vec![USE_SQL.to_owned()])
    };
    tokio::select! {
        biased;
        answer = answer => answer,
        end = waited => Err(end),
    }
}

impl Query {
    /// What `read` gives for `question`, its name and all that it depends on. A core that keeps answers
    /// (`Query::keeping`) gives it again while it is good (`Rests`); two equal questions at one time share one read.
    /// An error is kept for nobody.
    pub(crate) async fn kept<T>(
        &self,
        question: impl Debug,
        rests: Rests,
        budget: Budget,
        read: impl Future<Output = Result<T, ReadError>>,
    ) -> Result<T, ReadError>
    where
        T: Clone + Serialize + Send + Sync + 'static,
    {
        let Some(kept) = &self.kept else {
            return read.await;
        };
        let reads = AtomicBool::new(false);
        // each future around it would hold it again on the stack (`costed`)
        let read = Box::pin(read);
        let read = async {
            reads.store(true, Ordering::Relaxed);
            read.await
        };
        let answer = async {
            let state = match rests {
                Rests::OnNow => None,
                Rests::OnClosedDays | Rests::UntilTick => {
                    match self.state_of(rests, kept, budget).await {
                        // the read of the answer says what is wrong
                        None => return read.await,
                        state => state,
                    }
                }
            };
            let question = format!("{question:?} {}", type_name::<T>());
            let place = kept.answers.place(&question, rests, state, Instant::now());
            let answer = place.get_or_try_init(|| async {
                let answer = read.await?;
                let bytes = state.and_then(|_| bytes(&question, &answer));
                kept.answers.keep(&question, &place, bytes);
                Ok::<Answer, ReadError>(Arc::new(answer))
            });
            let answer = Arc::clone(answer.await?);
            // the question names the type of its answer
            let answer = answer.downcast::<T>().map_err(|_| ReadError::Row {
                view: "kept answers",
                detail: "two questions with one name".to_owned(),
            })?;
            Ok(T::clone(&answer))
        };
        in_time(budget, &reads, answer).await
    }

    /// A hash of the state of what `rests`, at most `Kept::good_for` old; `None`: it cannot be read. Whoever asks next makes
    /// the look, for all: its rows are in the count of no request.
    async fn state_of(&self, rests: Rests, kept: &Kept, budget: Budget) -> Option<u64> {
        let is_tick = rests == Rests::UntilTick;
        let look = if is_tick { &kept.tick } else { &kept.tables };
        let mut look = look.lock().await;
        if let Some((_, state)) = look.filter(|(at, _)| at.elapsed() < kept.good_for) {
            return Some(state);
        }
        let at = Instant::now();
        let state = if is_tick {
            self.state_of_collect(budget).await?
        } else {
            self.state_of_tables(budget).await?
        };
        *look = Some((at, state));
        Some(state)
    }

    /// A hash of what collect says of its asking. Its rows of the relays are written at the tick too, and a session that
    /// ended since shows at the next one.
    async fn state_of_collect(&self, budget: Budget) -> Option<u64> {
        let read = async { Ok(self.coordination.lock().await.asking(Wall.now_ms()).await?) };
        let asking = Rest::of(budget).within(read).await.ok()?;
        let mut hash = DefaultHasher::new();
        asking.hash(&mut hash);
        Some(hash.finish())
    }

    /// A hash of the state of every table of the statistics. The job of a table writes its state after its rows
    /// (docs/spec/statistics.md#checkpoint), so an answer that was read after a state has at least the rows of that
    /// state. The headline log has no state: the turns of its names stand for it, which the job marks after their rows,
    /// also for a name that got none. An answer about a role that is off and never counted ends yesterday, so the day
    /// is of the state too.
    async fn state_of_tables(&self, budget: Budget) -> Option<u64> {
        let day = now_s() / 86_400;
        let sql = format!(
            "SELECT sipHash64(arraySort(groupArray((toString(tbl), done_ins, epoch, canon, \
                   ifNull(canon_removed, 0), kept_months, toString(state), toUnixTimestamp64Milli(updated)))), \
                   {day}) \
                   FROM bigbrotr.derived_state FINAL"
        );
        let rest = Rest::of(budget);
        let read = self.read::<u64>(&sql, "state of every table", rest);
        let own = RowCount::new(budget.max_rows_to_read);
        let tables = own.over(read).await.ok()?.pop()?;
        let turns = rest.within(async { Ok(self.coordination.lock().await.headlines().await?) });
        // with PostgreSQL down no summary is read, and every other answer stays good
        let turns = turns.await.ok().map(|turns| (turns.day, turns.written));
        // an answer names the table that failed, and its next try
        let failed = self.failed(rest).await;
        let failed = serde_json::to_string(&failed).ok();
        let mut hash = DefaultHasher::new();
        (tables, turns, failed).hash(&mut hash);
        Some(hash.finish())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use futures_util::FutureExt;

    use super::*;

    const DAYS: Rests = Rests::OnClosedDays;

    fn filled(kept: &Kept, question: &str, now: Instant, bytes: usize) {
        let place = kept.answers.place(question, DAYS, Some(1), now);
        place.set(Arc::new(())).unwrap();
        kept.answers.keep(question, &place, Some(bytes));
    }

    fn held(kept: &Kept) -> Vec<String> {
        let mut held: Vec<String> = kept.answers.held().keys().cloned().collect();
        held.sort_unstable();
        held
    }

    // Property (`query::kept_answers_have_a_bound`): the answers of a memory never pass its bytes: the one that nobody
    // asked for the longest goes first, and one that would take more than a quarter of them is not kept. Source of truth:
    // docs/spec/api.md#kept, 4 MiB and 1 MiB.
    #[test]
    fn kept_answers_have_a_bound() {
        const MIB: usize = 1_048_576;
        let kept = Kept::new(LOOK);
        let now = Instant::now();
        let at = |s| now + Duration::from_secs(s);
        for (s, question) in [(1, "a"), (2, "b"), (3, "c"), (4, "d")] {
            filled(&kept, question, at(s), MIB);
        }
        assert_eq!(held(&kept), ["a", "b", "c", "d"]);
        assert!(kept.answers.place("a", DAYS, Some(1), at(5)).initialized());
        filled(&kept, "e", at(6), 1);
        assert_eq!(held(&kept), ["a", "c", "d", "e"]);
        filled(&kept, "large", at(7), MIB + 1);
        assert_eq!(held(&kept), ["a", "c", "d", "e"]);
    }

    // Property: an answer without a part that the next read can have is not kept, else a page says for 10 minutes that
    // PostgreSQL does not answer; one without a part that no read has is kept. Source of truth: what each word of
    // `missing` says of the next read.
    #[test]
    fn an_answer_without_a_late_part_is_not_kept() {
        let of = |word| {
            bytes(
                "q",
                &serde_json::json!({ "missing": { "failed.next_ms": word } }),
            )
        };
        assert_eq!(of(MissingWord::NotRead), None);
        assert_eq!(of(MissingWord::OverBudget), None);
        assert!(of(MissingWord::NotAudited).is_some());
    }

    // Property (`query::equal_questions_end_in_time`): callers whose shared read fails do not try it one after the other:
    // each has its answer within twice the time of a request, where a row of 8 takes 8 times it. A read of its own that
    // has begun is never cut here. Source of truth: docs/spec/api.md#budget; the time of tokio, which only waits move.
    #[tokio::test(start_paused = true)]
    async fn equal_questions_end_in_time() {
        let budget = Budget::ANONYMOUS;
        let place: OnceCell<()> = OnceCell::new();
        let begin = tokio::time::Instant::now();
        let ask = async || {
            let reads = AtomicBool::new(false);
            let answer = place.get_or_try_init(|| async {
                reads.store(true, Ordering::Relaxed);
                tokio::time::sleep(budget.max_time).await;
                Err(ReadError::NotShown)
            });
            let answer = in_time(budget, &reads, async { answer.await.copied() }).await;
            assert!(answer.is_err());
        };
        tokio::join!(ask(), ask(), ask(), ask(), ask(), ask(), ask(), ask());
        assert!(
            begin.elapsed() <= 2 * budget.max_time,
            "{:?}",
            begin.elapsed()
        );

        let reads = AtomicBool::new(true);
        let slow = async {
            tokio::time::sleep(2 * budget.max_time).await;
            Ok(7)
        };
        assert_eq!(in_time(budget, &reads, slow).await.unwrap(), 7);
    }

    // Property (`query::kept_answers_end`): an answer is given for less than 10 minutes, with the state that it was read
    // at and no other. An answer of now is given to those who ask while it is read, and to nobody after. A place whose read
    // failed is a new one for the next caller, and goes with the next question. Source of truth: docs/spec/api.md#kept.
    #[test]
    fn kept_answers_end() {
        const LAST: Duration = Duration::from_secs(600);
        let kept = Kept::new(LOOK);
        let now = Instant::now();
        let is_there =
            |question: &str, state, at| kept.answers.place(question, DAYS, state, at).initialized();
        filled(&kept, "a", now, 1);
        assert!(is_there("a", Some(1), now + LAST - Duration::from_nanos(1)));
        assert!(!is_there("a", Some(1), now + LAST));
        filled(&kept, "a", now, 1);
        assert!(!is_there("a", Some(2), now));

        let of_now = || kept.answers.place("relays", Rests::OnNow, None, now);
        let (first, second) = (of_now(), of_now());
        assert!(Arc::ptr_eq(&first, &second));
        drop(kept.answers.place("b", DAYS, Some(3), now));
        drop(kept.answers.place("c", DAYS, Some(3), now));
        assert_eq!(held(&kept), ["c", "relays"]);
        first.set(Arc::new(())).unwrap();
        assert!(second.initialized());
        assert!(!of_now().initialized());

        // one that rests on a tick stays beside those of the tables, and goes with the next tick alone
        let of_tick = |tick| {
            kept.answers
                .place("history", Rests::UntilTick, Some(tick), now)
        };
        filled(&kept, "a", now, 1);
        let place = of_tick(7);
        place.set(Arc::new(())).unwrap();
        kept.answers.keep("history", &place, Some(1));
        drop(kept.answers.place("b", DAYS, Some(1), now));
        assert!(of_tick(7).initialized() && is_there("a", Some(1), now));
        assert!(!of_tick(8).initialized() && is_there("a", Some(1), now));
    }

    // Property (`query::kept_windows`): the windows of the history are given again for less than a minute and with one
    // state of the record; two callers at one time make one read; one that fails or goes away is kept for nobody, and the
    // next caller reads; that they take too much is known too, so that nobody reads them twice. Source of truth:
    // docs/spec/api.md#count-windows.
    #[tokio::test]
    async fn kept_windows() {
        let kept = Kept::new(LOOK);
        let reads = AtomicUsize::new(0);
        let ask = |state, found: Result<Option<CoverageAt>, &'static str>| {
            kept.windows(state, |_| async {
                reads.fetch_add(1, Ordering::Relaxed);
                tokio::task::yield_now().await;
                found
            })
        };
        let empty = || Ok(Some(CoverageAt::default()));
        let (one, other) = tokio::join!(ask(1, empty()), ask(1, Err("a second read")));
        assert!(Arc::ptr_eq(
            &one.unwrap().unwrap(),
            &other.unwrap().unwrap()
        ));
        assert!(ask(1, Err("again")).await.unwrap().is_some());
        assert_eq!(reads.load(Ordering::Relaxed), 1);

        // the first one fails and the second one, which waits for it, reads
        let (one, other) = tokio::join!(ask(2, Err("failed")), ask(2, empty()));
        assert_eq!((one.err(), other.is_ok()), (Some("failed"), true));
        assert_eq!(reads.load(Ordering::Relaxed), 3);
        // one that goes away in the middle of its read
        assert!(ask(3, empty()).now_or_never().is_none());
        assert!(ask(3, Ok(None)).await.unwrap().is_none());
        assert!(ask(3, Err("again")).await.unwrap().is_none());
        assert_eq!(reads.load(Ordering::Relaxed), 5);

        let now = Instant::now();
        let is_there = |at| kept.windows.place("", DAYS, Some(3), at).initialized();
        assert!(is_there(now + Duration::from_secs(59)));
        assert!(!is_there(now + Duration::from_secs(60)));
    }
}
