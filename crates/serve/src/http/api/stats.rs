//! The statistics questions (docs/spec/api.md#res-stats). A parameter that a question does not take is refused.

use bigbrotr_core::doc::{
    ArrivalSpreadDoc, AuthorVolumeDoc, AuthorsDoc, CitedDoc, CountBy, DeletionComplianceDoc,
    DeletionsDoc, NoHolderLeftDoc, OneGroupDoc, OverlapDoc, RelayCensusDoc, RelayReachDoc,
    ReplicationDoc, SelectiveAbsenceDoc, SpotChecksDoc, StatsDelayDoc, StatsEventsDoc,
    StatsIndexDoc, StatsRelayDoc, StatsSummaryDoc, ZapsDoc,
};
use bigbrotr_query::stats::{
    self, ArrivalSpreadAsk, AuthorVolumeAsk, AuthorsAsk, CitedAsk, DelayAsk, DeletionComplianceAsk,
    DeletionsAsk, EventsAsk, GroupsAsk, NoHolderLeftAsk, OneGroupAsk, OverlapAsk, Paging, Range,
    RelayAsk, RelayCensusAsk, RelayReachAsk, ReplicationAsk, SelectiveAbsenceAsk, Since,
    SpotChecksAsk, SummaryAsk, When, Zapped, ZapsAsk, insert_day,
};

use bigbrotr_core::time::End;

use super::given::{
    Against, Answered, AsOf, AskedPeriods, CensusDays, CitedBy, CountedBy, Fact, Grouped,
    Headlines, InCommon, Kinds, Measured, MostFirst, OfKinds, OfRelay, OneRelay, Overlap,
    PagedOrFile, Periods, StandingOut, ZappedOnes,
};
use super::{Answer, Listed};
use crate::http::params::{self, Page, Params};
use crate::http::{Caller, Document, List, Relay, Routes};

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
        .public(__path_arrival_spread, arrival_spread)
        .public(__path_spot_checks, spot_checks)
        .public(__path_deletion_compliance, deletion_compliance)
        .public(__path_no_holder_left, no_holder_left)
        .public(__path_selective_absence, selective_absence)
        .public(__path_relay_reach, relay_reach)
        .public(__path_relay_census, relay_census)
        .public(__path_one_group, one_group)
        .public(__path_zaps, zaps)
}

/// Every question with its meaning, its parameters and its number now
#[utoipa::path(get, path = "/v1/stats")]
async fn index(caller: Caller, p: Params) -> Answer<StatsIndexDoc> {
    p.done()?;
    let doc = stats::index(caller.query(), caller.budget()).await?;
    Ok(Document(doc))
}

