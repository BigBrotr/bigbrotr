//! `/status`, the operator screen (docs/spec/web.md#status): the first screen of `bigbrotr status`, then its parts, each
//! number a field of `bigbrotr.status/1`. A part is drawn from the last status row of its role, and says so when the
//! role gives no sign of life.

use std::sync::Arc;

use askama::Template;
use axum::Extension;
use axum::extract::State;
use bigbrotr_core::doc::{
    Alert, AlertSeverity, CensusStatus, CollectStatus, Delivery, Disk, HeavyState, Last,
    MaintainStatus, RankSurface, RoleState, StatusDoc, StatusHoursDoc, VerdictState,
};
use bigbrotr_query::status::{PRUNE, ScreenLine, stages};
use serde::Serialize;

use super::blocks::Source;
use super::chart::Tables;
use super::fmt::{self, To};
use super::head::Context;
use super::html::Html;
use super::movement::{Movement, movement};
use super::page::{Page, Place};
use super::state::{self, Lens};
use crate::http::params::{self, Params};
use crate::http::{App, Problem};

pub(super) const PATH: &str = Place::Status.path();
const JSON: &str = "/v1/status";

/// `GET /status`; `refresh=off`: the page without its script.
pub(super) async fn status(
    State(app): State<Arc<App>>,
    Extension(context): Extension<Context>,
    tables: Tables,
    mut p: Params,
) -> Result<Html, Problem> {
    p.one("tables", params::word::<String>);
    let last = p.one("last", params::word::<Last>).unwrap_or_default();
    let refresh = p.one("refresh", |word| match word {
        "off" => Ok(()),
        _ => Err("the one value is off".to_owned()),
    });
    p.done()?;
    let doc = app.status().await?;
    // the page says what holds now also while this read fails
    let hours = app.installation.hours(last).await.ok();
    let lines = app.installation.screen(&doc);
    let shown = Shown {
        refresh: refresh.is_none(),
        tables,
        hours: hours.as_ref(),
    };
    Ok(page(context, &doc, &lines, &shown))
}

/// How the reader asked for the page, and what went before now.
#[derive(Clone, Copy, Default)]
pub struct Shown<'a> {
    /// The page fetches itself again.
    pub refresh: bool,
    pub tables: Tables,
    /// `None`: it could not be read.
    pub hours: Option<&'a StatusHoursDoc>,
}

impl Shown<'_> {
    /// The page with another span, or with the refresh turned.
    fn to(&self, last: &str, refresh: bool) -> String {
        let last = Some(last)
            .filter(|last| *last != "day")
            .map(|last| format!("last={last}"));
        let off = (!refresh).then(|| "refresh=off".to_owned());
        let query: Vec<String> = last.into_iter().chain(off).collect();
        match query.as_slice() {
            [] => PATH.to_owned(),
            query => format!("{PATH}?{}", query.join("&")),
        }
    }
}

