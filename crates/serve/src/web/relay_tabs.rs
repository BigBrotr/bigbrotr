//! The tabs of the page of a relay beside its summary (docs/spec/web.md#relay): the checks, what the record has of it,
//! the sessions, and its NIP-11 document.

use std::collections::BTreeSet;

use askama::Template;
use bigbrotr_core::Method;
use bigbrotr_core::doc::{
    ArrivalDelay, CheckItem, CheckStatus, CheckType, ChecksDoc, CoverageDoc, CoverageItems,
    Missing, MissingWord, Nip11VersionDoc, Nip11VersionsDoc, OpenCheck, RelayDoc, Removals,
    SessionItem, SessionsDoc, StatsRelayDoc,
};
use bigbrotr_core::session::Status;
use bigbrotr_core::time::End;
use bigbrotr_query::filter::{DEFAULT_LIMIT, MAX_LIMIT};
use bigbrotr_query::stats::Range;
use bigbrotr_query::{By, CheckFilter, CoverageFilter, ReadError, SessionFilter};
use serde_json::{Map, Value as Json};

use super::address::Address;
use super::blocks::{First, Pager, Source, Unread, or_unread};
use super::coverage;
use super::filters::Filters;
use super::fmt::{self, To};
use super::html::{self, Html};
use super::question::of_relay::{self, Answered, OfRelay};
use super::relay_cells as cells;
use super::relay_facts as facts;
use super::relay_page::{Of, Part, STATS, Tab, of_30_days, statistics};
use super::state::{self, Lens};
use crate::http::api::{clock, relays::hash};
use crate::http::params::{self, Page, Params};

/// The checks of a page that names no `since`.
const CHECKS_SINCE: &str = "30d";
const TYPES: [CheckType; 11] = [
    CheckType::Open,
    CheckType::Read,
    CheckType::Write,
    CheckType::Stored,
    CheckType::Retained,
    CheckType::Nip11,
    CheckType::Http,
    CheckType::Dns,
    CheckType::Ssl,
    CheckType::Net,
    CheckType::Geo,
];
const SINCE: [(&str, &str); 3] = [("24h", "24 h"), ("7d", "7 d"), ("30d", "30 d")];
/// The methods of a relay: an import is of none.
const METHODS: [Method; 3] = [Method::Live, Method::Req, Method::Neg];
/// The months of the removals and of the arrival delay; the document has them all.
const MONTHS: usize = 12;
/// The bytes of a NIP-11 document in the HTML, the characters of one of its values, and the fields of a difference that a
/// page writes: the text is that of a stranger.
const DOCUMENT: usize = 24_000;
const VALUE: usize = 240;
const FIELDS: usize = 20;

/// The parameters of the list of a tab: those of its document.
pub(super) struct List {
    checks: CheckFilter,
    sessions: SessionFilter,
    page: Page,
}

impl List {
    /// Takes the parameters of `tab`; those of another tab are refused with the unknown ones.
    pub(super) fn of(tab: Tab, p: &mut Params) -> List {
        let mut list = List {
            checks: CheckFilter::default(),
            sessions: SessionFilter::default(),
            page: Page::default(),
        };
        if matches!(tab, Tab::Checks | Tab::Sessions) {
            let (since, until) = p.range(clock);
            list.page = p.page();
            if tab == Tab::Checks {
                list.checks = CheckFilter {
                    kind: p.one("type", params::word),
                    since: since.or_else(|| clock(CHECKS_SINCE, End::First).ok()),
                    until,
                };
            } else {
                list.sessions = SessionFilter {
                    method: p.one("method", params::word),
                    status: p.one("status", params::word),
                    since,
                    until,
                };
            }
        } else if tab == Tab::Docs {
            list.page = p.page();
        }
        list
    }
}

/// What a tab reads beside the document of the relay.
pub(super) enum Read {
    Summary(Option<Box<StatsRelayDoc>>),
    Checks(ChecksDoc),
    /// Each block of its own read.
    Collection(
        Result<Option<Box<StatsRelayDoc>>, Unread>,
        Result<CoverageDoc, Unread>,
        Box<OfRelay>,
    ),
    /// Those of the last 7 days, and those of the list.
    Sessions(SessionsDoc, SessionsDoc),
    /// The versions, the current one and the one before it.
    Docs(Nip11VersionsDoc, Vec<Nip11VersionDoc>),
}

pub(super) async fn read(tab: Tab, of: &Of<'_>, list: &List) -> Result<Read, ReadError> {
    let (q, budget, url) = (of.visit.query(), of.visit.budget(), of.url);
    let page = &list.page;
    Ok(match tab {
        Tab::Summary => Read::Summary(of_30_days(of).await?.map(Box::new)),
        Tab::Checks => {
            let checks = q.checks(url, &list.checks, page.limit, page.after(), budget);
            Read::Checks(checks.await?)
        }
        Tab::Collection => {
            let filter = filter_of(of);
            let coverage = q.coverage(By::Relay, &filter, DEFAULT_LIMIT, None, budget);
            let stats = statistics(of, Range::default());
            let yesterday = of.now_ms.div_euclid(fmt::DAY_MS) - 1;
            let answered = of_relay::read(of.visit, url, yesterday);
            let then = async { (coverage.await, answered.await) };
            let (stats, (coverage, answered)) = of.visit.both(stats, then).await;
            let stats = or_unread("Months of its removals and of its delay", stats)?;
            Read::Collection(
                stats.map(|stats| stats.map(Box::new)),
                or_unread("Months of its history", coverage)?,
                Box::new(answered),
            )
        }
        Tab::Sessions => {
            let week = SessionFilter {
                since: clock("7d", End::First).ok(),
                ..SessionFilter::default()
            };
            let week = q.sessions(url, &week, MAX_LIMIT, None, budget);
            let sessions = q.sessions(url, &list.sessions, page.limit, page.after(), budget);
            let (week, sessions) = of.visit.both(week, sessions).await;
            Read::Sessions(week?, sessions?)
        }
        Tab::Docs => {
            let versions = q.nip11(url, page.limit, page.after(), budget).await?;
            let mut newest = Vec::new();
            if page.after().is_none() {
                for version in versions.items.iter().take(2) {
                    if let Ok(sha256) = hash(&version.sha256) {
                        newest.push(q.nip11_version(url, sha256, budget).await?);
                    }
                }
            }
            Read::Docs(versions, newest)
        }
    })
}

