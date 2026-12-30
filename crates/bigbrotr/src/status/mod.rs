//! `bigbrotr status` and its parts (docs/spec/cli.md#status, docs/spec/flow.md#status): what the roles do now, read
//! from the status rows in PostgreSQL, so it works with ClickHouse down and shows the last state after collect stops.
//! ClickHouse gives the count of sightings, whether this release can use the record, and the part of the census. The
//! builder is `bigbrotr_query::status`: its `View` holds the document of the first screen and gives that of each part
//! (`parts`), which `render::status` prints.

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
use bigbrotr_core::doc::{
    DISCOVERY, FailedTable, FailedWhy, MissingWord, OpenPrune, Sightings, StatusDoc, Verdict,
    VerdictState, every_key_required,
};
use bigbrotr_core::pace::{Conns, HOST_CONNS, RELAY_CONNS};
use bigbrotr_core::service::Service;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::addr::Part as Budget;
use bigbrotr_query::ReadError;
pub(crate) use bigbrotr_query::status::*;
use bigbrotr_store::coordination::{Coordination, RelayLookup};
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::ops::doctor::{CensusRounds, Finding, Severity as FindingSeverity};
use bigbrotr_store::pg::rows::relay_status::{HostStatus, RelayStatus};
use bigbrotr_store::pg::rows::role_status::Role;
use bigbrotr_store::{Error, interrupt, migrations};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::cli::{Failure, Global, Out, StatusArgs, StatusPart, Style};
use crate::config::{Checked, Config, Derived, FromKeys, Relays};
use crate::date::unix_ms;
use crate::login::User;
use crate::render::form::few;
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
    /// The most such bytes of one relay, in live and in history each; null before the first tick of collect.
    pub(crate) cold_per_relay_bytes: Option<u64>,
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
    /// and those of the census. Null on a host of the user, where that limit holds only for the 24 h after a refusal
    /// (docs/spec/collect.md#own-hosts).
    pub(crate) requests_per_minute_max: Option<u32>,
    /// The new connections that the relay has left now, and the most it can have: one comes back each 5 min.
    pub(crate) relay_connections_left: usize,
    /// The most new connections that the relay can have left.
    pub(crate) relay_connections_max: usize,
    /// The new connections that the host has left now, over all its relays: one comes back each minute; null on a
    /// host of the user.
    pub(crate) host_connections_left: Option<usize>,
    /// The most new connections that the host can have left; null on a host of the user.
    pub(crate) host_connections_max: Option<usize>,
    /// When the next new connection can go; null while one can go now.
    pub(crate) next_connection_ms: Option<i64>,
    /// The refusals of the host on this UTC day.
    pub(crate) refusals_today: i64,
    /// The end of the pause of the host; null when it is not paused.
    pub(crate) paused_until_ms: Option<i64>,
}

