//! `/status`, the operator screen (docs/spec/web.md#status): the first screen of `bigbrotr status`, then its parts, each
//! number a field of `bigbrotr.status/1`. A part is drawn from the last status row of its role, and says so when the
//! role gives no sign of life.

use std::sync::Arc;

use askama::Template;
use axum::Extension;
use axum::extract::State;
use bigbrotr_core::doc::{
    Alert, AlertSeverity, CensusStatus, CollectStatus, Delivery, HeavyState, MaintainStatus,
    RoleState, StatusDoc, VerdictState,
};
use bigbrotr_query::status::{PRUNE, ScreenLine};
use serde::Serialize;

use super::blocks::Source;
use super::fmt::{self, To};
use super::head::Context;
use super::html::Html;
use super::page::{Page, Place};
use super::state::{self, Lens};
use crate::http::{App, Problem, params::Params};

pub(super) const PATH: &str = "/status";
const JSON: &str = "/v1/status";

/// `GET /status`; `refresh=off`: the page without its script.
pub(super) async fn status(
    State(app): State<Arc<App>>,
    Extension(context): Extension<Context>,
    mut p: Params,
) -> Result<Html, Problem> {
    let refresh = p.one("refresh", |word| match word {
        "off" => Ok(()),
        _ => Err("the one value is off".to_owned()),
    });
    p.done()?;
    let doc = app.installation.status().await?;
    let lines = app.installation.screen(&doc);
    Ok(page(context, &doc, &lines, refresh.is_none()))
}

