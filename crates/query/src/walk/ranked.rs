//! The page of a search (docs/spec/api.md#search): the candidates are counted from the text index, then all of them are
//! ranked in one statement, which gives the keys of the page; the bodies follow by their keys. A row that a merge has not
//! replaced yet is in the count and in no ranking.

use std::collections::{BTreeMap, HashMap, HashSet};

use bigbrotr_core::doc::Match;
use serde::Deserialize;

use super::{Body, FINAL, Item, Loc, Member, Read, Reads, exact, fix, join, prefix};
use crate::cursor::Key;
use crate::filter::Filter;
use crate::search::analyzer::v1;
use crate::{ReadError, TooBroad};

/// The engine counts from the index alone only with no cached condition, so with no row that the budget holds.
const COUNT: &str = "SETTINGS use_skip_indexes = 1, use_query_condition_cache = 0";
/// Without the index a search is wrong (docs/spec/api.md#search); the exact mode reads the row that replaced a candidate.
const RANK: &str =
    "use_skip_indexes = 1, use_skip_indexes_if_final = 1, use_skip_indexes_if_final_exact_mode = 1";

/// The places of the ranking: the event is the query and no more, holds it as one phrase, or holds its terms apart.
const WHOLE: u8 = 0;
const PHRASE: u8 = 1;
const OTHER: u8 = 2;

/// The condition of a candidate that the text index answers.
const HOLDS: &str = "hasAllTokens(e.content, {tokens:Array(String)})";

/// A ranked event: its place, its `created_at` with each bit turned so that the newest is first, its id, its kind and its
/// author; id and author in lower-case hex.
type Ranked = (u8, u64, String, u16, String);

/// The answer of [`rank`].
#[derive(Clone, Debug, Default, clickhouse::Row, Deserialize)]
struct Ranking {
    matching: u64,
    top: Vec<Ranked>,
}

