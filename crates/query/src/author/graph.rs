//! The place of an author in the follow graph (docs/spec/api.md#res-author): its rank with the run that it comes from,
//! the measured counts at the cut of that run, and the followers gained and lost. The counts stand without a rank.

use bigbrotr_core::doc::{
    AuthorCounts, AuthorDoc, AuthorRank, AuthorRankRun, FollowsChange, MissingWord, RankState,
    RankSurface,
};
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::migrations::view;
use bigbrotr_store::periods::{Of, Periods};
use clickhouse::Row;
use serde::Deserialize;

use super::{Author, FOLLOWS};
use crate::ReadError;
use crate::error::date;
use crate::rank::Run;

/// The kinds that the counts read, beside `FOLLOWS`.
const NOTE: u16 = 1;
const REACTION: u16 = 7;
const REPORT: u16 = 1984;
const MUTES: u16 = 10_000;

/// The days of `follows_change` (start value).
const CHANGE_DAYS: u16 = 30;
/// `first_ca` of a key with no event, and the end of a span that is open.
const NONE: u64 = u64::MAX;

/// What `rank` and `author_counts` say of the key at one cut.
#[derive(Clone, Copy, Debug, Row, Deserialize)]
struct Counted {
    followers: u64,
    first_ca: u64,
    posts: u64,
    replies: u64,
    reactions_recd: u64,
    reports_recd: u64,
    reports_sent: u64,
}

/// The row of the key in `rank`.
#[derive(Clone, Copy, Debug, Row, Deserialize)]
struct Ranked {
    rank: u8,
    score: f64,
    position: u32,
    followers: u32,
    first_ca: u64,
    posts: u64,
    replies: u64,
    reactions_recd: u64,
    reports_recd: u64,
    reports_sent: u64,
}

impl From<Ranked> for Counted {
    fn from(key: Ranked) -> Counted {
        Counted {
            followers: key.followers.into(),
            first_ca: key.first_ca,
            posts: key.posts,
            replies: key.replies,
            reactions_recd: key.reactions_recd,
            reports_recd: key.reports_recd,
            reports_sent: key.reports_sent,
        }
    }
}

/// The parts of a document that the graph gives, each with the word of what is not known.
pub(super) struct Place {
    rank: Result<AuthorRank, RankState>,
    counts: Option<AuthorCounts>,
    follows_change: Option<FollowsChange>,
    missing: Vec<(&'static str, MissingWord)>,
}

impl Place {
    pub(super) fn into_document(self, doc: &mut AuthorDoc) {
        (doc.rank, doc.rank_state) = match self.rank {
            Ok(rank) => (Some(rank), None),
            Err(state) => (None, Some(state)),
        };
        doc.counts = self.counts;
        doc.follows_change = self.follows_change;
        let missing = self.missing.into_iter();
        doc.missing
            .0
            .extend(missing.map(|(field, word)| (field.to_owned(), word)));
    }
}

impl Author<'_> {
    /// The place of the key of `doc`, whose last closed insert day is `day`: the cut of the counts when there is no run. A
    /// one-time key has none: it is in no author statistic.
    pub(super) async fn place(
        &self,
        day: Option<u16>,
        doc: &AuthorDoc,
        failed: impl Fn(LookupError) -> ReadError,
    ) -> Result<Place, ReadError> {
        let runs = if self.q.ranks {
            let runs = self.rest.within(self.q.kept_runs(self.rest)).await;
            runs.map_err(&failed)?
        } else {
            Vec::new()
        };
        let run = runs.first();
        let ranked = match run {
            Some(run) => self.ranked(run).await.map_err(&failed)?,
            None => None,
        };
        let state = match (run, &ranked) {
            (Some(_), _) => RankState::NotInTheGraph,
            (None, _) if !self.q.ranks => RankState::NoSeeds,
            (None, _) => match self.q.unranked(self.rest).await? {
                RankSurface::OverTheMemoryBound => RankState::OverTheMemoryBound,
                RankSurface::ComputedAnew => RankState::ComputedAnew,
                RankSurface::Failed => RankState::Failed,
                _ => RankState::NoConvergedRun,
            },
        };
        let periods = self.rest.within(self.q.periods(self.rest)).await;
        let periods = &periods.map_err(&failed)?;
        let counts = match run.map(|run| run.as_of).or(day) {
            _ if doc.one_time_key => Err(MissingWord::NotMeasured),
            Some(cut) => {
                let of_run = ranked.as_ref().map(|(_, counted)| *counted);
                let from = of_run.zip(run.map(|run| run.started_ms));
                let counts = self.counts(cut, run.is_some(), from, doc.events.is_some(), periods);
                self.fitting(counts).await.map_err(&failed)?
            }
            None => Err(MissingWord::NotYet),
        };
        let follows_change = match day {
            _ if doc.one_time_key => Err(MissingWord::NotMeasured),
            Some(day) => {
                let change = self.follows_change(day, periods);
                let change = self.fitting(change).await.map_err(&failed)?;
                change.flatten()
            }
            None => Err(MissingWord::NotYet),
        };
        let mut missing = Vec::new();
        let counts = match counts {
            Ok((counts, words)) => {
                missing.extend(words);
                Some(counts)
            }
            Err(word) => {
                missing.push(("counts", word));
                None
            }
        };
        let follows_change = follows_change.map_err(|word| missing.push(("follows_change", word)));
        Ok(Place {
            rank: ranked.map(|(rank, _)| rank).ok_or(state),
            counts,
            follows_change: follows_change.ok(),
            missing,
        })
    }

