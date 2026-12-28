//! The exact number of a filter (docs/spec/api.md#counts), and what stands beside it: two reads, which a caller with a
//! second slot runs side by side.

use bigbrotr_core::doc::{
    Cost, CountBasis, CountCoverage, CountDoc, CountFormat, Cut, Denominator, GroupBy, Missing,
    MissingWord, ProblemField, without_tags,
};
use bigbrotr_core::time::at_second;
use tokio::sync::oneshot;

use crate::complete::Beside;
use crate::cost::costed;
use crate::doors::Rest;
use crate::filter::invalid;
use crate::walk::Counted;
use crate::{
    Budget, EventSort, Filter, Path, Plan, Query, ReadError, first_plan, no_kind_left, walk,
};

/// The number of a count, with all of its document but how complete it is.
pub struct Number {
    doc: CountDoc,
    /// `None`: the caller gets no kind of the filter, so there is no number and nothing stands beside it.
    cited: Option<Cited>,
}

/// What the line to cite a number says, but how many relays it covers.
struct Cited {
    /// Of a number from a statistics table; any other rests on what stands beside it.
    cut: Option<Cut>,
    words: String,
    at: String,
    command: String,
}

impl Number {
    fn with(self, q: &Query, beside: Beside) -> CountDoc {
        let Number { mut doc, cited } = self;
        let Some(cited) = cited else {
            return doc;
        };
        let mut lacks = |field: &str, word| doc.missing.0.push((field.to_owned(), word));
        let coverage = match beside.behind.0 {
            Ok(coverage) => Some(coverage),
            Err(word) => {
                if let Some(word) = word {
                    lacks("coverage", word);
                }
                None
            }
        };
        let now = beside.ground.map(|ground| q.cut_of(ground, doc.as_of_ms));
        let Cited {
            cut,
            words,
            at,
            command,
        } = cited;
        let Some(cut) = cut.or(now) else {
            lacks("cite", MissingWord::OverBudget);
            return doc;
        };
        let covered = |c: CountCoverage| Denominator::Covered {
            covered: c.relays_covered,
            collected: c.relays_collected,
            month: None,
        };
        let denominator = coverage.map_or(Denominator::None, covered);
        doc.coverage = coverage;
        doc.cite = Some(cut.cite_count(&words, &at, denominator, &command));
        doc
    }
}

impl Query {
    /// The exact count of the distinct events of `f`, and of each group of `by` (docs/spec/api.md#counts); refused with
    /// `422 query-too-broad` when it cannot be exact inside `budget`. A count has no order: `sort` and `limit` say
    /// nothing here, and the bounds of a walk by arrival are refused.
    pub async fn count(
        &self,
        f: &Filter,
        by: Option<GroupBy>,
        budget: Budget,
    ) -> Result<CountDoc, ReadError> {
        let (number, beside) = self.count_parts(f, by, budget);
        self.counted(budget, async { (number.await, beside.await) })
            .await
    }

    /// The document of a count, from `parts`: the two reads of `count_parts`, in turn or side by side.
    pub async fn counted(
        &self,
        budget: Budget,
        parts: impl Future<Output = (Result<Number, ReadError>, Result<Beside, ReadError>)>,
    ) -> Result<CountDoc, ReadError> {
        costed(self, budget, async {
            let (number, beside) = parts.await;
            Ok(number?.with(self, beside?))
        })
        .await
    }

