//! The statistics questions (docs/spec/api.md#res-stats). A parameter that a question does not take is refused.

use bigbrotr_core::doc::{
    AuthorVolumeDoc, AuthorsDoc, CitedDoc, CountBy, DeletionsDoc, OverlapDoc, ReplicationDoc,
    StatsDelayDoc, StatsEventsDoc, StatsIndexDoc, StatsRelayDoc, StatsSummaryDoc,
};
use bigbrotr_query::stats::{
    self, AuthorVolumeAsk, AuthorsAsk, CitedAsk, DelayAsk, DeletionsAsk, EventsAsk, GroupsAsk,
    OverlapAsk, Paging, Range, RelayAsk, ReplicationAsk, SummaryAsk, When, insert_day,
};

use super::Answer;
use super::given::{
    AsOf, CitedBy, CountedBy, Days, Grouped, Headlines, Kinds, OfKinds, OneRelay, Overlap, Paged,
};
use crate::http::params::{self, Page, Params};
use crate::http::{Caller, Document, Relay, Routes};

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .public(__path_index, index)
        .public(__path_summary, summary)
        .public(__path_events, events)
        .public(__path_replication, replication)
        .public(__path_authors, authors)
        .public(__path_author_volume, author_volume)
        .public(__path_delay, delay)
        .public(__path_cited, cited)
        .public(__path_deletions, deletions)
        .public(__path_overlap, overlap)
        .public(__path_relay, relay)
}

/// Every question with its meaning, its parameters and its number now
#[utoipa::path(get, path = "/v1/stats")]
async fn index(caller: Caller, p: Params) -> Answer<StatsIndexDoc> {
    p.done()?;
    let doc = stats::index(caller.query(), caller.budget()).await?;
    Ok(Document(doc))
}

