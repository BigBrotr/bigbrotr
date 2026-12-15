//! `bigbrotr relay probe <url>` (docs/spec/collect.md#class, docs/spec/cli.md#relay): the class probe of `net` on the
//! real socket of one relay, run by an actor of its own, and its `bigbrotr.relay.probe/1` document. The actor dials
//! through the dial guard with the addresses of the engines refused, and through the per-relay and per-host budget
//! of `net::addr`, as the actors of collect. Nothing is written.

use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bigbrotr_core::doc::ProblemDoc;
use bigbrotr_core::permit::Pool;
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_core::{Class, EventId, KindPolicy, Level, RelayId, SessionId};
use bigbrotr_net::actor::{self, Ids, Limits, Report, Shared, Stop};
use bigbrotr_net::addr::{Clock, Table, TokioClock};
use bigbrotr_net::dial::{DialError, Guard, HostResolver, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_store::engine_hosts;
use schemars::JsonSchema;
use serde::Serialize;
use tokio::sync::mpsc;

use crate::cli::{Out, Style};
use crate::config::MESSAGE_POOL;
use crate::render::thousands;

/// The probe gives up after this long with no class (exit 1): four steps of an open timeout (10 s) and a silence
/// (30 s) each take 160 s, so only a relay that keeps a step alive with bytes and never ends it reaches it.
pub(crate) const DEADLINE: Duration = Duration::from_secs(180);
/// A stopped actor sends its goodbye within 1 s (`actor::GOODBYE_WAIT`); the command does not wait longer.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// The largest `max_event_size` of the file, its default (docs/spec/config.md#event-size): no step fails on an event
/// that a collect of any file admits.
const MAX_EVENT_SIZE: u32 = 512 * 1024;
/// The byte pools of the one actor (docs/spec/flow.md#permits). History: room and credit for the largest NIP-77
/// message (2 MiB) and the reservation of a step by 500 ids (1.25 MB) at once. Live: a few messages of its socket.
const HISTORY_BYTES: u64 = 16 << 20;
const LIVE_BYTES: u64 = 4 << 20;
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
    /// No class after `DEADLINE`.
    Deadline,
    /// Ctrl-C.
    Interrupted,
}