fn filter_of(of: &Of<'_>) -> CoverageFilter {
    CoverageFilter {
        relay: Some(of.url.clone()),
        ..CoverageFilter::default()
    }
}

pub(super) fn part(of: &Of<'_>, doc: &RelayDoc, read: &Read, list: &List) -> Part {
    match read {
        // the summary is a page of its own
        Read::Summary(_) => Part::default(),
        Read::Checks(checks) => of_checks(of, doc, checks, list),
        Read::Collection(stats, coverage, answered) => {
            let answered = answered.blocks(of);
            of_collection(of, doc, (stats, coverage), answered)
        }
        Read::Sessions(week, sessions) => of_sessions(of, doc, week, sessions, list),
        Read::Docs(versions, newest) => of_documents(of, doc, versions, newest),
    }
}

/// The pages of a list of the tab.
fn pager(of: &Of<'_>, rows: usize, next: Option<&str>) -> Html {
    let to = |with: &[(&str, &str)]| of.address.to(&of.path(), &["cursor"], with);
    let is_first = !of.address.has("cursor");
    Pager {
        rows,
        first: (!is_first).then(|| to(&[])),
        next: next.map(|next| to(&[("cursor", next)])),
    }
    .into()
}

/// The words that the document has for a value of a closed list.
fn word(value: &impl serde::Serialize) -> String {
    let word = serde_json::to_value(value).ok();
    let word = word.and_then(|word| word.as_str().map(str::to_owned));
    word.unwrap_or_default()
}

/// The request of the list below `sub`, with its parameters.
fn list_json(of: &Of<'_>, sub: &str, with: &[(&str, &str)]) -> String {
    of.address
        .to(&of.document(Some(sub)), &["view", "tables"], with)
}

fn check_status(status: CheckStatus) -> Html {
    match status {
        CheckStatus::Ok => state::lens(Lens::Ok, "ok"),
        CheckStatus::Fail => state::lens(Lens::Down, "fail"),
        CheckStatus::Skip => state::lens(Lens::Off, "skip"),
        CheckStatus::Unknown => state::lens(Lens::Unknown, "unknown"),
    }
}

/// The latest check of one type.
struct Latest {
    name: &'static str,
    /// Its status and its time; `None` when no check of the type ran.
    ran: Option<(Html, Html)>,
    detail: Html,
    /// What the check is of: relays with one host or one address have it together.
    level: &'static str,
}

#[derive(Template)]
#[template(path = "relay-checks.html")]
struct Checks {
    latest: Vec<Latest>,
    /// Why there is no check.
    none: Html,
    pace: Option<String>,
    filters: Html,
    rows: Vec<Check>,
    pager: Html,
}

/// One row of the list of the checks.
struct Check {
    kind: String,
    status: Html,
    /// `None` for a check that collect wrote of a connection of its own.
    round: Option<u32>,
    reason: Option<String>,
    text: Option<String>,
    ms: Option<Html>,
    at: String,
}

impl Check {
    fn new(item: &CheckItem) -> Check {
        Check {
            kind: word(&item.kind),
            status: check_status(item.status),
            round: (item.round > 0).then_some(item.round),
            reason: item.reason.as_deref().map(fmt::visible),
            text: item.reason_text.as_deref().map(stranger),
            ms: item.ms.map(cells::latency),
            at: fmt::moment(item.at_ms, To::Second),
        }
    }
}

/// A text of a stranger in a cell.
fn stranger(text: &str) -> String {
    cells::cut(&fmt::visible(text), VALUE)
}

const RELAY: &str = "relay";
const HOST: &str = "shared by the host";
const ADDRESS: &str = "shared by the address";