impl HostDoc {
    /// `relay`: when every new connection of the relay is back; `own`: the host is one of the user.
    fn of(host: &HostStatus, relay: Option<SystemTime>, own: bool, now_ms: i64) -> HostDoc {
        let room = |conns: Conns, full| conns.room_at(full, instant(now_ms), 0);
        let of_relay = room(RELAY_CONNS, relay);
        let of_host = (!own).then(|| room(HOST_CONNS, host.conns_full));
        HostDoc {
            requests_today: host.requests_day,
            requests_per_minute_max: (!own || host.pace.is_some_and(|p| p.is_held(now_ms))).then(
                || {
                    host.pace
                        .map_or(Budget::default().requests_per_minute, |p| p.per_minute)
                        + Budget::CENSUS.requests_per_minute
                },
            ),
            relay_connections_left: of_relay.unwrap_or(0),
            relay_connections_max: RELAY_CONNS.size,
            host_connections_left: of_host.map(|room| room.unwrap_or(0)),
            host_connections_max: of_host.map(|_| HOST_CONNS.size),
            next_connection_ms: of_relay
                .err()
                .max(of_host.and_then(Result::err))
                .map(unix_ms),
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
    /// `cold_per_relay`: the quota that collect gives one relay (`stages::Sizes`).
    fn of(r: &RelayStatus, cold_per_relay: Option<u64>, host: HostDoc) -> RelayNow {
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

/// The engines of a command that says how the installation is: the URL of each, that of ClickHouse for a user that
/// reads.
#[derive(Clone)]
pub(crate) struct Engines {
    pub(crate) postgres: String,
    /// `None`: this command has no login for it.
    pub(crate) clickhouse: Option<String>,
}

impl Engines {
    /// PostgreSQL alone, whose rows give the status.
    pub(crate) fn of_postgres(url: impl Into<String>) -> Engines {
        Engines {
            postgres: url.into(),
            clickhouse: None,
        }
    }

    fn of_env() -> Result<Engines, Failure> {
        Ok(Engines {
            postgres: crate::postgres_url()?,
            clickhouse: crate::login::clickhouse_that_counts(&crate::env),
        })
    }
}

/// The view of the installation of `engines` at `now_ms`, with the comparison of the file at `path` with the roles. A
/// record that this binary cannot use is the verdict before all else: the start of a role does not mend it. Where that
/// record does not even hold the rows, it is the failure.
pub(crate) async fn view(
    engines: &Engines,
    limits: &Limits,
    path: &Path,
    now_ms: i64,
) -> Result<View, Failed> {
    let mut c = Coordination::connect_now(&engines.postgres)
        .await
        .map_err(Failed::Store)?;
    // Each asks ClickHouse, and a dead one holds the screen once.
    let (refused, sightings, prune) = tokio::join!(
        migrations::refused(&c, engines.clickhouse.as_deref()),
        sightings(engines.clickhouse.as_deref()),
        open_prune(engines.clickhouse.as_deref())
    );
    let (mut view, rows) = match bigbrotr_query::status::view(&mut c, limits, now_ms).await {
        Ok(read) => read,
        Err(e) => return Err(refused.map_or(Failed::Read(e), Failed::Store)),
    };
    if let Some(why) = refused {
        let problem = why.problem();
        let reason = match why {
            Error::Behind { .. } | Error::OtherRights => SCHEMA_BEHIND,
            _ => SCHEMA_REFUSED,
        };
        view.doc.verdict = Verdict {
            state: VerdictState::Fail,
            reason: Some(reason.to_owned()),
            value: Some(problem.detail),
            fix: problem.fix,
        };
    }
    (view.doc.sightings, view.doc.prune) = (sightings, prune);
    Ok(view.compare(crate::deploy::file(path), &rows))
}

/// The action of prune that has not ended, from the ClickHouse of the URL `clickhouse`.
async fn open_prune(clickhouse: Option<&str>) -> Option<OpenPrune> {
    let ch = clickhouse.and_then(bigbrotr_store::clickhouse_at)?;
    bigbrotr_query::open_prune(&ch).await
}

/// The one count of sightings, from the ClickHouse of the URL `clickhouse`.
pub(crate) async fn sightings(clickhouse: Option<&str>) -> Sightings {
    let Some(url) = clickhouse else {
        return Sightings::none(MissingWord::NoLogin);
    };
    match bigbrotr_store::clickhouse_at(url) {
        Some(ch) => bigbrotr_query::sightings(&ch).await,
        None => Sightings::none(MissingWord::NotRead),
    }
}

/// The reason of the verdict on a record that this binary cannot use.
const SCHEMA_REFUSED: &str = "SchemaRefused";
/// The same while a command of the user brings the engines to this binary: `migrate`, or for the rights of ClickHouse its
/// start with the files of `config env`.
const SCHEMA_BEHIND: &str = "SchemaBehind";

/// The state of collect, `None` with no tick that this build reads, and what it does now with the relay of `url`, `None`
/// while it has written no row for it. `own`: its host is one of the user.
pub(crate) async fn relay_now(
    postgres_url: &str,
    url: &RelayUrl,
    own: bool,
    now_ms: i64,
) -> Result<(Option<CollectNow>, Option<RelayNow>), Error> {
    let mut c = Coordination::connect(postgres_url).await?;
    let rows = read(&mut c, instant(now_ms)).await?;
    let part = (rows.governor.as_ref()).and_then(|g| Some((g, collect_part(g).ok()??)));
    let cold_per_relay = (part.as_ref()).map(|(_, part)| part.sizes.cold_per_relay_bytes);
    let collect = part.map(|(g, part)| {
        let roles = roles::roles(&rows, Runs::EVERY, Some(&part), now_ms);
        let role = roles.iter().find(|r| r.role == "collect");
        collect_now(&part, role, g.live, now_ms)
    });
    let RelayLookup::Row(row) = c.relay(url).await? else {
        return Ok((collect, None));
    };
    // `None` is a host with no relay: this one left the registry between the two reads.
    let host = c.url_host(url, instant(now_ms)).await?;
    let now = host.map(|(counts, host)| {
        let host = HostDoc::of(&host, counts.conns_full, own, now_ms);
        RelayNow::of(&row, cold_per_relay, host)
    });
    Ok((collect, now))
}

/// The relays out of live at the time of the view `v`, of those that `is_read` (`relays::document`).
async fn out_of_live(
    postgres_url: &str,
    v: &View,
    is_read: impl Fn(&str) -> bool,
) -> Result<relays::RelaysDoc, Failed> {
    let c = Coordination::connect_now(postgres_url)
        .await
        .map_err(Failed::Store)?;
    let now_ms = v.doc.as_of_ms;
    let rows = c
        .out_of_live(instant(now_ms))
        .await
        .map_err(Failed::Store)?;
    Ok(relays::document(&rows, is_read, &v.doc))
}

/// `bigbrotr health` with no role (docs/spec/cli.md#short-commands): exit 0 when the installation is ready; 1 with one
/// line on stderr when it is not, or when its rows cannot be read.
pub(crate) fn health(global: &Global, out: &Out) -> u8 {
    let ready = Engines::of_env()
        .map_err(|failure| failure.print(out))
        .and_then(|engines| {
            let keys = match crate::deploy::applied_file(&global.config).and_then(Checked::sound) {
                Some((_, keys)) => keys,
                None => crate::checked_file(global, out, "the installation has no verdict")?.1,
            };
            Ok((engines, keys, crate::runtime(out)?))
        });
    let (engines, keys, runtime) = match ready {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    match runtime.block_on(installation(
        &engines,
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

/// What `doctor` says of the installation of `postgres` beside its record: the verdict of `status`, `None` when no rows
/// give one, how far a census that runs is, the roles that do not run, and the statistics that failed. `doctor` has
/// compared the schema itself.
pub(crate) async fn judged(
    global: &Global,
    postgres: String,
) -> (
    Option<Verdict>,
    Option<CensusRounds>,
    Vec<Service>,
    Option<Finding>,
) {
    let Some((_, keys)) = crate::deploy::applied_file(&global.config).and_then(Checked::sound)
    else {
        return (None, None, Vec::new(), None);
    };
    let engines = Engines::of_postgres(postgres);
    let (limits, now_ms) = (keys.limits(), crate::date::now_ms());
    let verdict = view(&engines, &limits, &global.config, now_ms).await;
    let rows = async {
        let mut c = Coordination::connect_now(&engines.postgres).await.ok()?;
        read(&mut c, instant(now_ms)).await.ok()
    };
    let rows = rows.await;
    let stopped = rows.as_ref().map(|r| not_running(r, limits.runs()));
    let stopped = stopped.unwrap_or_default();
    let census = rows.filter(|_| !stopped.contains(&Service::Census));
    let census = census.and_then(|rows| {
        let row = rows.roles.iter().find(|r| r.role == Role::Census)?;
        Some(CensusRounds {
            last_round_ms: field(row, roles::LAST_ROUND),
        })
    });
    let doc = verdict.ok().map(|view| view.doc);
    let maintain = doc.as_ref().and_then(|doc| doc.roles.maintain.as_ref());
    let failed =
        maintain.and_then(|maintain| failed_statistics(maintain.failed.as_deref()?, now_ms));
    (doc.map(|doc| doc.verdict), census, stopped, failed)
}

/// The finding of `doctor` for what `failed`: the record is whole, and a number of it cannot be had, or a relay that it
/// names.
fn failed_statistics(failed: &[FailedTable], now_ms: i64) -> Option<Finding> {
    /// The failures that are told whole.
    const TOLD: usize = 3;
    let own: Vec<&FailedTable> = failed.iter().filter(|f| f.waits_for.is_none()).collect();
    if own.is_empty() {
        return None;
    }
    let mut detail: Vec<String> = (own.iter().take(TOLD))
        .map(|failed| format!("{}.", failed.clause(now_ms)))
        .collect();
    let named = |of: &[&FailedTable]| few(of.iter().map(|failed| failed.table.as_str()), TOLD);
    let more = own.get(TOLD..).unwrap_or_default();
    detail.extend((!more.is_empty()).then(|| format!("Failed too: {}.", named(more))));
    let behind: Vec<&FailedTable> = failed.iter().filter(|f| f.waits_for.is_some()).collect();
    detail.extend((!behind.is_empty()).then(|| format!("Behind them: {}.", named(&behind))));
    let is = |why| own.iter().any(|failed| failed.why == why);
    let memory = "for memory, a larger memory in [resources] of bigbrotr.toml, then: bigbrotr config env && docker \
                  compose up -d";
    let is_of = |discovery| (own.iter()).any(|f| (f.table == DISCOVERY) == discovery);
    let fix = [
        is_of(false).then(|| Service::Maintain.log()),
        is_of(true).then(|| Service::Census.log()),
        is(FailedWhy::Memory).then(|| memory.to_owned()),
        is(FailedWhy::Space).then(|| "bigbrotr status disk".to_owned()),
    ];
    Some(Finding {
        key: "statistics.failed".to_owned(),
        severity: FindingSeverity::Warning,
        detail: detail.join(" "),
        fix: fix.into_iter().flatten().collect(),
    })
}

/// Why the installation of `engines` is not ready at `now_ms`, by the rule of the heartbeat: its verdict is neither
/// `ok` nor `warn` (docs/spec/flow.md#alerts).
async fn installation(
    engines: &Engines,
    keys: &FromKeys,
    path: &Path,
    now_ms: i64,
) -> Result<(), String> {
    let view = view(engines, &keys.limits(), path, now_ms)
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

/// What a run of `status` reads again at each screen of `--watch`.
struct Source {
    part: Option<StatusPart>,
    engines: Engines,
    /// The file as the roles have it: the limits, and what a part compares with.
    file: (Config, Derived),
    /// The path of `-c`: the edited file, for what is not applied.
    path: PathBuf,
    /// The canary pools of the file, for the census.
    pools: Pools,
    /// The file is that of a role that does not read `bandwidth`: its default is no limit of this installation.
    no_bandwidth: bool,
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
        let mut engines = Engines::of_env().map_err(|failure| failure.print(out))?;
        let applied = crate::deploy::applied_file(&global.config).and_then(|file| file.valid);
        let file = match applied {
            Some(file) => file,
            None => crate::estimated_file(global, out, "status has no limits to compare with")?,
        };
        if part == Some(StatusPart::Census) {
            engines.clickhouse = crate::login::clickhouse_of_census(&crate::env);
            if engines.clickhouse.is_none() {
                crate::engines(User::Reader, out)?;
            }
        }
        Ok(Source {
            part,
            no_bandwidth: crate::config::of_status(&global.config).is_some(),
            engines,
            pools: crate::census::pools(&file.0),
            file,
            path: global.config.clone(),
        })
    }

    async fn read(&mut self) -> Result<Reading, Failed> {
        let (config, derived) = &self.file;
        let mut limits = derived.limits();
        if self.no_bandwidth {
            limits.bandwidth = None;
        }
        let view = view(&self.engines, &limits, &self.path, crate::date::now_ms());
        if self.part == Some(StatusPart::Census) {
            let clickhouse = self.engines.clickhouse.as_deref().unwrap_or_default();
            let outward = crate::census::outward(config);
            let pools = &mut self.pools;
            let postgres = &self.engines.postgres;
            // Both at once: each waits for a dead engine.
            let (view, doc) = tokio::join!(view, {
                let measured = (&limits.relays, &*limits.networks);
                crate::census::document(clickhouse, postgres, pools, outward, measured)
            });
            // A census answers also where no collect has run.
            let verdict = view.ok().map(|view| view.doc.verdict);
            let doc = doc.map_err(|e| match e {
                LookupError::Store(e) => Failed::Store(e),
                e => Failed::Counts(e),
            })?;
            return Ok(Reading::Census(Box::new(doc(verdict))));
        }
        let v = view.await?;
        Ok(match self.part {
            None | Some(StatusPart::Census) => Reading::First(Box::new(v.doc)),
            Some(StatusPart::Collect) => {
                Reading::Collect(Box::new(v.collect_part().map_err(Failed::Read)?))
            }
            Some(StatusPart::History) => {
                Reading::History(Box::new(v.history_part().map_err(Failed::Read)?))
            }
            Some(StatusPart::Relays) => {
                let listed: Option<BTreeSet<&str>> = match &config.relays {
                    Relays::Discovered => None,
                    Relays::Listed(urls) => Some(urls.iter().map(RelayUrl::as_str).collect()),
                };
                let is_on = |url: &RelayUrl| config.networks.contains(&url.network());
                let is_read = |url: &str| {
                    listed.as_ref().is_none_or(|urls| urls.contains(url))
                        && canonical(url).as_ref().map_or(true, is_on)
                };
                let doc = out_of_live(&self.engines.postgres, &v, is_read).await?;
                Reading::Relays(Box::new(doc))
            }
            Some(StatusPart::Disk) => {
                let doc = v.disk_part(config.disk_free_min);
                Reading::Disk(Box::new(doc.map_err(Failed::Read)?))
            }
            Some(StatusPart::Backup) => Reading::Backup(Box::new(v.backup_part())),
        })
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

/// `bigbrotr status` and its parts: the configuration for the limits, `BIGBROTR_POSTGRES_URL` for the rows. Of
/// ClickHouse it reads the ledger, when that answers in 3 s, and for the part of the census the counts. `--watch` reads
/// and prints again every 2 s until Ctrl-C: a reading that fails after one that did not prints its problem, and the
/// next one is tried.
pub(crate) fn command(args: StatusArgs, global: &Global, out: &Out) -> u8 {
    let ready = Source::of(args.part, global, out)
        .and_then(|source| crate::runtime(out).map(|runtime| (source, runtime)));
    let (mut source, runtime) = match ready {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let screens = async {
        let mut printed = false;
        loop {
            match source.read().await {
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
