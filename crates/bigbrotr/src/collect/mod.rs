//! The collect role (docs/spec/collect.md#role): the start path, one actor per listed relay, the admission stage, the
//! chain and the clean stop. The only point where net and store meet (docs/spec/code.md#interfaces).
//!
//! v0.1: the relays of the `[collect] relays` list, live only (docs/spec/collect.md#relays). The dedupe map, the
//! scheduler, the governor and the metrics come with v0.2.

mod admit;
mod health;

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bigbrotr_core::SessionId;
use bigbrotr_core::permit::Pool;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_net::actor::{self, Handle, Ids, Limits, Shared};
use bigbrotr_net::addr::{Clock, Table, TokioClock};
use bigbrotr_net::dial::{Dns, Guard, HostResolver, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_store::migrations::{self, Mode};
use bigbrotr_store::pg::SessionIds;
use bigbrotr_store::writer::Writer;
use bigbrotr_store::{Error, Store, chain};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::cli::Out;
use crate::config::{self, Relays, seeds::Seeds};
use crate::date::Date;
use crate::doc::ProblemDoc;

pub(crate) use health::health;

/// The reports of the actors and the rows of the chain wait in channels of this many messages; a full channel stops
/// the reads of the actors. The byte permits bound the bytes from v0.2 (docs/spec/flow.md#permits).
const QUEUE: usize = 512;
/// An engine that does not answer at start: collect tries again for this long, then exits 1
/// (docs/spec/cli.md#short-commands).
const ENGINES_WAIT: Duration = Duration::from_secs(60);
const ENGINES_RETRY: Duration = Duration::from_secs(2);
/// A database older than this binary: collect reads the ledgers again after this wait, until `migrate` ran.
const SCHEMA_WAIT: Duration = Duration::from_secs(5);
/// A session id that PostgreSQL did not give is asked again after this wait; the actor waits for it.
const IDS_RETRY: Duration = Duration::from_secs(1);

/// How the role ended after a signal: SIGTERM is the clean stop of Compose (exit 0), SIGINT a Ctrl-C (exit 130,
/// docs/spec/cli.md#exit-codes). Both stop the same way.
enum Stopped {
    Term,
    Interrupt,
}

enum Failure {
    Store(Error),
    /// The resolver or the signal handlers of the host did not start.
    Host(&'static str, std::io::Error),
}

impl From<Error> for Failure {
    fn from(e: Error) -> Failure {
        Failure::Store(e)
    }
}

/// `bigbrotr collect`: exit 0 after SIGTERM once the last epoch is acknowledged; 2 with a file or a schema that is not
/// valid for it; 1 when the database has another collect or an engine stays unreachable (docs/spec/cli.md#short-commands).
pub(crate) fn role(path: &Path, out: &Out) -> u8 {
    let checked = config::check(path, Date::today(), Seeds::load());
    let Some((config, derived)) = checked.valid else {
        let detail: Vec<String> = checked.errors.iter().map(|f| f.message.clone()).collect();
        return out.problem(
            &ProblemDoc::new(
                "config",
                format!("{} is not valid", path.display()),
                400,
                detail.join("; "),
                vec![format!("bigbrotr config check {}", path.display())],
            ),
            2,
        );
    };
    let urls: Vec<RelayUrl> = match &config.relays {
        Relays::Listed(list) => list
            .iter()
            .filter(|u| config.networks.contains(&u.network()))
            .cloned()
            .collect(),
        Relays::Discovered => {
            return out.problem(
                &ProblemDoc::new(
                    "config",
                    "collect of this build reads only a list of relays".into(),
                    400,
                    "\"discovered\" takes the relays of the registry from v0.3 (docs/spec/collect.md#relays)".into(),
                    vec!["list the relays in [collect] relays".into()],
                ),
                2,
            );
        }
    };
    // `config check` keeps it at 512 KiB at most.
    let limits = Limits::start(u32::try_from(config.max_event_size).unwrap_or(u32::MAX));
    let pool = Pool::new(
        derived.collect.live_bytes,
        derived.collect.history_cap,
        config::MESSAGE_POOL,
    );
    let ((ch, pg), runtime) = match crate::engines(out).and_then(|e| Ok((e, crate::runtime(out)?)))
    {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    match runtime.block_on(run(&ch, &pg, urls, limits, pool)) {
        Ok(Stopped::Term) => 0,
        Ok(Stopped::Interrupt) => 130,
        Err(Failure::Store(e)) => out.problem(&crate::store_problem(&e), e.exit_code()),
        Err(Failure::Host(what, e)) => out.problem(
            &ProblemDoc::new(
                "internal",
                format!("{what} does not start"),
                500,
                e.to_string(),
                Vec::new(),
            ),
            1,
        ),
    }
}

/// What the start path leaves for the run: the store that holds the lock, the writer, the relays with their ids, and
/// the start of the live gap that every relay asks first.
struct Started {
    store: Store,
    writer: Writer,
    relays: Vec<(bigbrotr_core::RelayId, RelayUrl)>,
    gap_from_ms: Option<i64>,
}

async fn run(
    ch: &str,
    pg: &str,
    urls: Vec<RelayUrl>,
    limits: Limits,
    pool: Pool,
) -> Result<Stopped, Failure> {
    // Before any step: a SIGTERM during the start ends the role with nothing written.
    let mut signals = Signals::new()?;
    let started = tokio::select! {
        started = start(ch, pg, urls) => started?,
        how = signals.next() => return Ok(how),
    };
    let resolver = Resolver::new().map_err(|e| Failure::Host("the DNS resolver", e))?;
    let Started {
        store,
        writer,
        relays,
        gap_from_ms,
    } = started;
    let store = Arc::new(store);
    let clock: Arc<dyn Clock> = Arc::new(TokioClock::default());
    let shared = Shared {
        // Step 8 of the guard (the engine addresses) is not wired yet: its tests need relays on an address that the
        // engines of the gate do not use (docs/spec/collect.md#dial-guard).
        guard: Guard::default(),
        resolver: Arc::new(resolver),
        table: Table::new(Arc::clone(&clock), &NetMetrics::default()),
        clock,
        ids: Arc::new(StoreIds {
            store: Arc::clone(&store),
            block: Mutex::new(SessionIds::default()),
        }),
        limits,
    };

    let (reports, reports_rx) = mpsc::channel(QUEUE);
    let (items, items_rx) = mpsc::channel(QUEUE);
    // Nothing in the role waits on an acknowledgement at v0.1: readiness reads the `batch` row that each one leaves.
    let (acks, _) = watch::channel(None);
    let chain = tokio::spawn(chain::run(items_rx, writer, acks));
    let tls: HashMap<_, _> = relays.iter().map(|(id, url)| (*id, url.tls())).collect();
    tracing::info!(relays = relays.len(), "collect starts");
    let actors: Vec<Handle> = relays
        .into_iter()
        .map(|(id, url)| {
            actor::spawn(
                id,
                url,
                gap_from_ms,
                shared.clone(),
                pool.clone(),
                reports.clone(),
            )
        })
        .collect();
    let (stopping, stopping_rx) = oneshot::channel();
    let stage = tokio::spawn(admit::stage(reports_rx, reports, tls, items, stopping_rx));

    let how = signals.next().await;
    // The clean stop (docs/spec/collect.md#start-stop-crash): stop reading, close every session, write the last epoch.
    // The stage ends when the last actor has sent its last row; the chain ends after it commits the last epoch.
    let _ = stopping.send(());
    for a in &actors {
        a.stop(actor::Stop::Clean);
    }
    for a in actors {
        a.join().await;
    }
    joined(stage).await;
    joined(chain).await;
    tracing::info!("collect stopped: the last epoch is acknowledged");
    Ok(how)
}

/// Start steps 1 to 6 of docs/spec/collect.md#start-stop-crash, as v0.1 has them: the configuration is checked
/// before (step 1); step 2 checks the versions of both engines and takes no schema lock; step 3 closes the open
/// sessions (no history cursor and no `marked_day` exist before v0.2); no dedupe map (step 4); the actors dial at
/// 4 opens per second per address in `net::addr` (step 5); step 6 reads W, from which each actor asks its gap.
async fn start(ch: &str, pg: &str, urls: Vec<RelayUrl>) -> Result<Started, Error> {
    let store = connect(ch, pg).await?;
    store.collect_lock().await?;
    schema(&store).await?;
    let mut writer = store.writer().await?;
    // A clean stop leaves no `open` session, so an `open` row is the sign of an unclean stop.
    let closed = writer.close_open_sessions().await?;
    if closed > 0 {
        tracing::warn!(
            sessions = closed,
            "start repair: open sessions closed as interrupted at W"
        );
    }
    // After the repair, which closes the open sessions at this W. No `batch` row of collect, or a W of 0, is a first
    // start: an epoch sealed before the admission stage sent a W has `w` 0 (`chain::run`), so no live row was ever
    // confirmed, and a gap from 0 would ask every relay for its whole history.
    let gap_from_ms = store.w_ms().await?.filter(|&w| w > 0);
    let mut relays = Vec::with_capacity(urls.len());
    for url in urls {
        // A listed URL is the user's permission: it enters the registry as `active`, like `relay add`.
        relays.push((store.relay_id(&url, "operator").await?, url));
    }
    Ok(Started {
        store,
        writer,
        relays,
        gap_from_ms,
    })
}

/// The engines, tried again for `ENGINES_WAIT` while they do not answer; a URL that cannot be read fails at once.
async fn connect(ch: &str, pg: &str) -> Result<Store, Error> {
    let first = Instant::now();
    loop {
        match Store::connect(ch, pg).await {
            Ok(store) => return Ok(store),
            Err(e @ Error::Url { .. }) => return Err(e),
            Err(e) if first.elapsed() >= ENGINES_WAIT => return Err(e),
            Err(e) => {
                tracing::warn!(error = %e, "an engine does not answer; collect tries again");
                tokio::time::sleep(ENGINES_RETRY).await;
            }
        }
    }
}

/// A newer schema or a changed migration is an error (exit 2); an older one makes collect wait for `migrate`.
async fn schema(store: &Store) -> Result<(), Error> {
    let mut said = false;
    loop {
        let pending = migrations::migrate(store, Mode::Check).await?;
        if pending.is_empty() {
            return Ok(());
        }
        if !said {
            tracing::warn!(
                pending = pending.len(),
                "the schema is older than this binary: collect waits for migrate"
            );
            said = true;
        }
        tokio::time::sleep(SCHEMA_WAIT).await;
    }
}

/// A task of the role ended: a panic goes on (a release build aborts before; docs/spec/code.md#roles).
async fn joined(task: JoinHandle<()>) {
    if let Err(e) = task.await
        && e.is_panic()
    {
        std::panic::resume_unwind(e.into_panic());
    }
}

/// The session ids of the actors: blocks of 1,000 from the sequence `session_id` (docs/spec/collect.md#sessions).
struct StoreIds {
    store: Arc<Store>,
    block: Mutex<SessionIds>,
}

impl Ids for StoreIds {
    fn next(&self) -> Pin<Box<dyn Future<Output = SessionId> + Send + '_>> {
        Box::pin(async move {
            let mut block = self.block.lock().await;
            loop {
                match block.next(&self.store).await {
                    Ok(id) => return id,
                    // PostgreSQL down: the actor waits, as the epochs do (docs/spec/collect.md#start-stop-crash).
                    Err(e) => {
                        tracing::warn!(error = %e, "no session id; asked again");
                        tokio::time::sleep(IDS_RETRY).await;
                    }
                }
            }
        })
    }
}

/// The resolver of the role: the host's. A test build of `net` (feature `test-dial`: its guard dials loopback,
/// docs/spec/code.md#replay) also answers the names of `BB_TEST_HOSTS`, `name=ip,…`: the process tests reach their
/// replay relays by names that the URL rules accept, while the URL rules refuse a loopback address in every build.
struct Resolver {
    host: HostResolver,
    fixed: HashMap<String, IpAddr>,
}

impl Resolver {
    fn new() -> std::io::Result<Resolver> {
        let test_build = Guard::default()
            .check(SocketAddr::from((Ipv4Addr::LOCALHOST, 1)))
            .is_ok();
        let fixed = match std::env::var("BB_TEST_HOSTS") {
            Ok(list) if test_build => list
                .split(',')
                .filter_map(|pair| pair.split_once('='))
                .filter_map(|(name, ip)| Some((name.to_owned(), ip.parse().ok()?)))
                .collect(),
            _ => HashMap::new(),
        };
        Ok(Resolver {
            host: HostResolver::from_host()?,
            fixed,
        })
    }
}

impl Resolve for Resolver {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        match self.fixed.get(host) {
            Some(ip) => Ok(vec![*ip]),
            None => self.host.lookup(host).await,
        }
    }
}

struct Signals {
    term: Signal,
    interrupt: Signal,
}

impl Signals {
    fn new() -> Result<Signals, Failure> {
        let handler = |kind| signal(kind).map_err(|e| Failure::Host("a signal handler", e));
        Ok(Signals {
            term: handler(SignalKind::terminate())?,
            interrupt: handler(SignalKind::interrupt())?,
        })
    }

    async fn next(&mut self) -> Stopped {
        tokio::select! {
            _ = self.term.recv() => Stopped::Term,
            _ = self.interrupt.recv() => Stopped::Interrupt,
        }
    }
}