/// The command: exit 0 with a class; 2 for a URL that a retry cannot probe; 1 when the relay gave no class now; 130
/// after Ctrl-C (docs/spec/cli.md#exit-codes).
pub(crate) fn command(input: &str, out: &Out) -> u8 {
    let url = match canonical(input) {
        Ok(url) => url,
        Err(e) => {
            return out.problem(
                &ProblemDoc::new(
                    "relay-url",
                    "the relay URL is not valid".into(),
                    400,
                    format!("URL rules v1: {e}"),
                    vec!["write the URL as ws://host or wss://host of a public host".into()],
                ),
                2,
            );
        }
    };
    if url.network() != Network::Clearnet {
        return out.problem(
            &ProblemDoc::new(
                "not-applicable",
                format!("{url} is a {} relay", url.network().as_str()),
                400,
                "this build dials clearnet relays only; overlay networks come with v0.5".into(),
                Vec::new(),
            ),
            2,
        );
    }
    let ((ch, pg), runtime) = match crate::engines(out).and_then(|e| Ok((e, crate::runtime(out)?)))
    {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let hosts = match engine_hosts(&ch, &pg) {
        Ok(hosts) => hosts,
        Err(e) => return out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
    };
    let result = runtime.block_on(async {
        let engines = engines(&hosts).await?;
        let resolver = HostResolver::from_host().map_err(|e| Fail::Host(e.to_string()))?;
        let guard = Guard::default().with_engines(engines);
        let interrupted = async {
            // A handler that does not start leaves the probe to its deadline.
            if tokio::signal::ctrl_c().await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        Ok(probe(url.clone(), guard, resolver, Vec::new(), interrupted).await)
    });
    match result {
        Ok(Ok(doc)) => out.document(&doc, |style| text(&doc, style)),
        Ok(Err(no)) => out.problem(&problem(&url, &no), exit(&no)),
        Err(Fail::Engine(host)) => out.problem(
            &ProblemDoc::new(
                "store-unavailable",
                format!("the engine host {host} has no address"),
                503,
                "the probe dials no relay before it knows every address of the engines (docs/spec/collect.md#dial-guard)"
                    .into(),
                vec!["check the hosts of BIGBROTR_CLICKHOUSE_URL and BIGBROTR_POSTGRES_URL".into()],
            ),
            1,
        ),
        Err(Fail::Host(e)) => out.problem(
            &ProblemDoc::new(
                "internal",
                "the DNS resolver does not start".into(),
                500,
                e,
                Vec::new(),
            ),
            1,
        ),
    }
}

/// The host of the command failed before a dial.
enum Fail {
    Engine(String),
    Host(String),
}

/// Step 8 of the dial guard: every address of every engine host, as its client reaches it (`lookup_host`). A host
/// with no address fails: the guard never runs without an engine address that a client can reach.
async fn engines(hosts: &[String]) -> Result<Vec<IpAddr>, Fail> {
    let mut addresses = Vec::new();
    for host in hosts {
        let ips: Vec<IpAddr> = tokio::net::lookup_host((host.as_str(), 0))
            .await
            .map(|found| found.map(|a| a.ip()).collect())
            .unwrap_or_default();
        if ips.is_empty() {
            return Err(Fail::Engine(host.clone()));
        }
        addresses.extend(ips);
    }
    Ok(addresses)
}

/// The probe of `url` by an actor of its own, with `ids` for step 4. Ends with a class, or without one at a refusal,
/// at a probe that measured nothing, at `DEADLINE`, or when `interrupted` ends. The actor stops before it returns.
pub(crate) async fn probe<R: Resolve + Send + Sync + 'static>(
    url: RelayUrl,
    guard: Guard,
    resolver: R,
    ids: Vec<EventId>,
    interrupted: impl Future<Output = ()>,
) -> Result<ProbeDoc, NoClass> {
    // A first lookup names a refused address or a failed lookup; the actor looks up and checks again at its dial.
    match guard.resolve(&url, &resolver).await {
        Ok(_) => {}
        Err(DialError::Blocked { addr, .. }) => return Err(NoClass::Blocked(addr.ip())),
        Err(e) => return Err(NoClass::Dns(e)),
    }
    let clock: Arc<dyn Clock> = Arc::new(TokioClock::default());
    let shared = Shared {
        guard,
        resolver: Arc::new(resolver),
        table: Table::new(Arc::clone(&clock), &NetMetrics::default()),
        clock,
        ids: Arc::new(LocalIds::default()),
        limits: Limits::start(MAX_EVENT_SIZE),
        policy: Arc::new(KindPolicy::all(Level::Full)),
        fingerprints: Arc::new(|_| None),
    };
    let pool = Pool::new(LIVE_BYTES, HISTORY_BYTES, MESSAGE_POOL);
    pool.credit().set(HISTORY_BYTES);
    let (sink, mut reports) = mpsc::channel(QUEUE);
    let handle = actor::spawn(RelayId(0), url.clone(), None, shared, pool, sink);
    let asked = !ids.is_empty();

    let mut result = handle.probe(ids);
    let mut refused = None;
    let measured = async {
        loop {
            tokio::select! {
                got = &mut result => break got.ok(),
                // Copies and session rows of the actor are dropped: the probe is a measurement, nothing is kept.
                Some(report) = reports.recv() => note(&mut refused, report),
            }
        }
    };
    let ended = tokio::select! {
        got = measured => got.ok_or(NoClass::Nothing),
        () = tokio::time::sleep(DEADLINE) => Err(NoClass::Deadline),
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

    let probe = match (ended, refused) {
        (Err(NoClass::Nothing), Some((refusal, retry_after_s))) => {
            return Err(NoClass::Refused {
                refusal,
                retry_after_s,
            });
        }
        (ended, _) => ended?,
    };
    Ok(ProbeDoc {
        format: ProbeFormat::V1,
        ok: true,
        url: url.to_string(),
        network: url.network().as_str().to_owned(),
        class: probe.class,
        auth_required: probe.auth_required,
        page: probe.page,
        frame_limit_bytes: (probe.class == Class::Nip77).then_some(probe.frame_limit),
        broad_filters_refused: asked.then_some(probe.broad_filters_refused),
    })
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

/// Session ids that no row ever holds: the actor of the probe opens its live session as every actor does, and the
/// command drops it.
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
        NoClass::Dns(_) | NoClass::Refused { .. } | NoClass::Nothing | NoClass::Deadline => 1,
    }
}

/// The problem document of a probe with no class. No byte of it comes from the relay: the refusal is its class and
/// its wait, never its text.
fn problem(url: &RelayUrl, no: &NoClass) -> ProblemDoc {
    let nothing = "nothing was written".to_owned();
    let again = format!("bigbrotr relay probe {url}");
    match no {
        NoClass::Blocked(ip) => ProblemDoc::new(
            "blocked-address",
            format!("{url} resolves to an address that is never dialled"),
            400,
            format!(
                "{ip} is private, reserved or an engine address (docs/spec/census.md#dial-guard); {nothing}"
            ),
            vec!["check the DNS records of the relay host".into()],
        ),
        NoClass::Dns(e) => ProblemDoc::new(
            "relay-unreachable",
            format!("the host of {url} has no address"),
            503,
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
                "relay-refused",
                format!("{url} refused this installation"),
                429,
                format!("the relay answered {answer}{wait}; a refusal is no class; {nothing}"),
                vec![format!("try again later: {again}")],
            )
        }
        NoClass::Nothing => ProblemDoc::new(
            "relay-unreachable",
            format!("{url} gave no answer to measure"),
            503,
            format!(
                "the connection failed or closed before a step of the probe was read; {nothing}"
            ),
            vec![format!("{again} -v")],
        ),
        NoClass::Deadline => ProblemDoc::new(
            "relay-timeout",
            format!("{url} gave no class in {} s", DEADLINE.as_secs()),
            504,
            format!("a step of the probe stayed open without its end; {nothing}"),
            vec![again],
        ),
        NoClass::Interrupted => ProblemDoc::new(
            "interrupted",
            "the probe was interrupted".into(),
            499,
            format!("Ctrl-C stopped the probe before it gave a class; {nothing}"),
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
        format!(
            "{} · {}\n  class    {class} · access {access} · page {}{frame} · broad filters {broad}\n",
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
        format!(
            "{}\t{}\t{class}\t{access}\t{}\t{frame}\t{broad}\n",
            doc.url, doc.network, doc.page
        )
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::{SystemTime, UNIX_EPOCH};

    use bigbrotr_core::Event;
    use bigbrotr_core::refusal::Refusal;
    use bigbrotr_core::url::canonical;
    use bigbrotr_core::{Class, EventId};
    use bigbrotr_net::dial::{Dns, Guard, Resolve};
    use bigbrotr_replay::fixtures::synthetic_at;
    use bigbrotr_replay::{
        Class as ReplayClass, Config, Hostile, Over, Rate, Refusal as Mode, Server,
    };
    use tokio::time::Instant;

    use super::{DEADLINE, NoClass, ProbeDoc, probe};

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
        let url = canonical(&format!("ws://relay.test:{}", net.addr(0).port())).unwrap();
        probe(
            url,
            Guard::default(),
            At(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            ids,
            std::future::pending(),
        )
        .await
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
        assert_eq!(
            run(&net, Vec::new()).await.unwrap_err(),
            NoClass::Refused {
                refusal: Refusal::Http(429),
                retry_after_s: Some(120),
            }
        );
    }

    // Property: the text is a rendering of the document: on a terminal the URL line and the class line of the
    // example of docs/spec/collect.md#class (no step lines, no registry id); in a pipe tab-separated words and bare
    // numbers, `-` for not measured; with `-q` the class only. Source of truth: the "Terminal", "Pipe" and `-q` rows
    // of docs/spec/cli.md#output.
    #[test]
    fn text_on_terminal_pipe_and_quiet() {
        use crate::cli::Style;
        let doc = ProbeDoc {
            format: super::ProbeFormat::V1,
            ok: true,
            url: "wss://nos.lol".into(),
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
        };
        assert_eq!(
            super::text(&doc, &style(true, false)),
            "wss://nos.lol · clearnet\n  class    nip77 · access anon · page 500 · frame 125,184 B · broad filters \
             not checked\n"
        );
        assert_eq!(
            super::text(&doc, &style(false, false)),
            "wss://nos.lol\tclearnet\tnip77\tanon\t500\t125184\t-\n"
        );
        assert_eq!(super::text(&doc, &style(false, true)), "nip77\n");
        let flagged = ProbeDoc {
            class: Class::Live,
            auth_required: true,
            frame_limit_bytes: None,
            broad_filters_refused: Some(true),
            ..doc
        };
        assert_eq!(
            super::text(&flagged, &style(false, false)),
            "wss://nos.lol\tclearnet\tlive\tauth\t500\t-\trefused\n"
        );
    }

    // Property: a host that resolves to a private address is never dialled, and Ctrl-C ends a probe at once, before
    // its relay answered. Source of truth: the address table of docs/spec/census.md#dial-guard (10.0.0.0/8 blocked),
    // and the upgrades that the replay relay counted.
    #[tokio::test(start_paused = true)]
    async fn private_address_and_interrupt() {
        let url = canonical("wss://relay.test").unwrap();
        let private = IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3));
        let got = probe(
            url,
            Guard::default(),
            At(private),
            Vec::new(),
            std::future::pending(),
        )
        .await;
        assert_eq!(got.unwrap_err(), NoClass::Blocked(private));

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
        let got = probe(
            url,
            Guard::default(),
            At(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            Vec::new(),
            tokio::time::sleep(std::time::Duration::from_secs(1)),
        )
        .await;
        assert_eq!(got.unwrap_err(), NoClass::Interrupted);
        assert!(start.elapsed() < std::time::Duration::from_secs(1) + super::STOP_WAIT);
    }
}
