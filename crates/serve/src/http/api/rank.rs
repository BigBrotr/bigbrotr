//! The ranking (docs/spec/api.md#res-rank): the keys of the newest converged run, or an estimate from one key.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use bigbrotr_core::doc::{Named, RankDoc, RankEstimateDoc};
use bigbrotr_query::filter::MAX_LIMIT;
use bigbrotr_query::stats::insert_day;
use bigbrotr_query::{MOST_ESTIMATED, RankAsk};
use utoipa::IntoResponses;
use utoipa::openapi::RefOr;
use utoipa::openapi::response::Response as Described;

use super::authors;
use super::given::{AsOf, Ranked};
use crate::http::params::{self, Params};
use crate::http::{App, Caller, Document, Problem, Routes, openapi};

pub(super) fn routes(routes: Routes) -> Routes {
    routes.public(__path_rank, rank)
}

/// The least scaled rank of a request.
pub(crate) fn least(text: &str) -> Result<u8, String> {
    let rank = params::number(text).ok().filter(|rank| *rank <= 100);
    rank.ok_or_else(|| "not a number from 0 to 100".to_owned())
}

/// The document that the parameters choose.
enum Ranking {
    Run(Box<RankDoc>),
    Estimate(RankEstimateDoc),
}

impl IntoResponse for Ranking {
    fn into_response(self) -> Response {
        match self {
            Ranking::Run(doc) => Document(doc).into_response(),
            Ranking::Estimate(doc) => Document(doc).into_response(),
        }
    }
}

impl IntoResponses for Ranking {
    fn responses() -> BTreeMap<String, RefOr<Described>> {
        let formats = [RankDoc::format(), RankEstimateDoc::format()];
        BTreeMap::from([("200".to_owned(), openapi::either(formats).into())])
    }
}

/// The keys of the newest ranking run by position, with the run; or, with `from`, the ranking from that key
#[utoipa::path(get, path = "/v1/rank", params(Ranked, AsOf))]
async fn rank(
    State(app): State<Arc<App>>,
    caller: Caller,
    mut p: Params,
) -> Result<Ranking, Problem> {
    p.apart("from", &["pubkey", "min_rank", "cursor"]);
    let most = if p.has("from") {
        MOST_ESTIMATED
    } else {
        MAX_LIMIT
    };
    let from = p.one("from", authors::key);
    let ask = RankAsk {
        pubkey: p.one("pubkey", authors::key),
        min_rank: p.one("min_rank", least),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page_of(1, most);
    p.done()?;
    let (core, budget) = (caller.query(), caller.budget());
    match from {
        // The core refuses an `as_of`, beside a key too: no graph of an earlier day is kept.
        Some(from) if ask.as_of.is_none() => {
            let doc = app.rank_from.estimate(core, from, page.limit, budget);
            Ok(Ranking::Estimate(doc.await?))
        }
        _ => {
            let doc = core.rank(&ask, page.limit, page.after(), budget);
            Ok(Ranking::Run(Box::new(doc.await?)))
        }
    }
}