    /// A part of the document, or its word when its read passes the budget of the request: a part that grows with the
    /// followers of the key takes no other part with it.
    async fn fitting<T>(
        &self,
        read: impl Future<Output = Result<T, LookupError>>,
    ) -> Result<Result<T, MissingWord>, LookupError> {
        match self.rest.within(read).await {
            Ok(part) => Ok(Ok(part)),
            Err(e) if e.limit().is_some() => Ok(Err(MissingWord::OverBudget)),
            Err(e) => Err(e),
        }
    }

    /// The key in `run`, with the counts that the run took at its cut; none: it is not in the graph.
    async fn ranked(&self, run: &Run) -> Result<Option<(AuthorRank, Counted)>, LookupError> {
        let sql = format!(
            "SELECT rank, score, position, followers, first_ca, posts, replies, reactions_recd, reports_recd, \
                    reports_sent FROM bigbrotr.rank WHERE run = {} AND pubkey = {}",
            run.run, self.key
        );
        let found: Vec<Ranked> = self.q.read(&sql, "rank of the author", self.rest).await?;
        Ok(found.into_iter().next().map(|key| {
            let rank = AuthorRank {
                rank: key.rank,
                score: key.score,
                position: key.position,
                run: AuthorRankRun::from(run),
            };
            (rank, key.into())
        }))
    }

    /// How many authors name the key in their list of `kind` at the end of the insert day `cut`, as SQL: the rule of the
    /// view `named_at`, which reads the lists of every author, for the authors who ever named the key.
    fn naming(&self, kind: u16, cut: u16) -> String {
        format!(
            "WITH f AS (SELECT author, t_from, t_to, list FROM bigbrotr.list_span FINAL \
                        WHERE kind = {kind} AND target = {key}) \
             SELECT count() FROM f \
             INNER JOIN (SELECT author, list, t_from, t_to, known FROM {lists} \
                         WHERE author IN (SELECT author FROM f)) AS w ON w.author = f.author \
             WHERE w.known = 1 \
               AND if(w.t_to > w.t_from, f.t_from <= w.t_from AND w.t_from < f.t_to, f.list = w.list)",
            key = self.key,
            lists = view(
                "lists_at",
                &[("kind", &kind.to_string()), ("cut", &cut.to_string())]
            )
        )
    }