/// The page of `doc`, whose first screen has `lines`.
pub fn page(
    mut context: Context,
    doc: &StatusDoc,
    lines: &[ScreenLine],
    shown: &Shown<'_>,
) -> Html {
    context.verdict = Some(doc.verdict.clone());
    let verdict = word(&doc.verdict.state);
    let title = match &doc.verdict.reason {
        Some(reason) => format!("{verdict} · {reason} · Status"),
        None => format!("{verdict} · Status"),
    };
    let firing: Vec<&Alert> = doc.alerts.iter().chain(&doc.warnings).flatten().collect();
    let calm = doc.verdict.state == VerdictState::Ok;
    let first = Summary::of(lines, calm);
    let r = &doc.roles;
    let tick = |state, age_s: u64| {
        let age_ms = i64::try_from(age_s.saturating_mul(1000)).unwrap_or(i64::MAX);
        let at_ms = doc.as_of_ms.saturating_sub(age_ms);
        Tick {
            state,
            at_ms,
            prunes: false,
        }
    };
    let collects = r.collect.as_ref().is_some_and(|c| c.state.runs());
    let movement = shown
        .hours
        .map(|hours| movement(hours, collects, |last| shown.to(last, shown.refresh)));
    let last = shown
        .hours
        .map_or("day".to_owned(), |hours| word(&hours.last));
    let sources = [
        Source {
            as_of: Some(fmt::instant(doc.as_of_ms, To::Second)),
            json: context.json(JSON.to_owned()),
            ..Source::new(&["bigbrotr.status/1"], doc.as_of_ms)
        },
        Source {
            json: context.json(format!("{JSON}/hours?last={last}")),
            ..Source::new(&["bigbrotr.status.hours/1"], doc.as_of_ms)
        },
    ];
    let collect = r.collect.as_ref().map(|c| {
        let tick = Tick {
            prunes: prunes(c),
            ..tick(c.state, c.heartbeat_age_s)
        };
        (tick, c)
    });
    let maintain = r
        .maintain
        .as_ref()
        .map(|m| (tick(m.state, m.heartbeat_age_s), m));
    let of_maintain = maintain.map(|(tick, _)| tick);
    Html::of(&StatusPage {
        page: Page {
            tables: shown.tables,
            numbers: movement
                .iter()
                .flat_map(|m| &m.charts)
                .map(|moved| moved.chart.numbers.clone())
                .collect(),
            sources: sources.into(),
            title,
            alone: true,
            place: Some(Place::Status),
            as_of_ms: Some(doc.as_of_ms),
            script: shown.refresh,
            cli: Some("bigbrotr status".to_owned()),
            context,
            ..Page::default()
        },
        refresh: shown.refresh,
        other: shown.to(&last, !shown.refresh),
        movement,
        is_welcome: !first.tries.is_empty(),
        summary: first_block(&first, doc),
        first,
        is_explained: firing
            .iter()
            .any(|alert| Some(&alert.name) == doc.verdict.reason.as_ref()),
        firing,
        // maintain writes the disk where no collect is to run, and before the first row nothing is old
        disk: collect
            .map(|(tick, _)| tick)
            .or(of_maintain)
            .unwrap_or(tick(RoleState::Running, 0)),
        collect,
        census: r
            .census
            .as_ref()
            .map(|c| (tick(c.state, c.heartbeat_age_s), c)),
        maintain,
        roles: roles(doc),
        doc,
    })
}

/// The first screen in the order of the command, but the verdict, which stands above it.
struct Summary<'a> {
    verdict: Option<&'a ScreenLine>,
    lines: Vec<&'a ScreenLine>,
    /// The commands to try, which end the screen in the first hours.
    tries: Vec<&'a String>,
}

impl<'a> Summary<'a> {
    /// With a verdict that is not `ok`, what fires stands under the verdict and not among the lines.
    fn of(lines: &'a [ScreenLine], calm: bool) -> Summary<'a> {
        let mut verdict = None;
        let mut kept = Vec::new();
        let mut of_alerts = false;
        for line in lines {
            // a line with no label goes on with the one before
            if !line.label.is_empty() {
                of_alerts = matches!(line.label.as_str(), "alerts" | "warnings");
            }
            match line.label.as_str() {
                "verdict" => verdict = Some(line),
                // the links to the parts stand under the lines
                "more" => {}
                _ if of_alerts && !calm => {}
                _ => kept.push(line),
            }
        }
        let first = kept.iter().position(|line| line.label == "try");
        let tries = kept.split_off(first.unwrap_or(kept.len()));
        Summary {
            verdict,
            lines: kept,
            tries: tries.iter().flat_map(|l| &l.groups).flatten().collect(),
        }
    }
}

impl Summary<'_> {
    /// The facts of the verdict behind its word: `RoleDown: collect: …`. The alert that gave the verdict stands in the
    /// table under it, so they are for a verdict with no such row.
    fn why(&self) -> &[String] {
        let facts = self.verdict.and_then(|line| line.groups.first());
        facts.and_then(|facts| facts.get(1..)).unwrap_or_default()
    }