/// The latest check of every type, with what it found.
fn latest(doc: &RelayDoc) -> Vec<Latest> {
    let l = &doc.latest;
    let mut all = Vec::new();
    // the reason of a check that did not pass comes first, then what it found
    let mut row = |name,
                   level,
                   of: Option<(i64, CheckStatus, &Option<String>, &Option<String>)>,
                   found: Vec<Option<Html>>| {
        let Some((at_ms, status, reason, text)) = of else {
            return;
        };
        let reason = reason.as_ref().map(|reason| {
            let text = text.as_ref().map(|text| format!(": {}", stranger(text)));
            let reason = facts::code(&fmt::visible(reason));
            cells::joined(&[reason, Html::text(&text.unwrap_or_default())])
        });
        let parts: Vec<Html> = std::iter::once(reason).chain(found).flatten().collect();
        all.push(Latest {
            name,
            ran: Some((
                check_status(status),
                fmt::said(&fmt::moment(at_ms, To::Second)),
            )),
            detail: cells::dotted(&parts),
            level,
        });
    };
    let said = |text: String| Some(fmt::said(&text));
    if let Some(c) = &l.open {
        let of = (c.at_ms, c.status, &c.reason, &c.reason_text);
        row("open", RELAY, Some(of), open(c));
    }
    if let Some(c) = &l.read {
        let events = c.events.map(|n| match (n, c.status) {
            (0, CheckStatus::Ok) => fmt::said("EOSE with no event"),
            (1, _) => fmt::said("1 event"),
            (n, _) => fmt::said(&format!("{} events", fmt::count(n.into()))),
        });
        let of = (c.at_ms, c.status, &c.reason, &c.reason_text);
        row(
            "read",
            RELAY,
            Some(of),
            vec![c.ms.map(cells::latency), events],
        );
    }
    let probe = l.write.as_ref();
    let facts_of_probe = [
        ("write", probe.and_then(|p| p.accepted.as_ref())),
        ("stored", probe.and_then(|p| p.stored.as_ref())),
        ("retained", probe.and_then(|p| p.retained.as_ref())),
    ];
    for (name, check) in facts_of_probe {
        let of = check.map(|c| (c.at_ms, c.status, &c.reason, &c.reason_text));
        let age = check
            .and_then(|c| c.probe_age_s)
            .map(|s| cells::with("the probe event was {} old", cells::hours(s.into())));
        let ms = check.and_then(|c| c.ms).map(cells::latency);
        row(name, RELAY, of, vec![ms, age]);
    }
    if let Some(c) = &l.nip11 {
        let errors = c.conformance_errors.len();
        let words = if errors == 1 { "error" } else { "errors" };
        let errors = format!("{errors} conformance {words} (rules v{})", c.rule_version);
        let of = (c.at_ms, c.status, &c.reason, &c.reason_text);
        let errors = (c.status == CheckStatus::Ok).then(|| fmt::said(&errors));
        row("nip11", RELAY, Some(of), vec![facts::software(c), errors]);
    }
    if let Some(c) = &l.http {
        let status = c.http_status.map(|n| fmt::said(&format!("HTTP {n}")));
        let server = c
            .server
            .as_deref()
            .map(|s| Html::text(&format!("server {}", stranger(s))));
        let of = (c.at_ms, c.status, &c.reason, &c.reason_text);
        row("http", RELAY, Some(of), vec![status, server]);
    }
    if let Some(c) = &l.dns {
        let list = |name: &str, all: &[String]| {
            let all: Vec<String> = all.iter().take(4).map(|a| fmt::visible(a)).collect();
            let all = if all.is_empty() {
                "none".to_owned()
            } else {
                all.join(", ")
            };
            said(format!("{name} {all}"))
        };
        let of = (c.at_ms, c.status, &c.reason, &c.reason_text);
        row(
            "dns",
            HOST,
            Some(of),
            vec![list("A", &c.a), list("AAAA", &c.aaaa)],
        );
    }
    if let Some(c) = &l.ssl {
        let verify = c
            .verify
            .as_deref()
            .map(|v| Html::text(&format!("verify {}", stranger(v))));
        let issuer = c.issuer.as_deref().map(|i| Html::text(&stranger(i)));
        let until = c
            .not_after_ms
            .map(|ms| fmt::said(&format!("valid until {}", fmt::day_of(ms))));
        let of = (c.at_ms, c.status, &c.reason, &c.reason_text);
        row("ssl", HOST, Some(of), vec![verify, issuer, until]);
    }
    if let Some(c) = &l.net {
        let org = c.as_org.as_deref().map(stranger).unwrap_or_default();
        let asn = c
            .asn
            .map(|n| Html::text(format!("AS {n} {org}").trim_end()));
        let prefix = c.prefix.as_deref().map(|p| Html::text(&fmt::visible(p)));
        let edge = (c.edge == Some(true)).then(|| Html::text("edge network"));
        let of = (c.at_ms, c.status, &c.reason, &c.reason_text);
        row("net", ADDRESS, Some(of), vec![asn, prefix, edge]);
    }
    if let Some(c) = &l.geo {
        let country = c.country.as_deref().map(fmt::visible);
        let place = match (&c.cdn, country) {
            (Some(cdn), _) => Some(format!("behind the CDN {}", fmt::visible(cdn))),
            (None, Some(country)) => Some(format!("{country}, the place of the address")),
            _ => None,
        };
        let of = (c.at_ms, c.status, &c.reason, &c.reason_text);
        row("geo", ADDRESS, Some(of), vec![place.and_then(said)]);
    }
    // a relay with no check yet has no row of the probe alone
    if probe.is_none() && !all.is_empty() {
        all.push(Latest {
            name: "write",
            ran: None,
            detail: state::unknown("not tested"),
            level: RELAY,
        });
    }
    all
}

/// `91 ms · v4 203.0.113.45 · tcp 61 ms, tls 22 ms, upgrade 8 ms; dns apart, 18 ms · TCP v4 ok, v6 none`.
fn open(c: &OpenCheck) -> Vec<Option<Html>> {
    let address = [c.family.as_deref(), c.ip.as_deref()].into_iter().flatten();
    let address: Vec<String> = address.map(fmt::visible).collect();
    let phases = [
        ("tcp", c.phases_ms.tcp),
        ("tls", c.phases_ms.tls),
        ("upgrade", c.phases_ms.upgrade),
    ];
    let phases = phases
        .iter()
        .filter_map(|(name, ms)| Some(format!("{name} {} ms", (*ms)?)));
    let phases: Vec<String> = phases.collect();
    let dns = c.phases_ms.dns.map(|ms| format!("dns apart, {ms} ms"));
    let phases = [(!phases.is_empty()).then(|| phases.join(", ")), dns];
    let phases: Vec<String> = phases.into_iter().flatten().collect();
    let families = [("v4", c.tcp_v4.as_deref()), ("v6", c.tcp_v6.as_deref())];
    let families = families
        .iter()
        .filter_map(|(name, said)| Some(format!("{name} {}", fmt::visible((*said)?))));
    let families: Vec<String> = families.collect();
    let said = |parts: String| (!parts.is_empty()).then(|| fmt::said(&parts));
    vec![
        c.ms.map(cells::latency),
        said(address.join(" ")),
        c.cdn
            .as_deref()
            .map(|cdn| Html::text(&format!("behind the CDN {}", fmt::visible(cdn)))),
        said(phases.join("; ")),
        said(if families.is_empty() {
            String::new()
        } else {
            format!("TCP {}", families.join(", "))
        }),
    ]
}

