//! `bigbrotr relay check <relay>` (docs/spec/collect.md#class, docs/spec/cli.md#relay): one relay, asked now. First the
//! question with which collect looks how a relay stands (`net::look`), and its facts (`collect::facts`); a relay that is
//! silent is weighed against others that stand online, as the fault can be one of this host. Then the class probe of `net`
//! on the real socket, run by the history part of an actor of its own (`actor::spawn_probe`: one socket, no live
//! subscription). A relay that did not answer, or said no, gets no second connection.
//!
//! The budget of new connections that collect and the CLI share (docs/spec/collect.md#limits): before its first dial the
//! command reads the pause of the host and the budgets of the relay and of its host, then counts that dial (`admitted`);
//! it opens no socket in a pause or with a budget spent, and exits with the time it can go. It counts each later dial, each
//! request and each refusal when the connections end, and gives back the dials that reached nothing (`count`). A host with
//! no relay in the registry has no row to count in. The class goes to the row of the relay unless a collect uses it
//! (`in_use`). No row of `relay_checks`: how a relay stands is what collect saw.

use std::collections::HashSet;
use std::future::Future;
use std::net::IpAddr;
use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::asks::Asks;
use bigbrotr_core::doc::{ProblemDoc, ProblemType, RelayState};
use bigbrotr_core::keep::Rule;
use bigbrotr_core::pace::{HOST_CONNS, RELAY_CONNS};
use bigbrotr_core::permit::Pool;
use bigbrotr_core::policy::LiveLists;
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::relay_check::{Answer, State};
use bigbrotr_core::relay_fact::{self, FactName};
use bigbrotr_core::time::created;
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_core::{Access, Class, RelayId, clock, shell_word};
use bigbrotr_net::actor::status::ReqFilter;
use bigbrotr_net::actor::{self, FirstAnswer, Limits, OwnFault, Report, Shared, Stop, Stored};
use bigbrotr_net::addr::{Clock, LIVE_ONLY, NewConnection, Table, TokioClock};
use bigbrotr_net::auth::Identity;
use bigbrotr_net::dial::{DialError, Guard, Resolve};
use bigbrotr_net::look::{Look, look};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_net::neg::ListRoom;
use bigbrotr_net::probe::{End, Form, Probed, Step};
use bigbrotr_net::socks::Proxy;
use bigbrotr_store::coordination::{Coordination, UrlRow};
use bigbrotr_store::pg::rows::relay_status;
use bigbrotr_store::pg::{self, Probe};
use bigbrotr_store::{Error, Store, door, engine_hosts};
use futures_util::future::join_all;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{mpsc, watch};

use crate::cli::{Class as Exit, Failure, Global, Out, Style};
use crate::collect::offset::Offset;
use crate::collect::{facts, heard};
use crate::date::unix_ms;
use crate::host::{Resolver, engine_addresses, no_address, tor_proxy};
use crate::key::identity_signer;
use crate::login::User;
use crate::render::checked;
use crate::render::form::{count, counted, day, second, span, word};
use crate::render::inert::{inert_field, inert_line};
use crate::render::mark::Mark;
use crate::render::screen::Screen;
use crate::settings::Settings;
use crate::settings::fit::MESSAGE_POOL;
use crate::settings::value::Relays;
use crate::status::collect_part;

/// The probe gives up after this long with no class (exit 1). A silent relay ends each step at its open timeout (10 s)
/// and silence (30 s), 120 s for three steps. A NIP-77 relay with many slow rounds (each round has its own silence) reaches
/// it.
pub(crate) const DEADLINE: Duration = Duration::from_secs(180);
/// A stopped actor sends its goodbye within 1 s (`actor::GOODBYE_WAIT`); the command does not wait longer.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// The largest event that is read: no step fails on an event
/// that a collect of any file admits.
pub(crate) const MAX_EVENT_SIZE: u32 = 512 * 1024;
/// The history pool of the one actor (docs/spec/flow.md#permits): room for the largest NIP-77 message
/// (2 MiB) and the reservation of a step by 500 ids (1.25 MB) at once. The live pool is empty: no live part runs.
const HISTORY_BYTES: u64 = 16 << 20;
/// The reports of the actor wait in a channel of this many messages; the command reads them all.
const QUEUE: usize = 64;
/// The relays that are asked beside a silence, at most.
const OTHERS: usize = 4;
/// The way forward when Tor reaches no relay.
const TOR_LOG: &str = "docker compose logs --tail 20 tor";

// docs/spec/collect.md#class.
/// `bigbrotr.relay.check/1`: what one relay answers now.
#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct CheckDoc {
    pub(crate) format: CheckFormat,
    /// A class was found.
    pub(crate) ok: bool,
    /// The canonical URL (URL rules v1).
    #[serde(rename = "relay")]
    pub(crate) url: String,
    /// The relay number; null for a URL that is no relay of the registry.
    pub(crate) relay_id: Option<u32>,
    /// The network that was tried.
    pub(crate) network: String,
    /// What it answered to one question; null when the fault is one of this host, and nothing is known of the relay.
    pub(crate) answer: Option<AnswerDoc>,
    /// The other relays that were asked because this one was silent.
    pub(crate) others: OthersDoc,
    /// What was seen of its `document`, `certificate`, `server`, `addresses`, `network` and `country`, in the form of the
    /// stored facts.
    pub(crate) facts: Vec<FactDoc>,
    /// The requests that went out, in the order they went out.
    pub(crate) steps: Vec<StepDoc>,
    /// `nip77`, `paged` or `live` (no history served); null when the probe gave none.
    pub(crate) class: Option<Class>,
    /// Why there is no class, as the problem that says it; null with a class.
    pub(crate) no_class: Option<ProblemDoc>,
    /// The access and the filter that the relay took are written, so the next collect starts with them.
    /// False for an `active` relay while a collect runs that can use it (it probes the relay itself), and for a URL that
    /// is no relay of the registry.
    pub(crate) stored: bool,
    /// Step 1 got `CLOSED auth-required:` or `restricted:`; null with no class.
    pub(crate) auth_required: Option<bool>,
    /// Class `nip77`: the largest NIP-77 frame of the client, in bytes before hex, from the largest frame of step 2;
    /// `null` for the other classes.
    pub(crate) frame_limit_bytes: Option<u32>,
}

/// What one connection with one question got from a relay.
#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct AnswerDoc {
    /// `online`, `auth_required`, `refuses`, `error` (its host answers, and not as a relay), `later` or `silent`.
    pub(crate) answer: String,
    /// The word of NIP-01, the HTTP status, or where the connection failed; empty when there is no more to say.
    pub(crate) detail: String,
    /// What the relay wrote, with no key, address or control character.
    pub(crate) text: String,
    /// The address that it reached; null over a proxy, and when it reached none.
    pub(crate) ip: Option<IpAddr>,
    /// The steps of the connection, each as far as it came.
    pub(crate) dns_ms: Option<u32>,
    pub(crate) tcp_ms: Option<u32>,
    pub(crate) tls_ms: Option<u32>,
    pub(crate) upgrade_ms: Option<u32>,
    /// From the question to the first answer.
    pub(crate) answer_ms: Option<u32>,
}

/// Relays that stood online, asked beside a silence: when none of them answers, the silence can be a fault of this host.
#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct OthersDoc {
    pub(crate) asked: u32,
    pub(crate) answered: u32,
}

