//! `bigbrotr status` and its parts (docs/spec/cli.md#status, docs/spec/flow.md#status): what the roles do now, read
//! from the status rows in PostgreSQL alone, so it works with ClickHouse down and shows the last state after collect
//! stops; only the part of the census reads ClickHouse. The builder is `bigbrotr_query::status`: its `View` holds the
//! document of the first screen and gives that of each part (`parts`), which `render::status` prints.

/// The value of `format` of the document of a part.
macro_rules! format_word {
    ($name:ident, $word:literal) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        pub(crate) enum $name {
            #[serde(rename = $word)]
            V1,
        }
    };
}

pub(crate) mod backup;
pub(crate) mod parts;
pub(crate) mod relays;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_census::canary::Pools;
use bigbrotr_census::status::Outward;
use bigbrotr_core::doc::{ProblemType, Sought, StatusDoc, every_key_required};
use bigbrotr_core::pace::HOST_PER_HOUR;
use bigbrotr_core::shell_word;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_net::addr::{CONNECTIONS_PER_RELAY, Part as Budget};
use bigbrotr_query::ReadError;
pub(crate) use bigbrotr_query::status::*;
use bigbrotr_store::Error;
use bigbrotr_store::coordination::{Coordination, RelayLookup};
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::pg::rows::relay_status::{HostStatus, RelayStatus};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::cli::{Failure, Global, Out, StatusArgs, StatusPart, Style};
use crate::config::{Config, Derived, Relays};
use crate::date::unix_ms;
use crate::login::User;
use crate::render::status as text;
use parts::Parts;

/// `bigbrotr.status.relay/1`: the status row of one relay, as `status relay <relay>` prints it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct RelayDoc {
    pub(crate) format: RelayFormat,
    /// The row was read.
    pub(crate) ok: bool,
    /// The canonical URL (URL rules v1).
    pub(crate) url: String,
    /// The number of the relay.
    pub(crate) relay: i32,
    /// The last write of the row, Unix ms.
    pub(crate) at_ms: i64,
    /// The socket state: `probe`, `connected`, `backoff`, `refused` or `revisit`.
    pub(crate) socket: String,
    /// `nip77`, `paged` or `live`; null before a probe.
    pub(crate) class: Option<String>,
    pub(crate) attempts: i32,
    /// The next attempt to connect, in Unix milliseconds; null when none waits.
    pub(crate) next_attempt_ms: Option<i64>,
    /// The text of the last error; it can hold bytes of the relay.
    pub(crate) last_error: Option<String>,
    /// The events that live subscriptions received from the relay in a second; null before the first.
    pub(crate) live_rate: Option<f32>,
    // docs/spec/collect.md#live-filter.
    /// The kinds of the last live subscription that the relay took: `kept`, `known`, `public` or `all`; null before the
    /// first.
    pub(crate) live_filter: Option<String>,
    /// The requests that the host may get at once now; null before the first.
    pub(crate) bucket: Option<f32>,
    /// How long the reading of the relay was paused, in milliseconds; null when it was not measured.
    pub(crate) read_pause_ms: Option<i64>,
    /// The bytes that the relay may still send for history; null when none was given.
    pub(crate) credit_bytes: Option<i64>,
    /// The bytes that the relay sent for history on this UTC day; null when none was counted.
    pub(crate) served_today_bytes: Option<i64>,
    /// The rows of the relay that wait in memory for an old month, in bytes; null when none was measured.
    pub(crate) cold_bytes: Option<i64>,
    /// The most such bytes of one relay.
    pub(crate) cold_per_relay_bytes: u64,
    /// The oldest receive time not acknowledged of a cold partition, Unix ms.
    pub(crate) pinned_ms: Option<i64>,
    /// The ids that the relay announced and whose body is missing; null when none was counted.
    pub(crate) wanted: Option<i32>,
    /// Counts by reject reason today.
    pub(crate) invalid: Option<serde_json::Value>,
    /// The connections that were closed because the relay was silent; null when none was counted.
    pub(crate) silence_closes: Option<i32>,
    // docs/spec/flow.md#seen-on-no-other.
    /// The share of the bodies that live made new in the last 24 h and that no other relay gave; `null`: collect does
    /// not ask the relay, or the sample holds fewer than 1,000 ids.
    pub(crate) seen_on_no_other: Option<f32>,
    pub(crate) host: HostDoc,
    /// The spot checks of the day by result (`passed`, `failed`, `not_checkable`); null with none.
    pub(crate) spot_checks_today: Option<BTreeMap<String, u64>>,
    /// The relay refuses a filter with neither authors nor kinds; null before a probe.
    pub(crate) broad_filters_refused: Option<bool>,
    /// The newest `created_at` of the deepest window that the relay refuses; null with none.
    pub(crate) depth_limit: Option<i64>,
}

