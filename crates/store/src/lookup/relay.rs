//! One relay (docs/spec/api.md#res-relay): the registry row and the status row of collect from PostgreSQL, the
//! aliases from the relay map, the sessions from `bb.session`, and the census evidence of `evidence`.
//! An alias address has no measurements: it is never contacted.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{
    Announced, Asked, Discovered, Health, HealthDay, Latency, Latest, Limited, LimitedRounds, Live,
    Missing, MissingWord, OpenSuccess, Pace, PaceFields, Received, Refused, RefusedBy, RelayAlert,
    RelayDoc, RelayFormat, RelayLinks, RelayState, RuleError, Sockets, Vantage,
};
use bigbrotr_core::pace::{LIVE_OPEN_READ_S, OPEN_READ_S, host_part};
use bigbrotr_core::relay_state::{LIMITED_503_MS, Words};
use bigbrotr_core::retry;
use bigbrotr_core::time::Date;
use bigbrotr_core::unix_ms;
use bigbrotr_core::url::RelayUrl;
use serde::Deserialize;

use super::check;
use super::collection::Collections;
use super::evidence::{self, DAY_MS, Facts, Rows, WEEK_MS};
use super::others;
use super::registry::{self, Collect, Registered, Relays};
use super::{Door, LookupError, Reads};
use crate::census::StoredRound;
use crate::migrations::view;
use crate::pg::Again;
use crate::pg::rows::relay_status::{self, Socket};
use crate::writer::{COLLECT_METHOD, Families};
use crate::{Error, Store, ch_error};

/// The interval of a `dormant` relay and of an `active` one under the 403 rule: once a day.
const DAILY_S: u32 = 86_400;
/// The census does not run when its heartbeat is older than 3 of its ticks (docs/spec/flow.md#status).
const CENSUS_STALE_MS: i64 = 30_000;
/// `SeenOnNoOtherHigh` fires above this share (start value, docs/spec/flow.md#alerts).
pub const SEEN_ON_NO_OTHER_HIGH: f64 = 0.25;
/// `ListedRelayDown` fires when a listed relay has given no answer this long (docs/spec/flow.md#alerts).
pub const LISTED_DOWN_HOLD_S: u64 = 300;
/// `CertificateExpiring` fires this long before the certificate ends (docs/spec/census.md#reading).
const EXPIRING_MS: i64 = 14 * DAY_MS;
/// The closed UTC days of `health_days` (docs/spec/api.md#res-relay).
const HEALTH_DAYS: u32 = 30;