impl Reads<'_> {
    /// The page of the search of `f` after `page`, the best first.
    pub(crate) async fn by_rank(
        mut self,
        f: &Filter,
        page: Option<Key>,
    ) -> Result<Read, ReadError> {
        let limit = usize::from(f.limit);
        self.keep_for_marks();
        // one row more than the page shows whether a next page is there
        let Ranking {
            matching,
            top: mut rows,
        } = self.ranked(f, page, limit + 1).await?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        let next = match rows.last() {
            Some((place, at, id, ..)) if more => Some(Key {
                place: *place,
                at: !at,
                id: super::event_id(id)?,
            }),
            _ => None,
        };
        let locs: Vec<Loc> = rows
            .iter()
            .map(|(_, at, id, kind, pubkey)| Loc {
                kind: *kind,
                created_at: !at,
                pk: prefix(pubkey),
                idp: id.clone(),
            })
            .collect();
        let ids: Vec<String> = rows.iter().map(|r| r.2.clone()).collect();
        let bodies = self.bodies(f, None, &locs, &Member::Ids(&ids)).await?;
        let mut bodies: HashMap<String, Body> = bodies
            .into_iter()
            .map(|b: Body| (b.id.clone(), b))
            .collect();
        // an event that maintain lowered or removed since the ranking has no body here
        let rows: Vec<(u8, Body)> = rows
            .iter()
            .filter_map(|r| Some((r.0, bodies.remove(&r.2)?)))
            .collect();
        let shown: HashSet<&str> = rows.iter().map(|(_, b)| b.id()).collect();
        let absent = self.absent(f, &shown).await?;
        let of: Vec<&Body> = rows.iter().map(|(_, b)| b).collect();
        let marks = self.marks(f, &of, limit).await?;
        let terms = self.question.as_ref().map_or(0, |q| q.tokens.len());
        let terms = u32::try_from(terms).unwrap_or(u32::MAX);
        let items = rows.into_iter().zip(marks).map(|((place, body), marks)| {
            let mut item = body.item(marks, None)?;
            item.matched = Some(Match {
                phrase: place <= PHRASE,
                terms,
            });
            Ok(item)
        });
        let items = items.collect::<Result<Vec<_>, ReadError>>()?;
        Ok(Read {
            not_found: self.not_found(absent, &items).await?,
            items,
            next,
            matching: Some(matching),
        })
    }

    /// The number of the events that the search of `f` matches.
    pub(super) async fn matching(&mut self, f: &Filter) -> Result<u64, ReadError> {
        Ok(self.ranked(f, None, 1).await?.matching)
    }

    /// How many events the search of `f` matches, and the best `n` of them after `page`.
    async fn ranked(
        &mut self,
        f: &Filter,
        page: Option<Key>,
        n: usize,
    ) -> Result<Ranking, ReadError> {
        if f.relay.is_some() {
            self.relay = self.relay_addresses(f).await?;
        }
        if !f.coordinates.is_empty() {
            self.current_versions(f).await?;
        }
        let fields = self.fields(f);
        self.within_cap(f, &fields).await?;
        let cond = match self.seen(f, &fields) {
            None => fields,
            Some(seen) => {
                self.estimate(&seen, f).await?;
                format!("{fields} AND (e.created_at, e.id) IN ({seen})")
            }
        };
        let sql = rank(&cond, page, n);
        self.estimate(&sql, f).await?;
        let ranking = self.fetch::<Ranking>(&sql, f).await?.pop();
        Ok(ranking.unwrap_or_default())
    }

    /// The conditions of `f` on a candidate, but for its relay.
    fn fields(&self, f: &Filter) -> String {
        let others = Filter {
            authors: Vec::new(),
            coordinates: Vec::new(),
            relay: None,
            search: None,
            written: BTreeMap::new(),
            limit: 0,
            ..f.clone()
        };
        let mut cond = HOLDS.to_owned();
        if others != Filter::default() {
            cond.push_str(&format!(" AND {}", exact(&others, None, self.plan)));
        }
        if !f.authors.is_empty() {
            // a set, which the key of `events` reads, and no literals: a statement can hold this condition twice
            cond.push_str(" AND e.pubkey IN (SELECT unhex(arrayJoin({authors:Array(String)})))");
        }
        if !f.coordinates.is_empty() {
            cond.push_str(" AND has({current:Array(String)}, lower(hex(e.id)))");
        }
        cond
    }

    /// The keys of the candidates that the relay of `f` gave.
    fn seen(&self, f: &Filter, fields: &str) -> Option<String> {
        f.relay.as_ref().map(|_| {
            format!(
                "SELECT created_at, id FROM bigbrotr.sightings WHERE relay IN ({}) AND (created_at, id) IN \
                 (SELECT e.created_at, e.id FROM bigbrotr.events AS e WHERE {fields})",
                join(&self.relay)
            )
        })
    }

    /// `422 query-too-broad` with more candidates than the caller may rank. The index counts those of the words with no
    /// read of a row; where they are too many, the other fields are counted too, when that read fits the budget.
    async fn within_cap(&mut self, f: &Filter, fields: &str) -> Result<(), ReadError> {
        let max = self.budget.max_candidates;
        let too_many = |candidates| TooBroad::Candidates { candidates, max };
        let words = format!("SELECT count() FROM bigbrotr.events AS e WHERE {HOLDS} {COUNT}");
        let of_words = self.fetch::<u64>(&words, f).await?.pop().unwrap_or(0);
        if of_words <= max {
            return Ok(());
        }
        if fields == HOLDS {
            return Err(self.too_broad(too_many(of_words), fix(f)));
        }
        let sql = format!("SELECT count() FROM bigbrotr.events AS e WHERE {fields} {COUNT}");
        let rows = self.estimated(&sql, f).await?;
        let Some(rows) = rows.filter(|r| self.has_room(*r)) else {
            return Err(self.too_broad(too_many(of_words), fix(f)));
        };
        self.spent += rows;
        let candidates = self.fetch::<u64>(&sql, f).await?.pop().unwrap_or(0);
        if candidates > max {
            return Err(self.too_broad(too_many(candidates), fix(f)));
        }
        Ok(())
    }

    /// The parameters of a statement of the search.
    pub(super) fn question_params(
        &self,
        mut query: clickhouse::query::Query,
        uses: impl Fn(&str) -> bool,
    ) -> clickhouse::query::Query {
        if let Some(q) = &self.question {
            for (name, list) in [
                ("tokens", &q.tokens),
                ("phrases", &q.phrases),
                ("runs", &q.runs),
            ] {
                if uses(name) {
                    query = query.param(name, list);
                }
            }
            if uses("whole") {
                query = query.param("whole", &q.whole);
            }
        }
        if let (Some(current), true) = (&self.current, uses("current")) {
            let ids: Vec<&String> = current.iter().map(|c| &c.body.idp).collect();
            query = query.param("current", ids);
        }
        query
    }
}

/// The statement that ranks every event with `cond`, checks its phrases, and gives how many are left and the best `n`
/// after `page`. `spaced` is as [`Question::whole`].
fn rank(cond: &str, page: Option<Key>, n: usize) -> String {
    let after = page.map_or_else(
        || "1".to_owned(),
        |k| {
            format!(
                "(place, turned, hexed) > ({}, bitNot(toUInt64({})), '{}')",
                k.place,
                k.at,
                hex::encode(k.id.0)
            )
        },
    );
    format!(
        "SELECT count() AS matching, groupArraySortedIf({n})((place, turned, hexed, kind, pubkey), {after}) AS top FROM \
         (SELECT concat(' ', arrayStringConcat(tokens({words}, 'splitByNonAlpha'), ' '), ' ') AS spaced, \
         {normal} AS normal, \
         multiIf(spaced = {{whole:String}}, {WHOLE}, position(spaced, {{whole:String}}) > 0, {PHRASE}, {OTHER}) \
         AS place, bitNot(e.created_at) AS turned, lower(hex(e.id)) AS hexed, e.kind AS kind, \
         lower(hex(e.pubkey)) AS pubkey FROM bigbrotr.events AS e FINAL WHERE {cond}) \
         WHERE arrayAll(p -> position(spaced, p) > 0, {{phrases:Array(String)}}) \
         AND arrayAll(r -> position(normal, r) > 0, {{runs:Array(String)}}) {FINAL}, {RANK}",
        words = *v1::SQL,
        normal = v1::NORMAL_SQL,
    )
}