/// The page of `doc`, whose first screen has `lines`.
pub fn page(mut context: Context, doc: &StatusDoc, lines: &[ScreenLine], refresh: bool) -> Html {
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
    Html::of(&StatusPage {
        page: Page {
            title,
            alone: true,
            place: Some(Place::Status),
            as_of_ms: Some(doc.as_of_ms),
            no_events: doc.seen.is_none(),
            script: refresh,
            json: vec![JSON.to_owned()],
            cli: Some("bigbrotr status".to_owned()),
            context,
            ..Page::default()
        },
        refresh,
        summary: first_block(&first, doc),
        first,
        firing,
        collect: r.collect.as_ref().map(|c| {
            let prunes = c.held_by.as_deref() == Some(PRUNE);
            (
                Tick {
                    prunes,
                    ..tick(c.state, c.heartbeat_age_s)
                },
                c,
            )
        }),
        census: r
            .census
            .as_ref()
            .map(|c| (tick(c.state, c.heartbeat_age_s), c)),
        maintain: r
            .maintain
            .as_ref()
            .map(|m| (tick(m.state, m.heartbeat_age_s), m)),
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
    /// The facts of the verdict behind its word: `RoleDown: collect: …`.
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

    fn source(&self) -> Html {
        source(self.at_ms)
    }
}

/// The source line of a block of the status rows.
fn source(at_ms: i64) -> Html {
    Source {
        as_of: Some(fmt::instant(at_ms, To::Second)),
        json: Some(JSON.to_owned()),
        ..Source::new(&["PostgreSQL: status rows"], at_ms)
    }
    .into()
}

/// One row of the table of the roles.
struct Role {
    name: &'static str,
    state: Html,
    since: Html,
    age: Html,
    now: Vec<Html>,
}

fn roles(doc: &StatusDoc) -> Vec<Role> {
    let r = &doc.roles;
    let role = |name, state, since_ms, age_s: u64, now| Role {
        name,
        state: role_state(state),
        since: fmt::instant(since_ms, To::Second),
        age: fmt::quantity(&fmt::count(age_s), "s"),
        now,
    };
    let collect = r.collect.as_ref().map(|c| {
        let live = match c.held_by.as_deref() {
            Some(PRUNE) => "waits for a prune".to_owned(),
            _ => format!("{} relays live", fmt::count(c.relays.live.into())),
        };
        role(
            "collect",
            c.state,
            c.since_ms,
            c.heartbeat_age_s,
            vec![fmt::said(&live)],
        )
    });
    let census = r.census.as_ref().map(|c| {
        let last = c.last_check_ms.map(|at| time_of("last check", at));
        role(
            "census",
            c.state,
            c.since_ms,
            c.heartbeat_age_s,
            last.into_iter().collect(),
        )
    });
    let serve = r.serve.as_ref().map(|s| {
        let now = [
            s.listen.clone(),
            word(&s.access_mode),
            format!("{} requests", fmt::count(s.requests)),
        ];
        let now = now.iter().map(|fact| fmt::said(&fmt::visible(fact)));
        role(
            "serve",
            s.state,
            s.since_ms,
            s.heartbeat_age_s,
            now.collect(),
        )
    });
    let maintain = r.maintain.as_ref().map(|m| {
        let next = m.next.first();
        let next = next.map(|job| time_of(&format!("next: {}", fmt::visible(&job.job)), job.at_ms));
        role(
            "maintain",
            m.state,
            m.since_ms,
            m.heartbeat_age_s,
            next.into_iter().collect(),
        )
    });
    [collect, census, serve, maintain]
        .into_iter()
        .flatten()
        .collect()
}

/// `last check 2026-12-09 10:40:02 UTC`.
fn time_of(words: &str, at_ms: i64) -> Html {
    #[derive(Template)]
    #[template(source = "{{ words }} {{ at }}", ext = "html")]
    struct TimeOf<'a> {
        words: &'a str,
        at: Html,
    }
    let at = fmt::instant(at_ms, To::Second);
    Html::of(&TimeOf { words, at })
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

/// The first screen of `doc` as one block: `lines` are its words.
pub(super) fn first_screen(lines: &[ScreenLine], doc: &StatusDoc) -> Html {
    first_block(
        &Summary::of(lines, doc.verdict.state == VerdictState::Ok),
        doc,
    )
}

fn first_block(first: &Summary<'_>, doc: &StatusDoc) -> Html {
    #[derive(Template)]
    #[template(path = "status-first.html")]
    struct First<'a> {
        first: &'a Summary<'a>,
        nothing_stored: bool,
        source: Html,
    }
    Html::of(&First {
        first,
        nothing_stored: doc.seen.is_none(),
        source: source(doc.as_of_ms),
    })
}

#[derive(Template)]
#[template(path = "status.html")]
struct StatusPage<'a> {
    page: Page,
    /// The page loads the script, which fetches it again every 10 s.
    refresh: bool,
    first: Summary<'a>,
    /// The lines of the first screen.
    summary: Html,
    /// The firing alerts, then the firing warnings.
    firing: Vec<&'a Alert>,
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

    fn is_refreshing(&self) -> bool {
        self.refresh
    }

    fn source(&self) -> Html {
        source(self.doc.as_of_ms)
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

    fn seconds(&self, seconds: &Option<f64>) -> Html {
        match seconds {
            Some(s) => fmt::quantity(&format!("{s:.2}"), "s"),
            None => self.dash(),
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

    /// The stages between a socket and a reader, each with its own p95.
    fn stages(&self) -> [(&'static str, Option<f64>); 5] {
        let lag = &self.doc.lag;
        [
            ("socket → admitted", lag.admit_s),
            ("admitted → epoch closed", lag.epoch_s),
            ("epoch → chain acknowledged", lag.chain_s),
            ("acknowledged → derived", lag.derived_s),
            ("receive → queryable", lag.live_p95_s),
        ]
    }

    /// The collected relays by what collect does with them now.
    fn contacts(&self, c: &CollectStatus) -> [(&'static str, u32, &'static str); 6] {
        let r = &c.relays;
        let backoff = "the connection failed; the next try waits longer each time";
        let paused = "the host refused, and is asked again when its pause ends";
        let revisit = "beyond the live budget or the cap of an address";
        [
            ("live", r.live, "an open live subscription"),
            ("connecting", r.connecting, ""),
            ("in backoff", r.backoff, backoff),
            ("waiting (rate limit)", r.paused, paused),
            (
                "refuse this installation",
                r.refusing,
                "refused rounds for days",
            ),
            ("daily revisit only", r.beyond_live_budget, revisit),
        ]
    }

    fn health(&self, c: &CensusStatus) -> [(Lens, &'static str, Option<u32>); 3] {
        let r = &c.relays;
        [
            (Lens::Ok, "up", r.up),
            (Lens::Down, "down", r.down),
            (Lens::Unknown, "not checked yet", r.unknown),
        ]
    }

    fn guards(&self) -> [(&'static str, u64, &'static str); 3] {
        let d = &self.doc.disk;
        let history = "history, audit, import, rebuilds, compaction";
        let collection = "every live subscription; no epoch is lost";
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