/// The document of the relay of `url` at `now_ms`, for an installation whose collect is `collect`, with the `collection`
/// of `collections`.
pub(super) async fn relay(
    door: Door<'_>,
    url: &RelayUrl,
    collect: &Collect,
    now_ms: i64,
    collections: Option<&Collections>,
) -> Result<RelayDoc, LookupError> {
    door.finds(url)?;
    let reads = Reads::of(door).await?;
    let store = door.store;
    let r = registry::one(store, url.as_str())
        .await?
        .ok_or(LookupError::NoRelay)?;
    let as_of_ms = reads.as_of().await?;
    let collected = r.is_collected(collect);
    let sessions = Sessions::read(&reads, r.id, now_ms).await?;
    let vantage = vantage(Store::newest_round(&door.clickhouse()).await?);
    let host_active = registry::active_on(store, r.host.0).await?;
    let mut missing = Vec::new();
    if !collected {
        missing.push(("live".to_owned(), MissingWord::NotCollected));
        missing.push(("collection".to_owned(), MissingWord::NotCollected));
    }
    if r.census_at_ms.is_none() {
        missing.insert(0, ("health".to_owned(), MissingWord::NotMeasured));
    }
    let collection = collections.filter(|_| collected).map(|c| c.object(r.id));
    let (collection, words) = collection.unzip();
    missing.extend(words.unwrap_or_default());
    let measured = if r.state == RelayState::Alias {
        Measured::none(vantage)?
    } else {
        Measured::read(
            &reads,
            &r,
            (url.port(), host_active),
            collect,
            vantage,
            &sessions,
            now_ms,
        )
        .await?
    };
    let mut alerts = alerts(&r, collect, now_ms);
    alerts.extend(measured.alerts);
    let health = health(
        &r,
        measured.facts.as_ref(),
        collect.host_plan(host_active).interval_s,
        now_ms,
    );
    let silent = health == Some(Health::Down) || r.state == RelayState::Dormant;
    let seen_up_by = match health {
        Some(Health::Down) => Some(others::seen_up(&reads, url, now_ms).await?),
        _ => None,
    };
    Ok(RelayDoc {
        format: RelayFormat::V1,
        url: r.url.clone(),
        relay_id: r.id,
        network: r.network,
        state: r.state,
        state_reason: r.state_reason.clone(),
        health,
        down_since_ms: r.silent_since_ms.filter(|_| silent),
        failing: measured
            .facts
            .as_ref()
            .and_then(Facts::failing)
            .filter(|_| health == Some(Health::Up)),
        seen_up_by,
        collected,
        class: r.class,
        aliases: aliases(&reads, &r.url).await?,
        twin: twin(store, &r.url).await?,
        alias_of: r.alias_of.clone(),
        discovered: Discovered {
            at_ms: r.discovered_ms,
            source: r.discovered_source.clone(),
        },
        refused: measured.refused,
        limited: measured.limited,
        pace: measured.pace,
        live: collected.then(|| sessions.live(&r)),
        received: sessions.received(),
        alerts,
        latest: measured.latest,
        tested_nips: measured.tested_nips,
        latency: measured.latency,
        health_days: measured.health_days,
        open_success: measured.open_success,
        asked: asked(store, &r, now_ms).await?,
        collection,
        missing: Missing(missing),
        links: RelayLinks {
            checks: format!("{}/-/checks", relay_path(&r.url)),
            nip11: format!("{}/-/nip11", relay_path(&r.url)),
            sessions: format!("{}/-/sessions", relay_path(&r.url)),
        },
        as_of_ms,
    })
}

/// The path of the document of the relay of the canonical URL `url`.
pub(super) fn relay_path(url: &str) -> String {
    format!("/v1/relays/{}", bigbrotr_core::url::relay_path(url))
}

/// The fields of the census evidence of the relay.
struct Measured {
    refused: Refused,
    limited: Limited,
    pace: Option<Pace>,
    latest: Latest,
    tested_nips: Vec<u16>,
    latency: Latency,
    open_success: OpenSuccess,
    health_days: Option<Vec<HealthDay>>,
    /// The alert facts that the census rows give.
    alerts: Vec<RelayAlert>,
    /// The census facts of the relay, for the health read rule.
    facts: Option<Facts>,
}

impl Measured {
    /// An address with no measurements: an alias.
    fn none(vantage: Vantage) -> Result<Measured, LookupError> {
        Ok(Measured {
            refused: Refused {
                last: "7d".to_owned(),
                count: 0,
                last_ms: None,
                paused_until_ms: None,
                since_ms: None,
                by: RefusedBy::default(),
                login_ms: None,
                words: None,
                answer: None,
            },
            limited: Limited::try_from(LimitedRounds {
                last: "24h".to_owned(),
                count: 0,
                answer: None,
            })
            .map_err(rule)?,
            pace: None,
            latest: Latest::default(),
            tested_nips: Vec::new(),
            latency: latency(None, vantage),
            open_success: OpenSuccess {
                last: "7d".to_owned(),
                attempted: 0,
                ok: 0,
                limited: 0,
                refused: 0,
                unknown: 0,
            },
            health_days: None,
            alerts: Vec::new(),
            facts: None,
        })
    }