#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub(crate) struct FactDoc {
    pub(crate) name: String,
    pub(crate) value: Value,
}

/// One request of the probe that went out, and its answer.
#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct StepDoc {
    pub(crate) step: StepName,
    /// The kinds that the request asked: a relay that refuses every kind is asked the same step again with a list.
    pub(crate) kinds: KindsWord,
    /// `auth`: after the relay took the AUTH of the identity key.
    pub(crate) access: Access,
    /// The relay did what the step asks. An answer with no event is one too: `class` says what the answers show.
    pub(crate) passed: bool,
    /// From the send of the request to the end of its answer.
    pub(crate) ms: u64,
    /// How the answer to a `REQ` ended; null for `nip77`.
    pub(crate) end: Option<EndWord>,
    /// `nip77` that completed: the `NEG-MSG`s of the relay; null for every other step.
    pub(crate) rounds: Option<u32>,
    /// `nip77` that completed: the ids that the relay has in the last hour.
    pub(crate) ids: Option<u64>,
    /// `nip77` that completed: the largest `NEG-MSG` of the relay, in bytes before hex.
    pub(crate) largest_frame_bytes: Option<u64>,
    /// `history`: the `EVENT`s that came, also those that failed their verification.
    pub(crate) events: Option<u32>,
    /// `history`: the valid events newer than its `until`: a relay that sends one ignores `until`.
    pub(crate) above: Option<u32>,
    /// `history`: the time of the first valid event, in Unix seconds as the event has it.
    pub(crate) created_at: Option<u64>,
}

// docs/spec/collect.md#class.
/// The step of the class probe. An open list.
#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StepName {
    /// Step 1, `REQ {"limit":0}`.
    Live,
    /// Step 2, `NEG-OPEN` on the last hour with an empty local set.
    Nip77,
    /// Step 3, `REQ {"until": now - 1 h, "limit": 1}`.
    History,
}

// docs/spec/collect.md#class.
/// The kinds that a request of the probe asked. An open list.
#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum KindsWord {
    /// Every kind: the filter names none.
    All,
    /// The kinds that the configuration keeps.
    Kept,
    /// The kinds that are known.
    Known,
    /// The known kinds that a relay serves to anyone.
    Public,
}

impl From<ReqFilter> for KindsWord {
    fn from(filter: ReqFilter) -> KindsWord {
        match filter {
            ReqFilter::All => KindsWord::All,
            ReqFilter::Kept => KindsWord::Kept,
            ReqFilter::Known => KindsWord::Known,
            ReqFilter::Public => KindsWord::Public,
        }
    }
}

/// How the answer to a `REQ` ended. An open list.
#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EndWord {
    /// `EOSE`; in step 1 also 30 s after its request once an event came.
    Eose,
    /// `CLOSED` with `auth-required:` or `restricted:`.
    AuthRequired,
    /// `CLOSED` with another prefix, or with none.
    Closed,
    /// No end came: silence, a closed socket, a message above the limit.
    Lost,
    /// Invalid events ended the request.
    Violation,
}

impl StepDoc {
    fn of(step: &Step) -> StepDoc {
        let word = |end| match end {
            End::Eose => EndWord::Eose,
            End::Closed { access: true, .. } => EndWord::AuthRequired,
            End::Closed { access: false, .. } => EndWord::Closed,
            End::Lost => EndWord::Lost,
            End::Violation => EndWord::Violation,
        };
        let of = |name, asks: Form| StepDoc {
            step: name,
            kinds: asks.filter.into(),
            access: asks.access,
            passed: step.passed(),
            ms: step.ms(),
            end: None,
            rounds: None,
            ids: None,
            largest_frame_bytes: None,
            events: None,
            above: None,
            created_at: None,
        };
        match *step {
            Step::Live { asks, end, .. } => StepDoc {
                end: Some(word(end)),
                ..of(StepName::Live, asks)
            },
            Step::Nip77 { asks, done, .. } => StepDoc {
                rounds: done.map(|d| d.rounds),
                ids: done.map(|d| d.ids),
                largest_frame_bytes: done.map(|d| d.largest),
                ..of(StepName::Nip77, asks)
            },
            Step::History {
                asks,
                end,
                events,
                above,
                created_at,
                ..
            } => StepDoc {
                end: Some(word(end)),
                events: Some(events),
                above: Some(above),
                created_at,
                ..of(StepName::History, asks)
            },
        }
    }
}

#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum CheckFormat {
    #[serde(rename = "bigbrotr.relay.check/1")]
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
    /// The Tor proxy of this installation does not answer.
    Proxy,
    /// The relay is silent, and so are the `asked` others on Tor: its silence says nothing of it.
    Tor { asked: u32 },
    /// The connection failed, and the fault can be one of this host: no other relay answered beside it.
    Unproved,
    /// The relay asks for a login, and the clock of this host is wrong, so no `AUTH` goes out.
    Clock,
    /// The probe measured nothing: a dial failed, or the socket closed before an answer was read.
    Nothing,
    /// A refusal paused the host for collect and the CLI until this time.
    Paused(SystemTime),
    /// The budget of new connections is spent: that of the host when `host`, else that of the relay, which has at most
    /// the `kept` left that are for its live socket. No socket was opened; the next connection can go at `until`.
    Spent {
        until: SystemTime,
        host: bool,
        kept: usize,
    },
    /// No class after `DEADLINE`.
    Deadline,
    /// Ctrl-C.
    Interrupted,
}