fn of_checks(of: &Of<'_>, doc: &RelayDoc, checks: &ChecksDoc, list: &List) -> Part {
    let path = of.path();
    let mut filters = Filters::new(of.address, &path, &["cursor"]);
    let types: Vec<String> = TYPES.iter().map(word).collect();
    let types: Vec<&str> = types.iter().map(String::as_str).collect();
    filters.one("type", &types);
    let since = of.address.values("since").next().unwrap_or(CHECKS_SINCE);
    let values = SINCE.map(|(value, text)| (value, text, None));
    if list.checks.until.is_none() {
        filters.choice("since", since, &values);
    }
    let json = if of.address.has("since") || list.checks.until.is_some() {
        list_json(of, "checks", &[])
    } else {
        list_json(of, "checks", &[("since", CHECKS_SINCE)])
    };
    let pace = doc
        .pace
        .as_ref()
        .map(|pace| format!("checked every {} min", pace.interval_s / 60));
    let html = Html::of(&Checks {
        latest: latest(doc),
        none: if facts::is_measured(doc) {
            Html::text("No census round has checked this relay yet.")
        } else {
            let word = state::unknown("not measured by this installation");
            cells::with("The checks of this relay: {}.", word)
        },
        pace,
        filters: filters.into(),
        rows: checks.items.iter().map(Check::new).collect(),
        pager: pager(of, checks.items.len(), checks.next.as_deref()),
    });
    Part {
        body: html,
        numbers: Vec::new(),
        method: vec![Html::text(
            "Each check is what this installation got from its place. A check that is shared by the host or by the \
             address is one for all the relays that stand there.",
        )],
        sources: vec![of.source("bigbrotr.checks/1", checks.as_of_ms, json)],
    }
}

#[derive(Template)]
#[template(path = "relay-collection.html")]
struct Collection {
    /// In place of every block for a relay that is not collected.
    missing: Option<Html>,
    removals: Vec<Removed>,
    /// What the relay declares that it keeps; `None` while its document says no retention here.
    declared: Option<String>,
    delays: Vec<Delay>,
    vantage: Option<String>,
    bands: Option<Html>,
    /// In the place of the months of its removals and of its delay, and of those of its history.
    unread: [Option<Html>; 2],
    /// How far back it is read, in words.
    history: Html,
    is_asked: bool,
    /// Its spot checks, the deletion requests that it gave, and the events that it was expected to hold.
    answered: Vec<Answered>,
}

/// The events of a month that an audit did not get back, by cause.
struct Removed {
    month: String,
    /// Retention, superseded, deleted, expired, no cause, back.
    causes: [Html; 6],
    audited: u64,
    share: Option<Html>,
}

impl Removed {
    /// The newest months: those of the statistics, else the last one, which the document of the relay has. Each document
    /// says of its own months why one has no number of `deleted`.
    fn months(doc: &RelayDoc, stats: Option<&StatsRelayDoc>) -> Vec<Removed> {
        let of_stats = stats.and_then(|stats| Some((stats.removals.as_ref()?, &stats.missing)));
        let (mut removals, path, missing): (Vec<&Removals>, _, _) = match of_stats {
            Some((months, missing)) => (months.iter().collect(), "removals.deleted", missing),
            None => {
                let last = doc.collection.as_ref().and_then(|c| c.removals.as_ref());
                let last = last.into_iter().collect();
                (last, "collection.removals.deleted", &doc.missing)
            }
        };
        removals.sort_by(|a, b| b.month.cmp(&a.month));
        let newest = removals.into_iter().take(MONTHS);
        newest.map(|r| Removed::new(r, path, missing)).collect()
    }

    /// `path`: where `missing` has the word of `deleted`.
    fn new(r: &Removals, path: &str, missing: &Missing) -> Removed {
        let deleted = r.deleted.map(fmt::number);
        Removed {
            month: r.month.clone(),
            causes: [
                fmt::number(r.retention),
                fmt::number(r.superseded),
                state::value(deleted, path, missing),
                fmt::number(r.expired),
                fmt::number(r.unexplained),
                fmt::number(r.back),
            ],
            audited: r.audited,
            share: r.unexplained_share.map(fmt::share),
        }
    }
}

/// How long after the first live arrival anywhere the events of a month came from the relay.
struct Delay {
    month: String,
    /// Under 1 ms, to 1.024 s, to 65.536 s, and more.
    shares: [Html; 4],
    events: u64,
}

/// The delays of each month, the newest first. A bucket is in the part that its start is in.
fn delays(buckets: &[ArrivalDelay]) -> Vec<Delay> {
    let months: BTreeSet<&str> = buckets.iter().map(|b| b.month.as_str()).collect();
    let of = |month: &str| {
        let mut parts = [0_u64; 4];
        for bucket in buckets.iter().filter(|b| b.month == month) {
            let [first, second, third, last] = &mut parts;
            let part = match bucket.from_ms {
                0 => first,
                1..1_024 => second,
                1_024..65_536 => third,
                _ => last,
            };
            *part += bucket.events;
        }
        let events = parts.iter().sum();
        Delay {
            month: month.to_owned(),
            shares: parts.map(|part| fmt::share(fmt::ratio(part, events))),
            events,
        }
    };
    months
        .iter()
        .rev()
        .take(MONTHS)
        .map(|month| of(month))
        .collect()
}