    /// `host`: the port of the relay, and the `active` relays of its host.
    async fn read(
        reads: &Reads<'_>,
        r: &Registered,
        host: (u16, u64),
        collect: &Collect,
        vantage: Vantage,
        sessions: &Sessions,
        now_ms: i64,
    ) -> Result<Measured, LookupError> {
        let key = (r.id, r.host.0);
        let facts = evidence::facts(reads, &Rows::Relay(r.id, r.host.0), now_ms)
            .await?
            .pop();
        let latest = check::latest(reads, key, host.0).await?;
        // the rows from the last answered round that the 503 rule reads in the 7 days, and from the run of refusals
        let from = (now_ms - WEEK_MS - LIMITED_503_MS).min(r.refused_since_ms.unwrap_or(i64::MAX));
        let lines = evidence::lines(reads, key, from, now_ms).await?;
        let ch = reads.door.clickhouse();
        let rounds = Store::rounds_by(&ch, system_time(from), system_time(now_ms)).await?;
        let judged = evidence::judge(&rounds, &lines, now_ms)?;
        let words = r.words(
            judged.relay.refused_no_only,
            judged.relay.cf_mitigated,
            now_ms,
        );
        let (count, last_ms, answer) = evidence::refused(&lines, now_ms);
        let delivers = evidence::delivers(&rounds, &lines);
        let pace = pace(r, collect, words, &lines, (host.1, delivers))?;
        Ok(Measured {
            refused: Refused {
                last: "7d".to_owned(),
                count,
                last_ms,
                paused_until_ms: r.refused_until_ms.filter(|u| *u > now_ms),
                since_ms: r.refused_since_ms,
                by: evidence::refused_by(&lines, sessions.refused_7d(), now_ms),
                login_ms: sessions.login_ms(evidence::last_read(&lines)),
                words,
                answer,
            },
            limited: Limited::try_from(judged.limited).map_err(rule)?,
            pace,
            health_days: Some(health_days(reads, &r.url, now_ms).await?),
            alerts: census_alerts(reads, key, &latest, now_ms).await?,
            latest,
            tested_nips: evidence::tested_nips(facts.as_ref(), r.class),
            latency: latency(facts.as_ref(), vantage),
            open_success: judged.open_success,
            facts,
        })
    }
}

fn rule(e: RuleError) -> LookupError {
    LookupError::Row {
        view: "checks",
        detail: e.to_string(),
    }
}

fn latency(facts: Option<&Facts>, vantage: Vantage) -> Latency {
    Latency {
        last: "24h".to_owned(),
        checks: facts.map_or(0, |f| f.opens),
        open_p50_ms: facts.and_then(Facts::open_p50_ms),
        read_p50_ms: facts.and_then(Facts::read_p50_ms),
        vantage,
    }
}

/// Where the measurements come from, by the latest `rounds` row: the families whose canary passed, the geohash and
/// the AS of the egress (`null` when the round has none).
fn vantage(newest: Option<StoredRound>) -> Vantage {
    let row = newest.map(|r| r.row);
    let families = match row.as_ref().and_then(|r| r.families) {
        Some(Families::V4) => vec!["v4"],
        Some(Families::V6) => vec!["v6"],
        Some(Families::V4V6) => vec!["v4", "v6"],
        None => Vec::new(),
    };
    Vantage {
        families: families.into_iter().map(str::to_owned).collect(),
        geohash: row
            .as_ref()
            .map(|r| r.vantage.clone())
            .filter(|v| !v.is_empty()),
        asn: row.and_then(|r| r.vantage_asn),
    }
}

/// The census runs at `now_ms`: its heartbeat, read with `r`, is at most 3 ticks old.
fn census_runs(r: &Registered, now_ms: i64) -> bool {
    r.census_at_ms
        .is_some_and(|at| now_ms - at <= CENSUS_STALE_MS)
}

/// The health that a surface shows at `now_ms`, on a host with the interval `host_s`: the word of the census, or
/// `unknown` for an `active` relay when the census is late, or when the newest evidence of the relay is older than 3
/// times its longest interval; none with no census (docs/spec/api.md#conventions, Relay words). The relay list and the
/// relay show it alike.
pub(super) fn health(
    r: &Registered,
    facts: Option<&Facts>,
    host_s: u32,
    now_ms: i64,
) -> Option<Health> {
    r.census_at_ms?;
    if r.state != RelayState::Active {
        return Some(r.health);
    }
    let holds = facts
        .filter(|_| census_runs(r, now_ms))
        .is_some_and(|f| evidence_ms(r, f) >= Some(holds_from(r, f, host_s, now_ms)));
    Some(if holds { r.health } else { Health::Unknown })
}