/// The command: exit 0 with a class; 2 for a URL that a retry cannot probe; 1 when the relay gave no class now, or the
/// shared budget lets no connection go now; 130 after Ctrl-C (docs/spec/cli.md#exit-codes).
pub(crate) fn command(input: &str, global: &Global, out: &Out) -> u8 {
    let url = match crate::cli::relay_reference(input, out) {
        Ok(url) => url,
        Err(code) => return code,
    };
    let config = match crate::read_settings(global, out, "no relay is tested") {
        Ok((config, _)) => config,
        Err(code) => return code,
    };
    let tor = match dials(&url, &config) {
        Ok(tor) => tor,
        Err(failure) => return failure.print(out),
    };
    // As collect: a relay that asks for AUTH gets the answer of the identity key.
    let signer = match config
        .collect
        .log_in
        .then(|| identity_signer(crate::env))
        .transpose()
    {
        Ok(signer) => signer.map(Arc::new),
        Err(why) => {
            return Failure::new(
                Exit::Usage,
                ProblemType::Config,
                "log_in = true needs the identity key".into(),
                why,
                Vec::new(),
            )
            .print(out);
        }
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(User::Reader, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let result: Result<Result<CheckDoc, (NoClass, bool)>, Fail> = runtime.block_on(async {
        // One wait for Ctrl-C from the first dial to the end, so none between two parts of the command is lost.
        let mut interrupted = pin!(interrupted());
        let Dialler { guard, resolver } = match Dialler::new(&url, &config, tor, (&ch, &pg)).await?
        {
            Ok(dialler) => dialler,
            Err(no) => return Ok(Err((no, false))),
        };
        let budget = Coordination::connect(&pg).await.map_err(Fail::Store)?;
        // No relay is asked for a record that cannot take the answer.
        let store = async { Store::connect(&ch, &pg).await?.with_clickhouse().await };
        let store = store.await.map_err(Fail::Store)?;
        let here = Host {
            own: config.machine.own_hosts.hold(&url),
            collects: config.collects(),
        };
        let now = clock::now();
        let counts_in = match room(&budget, &url, now, here).await.map_err(Fail::Store)? {
            Ok(row) => row,
            Err(no) => return Ok(Err((no, false))),
        };
        if let Some(row) = &counts_in {
            let counted = budget.count_connection(row.relay(), now).await;
            counted.map_err(Fail::Store)?;
        }
        let relay = counts_in.as_ref().and_then(|row| row.of(&url));
        let is_active = relay.is_some()
            && (counts_in.as_ref()).is_some_and(|row| row.state == RelayState::Active);
        let asked = (&url, counts_in.as_ref());
        let of = (&config, pg.as_str(), &store, &budget);
        let seen = ask(of, guard.clone(), asked, here, interrupted.as_mut()).await?;
        let Some((of, no_probe)) = seen else {
            return Ok(Err((NoClass::Interrupted, counts_in.is_some())));
        };
        if let Some(no) = no_probe {
            return Ok(Ok(without_class(&url, of, &no, counts_in.is_some())));
        }
        let governor = budget.governor().await.map_err(Fail::Store)?;
        let collect = governor.filter(|row| row.collect_runs(now));
        let collect = collect.and_then(|row| collect_part(&row).ok().flatten());
        let offset_s = collect.and_then(|c| c.clock_offset_s);
        let auth = signer.map(|s| Identity::new(s, watch::channel(offset_s).1));
        let asks = Asking::now(&store, auth).await.map_err(Fail::Store)?;
        let row_of = match admitted(&budget, &url, clock::now(), here)
            .await
            .map_err(Fail::Store)?
        {
            Ok(row_of) => row_of,
            Err(no) => return Ok(Ok(without_class(&url, of, &no, counts_in.is_some()))),
        };
        let question = (url.clone(), asks);
        let (probed, sent) = probe(question, guard, resolver, DEADLINE, interrupted).await;
        let at = clock::now();
        if let Some(row) = row_of {
            sent.count(&budget, (row, &url), at).await;
        }
        let probed = match probed {
            Ok(probed) => probed,
            Err(no @ NoClass::Interrupted) => return Ok(Err((no, row_of.is_some()))),
            Err(no) => return Ok(Ok(without_class(&url, of, &no, counts_in.is_some()))),
        };
        let written = match relay {
            // A collect that starts right here reads the class of this write or the one before it, and both are
            // measured: its next probe writes its own.
            Some(relay)
                if !(is_active && in_use(&store, global, &url).await.map_err(Fail::Store)?) =>
            {
                store
                    .write_probe(relay, at, &row(&probed, at))
                    .await
                    .map_err(Fail::Store)?;
                true
            }
            _ => false,
        };
        Ok(Ok(document(&url, &probed, of, written)))
    });
    match result {
        Ok(Ok(doc)) => {
            let code = out.document(&doc, |style| text(&doc, style));
            match &doc.no_class {
                // `-q` keeps the class alone, so why there is none goes where every other failure does.
                Some(no) if code == 0 && global.quiet && !global.json => out.problem(no, 1),
                Some(_) if code == 0 => 1,
                _ => code,
            }
        }
        Ok(Err((no, counted))) => failure(&url, &no, counted).print(out),
        Err(fail) => fail.failure("the probe").print(out),
    }
}

/// The host of a command that asks one relay failed before a dial.
pub(crate) enum Fail {
    Engine(String),
    Host(std::io::Error),
    /// The budget was not read or the dial not counted: no dial without its count.
    Store(Error),
}

impl Fail {
    /// `who`: the command that dials no relay.
    pub(crate) fn failure(&self, who: &str) -> Failure {
        match self {
            Fail::Engine(host) => no_address(host, who),
            Fail::Host(e) => {
                Failure::internal("the DNS resolver does not start".into(), e.to_string())
            }
            Fail::Store(e) => Failure::store(e),
        }
    }
}

/// The Tor proxy of `config` when it dials the network of `url`; `Err`: nothing here dials it.
pub(crate) fn dials(url: &RelayUrl, config: &Settings) -> Result<Option<Proxy>, Failure> {
    let tor = tor_proxy(config)?;
    let (why, fix) = match url.network() {
        Network::Clearnet => return Ok(tor),
        Network::Tor if tor.is_some() => return Ok(tor),
        Network::Tor => (
            "networks has no \"tor\", so nothing here dials it",
            vec!["networks = [\"clearnet\", \"tor\"] in [collect]".to_owned()],
        ),
        Network::I2p | Network::Loki => ("BigBrotr does not dial this network", Vec::new()),
    };
    Err(Failure::new(
        Exit::Usage,
        ProblemType::NotApplicable,
        format!("{url} is a {} relay", url.network().as_str()),
        why.into(),
        fix,
    ))
}

/// What a command dials a relay with.
pub(crate) struct Dialler {
    pub(crate) guard: Guard,
    /// That of collect: the same lookup of the engine hosts and of the relays.
    pub(crate) resolver: Resolver,
}

impl Dialler {
    /// `Ok(Err)`: the guard refuses the address of `url`.
    pub(crate) async fn new(
        url: &RelayUrl,
        config: &Settings,
        tor: Option<Proxy>,
        (clickhouse, postgres): (&str, &str),
    ) -> Result<Result<Dialler, NoClass>, Fail> {
        let hosts = engine_hosts(clickhouse, postgres).map_err(Fail::Store)?;
        let resolver = Resolver::new().map_err(Fail::Host)?;
        let engines = engine_addresses(&hosts, &resolver, Duration::ZERO)
            .await
            .map_err(Fail::Engine)?;
        let guard = config.guard(engines, tor);
        // The proxy resolves an onion name: no lookup of it leaves this machine.
        if url.network() == Network::Clearnet
            && let Err(no @ NoClass::Blocked(_)) = guarded(url, &guard, &resolver).await
        {
            return Ok(Err(no));
        }
        Ok(Ok(Dialler { guard, resolver }))
    }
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

/// Whether a collect can use the `active` relay `url` now, so the class of its row is that collect's to write: a process
/// holds the collect lock, and the settings say `"discovered"` or list the relay. With an error in them the relay counts as
/// in use.
async fn in_use(store: &Store, global: &Global, url: &RelayUrl) -> Result<bool, Error> {
    if !store.collect_locked().await? {
        return Ok(false);
    }
    let running = crate::settings::alone(global).ok();
    Ok(running.is_none_or(|config| match config.collect.relays {
        Relays::Discovered => true,
        Relays::Listed(list) => list.contains(url),
    }))
}

/// The fields of `relay_status` that the probe `p` gives at `at`.
pub(crate) fn row(p: &Probed, at: SystemTime) -> Probe {
    Probe {
        probed_at: Some(at),
        auth_required: Some(p.probe.auth_required),
        history_filter: Some(filter_column(p.probe.filter)),
    }
}

/// The word of `f` in the columns `live_filter` and `history_filter`.
pub(crate) fn filter_column(f: ReqFilter) -> relay_status::ReqFilter {
    match f {
        ReqFilter::Kept => relay_status::ReqFilter::Kept,
        ReqFilter::Known => relay_status::ReqFilter::Known,
        ReqFilter::Public => relay_status::ReqFilter::Public,
        ReqFilter::All => relay_status::ReqFilter::All,
    }
}

/// The filter that `history_filter` names.
pub(crate) fn filter_of(f: relay_status::ReqFilter) -> ReqFilter {
    match f {
        relay_status::ReqFilter::Kept => ReqFilter::Kept,
        relay_status::ReqFilter::Known => ReqFilter::Known,
        relay_status::ReqFilter::Public => ReqFilter::Public,
        relay_status::ReqFilter::All => ReqFilter::All,
    }
}

/// What the command knows of the relay before its probe.
#[derive(Clone, Default)]
struct Seen {
    answer: Option<AnswerDoc>,
    others: OthersDoc,
    facts: Vec<FactDoc>,
    /// The relay when the registry holds it.
    relay: Option<RelayId>,
}

/// The connections of this command to one relay, apart from its probe, and what they sent.
pub(crate) struct Line {
    table: Table,
    net: NetMetrics,
    dials: mpsc::UnboundedReceiver<NewConnection>,
}

impl Line {
    pub(crate) fn new() -> Line {
        let net = NetMetrics::default();
        let table = Table::new(Arc::new(TokioClock::default()), &net);
        Line {
            dials: table.new_connections(),
            table,
            net,
        }
    }

    pub(crate) async fn look(
        &self,
        url: &RelayUrl,
        guard: &Guard,
        resolver: &impl Resolve,
    ) -> Look {
        look(url, (1, None), guard, resolver, &self.table).await
    }

    /// Counts what went out to `url` (`Sent::count`), with the refusal that came, and its pause.
    pub(crate) async fn count(
        mut self,
        budget: &Coordination,
        to: (RelayId, &RelayUrl),
        refused: Option<Refusal>,
    ) {
        let dials: Vec<_> = std::iter::from_fn(|| self.dials.try_recv().ok()).collect();
        let back = dials.iter().filter(|d| d.back).fold(0, |n, _| n + 1);
        let sent = Sent {
            dials: dials.iter().filter(|d| !d.back).fold(0, |n, _| n + 1),
            back,
            requests: self.net.requests.get(),
            refusals: refused.into_iter().collect(),
        };
        sent.count(budget, to, clock::now()).await;
        // The relay asked for patience: collect and the next command wait too.
        if let Some(pause) = self.table.paused(to.1) {
            let until = UNIX_EPOCH + Duration::from_millis(pause.until_ms.unsigned_abs());
            let wait_s = i32::try_from(pause.wait_s).unwrap_or(i32::MAX);
            if let Err(e) = budget.pause_url(to.1, clock::now(), until, wait_s).await {
                tracing::warn!(error = %e, "the pause that a relay asked for is not written");
            }
        }
    }
}

/// The word with which `look` was told to wait, and for how long.
pub(crate) fn refused(look: &Look) -> Option<(Refusal, Option<u32>)> {
    match (&look.outcome, &look.said) {
        (Err(u), _) => {
            let DialError::Http(status) = u.reason else {
                return None;
            };
            let after = u.kept.retry_after.as_deref();
            let refusal = Refusal::from_upgrade(status, after.is_some())?;
            Some((refusal, after.and_then(|s| s.trim().parse().ok())))
        }
        (Ok(_), Some(said)) => match &said.first {
            FirstAnswer::Closed(text) => Some((Refusal::from_read(text)?, None)),
            _ => None,
        },
        (Ok(_), None) => None,
    }
}

/// Asks the relay one question, and for its facts; when it cannot be reached, others that stand online beside it. Also why
/// it is not asked for its class. The first dial is counted already. `None`: `interrupted` ended it, and what went out is
/// counted.
async fn ask(
    (config, pg, store, budget): (&Settings, &str, &Store, &Coordination),
    guard: Guard,
    (url, row): (&RelayUrl, Option<&UrlRow>),
    here: Host,
    interrupted: impl Future<Output = ()>,
) -> Result<Option<(Seen, Option<NoClass>)>, Fail> {
    let resolver = Arc::new(Resolver::new().map_err(Fail::Host)?);
    let line = Line::new();
    let relay = row.and_then(|row| row.of(url));
    let path = |file: &Option<String>| file.as_ref().map(std::path::PathBuf::from);
    let of_facts = facts::facts(
        guard.clone(),
        Arc::clone(&resolver),
        line.table.clone(),
        Coordination::connect(pg).await.map_err(Fail::Store)?,
        config.machine.own_hosts.clone(),
        (
            Arc::new(facts::places::Places::new(
                path(&config.census.asn_database.0),
                path(&config.census.geo_database.0),
            )),
            Offset::default(),
        ),
    );
    let asked = async {
        let look = line.look(url, &guard, &*resolver).await;
        let is_unreached = matches!(&look.outcome, Err(u) if !matches!(u.reason, DialError::Http(_) | DialError::Protocol));
        let others = async {
            match is_unreached && config.names_relays() {
                true => others((store, budget), (&guard, &*resolver), url, (config, here)).await,
                false => Ok(OthersDoc::default()),
            }
        };
        // A relay without a row has no number: its facts are looked up under one that no relay has.
        let (facts, others) =
            tokio::join!(of_facts(relay.unwrap_or(RelayId(0)), url.clone()), others);
        (look, facts, others)
    };
    let found = tokio::select! {
        found = asked => Some(found),
        () = interrupted => None,
    };
    let refusal = found.as_ref().and_then(|(look, ..)| refused(look));
    let is_paused = line.table.paused(url).is_some();
    if let Some(row) = row {
        let word = refusal.map(|(refusal, _)| refusal);
        line.count(budget, (row.relay(), url), word).await;
    }
    let Some((look, facts, others)) = found else {
        return Ok(None);
    };
    let others = others.map_err(Fail::Store)?;
    let saw = heard::saw_in(RelayId(0), &look, url.network(), false);
    let no_probe = match &look.outcome {
        _ if is_paused && let Some((refusal, retry_after_s)) = refusal => Some(NoClass::Refused {
            refusal,
            retry_after_s,
        }),
        Ok(_) => None,
        Err(u) => Some(match &u.reason {
            DialError::ProxyUnreachable => NoClass::Proxy,
            DialError::Http(_) | DialError::Protocol => NoClass::Nothing,
            _ if others.answered > 0 => NoClass::Nothing,
            _ if url.network() == Network::Tor => NoClass::Tor {
                asked: others.asked,
            },
            _ => NoClass::Unproved,
        }),
    };
    let facts = facts.into_iter().map(|fact| FactDoc {
        name: fact.name.word().to_owned(),
        value: serde_json::from_str(&fact.value).unwrap_or_default(),
    });
    let seen = Seen {
        answer: saw.map(|saw| AnswerDoc {
            answer: saw.answer.word().to_owned(),
            detail: saw.detail,
            text: saw.text,
            ip: saw.ip,
            dns_ms: saw.phases.dns_ms,
            tcp_ms: saw.phases.tcp_ms,
            tls_ms: saw.phases.tls_ms,
            upgrade_ms: saw.phases.upgrade_ms,
            answer_ms: saw.answer_ms,
        }),
        others,
        facts: facts.collect(),
        relay,
    };
    Ok(Some((seen, no_probe)))
}

/// Asks up to `OTHERS` relays that stand online on the network of `url`, each on a host of its own, all at once. One that
/// has no connection left for a command is not asked.
async fn others(
    (store, budget): (&Store, &Coordination),
    (guard, resolver): (&Guard, &Resolver),
    url: &RelayUrl,
    (config, here): (&Settings, Host),
) -> Result<OthersDoc, Error> {
    let now = clock::now();
    let standings = budget.relay_standings().await?.into_iter();
    let online: HashSet<RelayId> = standings
        .filter(|(_, standing)| standing.at(unix_ms(now)).state == State::Online)
        .map(|(relay, _)| relay)
        .collect();
    let mut hosts = HashSet::from([url.host().to_owned()]);
    let mut of = Vec::new();
    for other in store.relay_endpoints().await? {
        let other = other.relay;
        if other.state != pg::State::Active || !online.contains(&other.id) {
            continue;
        }
        let Ok(other) = canonical(&other.url) else {
            continue;
        };
        if other.network() != url.network() || !hosts.insert(other.host().to_owned()) {
            continue;
        }
        let here = Host {
            own: config.machine.own_hosts.hold(&other),
            ..here
        };
        if let Ok(Some(row)) = admitted(budget, &other, now, here).await? {
            of.push((other, row));
        }
        if of.len() == OTHERS {
            break;
        }
    }
    let asked = of.iter().fold(0, |n, _| n + 1);
    let looks = of.into_iter().map(|(other, row)| async move {
        let line = Line::new();
        let look = line.look(&other, guard, resolver).await;
        let word = refused(&look).map(|(refusal, _)| refusal);
        line.count(budget, (row, &other), word).await;
        let saw = heard::saw_in(row, &look, other.network(), true);
        saw.is_some_and(|saw| saw.answer != Answer::Silent)
    });
    let answered = join_all(looks)
        .await
        .into_iter()
        .filter(|a| *a)
        .fold(0, |n, _| n + 1);
    Ok(OthersDoc { asked, answered })
}

/// Ends at Ctrl-C. A handler that does not start leaves the probe to its deadline.
pub(crate) async fn interrupted() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// The document of a relay that was asked and gave no class: `no`, after dials that are `counted` or not.
fn without_class(url: &RelayUrl, of: Seen, no: &NoClass, counted: bool) -> CheckDoc {
    CheckDoc {
        no_class: Some(*failure(url, no, counted).problem),
        format: CheckFormat::V1,
        ok: false,
        url: url.to_string(),
        relay_id: of.relay.map(|r| r.0),
        network: url.network().as_str().to_owned(),
        answer: of.answer,
        others: of.others,
        facts: of.facts,
        steps: Vec::new(),
        class: None,
        stored: false,
        auth_required: None,
        frame_limit_bytes: None,
    }
}

/// The document of the probe `p` of `url`, of which `of` was seen before. `stored`: what it found was written.
fn document(url: &RelayUrl, p: &Probed, of: Seen, stored: bool) -> CheckDoc {
    CheckDoc {
        ok: true,
        steps: p.steps.iter().map(StepDoc::of).collect(),
        class: Some(p.probe.class),
        no_class: None,
        stored,
        auth_required: Some(p.probe.auth_required),
        frame_limit_bytes: (p.probe.class == Class::Nip77).then_some(p.probe.frame_limit),
        ..without_class(url, of, &NoClass::Nothing, true)
    }
}

/// What this installation is to the host of a URL that a command dials.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Host {
    /// The host is one of the user, which has no budget of its own.
    pub(crate) own: bool,
    /// collect runs: the last connections of an active relay are for its live socket alone (`LIVE_ONLY`).
    pub(crate) collects: bool,
}

impl Host {
    /// Whether the last connections of the relay of `row` are for its live socket.
    fn keeps_for_live(self, row: &UrlRow) -> bool {
        self.collects && row.state == RelayState::Active
    }
}

/// The shared budget at `at` before the first dial of a command to `url` (docs/spec/collect.md#limits): the pause of
/// its host, then the budgets of new connections of its host (60) and of the relay of the row that counts the dial (12),
/// which collect and the CLI share; then the count of that dial. The row is that of the relay, or of the
/// lowest relay of its host for a URL that the registry does not have, so no URL has a budget of its own. `Ok(Ok(row))`:
/// the dial goes; `None` for a host with no relay in the registry, which has no row: nothing counts its connections.
/// `Ok(Err)`: the wait, with nothing counted.
pub(crate) async fn admitted(
    budget: &Coordination,
    url: &RelayUrl,
    at: SystemTime,
    of: Host,
) -> Result<Result<Option<RelayId>, NoClass>, Error> {
    let row = match room(budget, url, at, of).await? {
        Ok(Some(row)) => row,
        Ok(None) => return Ok(Ok(None)),
        Err(no) => return Ok(Err(no)),
    };
    budget.count_connection(row.relay(), at).await?;
    Ok(Ok(Some(row.relay())))
}

/// `admitted` with nothing counted: the row that would count the dial.
async fn room(
    budget: &Coordination,
    url: &RelayUrl,
    at: SystemTime,
    of: Host,
) -> Result<Result<Option<UrlRow>, NoClass>, Error> {
    let Some((row, host)) = budget.url_host(url, at).await? else {
        return Ok(Ok(None));
    };
    if let Some(until) = host.refused_until.filter(|u| *u > at) {
        return Ok(Err(NoClass::Paused(until)));
    }
    let of_host = HOST_CONNS.room_at(host.conns_full, at, 0).err();
    let of_host = of_host.filter(|_| !of.own);
    let kept = if of.keeps_for_live(&row) {
        LIVE_ONLY
    } else {
        0
    };
    let of_relay = RELAY_CONNS.room_at(row.conns_full, at, kept).err();
    if let Some(until) = of_host.max(of_relay) {
        return Ok(Err(NoClass::Spent {
            until,
            host: of_host >= of_relay,
            kept,
        }));
    }
    Ok(Ok(Some(row)))
}

/// What a probe did to the relay (docs/spec/collect.md#limits).
#[derive(Debug, Default)]
pub(crate) struct Sent {
    /// The dials that its table let through, failed ones too.
    pub(crate) dials: u64,
    /// Those of them that never reached the relay.
    pub(crate) back: u64,
    /// Every `REQ` and `NEG-OPEN` that went out.
    pub(crate) requests: u64,
    pub(crate) refusals: Vec<Refusal>,
}

impl Sent {
    /// Counts at `at` in the row of `relay` the dials after the first, which `admitted` counted (each new socket of a
    /// relay that closed the one before), the requests and the refusals, and gives back those of its dials that never
    /// reached the relay. The probe has ended, so a count that fails is
    /// only logged.
    pub(crate) async fn count(
        &self,
        budget: &Coordination,
        (relay, url): (RelayId, &RelayUrl),
        at: SystemTime,
    ) {
        let counted = async {
            for _ in 1..self.dials {
                budget.count_connection(relay, at).await?;
            }
            // With no dial, that of `admitted`: the lookup of the actor failed.
            for _ in 0..self.back + u64::from(self.dials == 0) {
                budget.give_back(url).await?;
            }
            let asks = Asks::default();
            for _ in 0..self.requests {
                asks.request(relay, unix_ms(at));
            }
            for refusal in &self.refusals {
                asks.refusal(relay, unix_ms(at), *refusal);
            }
            budget.add_asked(at, &asks.take()).await.map(|_| ())
        };
        if let Err(e) = counted.await {
            tracing::warn!(error = %e, "what the probe sent is not counted in the shared budget");
        }
    }
}

/// What collect asks and answers, so that a probe finds what collect finds.
pub(crate) struct Asking {
    rule: Arc<Rule>,
    /// The kinds that live lists.
    lists: Option<LiveLists>,
    auth: Option<Identity>,
}

impl Asking {
    pub(crate) async fn now(
        store: &Store,
        auth: Option<Identity>,
    ) -> Result<Asking, bigbrotr_store::Error> {
        let (rule, _) = door::rule(store).await?;
        let lists = LiveLists::of(rule.kinds(), store.record_kinds().await?);
        Ok(Asking {
            rule: Arc::new(rule),
            lists,
            auth,
        })
    }
}

/// The one actor of a command, with the history socket alone.
pub(crate) struct Alone {
    pub(crate) handle: actor::Handle,
    pub(crate) reports: mpsc::Receiver<Report>,
    net: NetMetrics,
    dials: mpsc::UnboundedReceiver<NewConnection>,
}

impl Alone {
    /// It asks `url` through `guard` within `limits`, with what collect knows of the relay (`Stored`).
    pub(crate) fn start<R: Resolve + Send + Sync + 'static>(
        (url, stored): (RelayUrl, Stored),
        asks: Asking,
        (guard, resolver): (Guard, R),
        limits: Limits,
    ) -> Alone {
        let clock: Arc<dyn Clock> = Arc::new(TokioClock::default());
        let net = NetMetrics::default();
        let table = Table::new(Arc::clone(&clock), &net);
        let dials = table.new_connections();
        let shared = Shared {
            guard,
            resolver: Arc::new(resolver),
            table,
            clock,
            limits,
            // Room for the largest set of a window (`neg::SET_MAX`): this is the one reconciliation of the process.
            lists: ListRoom::of_rest(1 << 30),
            rule: asks.rule,
            live_lists: asks.lists.map(|l| watch::channel(Arc::new(l)).1),
            fingerprints: Arc::new(|_| None),
            verify: bigbrotr_net::verify::Verify::per_core(),
            bandwidth: None,
            evidence: false,
            asks: Default::default(),
            auth: asks.auth,
        };
        let pool = Pool::new(0, HISTORY_BYTES, MESSAGE_POOL);
        pool.let_history(true);
        let (sink, reports) = mpsc::channel(QUEUE);
        Alone {
            handle: actor::spawn_probe(RelayId(0), url, stored, shared, pool, sink),
            reports,
            net,
            dials,
        }
    }

    /// Stops the actor. Returns what went out to the relay, as the budget counts it, with the refusals that the caller
    /// read.
    pub(crate) async fn stop(self, refusals: Vec<Refusal>) -> Sent {
        let Alone {
            handle,
            mut reports,
            net,
            mut dials,
        } = self;
        handle.stop(Stop::Clean);
        let _ = tokio::time::timeout(STOP_WAIT, async {
            tokio::join!(handle.join(), async {
                while reports.recv().await.is_some() {}
            })
        })
        .await;
        // After the stop: the actor sends no more.
        Sent {
            dials: net.connections_opened.get(),
            back: std::iter::from_fn(|| dials.try_recv().ok())
                .filter(|new| new.back)
                .fold(0, |n, _| n + 1),
            requests: net.requests.get(),
            refusals,
        }
    }
}

/// The probe of `url` by the history part of an actor of its own, after `guarded`. Ends with a class, or without one at a refusal, at a probe that measured nothing, after `deadline`, or when `interrupted`
/// ends. The actor stops before it returns. Also returns what went out to the relay, as the budget counts it.
pub(crate) async fn probe<R: Resolve + Send + Sync + 'static>(
    (url, asks): (RelayUrl, Asking),
    guard: Guard,
    resolver: R,
    deadline: Duration,
    interrupted: impl Future<Output = ()>,
) -> (Result<Probed, NoClass>, Sent) {
    let limits = Limits::start(MAX_EVENT_SIZE);
    let mut alone = Alone::start((url, Stored::default()), asks, (guard, resolver), limits);
    // The handle lives until the stop below: a dropped handle stops the history part, and the probe with it.
    let mut result = alone.handle.probe();
    let mut refused = Vec::new();
    let measured = async {
        loop {
            tokio::select! {
                got = &mut result => break got.ok(),
                // Only a refusal is read: the probe is a measurement, nothing is kept.
                Some(report) = alone.reports.recv() => note(&mut refused, report),
            }
        }
    };
    let ended = tokio::select! {
        got = measured => got.ok_or(NoClass::Nothing),
        () = tokio::time::sleep(deadline) => Err(NoClass::Deadline),
        () = interrupted => Err(NoClass::Interrupted),
    };
    // A refusal is sent before the probe drops its reply: it is in the channel now.
    while let Ok(report) = alone.reports.try_recv() {
        note(&mut refused, report);
    }
    let ours = alone.handle.own_fault();
    let refusals = refused.iter().map(|(refusal, _)| *refusal).collect();
    let sent = alone.stop(refusals).await;
    let probed = match ended {
        Err(NoClass::Nothing) => Err(no_answer(refused.first(), ours)),
        ended => ended,
    };
    (probed, sent)
}

