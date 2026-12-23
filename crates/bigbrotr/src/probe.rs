//! `bigbrotr relay check <relay>` (docs/spec/collect.md#class, docs/spec/cli.md#relay): the class probe of `net` on the
//! real socket of one relay, run by the history part of an actor of its own (`actor::spawn_probe`: one socket, no live
//! subscription), and its `bigbrotr.relay.probe/1` document. The actor dials
//! through the dial guard with the addresses of the engines refused, and through the per-relay and per-host budget
//! of `net::addr`, as the actors of collect.
//!
//! The hourly budget of new connections that collect, the census and the CLI share (docs/spec/collect.md#limits): before
//! its first dial the command reads the pause of the host and the counts of this UTC hour of the relay and of its host
//! in `relay_status`, then counts that dial, as the census does (`admitted`); it opens no socket in a pause or with
//! the budget of the hour spent, and exits with the time it can go. A relay that closes its socket gets a new one for
//! the next step: the command counts each of those dials when the probe ends (`count_more`). A host with no relay in
//! the registry has no row to count in, as for a candidate of the census. It writes nothing else: no `checks` row.

use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{ProblemDoc, ProblemType};
use bigbrotr_core::permit::Pool;
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_core::{Class, EventId, KindPolicy, Level, RelayId, SessionId, shell_word};
use bigbrotr_net::actor::{self, Ids, Limits, Report, Shared, Stop};
use bigbrotr_net::addr::{CONNECTIONS_PER_HOST, CONNECTIONS_PER_RELAY, Clock, Table, TokioClock};
use bigbrotr_net::dial::{DialError, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_net::neg::ListRoom;
use bigbrotr_store::coordination::{Coordination, RelayLookup};
use bigbrotr_store::{Error, engine_hosts};
use schemars::JsonSchema;
use serde::Serialize;
use tokio::sync::mpsc;

use crate::cli::{Class as Exit, Failure, Global, Out, Style};
use crate::collect::{Resolver, engine_addresses, no_address};
use crate::config::MESSAGE_POOL;
use crate::date::unix_ms;
use crate::render::form::{second, thousands};

/// The probe gives up after this long with no class (exit 1). A silent relay ends each step at its open timeout (10 s)
/// and silence (30 s), 160 s for four steps. A relay that keeps a step alive with bytes and never ends it, or a NIP-77
/// relay with many slow rounds (each round has its own silence), reaches it.
pub(crate) const DEADLINE: Duration = Duration::from_secs(180);
/// A stopped actor sends its goodbye within 1 s (`actor::GOODBYE_WAIT`); the command does not wait longer.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// The budget of new connections counts per UTC clock hour (docs/spec/collect.md#limits).
const HOUR: Duration = Duration::from_secs(3_600);
/// The largest `max_event_size` of the file, its default (docs/spec/config.md#event-size): no step fails on an event
/// that a collect of any file admits.
const MAX_EVENT_SIZE: u32 = 512 * 1024;
/// The history pool of the one actor (docs/spec/flow.md#permits): room and credit for the largest NIP-77 message
/// (2 MiB) and the reservation of a step by 500 ids (1.25 MB) at once. The live pool is empty: no live part runs.
const HISTORY_BYTES: u64 = 16 << 20;
/// The reports of the actor wait in a channel of this many messages; the command reads them all.
const QUEUE: usize = 64;

/// `bigbrotr.relay.probe/1`: the result of the class probe of one relay (docs/spec/collect.md#class).
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ProbeDoc {
    pub(crate) format: ProbeFormat,
    /// A class was found: always true; a probe with no class prints a problem document.
    pub(crate) ok: bool,
    /// The canonical URL (URL rules v1).
    pub(crate) url: String,
    /// The relay number; null for a URL that is no relay of the registry.
    pub(crate) relay_id: Option<u32>,
    pub(crate) network: String,
    /// `nip77`, `paged` or `live` (no history served).
    pub(crate) class: Class,
    /// Step 1 got `CLOSED auth-required:` or `restricted:`.
    pub(crate) auth_required: bool,
    /// The page of the walks: the start value, which a walk measures (the probe does not).
    pub(crate) page: u32,
    /// Class `nip77`: the largest NIP-77 frame of the client, in bytes before hex, from the largest frame of step 2;
    /// `null` for the other classes.
    pub(crate) frame_limit_bytes: Option<u32>,
    /// `true`: step 4 served an id after an empty step 3, so the relay answers broad filters with nothing; `false`:
    /// it did not, or step 3 was not empty and step 4 was not sent; `null`: the probe had no id to ask.
    pub(crate) broad_filters_refused: Option<bool>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum ProbeFormat {
    #[serde(rename = "bigbrotr.relay.probe/1")]
    V1,
}

/// Why a probe gave no class.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NoClass {
    /// The host resolves to an address that the dial guard refuses (docs/spec/census.md#dial-guard).
    Blocked(IpAddr),
    /// The lookup of the host failed.
    Dns(DialError),
    /// The relay refused this installation; `retry_after_s` is its own wait, when it gave one.
    Refused {
        refusal: Refusal,
        retry_after_s: Option<u32>,
    },
    /// The probe measured nothing: a dial failed, or the socket closed before a step was read.
    Nothing,
    /// A refusal paused the host for collect, the census and the CLI until this time: no socket was opened.
    Paused(SystemTime),
    /// The new connections of this UTC hour are spent: 60 of the host when `host`, else 12 of the relay. No socket
    /// was opened; the next hour starts at `until`.
    Spent { until: SystemTime, host: bool },
    /// No class after `DEADLINE`.
    Deadline,
    /// Ctrl-C.
    Interrupted,
}

/// The command: exit 0 with a class; 2 for a URL that a retry cannot probe; 1 when the relay gave no class now, or the
/// shared budget lets no connection go now; 130 after Ctrl-C (docs/spec/cli.md#exit-codes).
pub(crate) fn command(input: &str, store: bool, global: &Global, out: &Out) -> u8 {
    let url = match crate::cli::relay_reference(input, out) {
        Ok(url) => url,
        Err(code) => return code,
    };
    if store {
        return Failure::unbuilt("relay check --store").print(out);
    }
    let identity = match crate::config::identity(&global.config) {
        Ok(identity) => identity,
        Err(errors) => {
            return crate::file_error(global, &errors, "no relay is tested").print(out);
        }
    };
    if url.network() != Network::Clearnet {
        return Failure::new(
            Exit::Usage,
            ProblemType::NotApplicable,
            format!("{url} is a {} relay", url.network().as_str()),
            "this build dials clearnet relays only; overlay networks come with v0.5".into(),
            Vec::new(),
        )
        .print(out);
    }
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let hosts = match engine_hosts(&ch, &pg) {
        Ok(hosts) => hosts,
        Err(e) => return out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
    };
    let result = runtime.block_on(async {
        // The resolver of collect: the same lookup of the engine hosts and of the relays.
        let resolver = Resolver::new().map_err(Fail::Host)?;
        let engines = engine_addresses(&hosts, &resolver, Duration::ZERO)
            .await
            .map_err(Fail::Engine)?;
        let guard = identity.guard(engines);
        if let Err(no) = guarded(&url, &guard, &resolver).await {
            return Ok((Err(no), false));
        }
        let budget = Coordination::connect(&pg).await.map_err(Fail::Store)?;
        let counted = match admitted(&budget, &url, SystemTime::now())
            .await
            .map_err(Fail::Store)?
        {
            Ok(counted) => counted,
            Err(no) => return Ok((Err(no), false)),
        };
        // The dial is counted in the row of the relay, so a relay of the registry has its row here.
        let relay_id = match budget.relay(&url).await.map_err(Fail::Store)? {
            RelayLookup::Row(row) => u32::try_from(row.tick.relay).ok(),
            RelayLookup::NoRow | RelayLookup::NoRelay => None,
        };
        let interrupted = async {
            // A handler that does not start leaves the probe to its deadline.
            if tokio::signal::ctrl_c().await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        let (probed, dials) = probe(
            url.clone(),
            guard,
            resolver,
            Vec::new(),
            DEADLINE,
            interrupted,
        )
        .await;
        if counted {
            count_more(&budget, &url, dials, SystemTime::now()).await;
        }
        Ok((probed.map(|doc| ProbeDoc { relay_id, ..doc }), counted))
    });
    match result {
        Ok((Ok(doc), _)) => out.document(&doc, |style| text(&doc, style)),
        Ok((Err(no), counted)) => out.problem(&problem(&url, &no, counted), exit(&no)),
        Err(Fail::Engine(host)) => no_address(&host, "the probe").print(out),
        Err(Fail::Host(e)) => {
            Failure::internal("the DNS resolver does not start".into(), e.to_string()).print(out)
        }
        Err(Fail::Store(e)) => out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
    }
}

/// The host of the command failed before a dial.
enum Fail {
    Engine(String),
    Host(std::io::Error),
    /// The budget was not read or the dial not counted: no dial without its count.
    Store(Error),
}

/// A first lookup of `url` through `guard`, before the budget and the dial: it names a refused address or a failed
/// lookup. The actor looks up and checks again at its dial.
pub(crate) async fn guarded<R: Resolve>(
    url: &RelayUrl,
    guard: &Guard,
    resolver: &R,
) -> Result<(), NoClass> {
    match guard.resolve(url, resolver).await {
        Ok(_) => Ok(()),
        Err(DialError::Blocked { addr, .. }) => Err(NoClass::Blocked(addr.ip())),
        Err(e) => Err(NoClass::Dns(e)),
    }
}

/// The shared budget at `at` before the first dial of a command to `url` (docs/spec/collect.md#limits): the pause of
/// its host, then the new connections of this UTC hour of its host (60) and of the relay (12), from the rows of
/// `relay_status` that collect, the census and the CLI count in; then the count of that dial
/// (`Coordination::count_url`): in the row of the relay, or of the lowest relay of its host for a URL that the
/// registry does not have, so the sum of the host has it. `Ok(Ok(counted))`: the dial goes; `counted` is false for a
/// host with no relay in the registry, which has no row: nothing counts its connections. `Ok(Err)`: the wait, with
/// nothing counted.
pub(crate) async fn admitted(
    budget: &Coordination,
    url: &RelayUrl,
    at: SystemTime,
) -> Result<Result<bool, NoClass>, Error> {
    let Some((_, host)) = budget.url_host(url, at).await? else {
        return Ok(Ok(false));
    };
    if let Some(until) = host.refused_until.filter(|u| *u > at) {
        return Ok(Err(NoClass::Paused(until)));
    }
    let hour = hour_start(at);
    let relay_hour = match budget.relay(url).await? {
        RelayLookup::Row(s) if s.hour_start == Some(hour) => {
            usize::try_from(s.conns_hour).unwrap_or(0)
        }
        _ => 0,
    };
    let host_spent = usize::try_from(host.conns_hour).unwrap_or(usize::MAX) >= CONNECTIONS_PER_HOST;
    if host_spent || relay_hour >= CONNECTIONS_PER_RELAY {
        return Ok(Err(NoClass::Spent {
            until: hour + HOUR,
            host: host_spent,
        }));
    }
    Ok(Ok(budget.count_url(url, at).await?))
}

/// Counts at `at` the `dials` of a probe after its first, which `admitted` counted, in the same row: each new socket
/// of a relay that closed the one before. The probe has ended, so a count that fails is only logged.
pub(crate) async fn count_more(budget: &Coordination, url: &RelayUrl, dials: u64, at: SystemTime) {
    for _ in 1..dials {
        if let Err(e) = budget.count_url(url, at).await {
            tracing::warn!(error = %e, "a connection of the probe is not counted in the shared budget");
            return;
        }
    }
}

/// The start of the UTC hour of `at`; a time before 1970 reads as 1970.
fn hour_start(at: SystemTime) -> SystemTime {
    let secs = at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    UNIX_EPOCH + Duration::from_secs(secs - secs % HOUR.as_secs())
}

/// The probe of `url` by the history part of an actor of its own, with `ids` for step 4, after `guarded`. Ends with a
/// class, or without one at a refusal, at a probe that measured nothing, after `deadline`, or when `interrupted`
/// ends. The actor stops before it returns. Also returns the dials that its table let through, failed ones too, as
/// the budget counts them: the first, and one for each new socket after the relay closed the one before.
pub(crate) async fn probe<R: Resolve + Send + Sync + 'static>(
    url: RelayUrl,
    guard: Guard,
    resolver: R,
    ids: Vec<EventId>,
    deadline: Duration,
    interrupted: impl Future<Output = ()>,
) -> (Result<ProbeDoc, NoClass>, u64) {
    let clock: Arc<dyn Clock> = Arc::new(TokioClock::default());
    let net = NetMetrics::default();
    let shared = Shared {
        guard,
        resolver: Arc::new(resolver),
        table: Table::new(Arc::clone(&clock), &net),
        clock,
        ids: Arc::new(LocalIds::default()),
        limits: Limits::start(MAX_EVENT_SIZE),
        // Room for the largest set of a window (`neg::SET_MAX`): this is the one reconciliation of the process.
        lists: ListRoom::of_rest(1 << 30),
        policy: Arc::new(KindPolicy::all(Level::Full)),
        fingerprints: Arc::new(|_| None),
        verify: bigbrotr_net::verify::Verify::per_core(),
        bandwidth: None,
        samples: false,
        evidence: false,
        auth: None,
    };
    let pool = Pool::new(0, HISTORY_BYTES, MESSAGE_POOL);
    pool.credit().set(HISTORY_BYTES);
    let (sink, mut reports) = mpsc::channel(QUEUE);
    // The handle lives until the stop below: a dropped handle stops the history part, and the probe with it.
    let handle = actor::spawn_probe(RelayId(0), url.clone(), shared, pool, sink);
    let asked = !ids.is_empty();

    let mut result = handle.probe(ids);
    let mut refused = None;
    let measured = async {
        loop {
            tokio::select! {
                got = &mut result => break got.ok(),
                // Only a refusal is read: the probe is a measurement, nothing is kept.
                Some(report) = reports.recv() => note(&mut refused, report),
            }
        }
    };
    let ended = tokio::select! {
        got = measured => got.ok_or(NoClass::Nothing),
        () = tokio::time::sleep(deadline) => Err(NoClass::Deadline),
        () = interrupted => Err(NoClass::Interrupted),
    };
    // A refusal is sent before the probe drops its reply: it is in the channel now.
    while let Ok(report) = reports.try_recv() {
        note(&mut refused, report);
    }
    handle.stop(Stop::Clean);
    let _ = tokio::time::timeout(STOP_WAIT, async {
        tokio::join!(handle.join(), async {
            while reports.recv().await.is_some() {}
        })
    })
    .await;
    // After the stop: the actor dials no more.
    let dials = net.connections_opened.get();

    let doc = match (ended, refused) {
        (Err(NoClass::Nothing), Some((refusal, retry_after_s))) => Err(NoClass::Refused {
            refusal,
            retry_after_s,
        }),
        (ended, _) => ended.map(|probed| {
            let probe = probed.probe;
            ProbeDoc {
                format: ProbeFormat::V1,
                ok: true,
                url: url.to_string(),
                // The probe knows no registry: the command fills it.
                relay_id: None,
                network: url.network().as_str().to_owned(),
                class: probe.class,
                auth_required: probe.auth_required,
                page: probe.page,
                frame_limit_bytes: (probe.class == Class::Nip77).then_some(probe.frame_limit),
                broad_filters_refused: asked.then_some(probe.broad_filters_refused),
            }
        }),
    };
    (doc, dials)
}

/// Keeps the first refusal that the actor reports.
fn note(refused: &mut Option<(Refusal, Option<u32>)>, report: Report) {
    if let Report::Refused {
        refusal,
        retry_after_s,
        ..
    } = report
    {
        refused.get_or_insert((refusal, retry_after_s));
    }
}

/// Session ids that no row ever holds: `Shared` takes a source of ids, and the history part of a probe takes none.
#[derive(Default)]
struct LocalIds(AtomicU64);

impl Ids for LocalIds {
    fn next(&self) -> Pin<Box<dyn Future<Output = SessionId> + Send + '_>> {
        let id = self.0.fetch_add(1, Ordering::Relaxed) + 1;
        Box::pin(async move { SessionId(id) })
    }
}