/// From when on a message of a socket of collect can change the `health` of `r`, whose `facts` have no `live` row;
/// `None` when none can: the word does not hang on evidence, or there is some inside 3 times the interval outside a
/// pause, which a newer message leaves inside it.
pub(super) fn live_from(
    r: &Registered,
    facts: Option<&Facts>,
    host_s: u32,
    now_ms: i64,
) -> Option<i64> {
    if r.state != RelayState::Active || r.health == Health::Unknown || !census_runs(r, now_ms) {
        return None;
    }
    let no_row = Facts::default();
    let f = facts.unwrap_or(&no_row);
    let outside_a_pause = now_ms - 3 * i64::from(interval_s(r, host_s)) * 1_000;
    (evidence_ms(r, f) < Some(outside_a_pause)).then(|| holds_from(r, f, host_s, now_ms))
}

/// The newest evidence of `r`. The census does not check a `down` relay that collect reads, so the connections of
/// collect count for it alone.
fn evidence_ms(r: &Registered, f: &Facts) -> Option<i64> {
    let collect_ms = f.collect_ms.filter(|_| r.health == Health::Down);
    f.checked_ms.max(f.live_ms).max(collect_ms)
}

/// The longest interval of `r` outside a pause of its host, whose interval is `host_s`.
fn interval_s(r: &Registered, host_s: u32) -> u32 {
    if r.health == Health::Down {
        host_s.max(u32::try_from(retry::LATE_S).unwrap_or(u32::MAX))
    } else {
        host_s
    }
}

/// From when on evidence keeps the word of `r`: 3 times its longest interval before `now_ms`. The interval is at least
/// 24 h while the end of a pause of its host, or a check that the pause skipped, is newer than its evidence and than
/// its last contact.
fn holds_from(r: &Registered, f: &Facts, host_s: u32, now_ms: i64) -> i64 {
    let paused_ms = r.refused_until_ms.max(f.paused_ms);
    let contact_ms = f
        .last_ms
        .max(f.contact_ms.filter(|_| r.health == Health::Down));
    let mut longest_s = interval_s(r, host_s);
    if paused_ms > evidence_ms(r, f).max(contact_ms) {
        longest_s = longest_s.max(DAILY_S);
    }
    now_ms - 3 * i64::from(longest_s) * 1_000
}

/// The pace of the `open` + `read` check (docs/spec/api.md#res-relay, `pace`; docs/spec/census.md#cadence and
/// #host-part). `delivers`: the socket of collect does since the last check.
fn pace(
    r: &Registered,
    collect: &Collect,
    words: Option<Words>,
    lines: &[evidence::Line],
    (host_active, delivers): (u64, bool),
) -> Result<Option<Pace>, LookupError> {
    if matches!(r.state, RelayState::Alias | RelayState::Blocked) || !collect.holds(&r.url) {
        return Ok(None);
    }
    let refuses_403 = words.is_some_and(Words::daily);
    let base = match (r.state, r.health) {
        (RelayState::Dormant, _) => DAILY_S,
        (_, Health::Down) => {
            let wait = evidence::failed_run(lines)?
                .map_or(Duration::ZERO, |(n, span)| retry::failure(n, span, 0));
            u32::try_from(wait.as_secs().max(retry::FIRST_HOUR_MAX_S)).unwrap_or(u32::MAX)
        }
        _ if refuses_403 => DAILY_S,
        (_, Health::Up) if delivers => LIVE_OPEN_READ_S,
        _ => OPEN_READ_S,
    };
    // A dormant relay does not stand in the line of its host.
    let interval = match r.state {
        RelayState::Dormant => base,
        _ => base.max(collect.host_plan(host_active).interval_s),
    };
    Pace::try_from(PaceFields {
        interval_s: interval,
        base_interval_s: base,
        stretched: interval > base,
        host: r.host.1.clone(),
        host_active_relays: host_active,
        host_ceiling_per_h: host_part(collect.runs),
    })
    .map(Some)
    .map_err(rule)
}