/// Why the actor of a command got no answer: the first refusal that it met, else a fault of this host.
pub(crate) fn no_answer(
    refused: Option<&(Refusal, Option<u32>)>,
    ours: Option<OwnFault>,
) -> NoClass {
    match (refused, ours) {
        (Some(&(refusal, retry_after_s)), _) => NoClass::Refused {
            refusal,
            retry_after_s,
        },
        (None, Some(OwnFault::Proxy)) => NoClass::Proxy,
        (None, Some(OwnFault::Clock)) => NoClass::Clock,
        // The table of this command is told of no path.
        (None, Some(OwnFault::Path) | None) => NoClass::Nothing,
    }
}

/// Keeps each refusal that the actor reports, with the wait that the relay asked for.
pub(crate) fn note(refused: &mut Vec<(Refusal, Option<u32>)>, report: Report) {
    if let Report::Refused {
        refusal,
        retry_after_s,
        ..
    } = report
    {
        refused.push((refusal, retry_after_s));
    }
}

/// The failure of a probe with no class: a refused address fails again without a change, the rest can pass later;
/// `counted`: `admitted` counted its dials. No byte of it comes from the relay: the refusal is its class and its wait,
/// never its text.
fn failure(url: &RelayUrl, no: &NoClass, counted: bool) -> Failure {
    let again = format!("bigbrotr relay check {}", shell_word(url.as_str()));
    failure_of(url, no, counted, &again)
}