/// The headline numbers over time, each as shown first and as shown last
#[utoipa::path(get, path = "/v1/stats/summary", params(Headlines, Days, AsOf, Paged))]
async fn summary(caller: Caller, mut p: Params) -> Answer<StatsSummaryDoc> {
    let ask = SummaryAsk {
        names: p.list("name", params::word),
        range: range(&mut p),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page();
    p.done()?;
    let doc = stats::summary(caller.query(), &ask, paging(&page), caller.budget());
    Ok(Document(doc.await?))
}

/// Events per closed day or month, by kind, NIP or family, or all together; `/v1/events/count` counts any filter now
#[utoipa::path(
    get,
    path = "/v1/stats/events",
    params(Days, OfKinds, Grouped, AsOf, Paged)
)]
async fn events(caller: Caller, mut p: Params) -> Answer<StatsEventsDoc> {
    let ask = EventsAsk {
        range: range(&mut p),
        groups: groups(&mut p),
        sort: p.one("sort", params::word).unwrap_or_default(),
        period: p.one("period", params::word),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page();
    p.done()?;
    let doc = stats::events(caller.query(), &ask, paging(&page), caller.budget());
    Ok(Document(doc.await?))
}

/// On how many relays the events of a month were seen
#[utoipa::path(
    get,
    path = "/v1/stats/replication",
    params(Days, Kinds, CountedBy, AsOf, Paged)
)]
async fn replication(caller: Caller, mut p: Params) -> Answer<ReplicationDoc> {
    let ask = ReplicationAsk {
        range: range(&mut p),
        kinds: p.list("kinds", params::number),
        count_by: p
            .one("count_by", params::word)
            .unwrap_or(CountBy::SeenAtAnyTime),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page();
    p.done()?;
    let doc = stats::replication(caller.query(), &ask, paging(&page), caller.budget());
    Ok(Document(doc.await?))
}

/// Active authors per day, week or month
#[utoipa::path(get, path = "/v1/stats/authors", params(Days, Grouped, AsOf, Paged))]
async fn authors(caller: Caller, mut p: Params) -> Answer<AuthorsDoc> {
    let ask = AuthorsAsk {
        range: range(&mut p),
        period: p.one("period", params::word),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page();
    p.done()?;
    let doc = stats::authors(caller.query(), &ask, paging(&page), caller.budget());
    Ok(Document(doc.await?))
}

/// How many authors signed an event of a kind, a NIP or a family in a month, and the share of the most active ones
#[utoipa::path(
    get,
    path = "/v1/stats/author-volume",
    params(Days, OfKinds, AsOf, Paged)
)]
async fn author_volume(caller: Caller, mut p: Params) -> Answer<AuthorVolumeDoc> {
    let ask = AuthorVolumeAsk {
        range: range(&mut p),
        groups: groups(&mut p),
        sort: p.one("sort", params::word).unwrap_or_default(),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page();
    p.done()?;
    let doc = stats::author_volume(caller.query(), &ask, paging(&page), caller.budget());
    Ok(Document(doc.await?))
}

/// The events that the most different authors referred to on one insert day
#[utoipa::path(get, path = "/v1/stats/cited", params(CitedBy, AsOf, Paged))]
async fn cited(caller: Caller, mut p: Params) -> Answer<CitedDoc> {
    let ask = CitedAsk {
        reference: p.one("reference", params::word).unwrap_or_default(),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page();
    p.done()?;
    let doc = stats::cited(caller.query(), &ask, paging(&page), caller.budget());
    Ok(Document(doc.await?))
}

/// How long after `created_at` an event first arrives, by month and kind
#[utoipa::path(get, path = "/v1/stats/delay", params(Days, Kinds, AsOf, Paged))]
async fn delay(caller: Caller, mut p: Params) -> Answer<StatsDelayDoc> {
    let ask = DelayAsk {
        range: range(&mut p),
        kinds: p.list("kinds", params::number),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page();
    p.done()?;
    let doc = stats::delay(caller.query(), &ask, paging(&page), caller.budget());
    Ok(Document(doc.await?))
}

/// Deletion and vanish requests per month, and the stored events that they mark
#[utoipa::path(get, path = "/v1/stats/deletions", params(Days, AsOf, Paged))]
async fn deletions(caller: Caller, mut p: Params) -> Answer<DeletionsDoc> {
    let ask = DeletionsAsk {
        range: range(&mut p),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page();
    p.done()?;
    let doc = stats::deletions(caller.query(), &ask, paging(&page), caller.budget());
    Ok(Document(doc.await?))
}

/// Which relays hold the same events
#[utoipa::path(get, path = "/v1/stats/overlap", params(Overlap, Days, AsOf, Paged))]
async fn overlap(caller: Caller, mut p: Params) -> Answer<OverlapDoc> {
    let start = OverlapAsk::default();
    let relay = p.one("relay", params::relay);
    let (a, b) = (
        p.one("relay_a", params::relay),
        p.one("relay_b", params::relay),
    );
    for (one, other, missing) in [(&a, &b, "relay_b"), (&b, &a, "relay_a")] {
        if one.is_some() && other.is_none() {
            p.refuse(missing, "a pair needs relay_a and relay_b");
        }
    }
    let ask = OverlapAsk {
        range: range(&mut p),
        relay,
        pair: a.zip(b),
        group_containment: p
            .one("group_containment", share)
            .unwrap_or(start.group_containment),
        group_min_shared: p
            .one("group_min_shared", params::number)
            .unwrap_or(start.group_min_shared),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page();
    p.done()?;
    let doc = stats::overlap(caller.query(), &ask, paging(&page), caller.budget());
    Ok(Document(doc.await?))
}

/// The statistics of one relay
#[utoipa::path(get, path = "/v1/stats/relays/{relay}", params(OneRelay, Days, AsOf))]
async fn relay(caller: Caller, Relay(url): Relay, mut p: Params) -> Answer<StatsRelayDoc> {
    let ask = RelayAsk {
        url,
        range: range(&mut p),
        as_of: p.one("as_of", insert_day),
    };
    p.done()?;
    let doc = stats::relay(caller.query(), &ask, caller.budget()).await?;
    Ok(Document(doc))
}

fn range(p: &mut Params) -> Range {
    let (since, until) = p.range(|text, _| When::parse(text));
    Range { since, until }
}

fn groups(p: &mut Params) -> GroupsAsk {
    GroupsAsk {
        by: p.one("by", params::word).unwrap_or_default(),
        kinds: p.list("kinds", params::number),
        families: p.list("family", params::word),
    }
}

fn paging(page: &Page) -> Paging<'_> {
    Paging {
        limit: page.limit,
        after: page.after(),
    }
}

/// A share: 0 to 1, never NaN.
fn share(text: &str) -> Result<f64, String> {
    let share = text.parse().ok().filter(|s| (0.0..=1.0).contains(s));
    share.ok_or_else(|| "not a share from 0 to 1".to_owned())
}