/// The alert facts whose subject is the relay (docs/spec/api.md#res-relay, `alerts`), in the order of the rules of
/// docs/spec/flow.md#alerts.
fn alerts(r: &Registered, collect: &Collect, now_ms: i64) -> Vec<RelayAlert> {
    let mut out = Vec::new();
    if let Some(share) = r
        .seen_on_no_other
        .filter(|s| f64::from(*s) > SEEN_ON_NO_OTHER_HIGH)
    {
        // the status row holds the share since its last write
        out.push(RelayAlert {
            name: "SeenOnNoOtherHigh".to_owned(),
            since_ms: r.status_at_ms.unwrap_or_default(),
            value: format!("seen on no other {:.1}%", share * 100.0),
        });
    }
    let listed = matches!(collect.relays, Relays::List(_)) && collect.holds(&r.url);
    let since = r
        .silent_since_ms
        .filter(|_| listed && r.state == RelayState::Active);
    let firing = since.map(|s| s.saturating_add_unsigned(LISTED_DOWN_HOLD_S * 1000));
    if let Some(firing) = firing.filter(|f| *f <= now_ms) {
        out.push(RelayAlert {
            name: "ListedRelayDown".to_owned(),
            since_ms: firing,
            value: silent_word(r.health).to_owned(),
        });
    }
    out
}

/// What `ListedRelayDown` says of a listed relay with no answer since a failed round.
pub fn silent_word(health: Health) -> &'static str {
    match health {
        Health::Down => "down",
        Health::Up | Health::Unknown => "failing",
    }
}

/// The two census facts of `alerts` (docs/spec/census.md#reading): the certificate of `latest.ssl` that ends in less
/// than 14 days, an expired one included, then the newest change of the NIP-11 document when it is less than 24 h old.
async fn census_alerts(
    reads: &Reads<'_>,
    (relay, host): (u32, u32),
    latest: &Latest,
    now_ms: i64,
) -> Result<Vec<RelayAlert>, Error> {
    let mut out = Vec::new();
    let not_after = latest.ssl.as_ref().and_then(|c| c.not_after_ms);
    if let Some(end) = not_after.filter(|end| end - now_ms < EXPIRING_MS) {
        out.push(RelayAlert {
            name: "CertificateExpiring".to_owned(),
            since_ms: end - EXPIRING_MS,
            value: day_of(end).to_string(),
        });
    }
    // a row with no document says nothing of a change, so the row before is the last one that had a document
    let changed: Option<(i64, String)> = reads
        .query(
            "SELECT toUnixTimestamp64Milli(at) AS at_ms, lower(hex(assumeNotNull(doc))) AS doc \
             FROM (SELECT at, doc, doc_norm, \
                     lagInFrame(doc_norm) OVER (ORDER BY at ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS before \
                   FROM checks \
                   WHERE type = 'nip11' AND host = ? AND relay = ? AND method < ? AND doc IS NOT NULL) \
             WHERE doc_norm != before ORDER BY at DESC LIMIT 1",
        )
        .bind(host)
        .bind(relay)
        .bind(COLLECT_METHOD)
        .fetch_optional()
        .await
        .map_err(ch_error("read the NIP-11 changes of a relay"))?;
    if let Some((since_ms, value)) = changed.filter(|(at, _)| now_ms - at < DAY_MS) {
        out.push(RelayAlert {
            name: "Nip11Changed".to_owned(),
            since_ms,
            value,
        });
    }
    Ok(out)
}

/// The UTC day of an instant.
fn day_of(at_ms: i64) -> Date {
    Date::from_days(at_ms.div_euclid(DAY_MS))
}

/// One row of `bb.relay_health_day`.
#[derive(clickhouse::Row, Deserialize)]
struct DayRow {
    day: String,
    rounds: u16,
    answered: u16,
    limited: u16,
    failed: u16,
    refused: u16,
    unknown: u16,
    open_p50_ms: Option<u32>,
    read_p50_ms: Option<u32>,
}

