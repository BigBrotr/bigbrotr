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
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_census::canary::Pools;
use bigbrotr_census::status::Outward;
use bigbrotr_core::doc::{StatusDoc, VerdictState, every_key_required};
use bigbrotr_core::pace::{Conns, HOST_CONNS, RELAY_CONNS};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_net::addr::Part as Budget;
use bigbrotr_query::ReadError;
pub(crate) use bigbrotr_query::status::*;
use bigbrotr_store::coordination::{Coordination, RelayLookup};
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::pg::rows::relay_status::{HostStatus, RelayStatus};
use bigbrotr_store::{Error, interrupt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::cli::{Failure, Global, Out, StatusArgs, StatusPart, Style};
use crate::config::{Config, Derived, FromKeys, Relays};
use crate::date::unix_ms;
use crate::login::User;
use crate::render::status as text;
use parts::Parts;

/// `now` of `relay show --json`: what collect does with one relay now, from its status row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct RelayNow {
    /// The last write of the row, Unix ms.
    pub(crate) at_ms: i64,
    /// The attempts to connect since the last connection.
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
    /// The rows of the relay that wait in memory for an old month, in bytes; null when none was measured.
    pub(crate) cold_bytes: Option<i64>,
    /// The most such bytes of one relay, in live and in history each.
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
    /// The host of the relay.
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
    /// The most requests to the host in a minute: those of collect, at the pace that it found from the answers of the host,
    /// and those of the census.
    pub(crate) requests_per_minute_max: u32,
    /// The new connections that the relay has left now, and the most it can have: one comes back each 5 min.
    pub(crate) relay_connections_left: usize,
    /// The most new connections that the relay can have left.
    pub(crate) relay_connections_max: usize,
    /// The new connections that the host has left now, over all its relays: one comes back each minute.
    pub(crate) host_connections_left: usize,
    /// The most new connections that the host can have left.
    pub(crate) host_connections_max: usize,
    /// When the next new connection can go; null while the relay and its host have one left.
    pub(crate) next_connection_ms: Option<i64>,
    /// The refusals of the host on this UTC day.
    pub(crate) refusals_today: i64,
    /// The end of the pause of the host; null when it is not paused.
    pub(crate) paused_until_ms: Option<i64>,
}