fn of_collection(
    of: &Of<'_>,
    doc: &RelayDoc,
    (stats, coverage): (
        &Result<Option<Box<StatsRelayDoc>>, Unread>,
        &Result<CoverageDoc, Unread>,
    ),
    mut answered: [Answered; 3],
) -> Part {
    let more = answered.each_mut().map(|block| block.source.take());
    let collection = doc.collection.as_ref();
    let nip11 = doc.latest.nip11.as_ref();
    let declared = nip11.and_then(|nip11| cells::retention(nip11.retention.as_deref()?));
    let declared = declared.map(|keeps| format!("The relay declares that it keeps {keeps}."));
    let filter = filter_of(of);
    // before the first closed day there is no band, and the document of the relay has the words
    let items = |coverage: &CoverageDoc| match (&coverage.items, &coverage.complete_to) {
        (CoverageItems::Relays(items), Some(to)) if !items.is_empty() => {
            let axis = coverage::axis(items, &filter, to);
            let bands = coverage::relays(of.visit.context(), items, axis, true);
            let reach = items.first().map(|item| coverage::reach(item, axis));
            (Some(bands), reach)
        }
        _ => (None, None),
    };
    let (bands, reach) = coverage.as_ref().map_or((None, None), items);
    let reach = reach.or_else(|| Some(collection?.history.as_ref()?.reach));
    let reach = reach.unwrap_or_default();
    let unread = [stats.as_ref().err(), coverage.as_ref().err()];
    let stats = stats.as_ref().map_or(None, Option::as_deref);
    let word = MissingWord::NotCollected;
    let html = Html::of(&Collection {
        missing: (!doc.collected)
            .then(|| state::block("What the record has of this relay", word, &of.why(word))),
        removals: Removed::months(doc, stats),
        declared,
        delays: delays(
            stats
                .and_then(|stats| stats.arrival_delay.as_deref())
                .unwrap_or_default(),
        ),
        vantage: cells::vantage(&doc.latency.vantage),
        bands,
        unread: unread.map(|unread| unread.map(|unread| unread.notice.clone())),
        history: fmt::said(&reach.to_string()),
        is_asked: reach.t_from.is_some(),
        answered: answered.into(),
    });
    let json = Address(vec![("relay".to_owned(), of.url.as_str().to_owned())]);
    let json = json.to("/v1/coverage", &[], &[]);
    Part {
        body: html,
        numbers: Vec::new(),
        method: vec![
            Html::text(
                "Gone: an audit asked the relay for the ids that the record says it had, and it did not return them. \
                 Retention, a newer version, a deletion and expiry are causes that the NIPs allow.",
            ),
            Html::text(
                "Covered: history sessions asked for that part of the past and passed their spot checks. A part that was \
                 never asked for is unknown, and not empty. All of it is all that the relay gave: a relay can drop old \
                 events and not say so.",
            ),
        ],
        sources: stats
            .map(|_| of.source(STATS, doc.as_of_ms, of.stats()))
            .into_iter()
            .chain(
                coverage
                    .as_ref()
                    .ok()
                    .map(|coverage| of.source("bigbrotr.coverage/1", coverage.page.as_of_ms, json)),
            )
            .chain(more.into_iter().flatten().filter(|_| doc.collected))
            .collect(),
    }
}

/// What a status says of the window of its session.
fn covers(status: Status) -> &'static str {
    match status {
        Status::Ok => "the whole window; every spot check passed",
        Status::Open => "it runs now",
        Status::Interrupted => "a part: from its start to the last event that was read",
        Status::Saturated => "all but one second that holds more events than a page",
        Status::Refused => "a part, until the relay refused more requests",
        Status::NoCredit => "a part, until this installation took its room away",
        Status::RefusedAuth => "nothing: the relay asked for a login",
        Status::RefusedSize => "nothing: the relay refused to compare even one hour",
        Status::RefusedAge => "nothing: the relay refuses dates past an age",
        Status::Violation => "nothing: more than 1 % of the ids were wrong or not served",
        Status::Inconsistent => "nothing: a spot check found an event that the relay had left out",
    }
}