/// The stored days of the relay `url` among the last `HEALTH_DAYS` UTC days before the day of `now_ms`, in day order. A
/// row whose outcomes are not its rounds is a problem, never a corrected count.
async fn health_days(
    reads: &Reads<'_>,
    url: &str,
    now_ms: i64,
) -> Result<Vec<HealthDay>, LookupError> {
    let today = day_of(now_ms);
    let rows: Vec<DayRow> = reads
        .query(&format!(
            "SELECT toString(h.day) AS day, rounds, answered, limited, failed, refused, unknown, open_p50_ms, read_p50_ms \
             FROM {} AS h WHERE h.day >= toDate(?) AND h.day < toDate(?) ORDER BY h.day",
            view("bb.relay_health_day", &[("relay", &format!("unhex('{}')", hex::encode(url)))])
        ))
        .bind(today.days_ago(HEALTH_DAYS).to_string())
        .bind(today.to_string())
        .fetch_all()
        .await
        .map_err(ch_error("read the health days of a relay"))?;
    rows.into_iter()
        .map(|r| {
            let outcomes = [r.answered, r.limited, r.failed, r.refused, r.unknown].map(u32::from);
            let sum: u32 = outcomes.iter().sum();
            if sum != u32::from(r.rounds) {
                return Err(LookupError::Row {
                    view: "bb.relay_health_day",
                    detail: format!(
                        "{}: {} rounds, but the outcomes add up to {sum}",
                        r.day, r.rounds
                    ),
                });
            }
            let [answered, limited, failed, refused, unknown] = outcomes;
            Ok(HealthDay {
                day: r.day,
                rounds: sum,
                answered,
                limited,
                failed,
                refused,
                unknown,
                open_p50_ms: r.open_p50_ms.map(u64::from),
                read_p50_ms: r.read_p50_ms.map(u64::from),
            })
        })
        .collect()
}

/// The day counters of the status row of `r` when they are of the UTC day of `now_ms`. An alias has none: an address
/// that became one keeps the row of its time as a relay.
async fn asked(store: &Store, r: &Registered, now_ms: i64) -> Result<Option<Asked>, LookupError> {
    if r.state == RelayState::Alias {
        return Ok(None);
    }
    let id = i32::try_from(r.id).unwrap_or(i32::MAX);
    let row = store
        .postgres_run(
            Again::Always,
            |c| async move { relay_status::read(c, id).await },
        )
        .await?;
    let today = now_ms.div_euclid(DAY_MS);
    let Some(row) = row.filter(|s| s.day.map(i64::from) == Some(today)) else {
        return Ok(None);
    };
    // The bytes are those of the day of the last tick of collect; another role can count on a later day.
    let served = row
        .tick
        .served_today
        .filter(|_| day_of(unix_ms(row.at)) == day_of(now_ms));
    let refusals: Option<BTreeMap<String, u64>> = row
        .refusals_day
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| LookupError::Row {
            view: "relay_status",
            detail: format!("refusals_day of relay {}: {e}", r.id),
        })?;
    Ok(Some(Asked {
        day: day_of(now_ms).to_string(),
        connections: u64::try_from(row.conns_day).unwrap_or(0),
        requests: u64::try_from(row.requests_day).unwrap_or(0),
        history_bytes: served.map_or(0, |b| u64::try_from(b).unwrap_or(0)),
        refusals: refusals.unwrap_or_default(),
    }))
}

/// The addresses that the relay map counts under `url`, in URL order, from the registry and the map alone (`bb.relay` finds
/// the state and the NIP-11 document of every relay first).
async fn aliases(reads: &Reads<'_>, url: &str) -> Result<Vec<String>, Error> {
    reads
        .query(
            "SELECT DISTINCT url FROM bigbrotr.relays WHERE url != ? \
               AND dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) \
                 IN (SELECT id FROM bigbrotr.relays WHERE url = ?) ORDER BY url",
        )
        .bind(url)
        .bind(url)
        .fetch_all()
        .await
        .map_err(ch_error("read the aliases of a relay"))
}

/// The URL that differs from `url` only in the scheme, when the registry holds it in a state other than `alias`.
async fn twin(store: &Store, url: &str) -> Result<Option<String>, Error> {
    let other = if let Some(rest) = url.strip_prefix("wss://") {
        format!("ws://{rest}")
    } else if let Some(rest) = url.strip_prefix("ws://") {
        format!("wss://{rest}")
    } else {
        return Ok(None);
    };
    Ok(registry::one(store, &other)
        .await?
        .filter(|t| t.state != RelayState::Alias)
        .map(|t| t.url))
}