/// The headline numbers over time, each as shown first and as shown last
#[utoipa::path(
    get,
    path = "/v1/stats/summary",
    params(Headlines, Periods, AsOf, PagedOrFile)
)]
async fn summary(caller: Caller, mut p: Params) -> Listed<StatsSummaryDoc> {
    let ask = SummaryAsk {
        names: p.list("name", params::word),
        range: range(&mut p),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::summary(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// Events per closed day or month, by kind, NIP or family, or all together; `/v1/events/count` counts any filter now
#[utoipa::path(
    get,
    path = "/v1/stats/events",
    params(Periods, OfKinds, Grouped, Against, AsOf, PagedOrFile)
)]
async fn events(caller: Caller, mut p: Params) -> Listed<StatsEventsDoc> {
    let ask = EventsAsk {
        range: range(&mut p),
        groups: groups(&mut p),
        sort: p.one("sort", params::word).unwrap_or_default(),
        period: p.one("period", params::word),
        compare: p.one("compare", params::word),
        as_of: p.one("as_of", insert_day),
        without_disk: false,
    };
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::events(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// On how many relays the events of a month were seen
#[utoipa::path(
    get,
    path = "/v1/stats/replication",
    params(Periods, Kinds, CountedBy, Against, AsOf, PagedOrFile)
)]
async fn replication(caller: Caller, mut p: Params) -> Listed<ReplicationDoc> {
    let ask = ReplicationAsk {
        range: range(&mut p),
        kinds: p.list("kinds", params::number),
        count_by: p
            .one("count_by", params::word)
            .unwrap_or(CountBy::SeenAtAnyTime),
        compare: p.one("compare", params::word),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::replication(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// Active authors per day, week or month
#[utoipa::path(
    get,
    path = "/v1/stats/authors",
    params(Periods, Grouped, Against, AsOf, PagedOrFile)
)]
async fn authors(caller: Caller, mut p: Params) -> Listed<AuthorsDoc> {
    let ask = AuthorsAsk {
        range: range(&mut p),
        period: p.one("period", params::word),
        compare: p.one("compare", params::word),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::authors(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// How many authors signed an event of a kind, a NIP or a family in a month, and the share of the most active ones
#[utoipa::path(
    get,
    path = "/v1/stats/author-volume",
    params(Periods, OfKinds, Against, AsOf, PagedOrFile)
)]
async fn author_volume(caller: Caller, mut p: Params) -> Listed<AuthorVolumeDoc> {
    let ask = AuthorVolumeAsk {
        range: range(&mut p),
        groups: groups(&mut p),
        sort: p.one("sort", params::word).unwrap_or_default(),
        compare: p.one("compare", params::word),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::author_volume(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// The events that the most different authors referred to on one insert day
#[utoipa::path(get, path = "/v1/stats/cited", params(CitedBy, AsOf, PagedOrFile))]
async fn cited(caller: Caller, mut p: Params) -> Listed<CitedDoc> {
    let ask = CitedAsk {
        reference: p.one("reference", params::word).unwrap_or_default(),
        only: p.one("only", params::word),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::cited(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// How long after `created_at` an event first arrives, by month and kind
#[utoipa::path(
    get,
    path = "/v1/stats/delay",
    params(Periods, Kinds, AsOf, PagedOrFile)
)]
async fn delay(caller: Caller, mut p: Params) -> Listed<StatsDelayDoc> {
    let ask = DelayAsk {
        range: range(&mut p),
        kinds: p.list("kinds", params::number),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::delay(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// Deletion and vanish requests per month, and the stored events that they mark
#[utoipa::path(
    get,
    path = "/v1/stats/deletions",
    params(Periods, Against, AsOf, PagedOrFile)
)]
async fn deletions(caller: Caller, mut p: Params) -> Listed<DeletionsDoc> {
    let ask = DeletionsAsk {
        range: range(&mut p),
        compare: p.one("compare", params::word),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::deletions(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// Which relays hold the same events
#[utoipa::path(
    get,
    path = "/v1/stats/overlap",
    params(Overlap, Periods, MostFirst, AsOf, PagedOrFile)
)]
async fn overlap(caller: Caller, mut p: Params) -> Listed<OverlapDoc> {
    let ask = overlap_of(&mut p);
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::overlap(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// The statistics of one relay
#[utoipa::path(
    get,
    path = "/v1/stats/relays/{relay}",
    params(OneRelay, Periods, AsOf)
)]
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

/// How far apart the first and the last relay gave one event, by month, kind and number of relays
#[utoipa::path(
    get,
    path = "/v1/stats/arrival-spread",
    params(Periods, Kinds, MostFirst, AsOf, PagedOrFile)
)]
async fn arrival_spread(caller: Caller, mut p: Params) -> Listed<ArrivalSpreadDoc> {
    let ask = ArrivalSpreadAsk {
        range: range(&mut p),
        kinds: p.list("kinds", params::number),
        sort: p.one("sort", params::word).unwrap_or_default(),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::arrival_spread(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// What each relay did when this installation asked it for one event by its id
#[utoipa::path(
    get,
    path = "/v1/stats/spot-checks",
    params(AskedPeriods, OfRelay, Answered, AsOf, PagedOrFile)
)]
async fn spot_checks(caller: Caller, mut p: Params) -> Listed<SpotChecksDoc> {
    let ask = spot_checks_of(&mut p);
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::spot_checks(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// What the relays that received a deletion request did with the events that it names
#[utoipa::path(
    get,
    path = "/v1/stats/deletion-compliance",
    params(Periods, OfRelay, Kinds, MostFirst, AsOf, PagedOrFile)
)]
async fn deletion_compliance(caller: Caller, mut p: Params) -> Listed<DeletionComplianceDoc> {
    let ask = deletion_compliance_of(&mut p);
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::deletion_compliance(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// The events that none of the relays that had them still has, as far as their audits say
#[utoipa::path(
    get,
    path = "/v1/stats/no-holder-left",
    params(Periods, Kinds, AsOf, PagedOrFile)
)]
async fn no_holder_left(caller: Caller, mut p: Params) -> Listed<NoHolderLeftDoc> {
    let ask = NoHolderLeftAsk {
        range: range(&mut p),
        kinds: p.list("kinds", params::number),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::no_holder_left(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// The events that a relay was expected to have and does not, and the authors whose events are missing more than others
#[utoipa::path(
    get,
    path = "/v1/stats/selective-absence",
    params(Periods, OfRelay, Kinds, StandingOut, MostFirst, AsOf, PagedOrFile)
)]
async fn selective_absence(caller: Caller, mut p: Params) -> Listed<SelectiveAbsenceDoc> {
    let ask = selective_absence_of(&mut p);
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::selective_absence(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// How much of the time each relay could be reached from this installation, and how fast it answered
#[utoipa::path(
    get,
    path = "/v1/stats/relay-reach",
    params(OfRelay, Measured, AsOf, PagedOrFile)
)]
async fn relay_reach(caller: Caller, mut p: Params) -> Listed<RelayReachDoc> {
    let ask = relay_reach_of(&mut p);
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::relay_reach(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// How many relays there were on each ended day, or of each value of one fact: what they state, and what a check found
#[utoipa::path(
    get,
    path = "/v1/stats/relay-census",
    params(CensusDays, Fact, AsOf, PagedOrFile)
)]
async fn relay_census(caller: Caller, mut p: Params) -> Listed<RelayCensusDoc> {
    let ask = relay_census_of(&mut p);
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::relay_census(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// The events of each month that were seen on the relays of one group alone: of one host, one country, one software
#[utoipa::path(
    get,
    path = "/v1/stats/one-group",
    params(Periods, InCommon, AsOf, PagedOrFile)
)]
async fn one_group(caller: Caller, mut p: Params) -> Listed<OneGroupDoc> {
    let ask = one_group_of(&mut p);
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::one_group(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// How much zap receipts state by month, and by receiver, zapped event or stated sender; no receipt proves a payment
#[utoipa::path(
    get,
    path = "/v1/stats/zaps",
    params(Periods, ZappedOnes, AsOf, PagedOrFile)
)]
async fn zaps(caller: Caller, mut p: Params) -> Listed<ZapsDoc> {
    let ask = ZapsAsk {
        range: range(&mut p),
        target_type: p.one("target_type", params::word),
        target: p.one("target", Zapped::parse),
        as_of: p.one("as_of", insert_day),
    };
    let page = p.page_or_file();
    p.done()?;
    let doc = stats::zaps(caller.query(), &ask, paging(&page), caller.budget());
    let doc = doc.await?;
    Ok(List::of(page, caller.query().source(), doc))
}

/// What a request asks of the relays of each day.
pub(crate) fn relay_census_of(p: &mut Params) -> RelayCensusAsk {
    RelayCensusAsk {
        range: range(p),
        by: p.one("by", params::word).unwrap_or_default(),
        scope: p.one("scope", params::word).unwrap_or_default(),
        as_of: p.one("as_of", insert_day),
    }
}

/// What a request asks of the events on the relays of one group.
pub(crate) fn one_group_of(p: &mut Params) -> OneGroupAsk {
    OneGroupAsk {
        range: range(p),
        by: p.one("by", params::word),
        as_of: p.one("as_of", insert_day),
    }
}

/// What a request asks of the pairs of relays.
pub(crate) fn overlap_of(p: &mut Params) -> OverlapAsk {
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
    OverlapAsk {
        range: range(p),
        relay,
        pair: a.zip(b),
        largest: p.one("largest", params::number),
        sort: p.one("sort", params::word).unwrap_or_default(),
        group_containment: p
            .one("group_containment", share)
            .unwrap_or(start.group_containment),
        group_min_shared: p
            .one("group_min_shared", params::number)
            .unwrap_or(start.group_min_shared),
        as_of: p.one("as_of", insert_day),
    }
}

/// What a request asks of the answers to spot checks.
pub(crate) fn spot_checks_of(p: &mut Params) -> SpotChecksAsk {
    let start = SpotChecksAsk::default();
    SpotChecksAsk {
        range: range(p),
        relay: p.one("relay", params::relay),
        min_answers: p
            .one("min_answers", params::number)
            .unwrap_or(start.min_answers),
        sort: p.one("sort", params::word).unwrap_or_default(),
        as_of: p.one("as_of", insert_day),
    }
}

/// What a request asks of the targets of deletion requests.
pub(crate) fn deletion_compliance_of(p: &mut Params) -> DeletionComplianceAsk {
    DeletionComplianceAsk {
        range: range(p),
        relay: p.one("relay", params::relay),
        kinds: p.list("kinds", params::number),
        sort: p.one("sort", params::word).unwrap_or_default(),
        as_of: p.one("as_of", insert_day),
    }
}

/// What a request asks of the expected events.
pub(crate) fn selective_absence_of(p: &mut Params) -> SelectiveAbsenceAsk {
    let start = SelectiveAbsenceAsk::default();
    SelectiveAbsenceAsk {
        range: range(p),
        relay: p.one("relay", params::relay),
        kinds: p.list("kinds", params::number),
        author_share: p.one("author_share", share).unwrap_or(start.author_share),
        relay_share: p.one("relay_share", share).unwrap_or(start.relay_share),
        sort: p.one("sort", params::word).unwrap_or_default(),
        as_of: p.one("as_of", insert_day),
    }
}

/// What a request asks of the reach of the relays.
pub(crate) fn relay_reach_of(p: &mut Params) -> RelayReachAsk {
    let start = RelayReachAsk::default();
    RelayReachAsk {
        days: p.one("days", params::number).unwrap_or(start.days),
        min_checks: p
            .one("min_checks", params::number)
            .unwrap_or(start.min_checks),
        network: p.one("network", params::word),
        relay: p.one("relay", params::relay),
        as_of: p.one("as_of", insert_day),
    }
}

pub(crate) fn range(p: &mut Params) -> Range {
    let (since, until) = p.range(|text, end| match end {
        End::First => Since::parse(text),
        End::Last => When::parse(text).map(Since::At),
    });
    Range {
        since: since.unwrap_or_default(),
        until: until.and_then(Since::at),
    }
}

fn groups(p: &mut Params) -> GroupsAsk {
    GroupsAsk {
        by: p.one("by", params::word).unwrap_or_default(),
        kinds: p.list("kinds", params::number),
        families: p.list("family", params::word),
    }
}

pub(crate) fn paging(page: &Page) -> Paging<'_> {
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