/// `failure` for the command `again`.
pub(crate) fn failure_of(url: &RelayUrl, no: &NoClass, counted: bool, again: &str) -> Failure {
    let nothing = "nothing was written".to_owned();
    // After a dial: its counts in the shared budget, when its host has a row to count in.
    let after = if counted {
        "no class was written; its connections, requests and refusals are counted"
    } else {
        "no class was written"
    };
    // A pause and a spent budget end the command before its first dial, or after the checks and before the probe.
    let unopened = if counted {
        format!("no socket was opened for the class; {after}")
    } else {
        format!("no socket was opened; {nothing}")
    };
    let again = again.to_owned();
    let utc = |t: &SystemTime| format!("{} UTC", second(unix_ms(*t)));
    match no {
        NoClass::Blocked(ip) => Failure::new(
            Exit::Usage,
            ProblemType::BlockedAddress,
            format!("{url} resolves to an address that is never dialled"),
            format!("{ip} is private, reserved or an engine address; {nothing}"),
            vec!["check the DNS records of the relay host".into()],
        ),
        NoClass::Dns(e) => Failure::new(
            Exit::Runtime,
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
                Refusal::ClosedBlocked => "CLOSED blocked".to_owned(),
                Refusal::Notice(_) => "a rate NOTICE".to_owned(),
            };
            let wait =
                retry_after_s.map_or(String::new(), |s| format!(", and asked to wait {s} s"));
            Failure::new(
                Exit::Runtime,
                ProblemType::RelayRefused,
                format!("{url} refused this installation"),
                format!("the relay answered {answer}{wait}; a refusal is no class; {after}"),
                vec![format!("try again later: {again}")],
            )
        }
        NoClass::Paused(until) => Failure::new(
            Exit::Runtime,
            ProblemType::HostPaused,
            format!("the host of {url} is paused until {}", utc(until)),
            format!(
                "a refused answer paused every new connection of collect and the CLI to this host; \
                 {unopened}"
            ),
            vec![format!("after {}: {again}", utc(until))],
        ),
        NoClass::Spent { until, host, kept } => {
            let (who, conns, kept) = if *host {
                (format!("the host of {url}"), HOST_CONNS, 0)
            } else {
                (url.to_string(), RELAY_CONNS, *kept)
            };
            let (n, minutes) = (conns.size, conns.every_ms / 60_000);
            let (left, live) = match kept {
                0 => (String::new(), String::new()),
                kept => (
                    " for a command".to_owned(),
                    format!(", but for the last {kept}, which are for its live socket"),
                ),
            };
            Failure::new(
                Exit::Runtime,
                ProblemType::ProbeLimit,
                format!("{who} has none of its {n} new connections left{left}"),
                format!(
                    "collect and the CLI share them{live}, and one comes back every {minutes} min; the \
                     next one is there at {}; {unopened}",
                    utc(until)
                ),
                vec![format!("after {}: {again}", utc(until))],
            )
        }
        NoClass::Proxy => Failure::new(
            Exit::Runtime,
            ProblemType::RelayUnreachable,
            format!("{url} is not reached"),
            format!("{}; {after}", DialError::ProxyUnreachable),
            vec!["docker compose ps -a tor".into()],
        ),
        NoClass::Tor { asked } => {
            let (why, fix) = match asked {
                0 => (
                    "it is silent, and no other Tor relay could be asked, so it is not known whether Tor works"
                        .to_owned(),
                    again,
                ),
                n => {
                    let others = match n {
                        1 => "the one other Tor relay asked is silent".to_owned(),
                        n => format!("each of the {n} other Tor relays asked is silent"),
                    };
                    let why = "so the silence of this one says nothing of it";
                    (format!("{others}, {why}"), TOR_LOG.to_owned())
                }
            };
            Failure::new(
                Exit::Runtime,
                ProblemType::RelayUnreachable,
                format!("{url} is not reached"),
                format!("{why}; {after}"),
                vec![fix],
            )
        }
        NoClass::Unproved => Failure::new(
            Exit::Runtime,
            ProblemType::RelayUnreachable,
            format!("{url} is not reached"),
            format!("the connection failed, and the fault can be one of this host; {after}"),
            vec![again],
        ),
        NoClass::Clock => Failure::new(
            Exit::Runtime,
            ProblemType::RelayUnreachable,
            format!("{url} asks for a login, and this installation cannot log in now"),
            format!(
                "the clock of this host is off by more than 60 s, so nothing is signed; {after}"
            ),
            vec!["date -u".into()],
        ),
        NoClass::Nothing => Failure::new(
            Exit::Runtime,
            ProblemType::RelayUnreachable,
            format!("{url} gave no answer to measure"),
            format!("the connection failed or closed before an answer was read; {after}"),
            vec![format!("{again} -v")],
        ),
        NoClass::Deadline => Failure::new(
            Exit::Runtime,
            ProblemType::RelayTimeout,
            format!("{url} gave no class in {} s", DEADLINE.as_secs()),
            format!("a step of the probe stayed open without its end; {after}"),
            vec![again],
        ),
        NoClass::Interrupted => Failure::new(
            Exit::Interrupted,
            ProblemType::Interrupted,
            "the probe was interrupted".into(),
            format!("Ctrl-C stopped the probe before it gave a class; {after}"),
            Vec::new(),
        ),
    }
}