impl HostDoc {
    /// `relay`: when every new connection of the relay is back.
    fn of(host: &HostStatus, relay: Option<SystemTime>, now_ms: i64) -> HostDoc {
        let room = |conns: Conns, full| conns.room_at(full, instant(now_ms), 0);
        let (of_relay, of_host) = (room(RELAY_CONNS, relay), room(HOST_CONNS, host.conns_full));
        HostDoc {
            requests_today: host.requests_day,
            requests_per_minute_max: host
                .pace
                .map_or(Budget::default().requests_per_minute, |p| p.per_minute)
                + Budget::CENSUS.requests_per_minute,
            relay_connections_left: of_relay.unwrap_or(0),
            relay_connections_max: RELAY_CONNS.size,
            host_connections_left: of_host.unwrap_or(0),
            host_connections_max: HOST_CONNS.size,
            next_connection_ms: of_relay.err().max(of_host.err()).map(unix_ms),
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

impl RelayNow {
    /// `cold_per_relay`: the quota of the file (`Collect::cold_per_relay`).
    fn of(r: &RelayStatus, cold_per_relay: u64, host: HostDoc) -> RelayNow {
        let t = &r.tick;
        RelayNow {
            at_ms: unix_ms(r.at),
            attempts: t.attempts,
            next_attempt_ms: t.next_attempt.map(unix_ms),
            last_error: t.last_error.clone(),
            live_rate: t.live_rate,
            live_filter: t.live_filter.map(|f| f.as_str().to_owned()),
            bucket: t.bucket,
            read_pause_ms: t.read_pause_ms,
            credit_bytes: t.credit_bytes,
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
}

fn instant(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

/// The view of the database of `postgres_url` at `now_ms`, with the comparison of the file at `path` with the roles.
pub(crate) async fn view(
    postgres_url: &str,
    limits: &Limits,
    path: &Path,
    now_ms: i64,
) -> Result<View, Failed> {
    let mut c = Coordination::connect(postgres_url)
        .await
        .map_err(Failed::Store)?;
    let (view, rows) = bigbrotr_query::status::view(&mut c, limits, now_ms)
        .await
        .map_err(Failed::Read)?;
    Ok(view.compare(crate::deploy::file(path), &rows))
}

/// The state of collect, `None` with no tick that this build reads, and what it does now with the relay of `url`, `None`
/// while it has written no row for it.
pub(crate) async fn relay_now(
    postgres_url: &str,
    url: &RelayUrl,
    cold_per_relay: u64,
    now_ms: i64,
) -> Result<(Option<CollectNow>, Option<RelayNow>), Error> {
    let mut c = Coordination::connect(postgres_url).await?;
    let rows = read(&mut c, instant(now_ms)).await?;
    let collect = rows.governor.as_ref().and_then(|g| {
        let part = collect_part(g).ok()??;
        let roles = roles::roles(&rows, true, Some(&part), now_ms);
        let role = roles.iter().find(|r| r.role == "collect");
        Some(collect_now(&part, role, g.live, now_ms))
    });
    let RelayLookup::Row(row) = c.relay(url).await? else {
        return Ok((collect, None));
    };
    // `None` is a host with no relay: this one left the registry between the two reads.
    let host = c.url_host(url, instant(now_ms)).await?;
    let now = host.map(|(counts, host)| {
        let host = HostDoc::of(&host, counts.conns_full, now_ms);
        RelayNow::of(&row, cold_per_relay, host)
    });
    Ok((collect, now))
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
    let collect = v.doc.roles.collect.as_ref().map(|c| CollectNow {
        state: c.state,
        heartbeat_age_s: c.heartbeat_age_s,
        held_by: c.held_by.clone(),
    });
    let collects = v.doc.collects;
    Ok(relays::document(&rows, only, collects, collect, now_ms))
}

/// `bigbrotr health` with no role (docs/spec/cli.md#short-commands): exit 0 when the installation is ready; 1 with one
/// line on stderr when it is not, or when its rows cannot be read.
pub(crate) fn health(global: &Global, out: &Out) -> u8 {
    let ready = crate::postgres_url()
        .map_err(|failure| failure.print(out))
        .and_then(|pg| {
            let (_, keys) = crate::checked_file(global, out, "the installation has no verdict")?;
            Ok((pg, keys, crate::runtime(out)?))
        });
    let (pg, keys, runtime) = match ready {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    match runtime.block_on(installation(
        &pg,
        &keys,
        &global.config,
        crate::date::now_ms(),
    )) {
        Ok(()) => 0,
        Err(why) => {
            out.line(&format!("the installation is not ready: {why}"));
            1
        }
    }
}

/// Why the installation of `postgres_url` is not ready at `now_ms`, by the rule of the heartbeat: its verdict is neither
/// `ok` nor `warn` (docs/spec/flow.md#alerts).
async fn installation(
    postgres_url: &str,
    keys: &FromKeys,
    path: &Path,
    now_ms: i64,
) -> Result<(), String> {
    let view = view(postgres_url, &keys.limits(), path, now_ms)
        .await
        .map_err(|why| {
            let problem = why.failure().problem;
            format!("{}: {}", problem.title, problem.detail)
        })?;
    let verdict = view.doc.verdict;
    if matches!(verdict.state, VerdictState::Ok | VerdictState::Warn) {
        return Ok(());
    }
    let reason = verdict.reason.into_iter().chain(verdict.value);
    Err(reason.collect::<Vec<_>>().join(": "))
}

/// The time between two screens of `--watch`.
const WATCH: Duration = Duration::from_secs(2);

/// How long `status` waits for the first row of a new installation: collect writes it in the seconds after its start,
/// and `init` gives `docker compose up -d` and `status` as one block. Once it is there it stays.
const FIRST_ROW: Duration = Duration::from_secs(10);

/// What a run of `status` reads again at each screen of `--watch`.
enum Source {
    /// The first screen and the parts that PostgreSQL alone gives, with the limits of the file.
    Rows {
        part: Part,
        limits: Box<(Config, Derived)>,
        /// The path of `-c`.
        file: PathBuf,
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
    Census(Box<bigbrotr_census::status::CensusStatusDoc>),
}

impl Source {
    /// The arguments, the file and the environment, before any engine. `Err` is the exit code after the problem.
    fn of(part: Option<StatusPart>, global: &Global, out: &Out) -> Result<Source, u8> {
        let rows = |part| {
            let limits =
                crate::estimated_file(global, out, "status has no limits to compare with")?;
            Ok(Source::Rows {
                part,
                limits: Box::new(limits),
                file: global.config.clone(),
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
                    crate::estimated_file(global, out, "status census has no canary pool to show")?;
                let (clickhouse, _) = crate::engines(User::Reader, out)?;
                Ok(Source::Census {
                    clickhouse,
                    pools: crate::census::pools(&config),
                    outward: crate::census::outward(&config),
                })
            }
        }
    }

    async fn read(&mut self, postgres_url: &str) -> Result<Reading, Failed> {
        match self {
            Source::Rows { part, limits, file } => {
                let (config, derived) = &**limits;
                let v = view(postgres_url, &derived.limits(), file, crate::date::now_ms()).await?;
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
    let ready = crate::postgres_url()
        .map_err(|failure| failure.print(out))
        .and_then(|pg| Source::of(args.part, global, out).map(|source| (pg, source)))
        .and_then(|(pg, source)| crate::runtime(out).map(|runtime| (pg, source, runtime)));
    let (pg, mut source, runtime) = match ready {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let screens = async {
        let mut printed = false;
        let start = tokio::time::Instant::now();
        loop {
            match source.read(&pg).await {
                Err(Failed::Read(ReadError::Status {
                    why: Unread::NoRow, ..
                })) if start.elapsed() < FIRST_ROW => {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }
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
            tokio::time::sleep(WATCH).await;
        }
    };
    let ended = runtime.block_on(interrupt::until(interrupt::ctrl_c(), screens));
    // A name that the system resolver still looks up does not hold the end.
    runtime.shutdown_background();
    ended.unwrap_or(130)
}

impl Failed {
    /// The problem, and its exit code.
    fn print(&self, out: &Out) -> u8 {
        self.failure().print(out)
    }

    fn failure(&self) -> Failure {
        match self {
            Failed::Store(e) => Failure::store(e),
            Failed::Counts(e) => {
                Failure::internal("status census has no document".into(), e.to_string())
            }
            Failed::Read(e) => {
                let mut failure = Failure::read(e);
                // The text of a part that does not parse can hold any byte.
                failure.problem.detail = crate::render::inert(&failure.problem.detail);
                failure
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