/// docs/spec/cli.md#exit-codes: a refused address fails again without a change (2); the rest can pass later (1).
fn exit(no: &NoClass) -> u8 {
    match no {
        NoClass::Blocked(_) => 2,
        NoClass::Interrupted => 130,
        NoClass::Dns(_)
        | NoClass::Refused { .. }
        | NoClass::Nothing
        | NoClass::Paused(_)
        | NoClass::Spent { .. }
        | NoClass::Deadline => 1,
    }
}

/// The problem document of a probe with no class; `counted`: `admitted` counted its dials. No byte of it comes from
/// the relay: the refusal is its class and its wait, never its text.
fn problem(url: &RelayUrl, no: &NoClass, counted: bool) -> ProblemDoc {
    let nothing = "nothing was written".to_owned();
    // After a dial: its count in the shared budget, when its host has a row to count in.
    let after = if counted {
        "nothing was written but the count of its connections in the hourly budget"
    } else {
        nothing.as_str()
    };
    let again = format!("bigbrotr relay check {}", shell_word(url.as_str()));
    let utc = |t: &SystemTime| format!("{} UTC", second(unix_ms(*t)));
    match no {
        NoClass::Blocked(ip) => ProblemDoc::new(
            ProblemType::BlockedAddress,
            format!("{url} resolves to an address that is never dialled"),
            format!(
                "{ip} is private, reserved or an engine address (docs/spec/census.md#dial-guard); {nothing}"
            ),
            vec!["check the DNS records of the relay host".into()],
        ),
        NoClass::Dns(e) => ProblemDoc::new(
            ProblemType::RelayUnreachable,
            format!("the host of {url} has no address"),
            format!("{e}; {nothing}"),
            vec![again],
        ),
        NoClass::Refused {
            refusal,
            retry_after_s,
        } => {
            let answer = match refusal {
                Refusal::Http(status) => format!("http {status}"),
                Refusal::ClosedRateLimited => "CLOSED rate-limited".to_owned(),
                Refusal::Notice => "a rate NOTICE".to_owned(),
            };
            let wait =
                retry_after_s.map_or(String::new(), |s| format!(", and asked to wait {s} s"));
            ProblemDoc::new(
                ProblemType::RelayRefused,
                format!("{url} refused this installation"),
                format!("the relay answered {answer}{wait}; a refusal is no class; {after}"),
                vec![format!("try again later: {again}")],
            )
        }
        NoClass::Paused(until) => ProblemDoc::new(
            ProblemType::HostPaused,
            format!("the host of {url} is paused until {}", utc(until)),
            format!(
                "a refused answer paused every new connection of collect, the census and the CLI to this host \
                 (docs/spec/collect.md#backoff); no socket was opened; {nothing}"
            ),
            vec![format!("after {}: {again}", utc(until))],
        ),
        NoClass::Spent { until, host } => {
            let (who, n) = if *host {
                (format!("the host of {url}"), CONNECTIONS_PER_HOST)
            } else {
                (url.to_string(), CONNECTIONS_PER_RELAY)
            };
            ProblemDoc::new(
                ProblemType::ProbeLimit,
                format!("{who} had its {n} new connections of this hour"),
                format!(
                    "collect, the census and the CLI share them in each UTC hour (docs/spec/collect.md#limits); the \
                     next hour starts at {}; no socket was opened; {nothing}",
                    utc(until)
                ),
                vec![format!("after {}: {again}", utc(until))],
            )
        }
        NoClass::Nothing => ProblemDoc::new(
            ProblemType::RelayUnreachable,
            format!("{url} gave no answer to measure"),
            format!("the connection failed or closed before a step of the probe was read; {after}"),
            vec![format!("{again} -v")],
        ),
        NoClass::Deadline => ProblemDoc::new(
            ProblemType::RelayTimeout,
            format!("{url} gave no class in {} s", DEADLINE.as_secs()),
            format!("a step of the probe stayed open without its end; {after}"),
            vec![again],
        ),
        NoClass::Interrupted => ProblemDoc::new(
            ProblemType::Interrupted,
            "the probe was interrupted".into(),
            format!("Ctrl-C stopped the probe before it gave a class; {after}"),
            Vec::new(),
        ),
    }
}