    /// The two reads of a count, each for a slot of its own (`in_a_slot`), or the first before the second in one: the
    /// number, and what it rests on and how complete it is. They share the time of the request. A number that is refused ends the second one.
    /// In turn the second has the time that the number leaves, so no number is refused for what stands beside it.
    pub fn count_parts<'q>(
        &'q self,
        f: &'q Filter,
        by: Option<GroupBy>,
        budget: Budget,
    ) -> (
        impl Future<Output = Result<Number, ReadError>> + 'q,
        impl Future<Output = Result<Beside, ReadError>> + 'q,
    ) {
        let rest = Rest::of(budget);
        let (alone, is_alone) = oneshot::channel();
        // on the heap: a caller holds both reads
        let number = Box::pin(async move {
            let number = self.number(f, by, None, rest).await;
            if !matches!(&number, Ok(number) if number.cited.is_some()) {
                let _ = alone.send(());
            }
            number
        });
        let beside = Box::pin(async move {
            tokio::select! {
                biased;
                Ok(()) = is_alone => Ok(Beside::NOTHING),
                beside = self.beside(f, rest) => beside,
            }
        });
        (number, beside)
    }

    /// The number of `count` by one of `plan::paths`, or by the cheapest: it is the same on each.
    pub async fn number_by(
        &self,
        f: &Filter,
        by: Option<GroupBy>,
        path: Option<Path>,
        budget: Budget,
    ) -> Result<CountDoc, ReadError> {
        let number = self.number(f, by, path, Rest::of(budget)).await?;
        Ok(number.doc)
    }

    /// The number of all events: the one that `status` shows, less those of the restricted kinds for a reader who does not
    /// get them (`open_alone`). `None` where that number is not the one of the record: the writers have counted nothing
    /// yet, or a prune has removed events, which they still count.
    pub(crate) async fn stored(
        &self,
        open_alone: bool,
        rest: Rest,
    ) -> Result<Option<u64>, ReadError> {
        let Some(all) = self.coordination.lock().await.stored().await? else {
            return Ok(None);
        };
        if self.has_pruned(rest.left().max_time).await? {
            return Ok(None);
        }
        if !open_alone {
            return Ok(Some(all));
        }
        // the engine hides their rows from a reader without a token, who gets no number of them
        let reads = walk::Reads::new(self.whole(), Plan::EventsKey, rest.left(), None);
        match reads.restricted().await {
            Ok(n) => Ok(Some(all.saturating_sub(n))),
            Err(ReadError::QueryTooBroad { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn number(
        &self,
        f: &Filter,
        by: Option<GroupBy>,
        path: Option<Path>,
        rest: Rest,
    ) -> Result<Number, ReadError> {
        if f.with_relays {
            let reason = "a count has no items".to_owned();
            return Err(invalid(vec![ProblemField::new("with", reason)]));
        }
        let f = &Filter {
            sort: EventSort::CreatedAt,
            ..f.clone()
        };
        let (fixed, _, _) = self.admit(f, None)?;
        let question = self.question(f).await?;
        let plan = first_plan(fixed, f);
        let mut doc = CountDoc {
            format: CountFormat::V1,
            count: None,
            basis: CountBasis::DistinctIds,
            by,
            items: None,
            coverage: None,
            complete_to: None,
            cut: None,
            cite: None,
            skipped_kinds: self.skipped(f),
            untagged_kinds: Vec::new(),
            restricted_kinds: self.left_out(&f.kinds),
            missing: Missing::default(),
            plan: plan.as_str().to_owned(),
            cost: Cost::default(),
            as_of_ms: self.as_of().await?,
            links: f.link_of_count(by),
        };
        if let Some(word) = no_kind_left(f, &doc.skipped_kinds, &doc.restricted_kinds) {
            doc.missing = Missing(vec![("count".to_owned(), word)]);
            return Ok(Number { doc, cited: None });
        }
        doc.untagged_kinds = self.untagged(f, rest).await?;
        let is_of_all = f.is_of_all() && by.is_none() && path.is_none();
        // the number and all that is said of it are of the kinds that this caller gets
        let f = &self.open_part(f);
        let reads = walk::Reads::new(self, plan, rest.budget, question);
        let stored = match is_of_all {
            true => self.stored(f.without_restricted, rest).await?,
            false => None,
        };
        let counted = match stored {
            Some(n) => Counted::stored(n),
            None => reads.count(f, by, path).await?,
        };
        if counted.count == 0 && doc.is_at_least() {
            doc.missing = Missing(vec![("count".to_owned(), MissingWord::NotMeasured)]);
            return Ok(Number { doc, cited: None });
        }
        doc.count = Some(counted.count);
        doc.basis = counted.basis;
        doc.items = counted.items;
        doc.plan = counted.plan.as_str().to_owned();
        let (at, cut) = match &counted.cut {
            Some((day, cut)) => (format!("insert day {day}"), Some(cut.clone())),
            // no epoch is acknowledged
            None if doc.as_of_ms == 0 => ("the start of this record".to_owned(), None),
            None => (at_second(doc.as_of_ms), None),
        };
        let words = match without_tags(&doc.untagged_kinds) {
            Some(why) => format!("{} (at least: {why})", f.words()),
            None => f.words(),
        };
        let cited = Cited {
            cut,
            words,
            at,
            command: f.command(by),
        };
        (doc.complete_to, doc.cut) = counted.cut.unzip();
        Ok(Number {
            doc,
            cited: Some(cited),
        })
    }
}