    fn fix(&self) -> &[String] {
        self.verdict.map_or(&[], |line| &line.fix)
    }
}

/// The last status row of a role: its state and its time.
#[derive(Clone, Copy)]
struct Tick {
    state: RoleState,
    at_ms: i64,
    /// A prune has collect wait, which writes no row until it goes on.
    prunes: bool,
}

impl Tick {
    /// Since when a role that is to run gives no sign of life.
    fn silent(&self) -> Option<Html> {
        (self.state == RoleState::Stale).then(|| fmt::instant(self.at_ms, To::Second))
    }
}

/// Since when a role runs, and its last sign of life: the first screen has its state and its numbers.
struct Role {
    name: &'static str,
    since: Html,
    age: Html,
    /// A prune has it wait, so that sign can be old.
    prunes: bool,
}

/// Whether a prune has collect wait.
fn prunes(collect: &CollectStatus) -> bool {
    collect.held_by.as_deref() == Some(PRUNE)
}

fn roles(doc: &StatusDoc) -> Vec<Role> {
    let r = &doc.roles;
    let role = |name, since_ms, age_s: u64| Role {
        name,
        since: fmt::instant(since_ms, To::Second),
        age: fmt::quantity(&fmt::count(age_s), "s"),
        prunes: false,
    };
    let of = [
        r.collect.as_ref().map(|c| Role {
            prunes: prunes(c),
            ..role("collect", c.since_ms, c.heartbeat_age_s)
        }),
        r.census
            .as_ref()
            .map(|c| role("census", c.since_ms, c.heartbeat_age_s)),
        r.serve
            .as_ref()
            .map(|s| role("serve", s.since_ms, s.heartbeat_age_s)),
        r.maintain
            .as_ref()
            .map(|m| role("maintain", m.since_ms, m.heartbeat_age_s)),
    ];
    of.into_iter().flatten().collect()
}

/// The state of a role beside its lens: a role that was stopped is off, one that went away is down; one that is late
/// lives.
fn role_state(state: RoleState) -> Html {
    let lens = match state {
        RoleState::Running | RoleState::Idle => Lens::Ok,
        RoleState::Paused | RoleState::Late => Lens::Part,
        RoleState::Stopped => Lens::Off,
        RoleState::Stale => Lens::Down,
    };
    state::lens(lens, &word(&state))
}

/// The state word of a line of the first screen; `no state`: the role has not given one yet.
fn shown_state(shown: &str) -> Html {
    let known = [
        RoleState::Running,
        RoleState::Idle,
        RoleState::Paused,
        RoleState::Stopped,
        RoleState::Late,
        RoleState::Stale,
    ];
    let state = known.into_iter().find(|state| word(state) == shown);
    state.map_or_else(|| state::lens(Lens::Unknown, shown), role_state)
}

/// A word of a closed list, as the document writes it.
fn word<T: Serialize>(value: &T) -> String {
    let value = serde_json::to_value(value).unwrap_or_default();
    value.as_str().unwrap_or_default().to_owned()
}

/// A fact of the first screen. `how: https://…`, which the command writes for a page of the documentation, is a link.
fn fact(fact: &str) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"how: <a href="{{ address }}">{{ address }}</a>"#,
        ext = "html"
    )]
    struct How<'a> {
        address: &'a str,
    }
    match fact.strip_prefix("how: ") {
        Some(address) if address.starts_with("https://") && !address.contains(' ') => {
            Html::of(&How { address })
        }
        _ => marked(fact),
    }
}

/// The first screen of `doc` as one block.
fn first_block(first: &Summary<'_>, doc: &StatusDoc) -> Html {
    #[derive(Template)]
    #[template(path = "status-first.html")]
    struct First<'a> {
        first: &'a Summary<'a>,
        nothing_stored: bool,
    }
    Html::of(&First {
        first,
        nothing_stored: doc.stored.is_none(),
    })
}