/// The text of the document (docs/spec/cli.md#output): on a terminal the relay, a line for its answer, each
/// fact and each step, and the class; in a pipe the result in one record, then a record for each of them, and `class` with
/// the reason where there is no class; with `-q` the class only.
pub(crate) fn text(doc: &CheckDoc, style: &Style) -> String {
    let class = doc.class.map_or("-".to_owned(), |c| word(&c));
    if style.quiet {
        return format!("{class}\n");
    }
    let url = inert_line(&doc.url);
    let mut s = Screen::new(style, 11);
    if !style.tty {
        let dash = |v: Option<String>| v.unwrap_or_else(|| "-".to_owned());
        s.line(
            &[
                url,
                dash(doc.relay_id.map(|id| id.to_string())),
                inert_line(&doc.network),
                class,
                dash(
                    doc.auth_required
                        .map(|auth| if auth { "auth" } else { "anon" }.to_owned()),
                ),
                dash(doc.frame_limit_bytes.map(|b| b.to_string())),
                if doc.stored { "written" } else { "not written" }.to_owned(),
            ]
            .join("\t"),
        );
        for (label, facts) in seen_lines(doc, style) {
            s.row(&label, &[facts]);
        }
        for step in &doc.steps {
            let (label, facts) = step_facts(step, style);
            s.row(label, &[facts]);
        }
        if let Some(no) = &doc.no_class {
            let said = [&no.title, &no.detail].into_iter().chain(&no.fix);
            s.row("class", &[said.map(|t| inert_line(t)).collect()]);
        }
        return s.end();
    }
    let mut about: Vec<String> = Vec::new();
    about.extend(doc.relay_id.map(|id| format!("relay {id}")));
    about.push(inert_line(&doc.network));
    s.name(&url, &about);
    for (label, facts) in seen_lines(doc, style) {
        s.row(&format!("  {label}"), &[facts]);
    }
    s.row("", &[vec!["one-off check: printed, not stored".to_owned()]]);
    for step in &doc.steps {
        let (label, facts) = step_facts(step, style);
        s.row(&format!("  {label}"), &[facts]);
    }
    if let Some(no) = &doc.no_class {
        let title = inert_line(&no.title);
        let why = format!("{} no class: {title}", Mark::Refused.show(style));
        let mut lines = vec![vec![why], vec![inert_line(&no.detail)]];
        lines.extend(no.fix.iter().map(|fix| vec![inert_line(fix)]));
        s.row("  class", &lines);
        return s.end();
    }
    let access = if doc.auth_required == Some(true) {
        "auth required"
    } else {
        "access anon"
    };
    s.row("  class", &[vec![class, access.to_owned()]]);
    if !doc.stored {
        let why = if doc.relay_id.is_none() {
            "the registry does not hold this relay"
        } else {
            "a collect runs, and it probes this relay itself"
        };
        s.row("", &[vec![format!("not written: {why}")]]);
    }
    s.end()
}