// docs/spec/collect.md#limits.
/// The new connections, the requests and the refusals of a relay and of its host, all roles and the CLI together,
/// against their limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct HostDoc {
    /// The requests to the host on this UTC day, and the most in any minute.
    pub(crate) requests_today: i64,
    /// The most requests to the host in a minute.
    pub(crate) requests_per_minute_max: u32,
    /// The new connections to the relay in this UTC hour.
    pub(crate) relay_connections_hour: i64,
    /// The most new connections to the relay in an hour.
    pub(crate) relay_connections_hour_max: u64,
    /// The new connections to the host in this UTC hour.
    pub(crate) host_connections_hour: i64,
    /// The most new connections to the host in an hour.
    pub(crate) host_connections_hour_max: u32,
    /// The refusals of the host on this UTC day.
    pub(crate) refusals_today: i64,
    /// The end of the pause of the host; null when it is not paused.
    pub(crate) paused_until_ms: Option<i64>,
}

impl HostDoc {
    /// `relay`: the new connections of the relay in the hour of `now_ms`.
    fn of(host: &HostStatus, relay: i64, now_ms: i64) -> HostDoc {
        HostDoc {
            requests_today: host.requests_day,
            requests_per_minute_max: Budget::default().requests_per_minute
                + Budget::CENSUS.requests_per_minute,
            relay_connections_hour: relay,
            relay_connections_hour_max: u64::try_from(CONNECTIONS_PER_RELAY).unwrap_or(u64::MAX),
            host_connections_hour: host.conns_hour,
            host_connections_hour_max: HOST_PER_HOUR,
            refusals_today: host.refusals_day,
            paused_until_ms: host
                .refused_until
                .map(unix_ms)
                .filter(|until| *until > now_ms),
        }
    }
}

/// The spot checks of a `spot_checks_day` value, by claim and then by result, summed over the claims.
fn spot_checks(day: &serde_json::Value) -> BTreeMap<String, u64> {
    let mut sums = BTreeMap::new();
    let claims = day.as_object().into_iter().flatten();
    for (result, n) in claims.filter_map(|(_, r)| r.as_object()).flatten() {
        *sums.entry(result.clone()).or_default() += n.as_u64().unwrap_or(0);
    }
    sums
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) enum RelayFormat {
    #[serde(rename = "bigbrotr.status.relay/1")]
    V1,
}

impl RelayDoc {
    /// `cold_per_relay`: the quota of the file (`Collect::cold_per_relay`).
    pub(crate) fn of(url: &str, r: &RelayStatus, cold_per_relay: u64, host: HostDoc) -> RelayDoc {
        let t = &r.tick;
        RelayDoc {
            format: RelayFormat::V1,
            ok: true,
            url: url.to_owned(),
            relay: t.relay,
            at_ms: unix_ms(r.at),
            socket: t.socket.as_str().to_owned(),
            class: t.class.map(|c| c.as_str().to_owned()),
            attempts: t.attempts,
            next_attempt_ms: t.next_attempt.map(unix_ms),
            last_error: t.last_error.clone(),
            live_rate: t.live_rate,
            live_filter: t.live_filter.map(|f| f.as_str().to_owned()),
            bucket: t.bucket,
            read_pause_ms: t.read_pause_ms,
            credit_bytes: t.credit_bytes,
            served_today_bytes: t.served_today,
            cold_bytes: t.cold_bytes,
            cold_per_relay_bytes: cold_per_relay,
            pinned_ms: t.pinned,
            wanted: t.wanted,
            invalid: t.invalid.clone(),
            silence_closes: t.silence_closes,
            seen_on_no_other: t.seen_on_no_other,
            host,
            spot_checks_today: t.spot_checks_day.as_ref().map(spot_checks),
            broad_filters_refused: t.broad_filters_refused,
            depth_limit: t.depth_limit,
        }
    }
}