#[derive(Template)]
#[template(path = "status.html")]
struct StatusPage<'a> {
    page: Page,
    /// The page loads the script, which fetches it again every 10 s.
    refresh: bool,
    /// The page with the refresh turned.
    other: String,
    movement: Option<Movement>,
    /// The first hours: the summary leads.
    is_welcome: bool,
    first: Summary<'a>,
    /// The lines of the first screen.
    summary: Html,
    /// The firing alerts, then the firing warnings.
    firing: Vec<&'a Alert>,
    /// The table of the firing alerts has the reason of the verdict.
    is_explained: bool,
    /// The row that has the disk.
    disk: Tick,
    collect: Option<(Tick, &'a CollectStatus)>,
    census: Option<(Tick, &'a CensusStatus)>,
    maintain: Option<(Tick, &'a MaintainStatus)>,
    roles: Vec<Role>,
    doc: &'a StatusDoc,
}

impl StatusPage<'_> {
    fn verdict(&self) -> Html {
        state::verdict(self.doc.verdict.state)
    }

    /// A number that is not known yet.
    fn dash(&self) -> Html {
        Html::text("—")
    }

    /// The relays with one health.
    fn relays_of(&self, health: &str) -> Option<String> {
        self.page
            .context
            .to("/relays", &format!("?health={health}"))
    }

    /// The document says nothing of the files: this serve does not see the install folder.
    fn is_config_unknown(&self) -> bool {
        self.doc.config_applied.is_none() && self.doc.generated_current.is_none()
    }

    fn is_refreshing(&self) -> bool {
        self.refresh
    }

    /// The limit that all relays share, when it sets the end: then the days are the least that history takes
    /// (docs/spec/flow.md#history-days).
    fn shared_limit(&self, c: &CollectStatus) -> Option<&'static str> {
        (c.history.end.as_deref()).and_then(stages::shared_limit)
    }

    fn share(&self, ratio: &f64) -> Html {
        fmt::share(*ratio)
    }

    /// `34.7`, a rate of a second.
    fn rate(&self, rate: &f64) -> Html {
        fmt::said(&format!("{rate:.1}"))
    }

    fn size(&self, bytes: &u64) -> Html {
        fmt::bytes(*bytes)
    }

    /// A time of the last minute; `none`: what is said of a minute that had none.
    fn seconds(&self, seconds: &Option<f64>, none: &str) -> Html {
        let collect = self.doc.roles.collect.as_ref();
        match seconds {
            Some(s) => fmt::quantity(&format!("{s:.2}"), "s"),
            None if collect.is_some_and(|c| c.is_measured(self.doc.as_of_ms)) => {
                state::unknown(none)
            }
            None => state::unknown("not measured yet"),
        }
    }

    fn count(&self, n: &Option<u32>) -> Html {
        n.map_or_else(|| self.dash(), fmt::number)
    }

    fn bytes(&self, n: &Option<u64>) -> Html {
        n.map_or_else(|| self.dash(), fmt::bytes)
    }

    fn at(&self, ms: &i64) -> Html {
        fmt::instant(*ms, To::Second)
    }

    fn severity(&self, severity: &AlertSeverity) -> Html {
        state::lens(
            match severity {
                AlertSeverity::Critical => Lens::Down,
                AlertSeverity::Warn => Lens::Part,
            },
            &word(severity),
        )
    }

    fn word<T: Serialize>(&self, value: &T) -> String {
        word(value)
    }

    /// The stages between a socket and a reader, each with its own p95, and what a minute with none of its events says: the
    /// last one is of live events alone, and history can come in all the same.
    fn stages(&self) -> [(&'static str, Option<f64>, &'static str); 5] {
        const NONE: &str = "no event in the last minute";
        let lag = &self.doc.lag;
        [
            ("socket → admitted", lag.admit_s, NONE),
            ("admitted → epoch closed", lag.epoch_s, NONE),
            ("epoch → chain acknowledged", lag.chain_s, NONE),
            ("acknowledged → derived", lag.derived_s, NONE),
            (
                "receive → queryable",
                lag.live_p95_s,
                "no live event in the last minute",
            ),
        ]
    }

    /// The collected relays by what collect does with them now.
    fn contacts(&self, c: &CollectStatus) -> [(&'static str, u32, &'static str); 10] {
        let r = &c.relays;
        let backoff = "the connection failed; the next try waits longer each time";
        let paused = "the host refused, and is asked again when its pause ends";
        let revisit = "beyond the live budget, the cap of an address or the traffic limit";
        let revisits = r.beyond_live_budget.saturating_add(r.beyond_traffic);
        let probe = "no live connection; the next probe asks again";
        let spent = "the shared budget of new connections is spent; the next one comes in minutes";
        [
            ("live", r.live, "an open live subscription"),
            ("connecting", r.connecting, ""),
            ("without a new connection", r.spent, spent),
            ("in backoff", r.backoff, backoff),
            ("waiting (rate limit)", r.paused, paused),
            (
                "refuse this installation",
                r.refusing,
                "refused rounds for days",
            ),
            ("read each hour or each day", revisits, revisit),
            ("let only a known key read", r.no_live.auth_required, probe),
            (
                "refuse a question for all events",
                r.no_live.broad_filters_refused,
                probe,
            ),
            ("blocked the last live question", r.no_live.blocked, probe),
        ]
    }

    /// Each word of the health, its text and its count.
    fn health(&self, c: &CensusStatus) -> [(Lens, &'static str, &'static str, Option<u32>); 3] {
        let r = &c.relays;
        let unknown = "not checked yet, or not sure";
        [
            (Lens::Ok, "up", "up", r.up),
            (Lens::Down, "down", "down", r.down),
            (Lens::Unknown, "unknown", unknown, r.unknown),
        ]
    }

    fn guards(&self, d: &Disk) -> [(&'static str, u64, &'static str); 3] {
        let history =
            "history, audit, imports, rebuilds, compaction, the ranking, the monthly statistics";
        let collection = "every live subscription, the daily statistics; no epoch is lost";
        [
            ("history", d.history_guard_bytes, history),
            ("collection", d.collection_guard_bytes, collection),
            ("engine", d.refuse_bytes, "ClickHouse refuses inserts"),
        ]
    }

    /// The engines, whose use of the memory no status row holds, with their shares.
    fn engines(&self) -> [(&'static str, u64); 2] {
        let m = &self.doc.memory;
        [
            ("clickhouse", m.clickhouse.limit_bytes),
            ("postgres", m.postgres.limit_bytes),
        ]
    }

    fn deliveries(&self) -> [(&'static str, Option<&Delivery>); 2] {
        let doc = self.doc;
        [
            ("notify", doc.notify.as_ref()),
            ("heartbeat", doc.heartbeat.as_ref()),
        ]
    }

    /// A heavy migration waits for its command.
    fn asks(&self, state: &HeavyState) -> bool {
        matches!(state, HeavyState::Waiting | HeavyState::Failed)
    }
}

/// A fact of the first screen, with the signs of the page in place of those of a terminal: `!` a value past its
/// threshold, `✗` a failure.
fn marked(fact: &str) -> Html {
    #[derive(Template)]
    #[template(
        source = r##"{% for (sign, text) in parts %}{% if let Some((name, word)) = sign %}<svg class="mark sign {{ name }}" viewBox="0 0 12 12" width="12" height="12" aria-hidden="true" focusable="false"><use href="#s-mark-{{ name }}"/></svg><span class="sr">{{ word }}</span>{% else %}{{ text }}{% endif %}{% endfor %}"##,
        ext = "html"
    )]
    struct Marked {
        parts: Vec<(Option<(&'static str, &'static str)>, Html)>,
    }
    let mut parts = Vec::new();
    for (i, piece) in fact.split(' ').enumerate() {
        if i > 0 {
            parts.push((None, Html::text(" ")));
        }
        let sign = match piece {
            "!" => Some(("warn", "past its threshold")),
            "✗" => Some(("err", "failed")),
            _ => None,
        };
        parts.push((sign, fmt::said(piece)));
    }
    Html::of(&Marked { parts })
}
