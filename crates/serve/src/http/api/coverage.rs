//! The coverage of the history (docs/spec/api.md#res-coverage).

use bigbrotr_core::doc::CoverageDoc;
use bigbrotr_core::time::{self, Axis, DayOrMonth, End, Time};
use bigbrotr_query::CoverageFilter;

use super::Answer;
use super::given::{CoverageOf, Days, Ended, Paged, SessionMethod};
use crate::http::params::{self, Params};
use crate::http::{Caller, Document, Routes};

pub(super) fn routes(routes: Routes) -> Routes {
    routes.public(__path_coverage, coverage)
}

/// How much of the past the collected relays gave, per relay and method or per month
#[utoipa::path(
    get,
    path = "/v1/coverage",
    params(CoverageOf, SessionMethod, Ended, Days, Paged)
)]
async fn coverage(caller: Caller, mut p: Params) -> Answer<CoverageDoc> {
    let by = p.one("by", params::word).unwrap_or_default();
    let filter = filter(&mut p);
    let page = p.page();
    p.done()?;
    let core = caller.query();
    let doc = core.coverage(by, &filter, page.limit, page.after(), caller.budget());
    Ok(Document(doc.await?))
}

/// The filter of the parameters.
pub(crate) fn filter(p: &mut Params) -> CoverageFilter {
    let (since, until) = p.range(second);
    CoverageFilter {
        relay: p.one("relay", params::relay),
        network: p.list("network", params::word),
        state: p.list("state", params::word),
        method: p.one("method", params::word),
        status: p.one("status", params::word),
        since,
        until,
    }
}

/// The first or the last second of a day or a month: this resource has no finer time.
fn second(text: &str, end: End) -> Result<u64, String> {
    DayOrMonth::parse(text)?;
    match time::parse(text, Axis::CreatedAt, end)? {
        Time::At(second) => Ok(second),
        Time::Back(_) => Err("not a day 2026-11-28 or a month 2026-11".to_owned()),
    }
}