/// Why `status` printed no state.
pub(crate) enum Failed {
    Store(Error),
    /// The rows give no status.
    Read(ReadError),
    /// The views gave no counts of the census.
    Counts(LookupError),
    NoRelay(String),
    /// A relay of the registry with no `relay_status` row of now: collect has not written it yet, or none is to run.
    NoRelayRow {
        url: String,
        collects: bool,
    },
}

fn instant(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

/// The view of the database of `postgres_url` at `now_ms`.
pub(crate) async fn view(postgres_url: &str, limits: &Limits, now_ms: i64) -> Result<View, Failed> {
    let mut c = Coordination::connect(postgres_url)
        .await
        .map_err(Failed::Store)?;
    bigbrotr_query::status::view(&mut c, limits, now_ms)
        .await
        .map_err(Failed::Read)
}

/// The row of the relay of `url`. Only a URL of no relay is "not found": a relay with no row yet cannot answer, and
/// neither can one whose row an earlier file's collect left where none runs (`collects`).
async fn relay(
    postgres_url: &str,
    url: &RelayUrl,
    cold_per_relay: u64,
    collects: bool,
) -> Result<RelayDoc, Failed> {
    let c = Coordination::connect(postgres_url)
        .await
        .map_err(Failed::Store)?;
    let now_ms = crate::date::now_ms();
    match c.relay(url).await.map_err(Failed::Store)? {
        RelayLookup::Row(r) if collects => {
            let host = c.url_host(url, instant(now_ms)).await;
            // `None` is a host with no relay: this one left the registry between the two reads.
            let Some((counts, host)) = host.map_err(Failed::Store)? else {
                return Err(Failed::NoRelay(url.as_str().to_owned()));
            };
            let host = HostDoc::of(&host, counts.conns_hour.into(), now_ms);
            Ok(RelayDoc::of(url.as_str(), &r, cold_per_relay, host))
        }
        RelayLookup::NoRelay => Err(Failed::NoRelay(url.as_str().to_owned())),
        RelayLookup::Row(_) | RelayLookup::NoRow => {
            let url = url.as_str().to_owned();
            Err(Failed::NoRelayRow { url, collects })
        }
    }
}

/// The relays out of live at the time of the view `v`. `only`: the URLs of an explicit `[collect] relays` list.
async fn out_of_live(
    postgres_url: &str,
    v: &View,
    only: Option<&BTreeSet<String>>,
) -> Result<relays::RelaysDoc, Failed> {
    let c = Coordination::connect(postgres_url)
        .await
        .map_err(Failed::Store)?;
    let now_ms = v.doc.as_of_ms;
    let rows = c
        .out_of_live(instant(now_ms))
        .await
        .map_err(Failed::Store)?;
    let collect = v.doc.roles.collect.as_ref();
    let collect = collect.map(|c| (c.state, c.heartbeat_age_s));
    let collects = v.doc.collects;
    Ok(relays::document(&rows, only, collects, collect, now_ms))
}

/// The time between two screens of `--watch`.
const WATCH: Duration = Duration::from_secs(2);

/// What a run of `status` reads again at each screen of `--watch`.
enum Source {
    /// The first screen and the parts that PostgreSQL alone gives, with the limits of the file.
    Rows {
        part: Part,
        limits: Box<(Config, Derived)>,
    },
    Relay {
        url: RelayUrl,
        cold_per_relay: u64,
        collects: bool,
    },
    /// The census counts, from both engines, with the canary pool of the file and what it turns on.
    Census {
        clickhouse: String,
        pools: Pools,
        outward: Outward,
    },
}

/// A part of the governor row, or the first screen.
#[derive(Clone, Copy)]
enum Part {
    First,
    Collect,
    History,
    Relays,
    Disk,
    Backup,
}

/// The document of one reading.
enum Reading {
    First(Box<StatusDoc>),
    Collect(Box<parts::CollectDoc>),
    History(Box<parts::HistoryDoc>),
    Relays(Box<relays::RelaysDoc>),
    Disk(Box<parts::DiskDoc>),
    Backup(Box<backup::BackupDoc>),
    Relay(Box<RelayDoc>),
    Census(Box<bigbrotr_census::status::CensusStatusDoc>),
}

impl Source {
    /// The arguments, the file and the environment, before any engine. `Err` is the exit code after the problem.
    fn of(part: Option<StatusPart>, global: &Global, out: &Out) -> Result<Source, u8> {
        let rows = |part| {
            let limits = crate::checked_file(global, out, "status has no limits to compare with")?;
            Ok(Source::Rows {
                part,
                limits: Box::new(limits),
            })
        };
        match part {
            None => rows(Part::First),
            Some(StatusPart::Collect) => rows(Part::Collect),
            Some(StatusPart::History) => rows(Part::History),
            Some(StatusPart::Relays) => rows(Part::Relays),
            Some(StatusPart::Disk) => rows(Part::Disk),
            Some(StatusPart::Backup) => rows(Part::Backup),
            Some(StatusPart::Census) => {
                let (config, _) =
                    crate::checked_file(global, out, "status census has no canary pool to show")?;
                let (clickhouse, _) = crate::engines(User::Reader, out)?;
                Ok(Source::Census {
                    clickhouse,
                    pools: crate::census::pools(&config),
                    outward: crate::census::outward(&config),
                })
            }
            Some(StatusPart::Relay { relay }) => {
                let url = crate::cli::relay_reference(&relay, out)?;
                // The quota of one relay is a part of the cold total of the file (docs/spec/flow.md#cold-quota).
                let derived = crate::derived(
                    global,
                    out,
                    "status relay has no cold quota to compare with",
                )?;
                Ok(Source::Relay {
                    url,
                    cold_per_relay: derived.collect.cold_per_relay,
                    collects: derived.collects,
                })
            }
        }
    }

    async fn read(&mut self, postgres_url: &str) -> Result<Reading, Failed> {
        match self {
            Source::Rows { part, limits } => {
                let (config, derived) = &**limits;
                let v = view(postgres_url, &derived.limits(), crate::date::now_ms()).await?;
                Ok(match part {
                    Part::First => Reading::First(Box::new(v.doc)),
                    Part::Collect => Reading::Collect(Box::new(v.collect_part())),
                    Part::History => Reading::History(Box::new(v.history_part())),
                    Part::Relays => {
                        let only = match &config.relays {
                            Relays::Discovered => None,
                            Relays::Listed(urls) => {
                                Some(urls.iter().map(|u| u.as_str().to_owned()).collect())
                            }
                        };
                        out_of_live(postgres_url, &v, only.as_ref())
                            .await
                            .map(|doc| Reading::Relays(Box::new(doc)))?
                    }
                    Part::Disk => Reading::Disk(Box::new(v.disk_part(config.disk_free_min))),
                    Part::Backup => Reading::Backup(Box::new(v.backup_part())),
                })
            }
            Source::Relay {
                url,
                cold_per_relay,
                collects,
            } => relay(postgres_url, url, *cold_per_relay, *collects)
                .await
                .map(|doc| Reading::Relay(Box::new(doc))),
            Source::Census {
                clickhouse,
                pools,
                outward,
            } => crate::census::document(clickhouse, postgres_url, pools, *outward)
                .await
                .map(|doc| Reading::Census(Box::new(doc)))
                .map_err(|e| match e {
                    LookupError::Store(e) => Failed::Store(e),
                    e => Failed::Counts(e),
                }),
        }
    }
}

impl Reading {
    /// The document or its text; `again` puts it in the place of the last one. `Err` is the exit code of an output
    /// that ended.
    fn print(&self, out: &Out, again: bool) -> Result<u8, u8> {
        fn give<T: Serialize>(
            doc: &T,
            text: impl FnOnce(&Style) -> String,
            out: &Out,
            again: bool,
        ) -> Result<u8, u8> {
            if again {
                out.redraw(doc, text).map(|()| 0)
            } else {
                Ok(out.document(doc, text))
            }
        }
        match self {
            Reading::First(d) => give(d, |style| text::status(d, style), out, again),
            Reading::Collect(d) => give(d, |style| text::collect(d, style), out, again),
            Reading::History(d) => give(d, |style| text::history(d, style), out, again),
            Reading::Relays(d) => give(d, |style| text::relays_part(d, style), out, again),
            Reading::Disk(d) => give(d, |style| text::disk(d, style), out, again),
            Reading::Backup(d) => give(d, |style| text::backup_part(d, style), out, again),
            Reading::Relay(d) => give(d, |style| text::relay(d, style), out, again),
            Reading::Census(d) => give(
                d,
                |style| crate::render::census::status(d, style),
                out,
                again,
            ),
        }
    }
}

/// `bigbrotr status` and its parts: the configuration for the limits, `BIGBROTR_POSTGRES_URL` for the rows; only the
/// part of the census asks ClickHouse. `--watch` reads and prints again every 2 s until Ctrl-C: a reading that fails
/// after one that did not prints its problem, and the next one is tried.
pub(crate) fn command(args: StatusArgs, global: &Global, out: &Out) -> u8 {
    let ready = crate::postgres_url("status reads the status rows in PostgreSQL")
        .map_err(|failure| failure.print(out))
        .and_then(|pg| Source::of(args.part, global, out).map(|source| (pg, source)))
        .and_then(|(pg, source)| crate::runtime(out).map(|runtime| (pg, source, runtime)));
    let (pg, mut source, runtime) = match ready {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let mut printed = false;
    loop {
        match runtime.block_on(source.read(&pg)) {
            Ok(reading) => match reading.print(out, args.watch) {
                Ok(0) if args.watch => printed = true,
                Ok(code) | Err(code) => return code,
            },
            Err(failed) => {
                let code = failed.print(out);
                if !printed {
                    return code;
                }
            }
        }
        std::thread::sleep(WATCH);
    }
}

impl Failed {
    /// The problem, and its exit code.
    fn print(&self, out: &Out) -> u8 {
        match self {
            Failed::Store(e) => Failure::store(e).print(out),
            Failed::Counts(e) => {
                Failure::internal("status census has no document".into(), e.to_string()).print(out)
            }
            Failed::Read(e) => {
                let mut failure = Failure::read(e);
                // The text of a part that does not parse can hold any byte.
                failure.problem.detail = crate::render::inert(&failure.problem.detail);
                failure.print(out)
            }
            Failed::NoRelay(url) => Failure::not_found(
                Sought::Relay,
                "no relay has this URL".into(),
                format!(
                    "{}: no relay of the registry has this URL",
                    crate::render::inert(url)
                ),
                vec!["bigbrotr relay list".into()],
            )
            .print(out),
            Failed::NoRelayRow {
                url,
                collects: false,
            } => Failure::unavailable(
                ProblemType::NoStatus,
                "no collect runs, so this relay has no status".into(),
                format!(
                    "{}: every kind of the configuration is skip; the census measures the relay",
                    crate::render::inert(url)
                ),
                vec![format!(
                    "bigbrotr relay show {}",
                    shell_word(&crate::render::inert(url))
                )],
            )
            .print(out),
            Failed::NoRelayRow { url, .. } => Failure::unavailable(
                ProblemType::NoStatus,
                "collect has not written the status row of this relay yet".into(),
                format!(
                    "{}: the relay is in the registry, and collect has written no row for it yet",
                    crate::render::inert(url)
                ),
                vec!["docker compose up -d collect".into()],
            )
            .print(out),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