#[derive(Template)]
#[template(path = "relay-sessions.html")]
struct Sessions {
    missing: Option<Html>,
    /// The sessions of 7 days by status, each with its count per method.
    week: Vec<(Html, Vec<u64>, &'static str)>,
    /// The count is of the newest ones only.
    is_cut: bool,
    filters: Html,
    rows: Vec<Session>,
    pager: Html,
}

impl Sessions {
    fn methods(&self) -> [&'static str; 3] {
        METHODS.map(Method::as_str)
    }
}

struct Session {
    id: u64,
    status: Html,
    method: &'static str,
    access: &'static str,
    window: Html,
    ran: Html,
    found: u64,
    missing: u64,
}

impl Session {
    fn new(s: &SessionItem) -> Session {
        // a bound on midnight is a day
        let bound = |second: u64| {
            let ms = i64::try_from(second)
                .unwrap_or(i64::MAX)
                .saturating_mul(1_000);
            if second.is_multiple_of(86_400) {
                fmt::day_of(ms)
            } else {
                fmt::moment(ms, To::Second)
            }
        };
        let window = if s.t_from == s.t_to {
            Html::text("none")
        } else {
            fmt::said(&format!("{} to {}", bound(s.t_from), bound(s.t_to)))
        };
        let started = fmt::moment(s.started_ms, To::Second);
        let ran = match s.ended_ms {
            Some(ended) if fmt::day_of(ended) == fmt::day_of(s.started_ms) => {
                format!("{started} to {}", fmt::clock(ended, To::Second))
            }
            Some(ended) => format!("{started} to {}", fmt::moment(ended, To::Second)),
            None => format!("since {started}"),
        };
        Session {
            id: s.id,
            status: coverage::status(s.status),
            method: s.method.as_str(),
            access: s.access.as_str(),
            window,
            ran: fmt::said(&ran),
            found: s.found,
            missing: s.missing,
        }
    }
}

fn of_sessions(
    of: &Of<'_>,
    doc: &RelayDoc,
    week: &SessionsDoc,
    sessions: &SessionsDoc,
    list: &List,
) -> Part {
    let count = |status: Status, method: Method| {
        let of = week.items.iter();
        let n = of
            .filter(|s| s.status == status && s.method == method)
            .count();
        u64::try_from(n).unwrap_or_default()
    };
    let by_status = Status::ALL.into_iter().map(|status| {
        let counts = METHODS.map(|method| count(status, method)).to_vec();
        (coverage::status(status), counts, covers(status))
    });
    let path = of.path();
    let mut filters = Filters::new(of.address, &path, &["cursor"]);
    filters.one("method", &METHODS.map(Method::as_str));
    filters.one("status", &Status::ALL.map(Status::as_str));
    if list.sessions.until.is_none() {
        filters.named("since", "since", &SINCE);
    }
    let is_empty = week.items.is_empty() && sessions.items.is_empty();
    let word = MissingWord::NotCollected;
    let html = Html::of(&Sessions {
        missing: (!doc.collected && is_empty)
            .then(|| state::block("Sessions", word, &of.why(word))),
        week: by_status
            .filter(|(_, counts, _)| counts.iter().any(|n| *n > 0))
            .collect(),
        is_cut: week.next.is_some(),
        filters: filters.into(),
        rows: sessions.items.iter().map(Session::new).collect(),
        pager: pager(of, sessions.items.len(), sessions.next.as_deref()),
    });
    let week = format!(
        "{}?since=7d&limit={MAX_LIMIT}",
        of.document(Some("sessions"))
    );
    let format = "bigbrotr.sessions/1";
    Part {
        body: html,
        numbers: Vec::new(),
        method: vec![Html::text(
            "A session is one run of questions to the relay. Found: the events that the relay named in the window. \
             Missing: those that this installation did not have.",
        )],
        sources: vec![
            of.source(format, sessions.as_of_ms, list_json(of, "sessions", &[])),
            of.source(format, sessions.as_of_ms, week),
        ],
    }
}

#[derive(Template)]
#[template(path = "relay-docs.html")]
struct Documents {
    /// Why there is no document.
    none: Option<Html>,
    fetched: Option<Html>,
    /// What the relay declares, each field with its value.
    declared: Vec<(Html, Html)>,
    text: Option<String>,
    is_cut: bool,
    /// The whole document, where this serve answers it.
    json: Option<String>,
    /// The fields that changed with the current version, and the last day of the one before: a document that comes
    /// back has its first day before that.
    changed: Option<(String, First<Change>)>,
    versions: Vec<Version>,
    is_first: bool,
    pager: Html,
}

struct Change {
    name: String,
    /// The value before and the one now, each with the label of its cell.
    values: [(&'static str, Option<String>); 2],
}

struct Version {
    sha256: String,
    first: String,
    last: String,
}

/// The document as text: indented JSON, or the bytes that are no JSON.
fn text(version: &Nip11VersionDoc) -> Option<String> {
    let indented = version.document.as_ref();
    let indented = indented.and_then(|json| serde_json::to_string_pretty(json).ok());
    indented.or_else(|| version.raw.clone())
}

/// The lines of a document that the page has room for, and whether there are more.
fn lines(text: &str) -> (String, bool) {
    let mut left = DOCUMENT;
    let mut lines = Vec::new();
    for line in text.lines() {
        let bytes = html::bytes(&fmt::visible(line)) + 1;
        let said = fmt::first_bytes(line, left);
        lines.push(said);
        match left.checked_sub(bytes) {
            Some(rest) => left = rest,
            None => return (lines.join("\n"), true),
        }
    }
    (lines.join("\n"), false)
}

/// The fields of two documents that differ, by name.
fn changed(now: &Json, before: &Json) -> First<Change> {
    let none = Map::new();
    let (now, before) = match (now, before) {
        (Json::Object(now), Json::Object(before)) => (now, before),
        _ => (&none, &none),
    };
    let names: BTreeSet<&String> = now.keys().chain(before.keys()).collect();
    let said = |value: Option<&Json>| value.map(|value| stranger(&value.to_string()));
    let mut of: Vec<&String> = names.into_iter().collect();
    of.retain(|name| now.get(*name) != before.get(*name));
    let changes = of.into_iter().map(|name| Change {
        name: cells::cut(&fmt::visible(name), 48),
        values: [
            ("before", said(before.get(name))),
            ("now", said(now.get(name))),
        ],
    });
    First::of(changes, FIELDS, |change| {
        let values = change
            .values
            .iter()
            .filter_map(|(_, value)| value.as_deref());
        html::bytes(&change.name) + values.map(html::bytes).sum::<usize>()
    })
}

fn of_documents(
    of: &Of<'_>,
    doc: &RelayDoc,
    versions: &Nip11VersionsDoc,
    newest: &[Nip11VersionDoc],
) -> Part {
    let nip11 = doc.latest.nip11.as_ref();
    let mut declared: Vec<(Html, Html)> = Vec::new();
    let nips = nip11.and_then(|nip11| nip11.declared_nips.as_deref());
    if let Some(nips) = nips.and_then(|nips| cells::nips(Some(nips), &[])) {
        declared.push((Html::text("declares NIPs"), nips));
    }
    if let Some(tested) = cells::nips(None, &doc.tested_nips) {
        declared.push((Html::text("seen to work here"), tested));
    }
    if let Some(limitation) = nip11.and_then(|nip11| nip11.limitation.as_ref()) {
        let fields = facts::declared(limitation).into_iter();
        declared.extend(fields.map(|(name, value)| (facts::code(&name), fmt::said(&value))));
    }
    if let Some(said) = nip11.and_then(|nip11| cells::retention(nip11.retention.as_deref()?)) {
        declared.push((facts::code("retention"), fmt::said(&said)));
    }
    let current = newest.first();
    let (shown, is_cut) = current.and_then(text).map(|text| lines(&text)).unzip();
    let changed = match newest {
        [now, before] => now
            .document
            .as_ref()
            .zip(before.document.as_ref())
            .map(|(n, b)| changed(n, b)),
        _ => None,
    };
    let since = versions
        .items
        .get(1)
        .map(|version| fmt::day_of(version.last_fetched_ms));
    let is_first = !of.address.has("cursor");
    let none = (versions.items.is_empty() && is_first).then(|| match nip11 {
        _ if !facts::is_measured(doc) => {
            let word = MissingWord::NotMeasured;
            state::block("NIP-11 document", word, &of.why(word))
        }
        Some(check) => state::unknown(&match &check.reason {
            Some(reason) => format!("no document: the last check says {}", fmt::visible(reason)),
            None => "no document is stored".to_owned(),
        }),
        None => state::unknown("no NIP-11 document of this relay is stored yet"),
    });
    let document = of.document(Some("nip11"));
    let format = "bigbrotr.nip11_doc/1";
    let whole = |version: &Nip11VersionDoc| format!("{document}/{}", version.sha256);
    let mut sources: Vec<Source> = vec![of.source(
        "bigbrotr.nip11/1",
        versions.as_of_ms,
        list_json(of, "nip11", &[]),
    )];
    let of_version = |version| of.source(format, versions.as_of_ms, whole(version));
    sources.extend(newest.iter().map(of_version));
    let html = Html::of(&Documents {
        none,
        fetched: current.map(|version| fmt::instant(version.fetched_ms, To::Second)),
        declared,
        text: shown,
        is_cut: is_cut.unwrap_or(false),
        json: current.and_then(|version| of.visit.context().json(whole(version))),
        changed: since.zip(changed).filter(|(_, fields)| !fields.is_empty()),
        versions: versions
            .items
            .iter()
            .map(|v| Version {
                sha256: v.sha256.clone(),
                first: fmt::moment(v.first_fetched_ms, To::Second),
                last: fmt::moment(v.last_fetched_ms, To::Second),
            })
            .collect(),
        is_first,
        pager: pager(of, versions.items.len(), versions.next.as_deref()),
    });
    Part {
        body: html,
        numbers: Vec::new(),
        method: vec![Html::text(
            "The document is what the relay says of itself. Nothing in it is a measurement but the NIPs that were seen to \
             work here.",
        )],
        sources,
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::doc::GoneByCause;

    use super::*;

    /// The rows of the tables of `html`, the text of each cell between bars.
    fn rows(html: &Html) -> Vec<String> {
        let html = html.to_string();
        let body = |row: &str| row.split("</tr>").next().map(str::to_owned);
        let rows = html.split("<tr>").skip(1).filter_map(body);
        let text = |row: String| -> String {
            let row = row.replace("</td>", "|").replace("&nbsp;", " ");
            let parts = row
                .split('<')
                .map(|part| part.split_once('>').map_or(part, |(_, t)| t));
            parts.collect()
        };
        rows.map(text)
            .filter(|row| !row.contains("Month"))
            .collect()
    }

    fn collection(removals: &[Removals], buckets: &[ArrivalDelay]) -> Html {
        let path = "removals.deleted";
        let missing = Missing(vec![(path.to_owned(), MissingWord::NotCollected)]);
        let removals = removals.iter().map(|r| Removed::new(r, path, &missing));
        page(removals.collect(), buckets)
    }

    fn page(removals: Vec<Removed>, buckets: &[ArrivalDelay]) -> Html {
        Html::of(&Collection {
            missing: None,
            removals,
            declared: None,
            delays: delays(buckets),
            vantage: None,
            bands: None,
            unread: [None, None],
            history: Html::default(),
            is_asked: false,
            answered: Vec::new(),
        })
    }

    // Property: each cause has its own column, the share is of the ids that the audit asked for with no cause alone, a
    // month with no audit has no share, and one with no known request no number of deletions. Source of truth: by hand,
    // from docs/spec/web.md#relay ("Removals").
    #[test]
    fn removals_stand_by_cause() {
        let gone = GoneByCause {
            retention: 41,
            superseded: 7,
            deleted: Some(5),
            expired: 2,
            unexplained: 3,
        };
        let audited = Removals::new("2026-11".to_owned(), &gone, 11, 1_000);
        let not = Removals::new("2026-10".to_owned(), &gone, 0, 0);
        let of_no_request = GoneByCause {
            deleted: None,
            ..gone.clone()
        };
        let unknown = Removals::new("2026-11".to_owned(), &of_no_request, 11, 1_000);
        let of_unknown = rows(&collection(&[unknown], &[]));
        assert_eq!(
            of_unknown[0],
            "2026-11|41|7|not collected|2|3|11|1,000|0.3 %|"
        );
        let found = rows(&collection(&[audited, not], &[]));
        assert_eq!(found[0], "2026-11|41|7|5|2|3|11|1,000|0.3 %|");
        assert!(found[1].starts_with("2026-10|41|7|5|2|3|0|0|"), "{found:?}");
        assert!(found[1].ends_with("not audited|"), "{found:?}");
    }

    // Property: a month with no number of `deleted` has the word of the document that has the month: that of the statistics
    // for each of their months, whatever the relay document says of its last one, and that of the relay document when no
    // statistics came. Source of truth: the golden documents of docs/spec/api.md, with the words written here.
    #[test]
    fn a_month_has_the_word_of_its_document() {
        let word = |path: &str, word| Missing(vec![(path.to_owned(), word)]);
        let text = include_str!("../../../core/tests/golden/relay-1.json");
        let mut doc: RelayDoc = serde_json::from_str(text).unwrap();
        doc.missing = word("collection.removals.deleted", MissingWord::NotCollected);
        let of_no_request = |month: &str| {
            let gone = GoneByCause {
                retention: 0,
                superseded: 2_611,
                deleted: None,
                expired: 41,
                unexplained: 112,
            };
            Removals::new(month.to_owned(), &gone, 12, 1_220_400)
        };
        doc.collection.as_mut().unwrap().removals = Some(of_no_request("2026-11"));
        let text = include_str!("../../../core/tests/golden/stats.relay-1.json");
        let mut stats: StatsRelayDoc = serde_json::from_str(text).unwrap();
        stats.missing = word("removals.deleted", MissingWord::NotMeasured);
        let months = stats.removals.as_mut().unwrap();
        months.insert(0, of_no_request("2026-10"));

        let found = rows(&page(Removed::months(&doc, Some(&stats)), &[]));
        assert!(found[0].starts_with("2026-11|0|2,611|340|"), "{found:?}");
        let older = "2026-10|0|2,611|not measured by this installation|";
        assert!(found[1].starts_with(older), "{found:?}");
        let found = rows(&page(Removed::months(&doc, None), &[]));
        let last = "2026-11|0|2,611|not collected|";
        assert!(found[0].starts_with(last) && found.len() == 1, "{found:?}");
    }

    // Property: a bucket of the arrival delay is in the part that its start is in, a part is a share of the events of its
    // month, the newest month is first, and with no bucket there is no block. Source of truth: by hand.
    #[test]
    fn delays_add_up_by_month() {
        let bucket = |month: &str, from_ms, to_ms, events| ArrivalDelay {
            month: month.to_owned(),
            from_ms,
            to_ms,
            events,
        };
        let buckets = [
            bucket("2026-10", 0, 1, 8),
            bucket("2026-11", 0, 1, 50),
            bucket("2026-11", 1, 2, 10),
            bucket("2026-11", 512, 1_024, 15),
            bucket("2026-11", 1_024, 2_048, 20),
            bucket("2026-11", 65_536, 131_072, 5),
        ];
        let found = rows(&collection(&[], &buckets));
        assert_eq!(found[0], "2026-11|50.0 %|25.0 %|20.0 %|5.0 %|100|");
        assert_eq!(found[1], "2026-10|100.0 %|0 %|0 %|0 %|8|");
        assert!(!collection(&[], &[]).to_string().contains("Arrival delay"));
    }

    // Property: the tab of the documents leaves room for the rest of its page under 100 KB with a document of the characters
    // that take the most bytes in the HTML, which declares every NIP number and has no field of the one before; what is
    // left out is counted. Source of truth: docs/spec/web.md#speed.
    #[test]
    fn the_largest_document_has_its_budget() {
        const REST: usize = 20_000;
        let document = |start: &str| -> Json {
            let field = |n: usize| {
                (
                    format!("{start}{n:03}{}", "<".repeat(45)),
                    Json::from("<".repeat(1_000)),
                )
            };
            Json::Object((0..1_000).map(field).collect())
        };
        let (now, before) = (document("a"), document("b"));
        let every: Vec<u16> = (0..=u16::MAX).collect();
        let nips = cells::nips(Some(&every), &[]).unwrap();
        let (shown, is_cut) = lines(&serde_json::to_string_pretty(&now).unwrap());
        assert!(is_cut);
        assert_eq!(lines("{\n}"), ("{\n}".to_owned(), false));
        let changed = changed(&now, &before);
        let left = 2_000 - changed.rows.len();
        let version = |n: i64| Version {
            sha256: "ab".repeat(32),
            first: fmt::moment(n, To::Second),
            last: fmt::moment(n, To::Second),
        };
        let page = Html::of(&Documents {
            none: None,
            fetched: None,
            declared: vec![(Html::text("declares NIPs"), nips)],
            text: Some(shown),
            is_cut,
            json: Some("/v1/relays/wss/r.example/-/nip11/ab".to_owned()),
            changed: Some(("2026-12-09".to_owned(), changed)),
            versions: (0..i64::from(DEFAULT_LIMIT)).map(version).collect(),
            is_first: true,
            pager: Html::default(),
        });
        let page = page.as_str();
        assert!(page.len() < 100_000 - REST, "{}", page.len());
        for more in [65_476, left] {
            let more = format!("{} more", fmt::number(more));
            assert!(page.contains(&more), "{more}: {page}");
        }
        assert_eq!(page.matches("nip11/ab\">the JSON</a>").count(), 2);
    }
}