/// The text of the document (docs/spec/cli.md#output): the URL line and the class line on a terminal; tab-separated
/// words and bare numbers in a pipe; with `-q` the class only.
pub(crate) fn text(doc: &ProbeDoc, style: &Style) -> String {
    let class = match doc.class {
        Class::Nip77 => "nip77",
        Class::Paged => "paged",
        Class::Live => "live",
    };
    if style.quiet {
        return format!("{class}\n");
    }
    let access = if doc.auth_required {
        "auth required"
    } else {
        "anon"
    };
    let broad = match doc.broad_filters_refused {
        Some(true) => "refused",
        Some(false) => "served",
        None => "not checked",
    };
    if style.tty {
        let frame = doc.frame_limit_bytes.map_or(String::new(), |b| {
            format!(" · frame {} B", thousands(b.into()))
        });
        let relay = doc
            .relay_id
            .map_or(String::new(), |id| format!(" · relay {id}"));
        format!(
            "{}{relay} · {}\n  class    {class} · access {access} · page {}{frame} · broad filters {broad}\n",
            doc.url, doc.network, doc.page
        )
    } else {
        let frame = doc
            .frame_limit_bytes
            .map_or("-".to_owned(), |b| b.to_string());
        let broad = if doc.broad_filters_refused.is_some() {
            broad
        } else {
            "-"
        };
        let access = if doc.auth_required { "auth" } else { "anon" };
        let relay = doc.relay_id.map_or("-".to_owned(), |id| id.to_string());
        format!(
            "{}\t{relay}\t{}\t{class}\t{access}\t{}\t{frame}\t{broad}\n",
            doc.url, doc.network, doc.page
        )
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use bigbrotr_core::Event;
    use bigbrotr_core::RelayId;
    use bigbrotr_core::refusal::Refusal;
    use bigbrotr_core::url::canonical;
    use bigbrotr_core::{Class, EventId};
    use bigbrotr_net::addr::CONNECTIONS_PER_RELAY;
    use bigbrotr_net::dial::{Dns, Guard, Resolve};
    use bigbrotr_replay::fixtures::synthetic_at;
    use bigbrotr_replay::{
        Class as ReplayClass, Config, Hostile, Over, Rate, Refusal as Mode, Server,
    };
    use bigbrotr_store::coordination::Coordination;
    use bigbrotr_store::testkit::TempDb;
    use tokio::time::Instant;

    use super::{DEADLINE, NoClass, ProbeDoc, admitted, count_more, guarded, probe};

    /// Every name has `ip`: the replay relays listen on loopback, which the URL rules refuse as a literal.
    struct At(IpAddr);

    impl Resolve for At {
        async fn lookup(&self, _host: &str) -> Result<Vec<IpAddr>, Dns> {
            Ok(vec![self.0])
        }
    }

    /// Events two hours old by the wall clock that the probe reads: below `until` of step 3 (now − 1 h) and outside
    /// the last hour that step 2 reconciles.
    fn old(n: usize) -> Vec<Event> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        synthetic_at(n, now - 7_200)
    }

    /// One replay relay with `corpus`, playing `hostile` when given, of class `class`, live events at `rate`.
    async fn relay(
        corpus: Vec<Event>,
        hostile: Option<Hostile>,
        class: ReplayClass,
        rate: Rate,
    ) -> bigbrotr_replay::Handle {
        Server::spawn(Config {
            corpus,
            relays: usize::from(hostile.is_none()),
            rate,
            hostile: hostile.into_iter().collect(),
            classes: vec![class],
            served_log: None,
        })
        .await
        .unwrap()
    }

    /// The probe of the relay of `net` by a name that resolves to its loopback address, never interrupted.
    async fn run(net: &bigbrotr_replay::Handle, ids: Vec<EventId>) -> Result<ProbeDoc, NoClass> {
        run_until(net, ids, DEADLINE).await.0
    }

    /// `run` with the deadline `deadline`, and the dials that the table of the probe let through.
    async fn run_until(
        net: &bigbrotr_replay::Handle,
        ids: Vec<EventId>,
        deadline: Duration,
    ) -> (Result<ProbeDoc, NoClass>, u64) {
        let url = canonical(&format!("ws://relay.test:{}", net.addr(0).port())).unwrap();
        let (guard, at) = (Guard::default(), At(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        if let Err(no) = guarded(&url, &guard, &at).await {
            return (Err(no), 0);
        }
        probe(url, guard, at, ids, deadline, std::future::pending()).await
    }

    /// Returns when the relay of `net` has parsed `n` requests (`REQ`, `COUNT`, `NEG-OPEN`).
    async fn requests(net: &bigbrotr_replay::Handle, n: usize) {
        while net.counters(0).requests.len() < n {
            tokio::task::yield_now().await;
        }
    }

    /// The `type` of the problem document of `no`, and the exit code of the command.
    fn outcome(no: &NoClass) -> (String, u8) {
        let url = canonical("wss://relay.test").unwrap();
        (super::problem(&url, no, true).kind, super::exit(no))
    }

    /// The text of `doc` in a pipe.
    fn piped(doc: &ProbeDoc) -> String {
        super::text(
            doc,
            &crate::cli::Style {
                tty: false,
                color: false,
                quiet: false,
                width: 80,
            },
        )
    }

    /// Each class (docs/spec/collect.md#class, step 5) of a relay behind a proxy that lets one connection per address
    /// through and answers the next with HTTP 503 (`limit_conn` of nginx): the input of review round 1 of #1470, where a
    /// live socket beside the probe took the one place and the command printed no class.
    fn one_place() -> Option<Hostile> {
        Some(Hostile::LimitConn {
            per_address: 1,
            over: Over::Http503,
        })
    }

    // Property: behind `LimitConn` with one place per address and HTTP 503 past it, the probe gives the class of each
    // replay relay, and the command prints it: the relay sees exactly one upgrade and only the probe's requests,
    // step 1, `NEG-OPEN` and step 3, none on a `live` subscription. Source of truth: the replay's counters, the
    // replay corpus (its event times) against step 5 of docs/spec/collect.md#class, and the class each relay plays.
    #[tokio::test(start_paused = true)]
    async fn one_socket_and_no_live_req_for_each_class() {
        let cases = [
            (
                old(5),
                ReplayClass::Nip77(Default::default()),
                Class::Nip77,
                "nip77",
            ),
            (old(5), ReplayClass::Paged, Class::Paged, "paged"),
            (Vec::new(), ReplayClass::Paged, Class::Live, "live"),
        ];
        for (corpus, class, want, word) in cases {
            let net = relay(corpus, one_place(), class, Rate::off()).await;
            let (got, dials) = run_until(&net, Vec::new(), DEADLINE).await;
            let got = got.unwrap();
            assert_eq!(got.class, want);
            let counters = net.counters(0);
            assert_eq!(counters.upgrades.len(), 1, "{word}");
            assert_eq!(dials, 1, "{word}");
            assert_eq!(counters.requests.len(), 3, "{word}");
            assert!(counters.reqs.iter().all(|r| r.sub != "live"), "{word}");
            assert_eq!(counters.reqs[0].filters[0].limit, Some(0), "{word}");
            assert_eq!(piped(&got).split('\t').nth(3), Some(word));
        }
    }

    // Property: a flood of `NOTICE`s on the probe's socket, each with an escape byte, while a step waits for its
    // answer, is no refusal and no failure: the probe gives the class, on its one socket, and no byte of a `NOTICE`
    // reaches the document or its text. Source of truth: the replay's `notice`, its upgrade count, and the corpus.
    #[tokio::test(start_paused = true)]
    async fn notice_flood_still_gives_the_class() {
        let net = relay(old(5), one_place(), ReplayClass::Paged, Rate::off()).await;
        let probing = run(&net, Vec::new());
        tokio::pin!(probing);
        let mut flooded = false;
        let got = loop {
            tokio::select! {
                biased;
                got = &mut probing => break got,
                () = tokio::task::yield_now() => {
                    if !flooded && !net.counters(0).requests.is_empty() {
                        for i in 0..500 {
                            net.notice(0, &format!("note {i} \u{1b}[31m"));
                        }
                        flooded = true;
                    }
                }
            }
        };
        assert!(flooded, "the probe ended before the flood");
        let got = got.unwrap();
        assert_eq!(got.class, Class::Paged);
        assert_eq!(net.counters(0).upgrades.len(), 1);
        let json = serde_json::to_string(&got).unwrap();
        assert!(!json.contains('\u{1b}') && !piped(&got).contains('\u{1b}'));
    }

    // Property: the relay closes the socket in the middle of step 1. When it serves again, the next steps go out on a
    // second socket and the class is that of the relay; when it does not, the probe measured nothing: exit 1 with
    // `relay-unreachable`, inside the deadline. Neither sends a `live` subscription. The probe gives the command each
    // dial of its table for the shared budget: both upgrades when the relay serves again, and the dial to the closed
    // port too when it does not (a dial that the budget let through counts, docs/spec/collect.md#limits). Source of
    // truth: the replay's `kill` and `restart`, its counters, and the class it plays (`NoEose` keeps step 1 open until
    // the close).
    #[tokio::test(start_paused = true)]
    async fn close_in_the_middle_of_the_probe() {
        for again in [true, false] {
            let net = relay(
                old(5),
                Some(Hostile::NoEose),
                ReplayClass::Nip77(Default::default()),
                Rate::off(),
            )
            .await;
            let start = Instant::now();
            let ((got, dials), ()) = tokio::join!(run_until(&net, Vec::new(), DEADLINE), async {
                requests(&net, 1).await;
                net.kill(0).await;
                if again {
                    net.restart(0).await.unwrap();
                }
            });
            assert!(start.elapsed() < DEADLINE, "again {again}");
            let counters = net.counters(0);
            assert!(
                counters.reqs.iter().all(|r| r.sub != "live"),
                "again {again}"
            );
            if again {
                assert_eq!(got.unwrap().class, Class::Nip77);
                assert_eq!(counters.upgrades.len(), 2);
                assert_eq!(dials, 2);
            } else {
                assert_eq!(counters.upgrades.len(), 1);
                assert_eq!(dials, 2);
                let no = got.unwrap_err();
                assert_eq!(no, NoClass::Nothing);
                assert_eq!(
                    outcome(&no),
                    ("/docs/problems#relay-unreachable".to_owned(), 1)
                );
            }
        }
    }

    // Property: the deadline of the command ends the probe in whichever step it falls: no class (`relay-timeout`,
    // exit 1), no request after it, and the probe returns within the stop wait after it; a deadline after the end of
    // the probe changes nothing. Source of truth: the replay's request times on a `Slow` relay (8 bytes a second of
    // the paused clock, so each answer takes seconds) of a probe with no deadline, and the request count of each
    // probe with one.
    #[tokio::test(start_paused = true)]
    async fn deadline_in_each_step() {
        let slow = || {
            relay(
                old(5),
                Some(Hostile::Slow { bytes_per_s: 8 }),
                ReplayClass::Nip77(Default::default()),
                Rate::off(),
            )
        };
        let net = slow().await;
        let start = Instant::now();
        let full = run(&net, Vec::new()).await.unwrap();
        let end = start.elapsed();
        let sent: Vec<Duration> = net
            .counters(0)
            .requests
            .iter()
            .map(|t| *t - start)
            .collect();
        assert_eq!(sent.len(), 3, "{sent:?}");
        let mut marks = sent.clone();
        marks.push(end);
        for step in 0..sent.len() {
            let net = slow().await;
            // Halfway between the request of this step and the next request, or the end.
            let deadline = (marks[step] + marks[step + 1]) / 2;
            assert!(
                deadline > marks[step] && deadline < marks[step + 1],
                "{marks:?}"
            );
            let start = Instant::now();
            let no = run_until(&net, Vec::new(), deadline).await.0.unwrap_err();
            assert_eq!(no, NoClass::Deadline, "step {}", step + 1);
            assert!(
                start.elapsed() < deadline + super::STOP_WAIT,
                "step {}",
                step + 1
            );
            assert_eq!(net.counters(0).requests.len(), step + 1, "{marks:?}");
            assert_eq!(outcome(&no), ("/docs/problems#relay-timeout".to_owned(), 1));
        }
        let net = slow().await;
        let got = run_until(&net, Vec::new(), end + Duration::from_secs(1))
            .await
            .0
            .unwrap();
        assert_eq!(got.class, full.class);
        assert_eq!(full.class, Class::Nip77);
    }

    // Property: the class of the step 5 table of docs/spec/collect.md#class, one replay relay per class: a NIP-77
    // relay with history is `nip77` with its frame limit; a relay that answers NEG-OPEN with NEG-ERR and serves an
    // event below `until` is `paged`; the same relay with nothing older than 1 h is `live`. Source of truth: the
    // replay corpus (its event times) and the class each replay relay plays.
    #[tokio::test(start_paused = true)]
    async fn class_of_each_replay_relay() {
        let nip77 = relay(
            old(5),
            None,
            ReplayClass::Nip77(Default::default()),
            Rate::off(),
        )
        .await;
        let got = run(&nip77, Vec::new()).await.unwrap();
        assert_eq!(got.class, Class::Nip77);
        // An empty set gives small frames: the limit is the smallest the negentropy reference takes.
        assert_eq!(got.frame_limit_bytes, Some(4_096));
        assert_eq!(
            (got.auth_required, got.page, got.broad_filters_refused),
            (false, 500, None)
        );

        let paged = relay(old(5), None, ReplayClass::Paged, Rate::off()).await;
        let got = run(&paged, Vec::new()).await.unwrap();
        assert_eq!((got.class, got.frame_limit_bytes), (Class::Paged, None));

        let live = relay(Vec::new(), None, ReplayClass::Paged, Rate::off()).await;
        let got = run(&live, Vec::new()).await.unwrap();
        assert_eq!((got.class, got.frame_limit_bytes), (Class::Live, None));

        let json = serde_json::to_string(&got).unwrap();
        assert!(
            json.starts_with("{\"format\":\"bigbrotr.relay.probe/1\",\"ok\":true,"),
            "{json}"
        );
        assert!(json.contains("\"class\":\"live\""), "{json}");
    }

    // Property: with an id to ask, a relay that answers every broad filter with an empty EOSE and serves the id is
    // flagged `broad filters refused` and is class `live`. Source of truth: the replay mode `EmptyAnswer` and the
    // id of its corpus.
    #[tokio::test(start_paused = true)]
    async fn broad_filters_refused_with_an_id() {
        let corpus = old(5);
        let id = corpus[0].id;
        let net = relay(
            corpus,
            Some(Hostile::EmptyAnswer),
            ReplayClass::Paged,
            Rate::off(),
        )
        .await;
        let got = run(&net, vec![id]).await.unwrap();
        assert_eq!(
            (got.class, got.broad_filters_refused),
            (Class::Live, Some(true))
        );
    }

    // Property: a hostile relay gives a class or a probe with no class, never a panic, and the probe ends inside
    // `DEADLINE`: garbage messages and a message far above the limit still give a class; a relay that never sends a
    // byte gives nothing to measure; one that keeps step 1 open with live events and no EOSE reaches the deadline.
    // Source of truth: the replay modes, and the deadline of the command, on the paused clock.
    #[tokio::test(start_paused = true)]
    async fn hostile_relays_end_inside_the_deadline() {
        for hostile in [Hostile::Malformed, Hostile::Huge { bytes: 4 << 20 }] {
            let net = relay(
                old(5),
                Some(hostile.clone()),
                ReplayClass::Paged,
                Rate::off(),
            )
            .await;
            let start = Instant::now();
            let got = run(&net, Vec::new()).await;
            assert!(got.is_ok(), "{hostile:?}: {got:?}");
            assert!(start.elapsed() < DEADLINE, "{hostile:?}");
        }

        let silent = relay(
            old(5),
            Some(Hostile::LimitConn {
                per_address: 0,
                over: Over::Drop,
            }),
            ReplayClass::Paged,
            Rate::off(),
        )
        .await;
        let start = Instant::now();
        assert_eq!(
            run(&silent, Vec::new()).await.unwrap_err(),
            NoClass::Nothing
        );
        assert!(start.elapsed() < DEADLINE);

        let endless = relay(
            old(5),
            Some(Hostile::NoEose),
            ReplayClass::Paged,
            Rate::live(1.0),
        )
        .await;
        let start = Instant::now();
        assert_eq!(
            run(&endless, Vec::new()).await.unwrap_err(),
            NoClass::Deadline
        );
        assert!(start.elapsed() < DEADLINE + super::STOP_WAIT + super::STOP_WAIT);
    }

    // Property: a refusal is no class: the probe ends with the refusal and the relay's own wait. Source of truth:
    // the replay mode `Refuse` (429 with `Retry-After: 120` on the upgrade).
    #[tokio::test(start_paused = true)]
    async fn refusal_is_no_class() {
        let net = relay(
            old(5),
            Some(Hostile::Refuse(Mode::Upgrade {
                status: 429,
                retry_after_s: Some(120),
                headers: Vec::new(),
            })),
            ReplayClass::Paged,
            Rate::off(),
        )
        .await;
        let no = run(&net, Vec::new()).await.unwrap_err();
        assert_eq!(
            no,
            NoClass::Refused {
                refusal: Refusal::Http(429),
                retry_after_s: Some(120),
            }
        );
        assert_eq!(outcome(&no), ("/docs/problems#relay-refused".to_owned(), 1));
        assert_eq!(net.counters(0).upgrades.len(), 1);
    }

    // Property: the text is a rendering of the document: on a terminal the URL line and the class line of the
    // example of docs/spec/collect.md#class (no step lines), with no number for a URL that is no relay; in a pipe
    // tab-separated words and bare numbers, `-` for not measured; with `-q` the class only. Source of truth: the
    // "Terminal", "Pipe" and `-q` rows of docs/spec/cli.md#output.
    #[test]
    fn text_on_terminal_pipe_and_quiet() {
        use crate::cli::Style;
        let doc = ProbeDoc {
            format: super::ProbeFormat::V1,
            ok: true,
            url: "wss://nos.lol".into(),
            relay_id: Some(17),
            network: "clearnet".into(),
            class: Class::Nip77,
            auth_required: false,
            page: 500,
            frame_limit_bytes: Some(125_184),
            broad_filters_refused: None,
        };
        let style = |tty, quiet| Style {
            tty,
            color: false,
            quiet,
            width: 80,
        };
        assert_eq!(
            super::text(&doc, &style(true, false)),
            "wss://nos.lol · relay 17 · clearnet\n  class    nip77 · access anon · page 500 · frame 125,184 B · broad filters \
             not checked\n"
        );
        assert_eq!(
            super::text(&doc, &style(false, false)),
            "wss://nos.lol\t17\tclearnet\tnip77\tanon\t500\t125184\t-\n"
        );
        assert_eq!(super::text(&doc, &style(false, true)), "nip77\n");
        let flagged = ProbeDoc {
            relay_id: None,
            class: Class::Live,
            auth_required: true,
            frame_limit_bytes: None,
            broad_filters_refused: Some(true),
            ..doc
        };
        assert_eq!(
            super::text(&flagged, &style(false, false)),
            "wss://nos.lol\t-\tclearnet\tlive\tauth\t500\t-\trefused\n"
        );
        assert!(
            super::text(&flagged, &style(true, false)).starts_with("wss://nos.lol · clearnet\n")
        );
    }

    // Property: a host that resolves to a private address is never dialled, and Ctrl-C ends a probe at once, before
    // its relay answered. The first lookup names the address before any count of the budget; a probe of it all the
    // same gives no dial for the budget, as its guard refuses before the table. Source of truth: the address table of
    // docs/spec/census.md#dial-guard (10.0.0.0/8 blocked), and the upgrades that the replay relay counted.
    #[tokio::test(start_paused = true)]
    async fn private_address_and_interrupt() {
        let url = canonical("wss://relay.test").unwrap();
        let private = IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3));
        let no = guarded(&url, &Guard::default(), &At(private))
            .await
            .unwrap_err();
        assert_eq!(no, NoClass::Blocked(private));
        assert_eq!(
            outcome(&no),
            ("/docs/problems#blocked-address".to_owned(), 2)
        );
        let (got, dials) = probe(
            url,
            Guard::default(),
            At(private),
            Vec::new(),
            DEADLINE,
            std::future::pending(),
        )
        .await;
        assert_eq!((got.unwrap_err(), dials), (NoClass::Nothing, 0));

        let net = relay(
            old(5),
            Some(Hostile::LimitConn {
                per_address: 0,
                over: Over::Drop,
            }),
            ReplayClass::Paged,
            Rate::off(),
        )
        .await;
        let url = canonical(&format!("ws://relay.test:{}", net.addr(0).port())).unwrap();
        let start = Instant::now();
        let (got, _) = probe(
            url,
            Guard::default(),
            At(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            Vec::new(),
            DEADLINE,
            tokio::time::sleep(Duration::from_secs(1)),
        )
        .await;
        let no = got.unwrap_err();
        assert_eq!(no, NoClass::Interrupted);
        assert_eq!(outcome(&no), ("/docs/problems#interrupted".to_owned(), 130));
        assert!(start.elapsed() < Duration::from_secs(1) + super::STOP_WAIT);
    }

    /// The `conns_hour` of the row of `relay`; 0 with no row.
    async fn conns(db: &TempDb, relay: RelayId) -> i16 {
        db.postgres()
            .query_opt(
                "SELECT conns_hour FROM relay_status WHERE relay = $1",
                &[&i32::try_from(relay.0).unwrap()],
            )
            .await
            .unwrap()
            .map_or(0, |r| r.get(0))
    }

    // Property: before the first dial of a command, `admitted` reads the pause of the host of the URL and the counts
    // of the UTC hour of `at`: a relay with its 12 connections of that hour, or a host with its 60 over its relays,
    // waits until the next hour with nothing counted, and in the next hour the counts start again at 0; a pause of
    // the host waits until its end, with budget left; below both it counts the dial, and `count_more` the later dials
    // of a probe, in the row of the relay itself, also when another relay of its host has a lower id, so the sum of
    // the host has them. A host with no relay has no row: the dial goes, with nothing written. Source of truth:
    // docs/spec/collect.md#limits (12 a relay, 60 a host, per UTC clock hour; the pause wins) and the rows of
    // `relay_status`, read by SQL and by `Coordination::url_host`.
    #[tokio::test]
    async fn admitted_reads_and_counts_the_hour() {
        let db = TempDb::new().await;
        let c = Coordination::connect(&db.postgres_url()).await.unwrap();
        // 30 min into the hour that starts at 1,800,000,000 s.
        let at = UNIX_EPOCH + Duration::from_secs(1_800_001_800);
        let next = UNIX_EPOCH + Duration::from_secs(1_800_003_600);
        let url = |s: &str| canonical(s).unwrap();
        let relay = async |s: &str| db.store().relay_id(&url(s), "operator").await.unwrap();
        let host_hour =
            async |s: &str| c.url_host(&url(s), at).await.unwrap().unwrap().1.conns_hour;

        assert_eq!(
            admitted(&c, &url("wss://nobody.test"), at).await.unwrap(),
            Ok(false)
        );
        let rows: i64 = db
            .postgres()
            .query_one("SELECT count(*) FROM relay_status", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(rows, 0);

        // The relay: 12 dials go, each counted, then the hour is spent for it.
        let one = relay("wss://one.test").await;
        let mut gone = 0;
        let spent = loop {
            match admitted(&c, &url("wss://one.test"), at).await.unwrap() {
                Ok(true) => gone += 1,
                Ok(false) => panic!("a dial of a relay in the registry is not counted"),
                Err(no) => break no,
            }
            assert!(gone <= 12, "{gone} dials in one hour");
        };
        assert_eq!(
            (gone, spent, conns(&db, one).await),
            (
                12,
                NoClass::Spent {
                    until: next,
                    host: false
                },
                12
            )
        );
        assert_eq!(
            admitted(&c, &url("wss://one.test"), next).await.unwrap(),
            Ok(true)
        );
        assert_eq!(conns(&db, one).await, 1);

        // The host: six relays with 10, 10, 10, 10, 10 and 9 of this hour; the 60th goes, then the host is spent
        // with 9 for the relay itself.
        let mut two = Vec::new();
        for i in 0..6 {
            let r = relay(&format!("wss://two.test/{i}")).await;
            for _ in 0..(if i == 5 { 9 } else { 10 }) {
                c.count_connection(r, at).await.unwrap();
            }
            two.push(r);
        }
        let last = url("wss://two.test/5");
        assert_eq!(admitted(&c, &last, at).await.unwrap(), Ok(true));
        assert_eq!(host_hour("wss://two.test/5").await, 60);
        assert_eq!(
            admitted(&c, &last, at).await.unwrap(),
            Err(NoClass::Spent {
                until: next,
                host: true
            })
        );
        assert_eq!(host_hour("wss://two.test/5").await, 60);

        // A pause with budget left: no dial until its end, nothing counted; after it the dial goes.
        let three = relay("wss://three.test").await;
        let until = at + Duration::from_secs(600);
        c.pause_host(three, at, until, 600).await.unwrap();
        assert_eq!(
            admitted(&c, &url("wss://three.test"), at).await.unwrap(),
            Err(NoClass::Paused(until))
        );
        assert_eq!(conns(&db, three).await, 0);
        assert_eq!(
            admitted(&c, &url("wss://three.test"), until).await.unwrap(),
            Ok(true)
        );

        // A probe of three dials: two more, in the same hour.
        count_more(&c, &url("wss://three.test"), 3, until).await;
        assert_eq!(conns(&db, three).await, 3);

        // Two relays of one host: the dials of the one with the higher id count in its own row, so its 13th waits
        // and the other keeps its hour.
        let low = relay("wss://four.test/a").await;
        let high = relay("wss://four.test/b").await;
        assert!(low.0 < high.0);
        let b = url("wss://four.test/b");
        for i in 0..CONNECTIONS_PER_RELAY {
            assert_eq!(admitted(&c, &b, at).await.unwrap(), Ok(true), "dial {i}");
        }
        assert_eq!(
            admitted(&c, &b, at).await.unwrap(),
            Err(NoClass::Spent {
                until: next,
                host: false
            })
        );
        assert_eq!((conns(&db, high).await, conns(&db, low).await), (12, 0));
        count_more(&c, &b, 2, next).await;
        assert_eq!((conns(&db, high).await, conns(&db, low).await), (1, 0));
    }

    // Property: the problem of a probe that dialled and gave no class names the count of its connections only when
    // `admitted` wrote one; a host with no relay in the registry has none. Source of truth: `admitted`, which gives
    // `false` for such a host with no row written (`admitted_reads_and_counts_the_hour`).
    #[test]
    fn problem_names_only_a_written_count() {
        let url = canonical("wss://relay.test").unwrap();
        let refused = NoClass::Refused {
            refusal: Refusal::Notice,
            retry_after_s: None,
        };
        for no in [
            refused,
            NoClass::Nothing,
            NoClass::Deadline,
            NoClass::Interrupted,
        ] {
            let (counted, not) = (
                super::problem(&url, &no, true).detail,
                super::problem(&url, &no, false).detail,
            );
            assert!(
                counted.ends_with(
                    "nothing was written but the count of its connections in the hourly budget"
                ),
                "{counted}"
            );
            assert!(not.ends_with("; nothing was written"), "{not}");
        }
    }
}