/// The line of the answer, of each fact, and `host`: whether the network of this host works.
fn seen_lines(doc: &CheckDoc, style: &Style) -> Vec<(String, Vec<String>)> {
    let mut lines = Vec::new();
    if let Some(a) = &doc.answer {
        let word = a.answer.replace('_', " ");
        let mark = match a.answer.as_str() {
            "online" | "auth_required" => Mark::Done,
            "later" => Mark::Attention,
            _ => Mark::Refused,
        };
        let mut said = vec![format!("{} {word}", mark.show(style))];
        let texts = [&a.detail, &a.text].into_iter().filter(|t| !t.is_empty());
        said.extend(texts.map(|t| inert_field(style, t)));
        said.extend(a.ip.map(|ip| ip.to_string()));
        let steps = [
            ("dns", a.dns_ms),
            ("tcp", a.tcp_ms),
            ("tls", a.tls_ms),
            ("upgrade", a.upgrade_ms),
            ("answer", a.answer_ms),
        ];
        let steps = steps.iter().filter_map(|(name, ms)| Some((name, (*ms)?)));
        said.extend(steps.map(|(name, ms)| format!("{name} {ms} ms")));
        lines.push(("answer".to_owned(), said));
    }
    for fact in &doc.facts {
        let said = FactName::of_word(&fact.name).map(|name| fact_said(name, &fact.value, style));
        lines.push((inert_line(&fact.name), said.unwrap_or_default()));
    }
    let OthersDoc { asked, answered } = doc.others;
    let host = match (&doc.answer, asked) {
        (Some(a), 0) if a.answer != Answer::Silent.word() || a.upgrade_ms.is_some() => format!(
            "{} this relay answered, so the network of this host works",
            Mark::Done.show(style)
        ),
        (_, 0) => format!(
            "{} no other relay was asked: a failure can be one of this host",
            Mark::Attention.show(style)
        ),
        (_, asked) => {
            let mark = if answered > 0 {
                Mark::Done
            } else {
                Mark::Refused
            };
            let others = counted(style, asked.into(), "other relay", "other relays");
            format!(
                "{} {} of {others} answered",
                mark.show(style),
                count(style, answered.into())
            )
        }
    };
    lines.push(("host".to_owned(), vec![host]));
    lines
}