    /// The counts at the end of the insert day `cut`, and the word of each that is not known. `ranked` has them for a
    /// key of the graph, with the start of the run that read them; a key that the run left out can have followers when it
    /// was a one-time key at the cut. With `has_events` false every event of the key came after the last closed day, so
    /// none of its own is counted yet.
    async fn counts(
        &self,
        cut: u16,
        is_of_a_run: bool,
        ranked: Option<(Counted, i64)>,
        has_events: bool,
        periods: &Periods,
    ) -> Result<(AuthorCounts, Vec<(&'static str, MissingWord)>), LookupError> {
        let key = &self.key;
        let counted = match ranked {
            Some((counted, _)) => counted,
            None => {
                let followers = if is_of_a_run {
                    format!("assumeNotNull(({}))", self.naming(FOLLOWS, cut))
                } else {
                    // The current lists: the open rows of the key, and no list of another author.
                    format!(
                        "assumeNotNull((SELECT count() FROM bigbrotr.list_span FINAL \
                                        WHERE kind = {FOLLOWS} AND target = {key} AND t_to = {NONE}))"
                    )
                };
                let sql = format!(
                    "SELECT toUInt64({followers}) AS followers, if(count() = 0, {NONE}, min(t.first_ca)) AS first_ca, \
                            sum(t.posts) AS posts, sum(t.replies) AS replies, sum(t.reactions_recd) AS reactions_recd, \
                            sum(t.reports_recd) AS reports_recd, sum(t.reports_sent) AS reports_sent \
                     FROM bigbrotr.author_counts AS t FINAL WHERE t.pubkey = {key} AND t.ins <= {cut}"
                );
                let rows: Vec<Counted> =
                    self.q.read(&sql, "counts of the author", self.rest).await?;
                rows.into_iter().next().ok_or(LookupError::Row {
                    view: "author_counts",
                    detail: "no row of an aggregate".to_owned(),
                })?
            }
        };
        // At the cut, as every other count: the lists of today can be of a later day than the run.
        let sql = self.naming(MUTES, cut);
        let muted: Vec<u64> = self.q.read(&sql, "mutes of the author", self.rest).await?;
        let muted_by = muted.first().copied().unwrap_or(0);

        let mut words = Vec::new();
        // One list or event with no tags can name the key, so a count over them would be too low.
        let counts = |table| match ranked {
            Some((_, at)) => Of::TableAt(table, at),
            None => Of::Table(table),
        };
        let (lists, events) = (counts("list_span"), counts("author_counts"));
        let mut known = |field, kind, of, n| {
            let is_known = periods.known(&self.q.kinds, kind, of);
            is_known.map_err(|word| words.push((field, word))).ok()?;
            Some(n)
        };
        let mut counts = AuthorCounts {
            as_of: date(cut.into()),
            followers: known("counts.followers", FOLLOWS, lists, counted.followers),
            muted_by: known("counts.muted_by", MUTES, Of::Table("list_span"), muted_by),
            reports_recd: known("counts.reports_recd", REPORT, events, counted.reports_recd),
            reports_sent: known("counts.reports_sent", REPORT, events, counted.reports_sent),
            notes: known(
                "counts.notes",
                NOTE,
                events,
                counted.posts + counted.replies,
            ),
            replies: known("counts.replies", NOTE, events, counted.replies),
            reactions_recd: known(
                "counts.reactions_recd",
                REACTION,
                events,
                counted.reactions_recd,
            ),
            first_created_at: Some(counted.first_ca).filter(|first| *first != NONE),
        };
        if !has_events {
            for (field, own) in [
                ("counts.reports_sent", &mut counts.reports_sent),
                ("counts.notes", &mut counts.notes),
                ("counts.replies", &mut counts.replies),
            ] {
                words.extend(own.take().map(|_| (field, MissingWord::NotYet)));
            }
        }
        Ok((counts, words))
    }

    /// The followers gained and lost in the days up to the insert day `day` (docs/spec/statistics.md#list-span): a
    /// follower is gained when a list names the key and the list before it did not, never by a first list, and lost when
    /// the next list names it no more. A list stored without its tags says neither.
    async fn follows_change(
        &self,
        day: u16,
        periods: &Periods,
    ) -> Result<Result<FollowsChange, MissingWord>, LookupError> {
        if let Err(word) = periods.known(&self.q.kinds, FOLLOWS, Of::Table("list_span")) {
            return Ok(Err(word));
        }
        let since = day.saturating_sub(CHANGE_DAYS);
        let end = |day: u16| (u64::from(day) + 1) * 86_400;
        let (t0, t1) = (end(since), end(day));
        // The authors with a change in the window alone: their lists are found by the key of the table.
        let sql = format!(
            "WITH s AS (SELECT author, t_from, t_to FROM bigbrotr.list_span FINAL \
                        WHERE kind = {FOLLOWS} AND target = {key} AND t_from < t_to \
                          AND (t_from >= {t0} AND t_from < {t1} OR t_to >= {t0} AND t_to < {t1})), \
                  v AS (SELECT author, t_from, t_to FROM bigbrotr.list_span FINAL \
                        WHERE kind = {FOLLOWS} AND target = toFixedString('', 32) AND t_from < t_to AND tags_known = 1 \
                          AND author IN (SELECT author FROM s)) \
             SELECT assumeNotNull((SELECT count() FROM s WHERE t_from >= {t0} AND t_from < {t1} \
                                     AND (author, t_from) IN (SELECT author, t_to FROM v))), \
                    assumeNotNull((SELECT count() FROM s WHERE t_to >= {t0} AND t_to < {t1} \
                                     AND (author, t_to) IN (SELECT author, t_from FROM v)))",
            key = self.key
        );
        let rows: Vec<(u64, u64)> = self
            .q
            .read(&sql, "followers gained and lost", self.rest)
            .await?;
        let (gained, lost) = rows.first().copied().unwrap_or_default();
        Ok(Ok(FollowsChange {
            since: date(since.into()),
            gained,
            lost,
        }))
    }
}