/// The sessions of one address, summed: the open ones for `live`, the closed ones for `received`.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct Sessions {
    live: u64,
    history: u64,
    session: u64,
    since_ms: i64,
    last_24h: u64,
    total: u64,
    rejected: u64,
    announced_24h: u64,
    announced_total: u64,
    login_7d: u64,
    rate_7d: u64,
    /// The end of the last session in which the relay asked for a login, and of the last one that brought something or
    /// ended well; 0 with none.
    login_ms: i64,
    gave_ms: i64,
}

impl Sessions {
    async fn read(reads: &Reads<'_>, relay: u32, now_ms: i64) -> Result<Sessions, Error> {
        let open = "status = 'open'";
        // no time for an open session: `ended` is NULL
        let day = format!("ended >= fromUnixTimestamp64Milli({})", now_ms - DAY_MS);
        let week = format!("ended >= fromUnixTimestamp64Milli({})", now_ms - WEEK_MS);
        reads
            .query(&format!(
                "SELECT countIf({open} AND method = 'live') AS live, countIf({open} AND method != 'live') AS history, \
                   argMaxIf(id, started, {open} AND method = 'live') AS session, \
                   toUnixTimestamp64Milli(maxIf(started, {open} AND method = 'live')) AS since_ms, \
                   sumIf(found, {day} AND method != 'neg') AS last_24h, \
                   sumIf(found, status != 'open' AND method != 'neg') AS total, \
                   sumIf(arraySum(mapValues(rejected)), status != 'open') AS rejected, \
                   sumIf(found, {day} AND method = 'neg') AS announced_24h, \
                   sumIf(found, status != 'open' AND method = 'neg') AS announced_total, \
                   countIf({week} AND status = 'refused_auth') AS login_7d, \
                   countIf({week} AND status = 'refused') AS rate_7d, \
                   toUnixTimestamp64Milli(maxIf(assumeNotNull(ended), status = 'refused_auth')) AS login_ms, \
                   toUnixTimestamp64Milli(maxIf(assumeNotNull(ended), \
                     status = 'ok' OR status NOT IN ('open', 'refused_auth') AND found > 0)) AS gave_ms \
                 FROM bb.session WHERE relay_id = ?"
            ))
            .bind(relay)
            .fetch_one()
            .await
            .map_err(ch_error("read the sessions of a relay"))
    }

    /// The collect side of a collected relay: its socket state (`probe` before collect wrote its status row), and
    /// its open sessions.
    fn live(&self, r: &Registered) -> Live {
        let open = self.live > 0;
        Live {
            socket: r.socket.unwrap_or(Socket::Probe).as_str().to_owned(),
            revisit_reason: r.revisit_reason.map(|r| r.as_str().to_owned()),
            sockets: Sockets {
                live: u8::try_from(self.live).unwrap_or(u8::MAX),
                history: u8::try_from(self.history).unwrap_or(u8::MAX),
            },
            session: open.then_some(self.session),
            since_ms: open.then_some(self.since_ms),
        }
    }

    /// The sessions of 7 days that ended with a refusal.
    fn refused_7d(&self) -> RefusedBy {
        RefusedBy {
            login: self.login_7d,
            rate: self.rate_7d,
            ..RefusedBy::default()
        }
    }

    /// When the relay last asked for a login, if it gave nothing since: no session, no `read` of the census (`read`:
    /// the newest, and whether it asked too), and no live session that it has let open.
    fn login_ms(&self, read: Option<(i64, bool)>) -> Option<i64> {
        let (at, asked) = read.unwrap_or_default();
        let login = self.login_ms.max(if asked { at } else { 0 });
        let gave = self.gave_ms.max(if asked { 0 } else { at });
        (login > gave.max(self.since_ms)).then_some(login)
    }

    fn received(&self) -> Received {
        Received {
            open_sessions: self.live + self.history,
            last_24h: self.last_24h,
            total: self.total,
            rejected: self.rejected,
            announced: Announced {
                last_24h: self.announced_24h,
                total: self.announced_total,
            },
        }
    }
}

pub(super) fn system_time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}