/// What a line says of a fact.
fn fact_said(name: FactName, value: &Value, style: &Style) -> Vec<String> {
    let text = |key: &str| value[key].as_str().map(|t| inert_field(style, t));
    let list = |key: &str| {
        let list = value[key].as_array().into_iter().flatten();
        list.filter_map(Value::as_str)
            .map(inert_line)
            .collect::<Vec<_>>()
    };
    let mut said: Vec<String> = Vec::new();
    match name {
        FactName::Document if value["doc"].is_null() => said.push("no document".to_owned()),
        FactName::Document => {
            let field = |name: &str| relay_fact::field(value, name);
            let stated = ["software", "version"].map(|f| field(f).and_then(Value::as_str));
            let nips = field("supported_nips").and_then(Value::as_array);
            let nips: Option<Vec<u16>> = nips.map(|nips| {
                let nips = nips.iter().filter_map(Value::as_u64);
                nips.filter_map(|n| u16::try_from(n).ok()).collect()
            });
            said.push(checked::software(style, (stated[0], stated[1]), &[]));
            said.push(checked::nips(style, nips.as_deref(), &[]));
            let most = field("limitation/max_limit").and_then(Value::as_u64);
            said.extend(most.map(|n| format!("at most {} events an answer", count(style, n))));
        }
        FactName::Certificate => {
            said.extend(text("verify").map(|v| v.replace('_', " ")));
            said.extend(text("issuer"));
            let until = value["not_after_ms"].as_i64();
            said.extend(until.map(|ms| format!("expires {}", day(ms))));
        }
        FactName::Server => said.extend(text("server")),
        FactName::Addresses => said.extend(["a", "aaaa"].iter().flat_map(|key| list(key))),
        FactName::Network => {
            said.extend(value["asn"].as_u64().map(|asn| format!("AS{asn}")));
            said.extend(text("company"));
            said.extend(text("prefix"));
            said.extend(value["cdn"].as_str().map(|cdn| checked::behind(style, cdn)));
        }
        FactName::Country => said.extend(text("country")),
    }
    if said.is_empty() {
        said.push("-".to_owned());
    }
    said
}

/// The label of a step, and its request with its answer.
fn step_facts(step: &StepDoc, style: &Style) -> (&'static str, Vec<String>) {
    let took = if step.ms < 1_000 {
        format!("{} ms", step.ms)
    } else {
        span(step.ms)
    };
    let kinds = match step.kinds {
        KindsWord::All => "",
        KindsWord::Kept => ", the kept kinds",
        KindsWord::Known => ", the known kinds",
        KindsWord::Public => ", the public kinds",
    };
    let access = match step.access {
        Access::Anon => "",
        Access::Auth => ", after AUTH",
    };
    let ended = match step.end {
        Some(EndWord::Eose) => "EOSE",
        Some(EndWord::AuthRequired) => "CLOSED auth-required",
        Some(EndWord::Closed) => "CLOSED",
        Some(EndWord::Violation) => "invalid events",
        Some(EndWord::Lost) | None => "no answer",
    };
    let (label, asked, answer) = match step.step {
        StepName::Live => (
            "live",
            format!("REQ {{\"limit\":0}}{kinds}{access}"),
            format!("{ended} in {took}"),
        ),
        StepName::Nip77 => (
            "nip-77",
            format!("NEG-OPEN last 1 h, empty set{kinds}"),
            match (step.rounds, step.ids) {
                (Some(rounds), Some(ids)) => format!(
                    "{}, {} in {took}",
                    counted(style, rounds.into(), "round", "rounds"),
                    counted(style, ids, "id", "ids")
                ),
                _ => format!("not reconciled in {took}"),
            },
        ),
        StepName::History => {
            let events = counted(style, step.events.unwrap_or(0).into(), "event", "events");
            let answer = match step.created_at.map(created) {
                Some(at) if step.above.unwrap_or(0) > 0 => {
                    format!("{events} ({at}), newer than asked")
                }
                Some(at) => format!("{events} ({at})"),
                None if step.events.unwrap_or(0) > 0 => format!("{events}, none valid"),
                None if step.passed => format!("answers; gave no event, in {took}"),
                None => format!("{ended}, no event in {took}"),
            };
            (
                "history",
                format!("REQ until now\u{2212}1h limit 1{kinds}{access}"),
                answer,
            )
        }
    };
    let mark = if step.passed {
        Mark::Done
    } else {
        Mark::Refused
    };
    let (mark, to) = (mark.show(style), Mark::To.show(style));
    let mut facts = vec![format!("{mark} {asked} {to} {answer}")];
    facts.extend(
        step.largest_frame_bytes
            .map(|b| format!("largest frame {} B", count(style, b))),
    );
    if step.created_at.is_some() && step.above == Some(0) && !step.passed {
        facts.push("the relay never said that it was done".to_owned());
    }
    (label, facts)
}

#[cfg(test)]
mod tests;
