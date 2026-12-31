//! `bigbrotr relay check <relay>` (docs/spec/collect.md#class, docs/spec/cli.md#relay): the class probe of `net` on the
//! real socket of one relay, run by the history part of an actor of its own (`actor::spawn_probe`: one socket, no live
//! subscription), and its `bigbrotr.relay.probe/1` document. The actor dials
//! through the dial guard with the addresses of the engines refused, and through the per-relay and per-host budget
//! of `net::addr`, as the actors of collect. Before the probe every check of the census runs on the relay once
//! (`census::by_hand`), and a relay whose `open` failed gets no probe: no second connection to a relay that is down.
//! The ids of step 4 (`step_ids`) and the row of a result (`row`) are those of the probe of collect too.
//!
//! The budget of new connections that collect, the census and the CLI share (docs/spec/collect.md#limits): before its
//! first dial the command reads the pause of the host and the budgets of the relay and of its host, then counts that
//! dial, as the census does (`admitted`); it opens no socket in a pause or with a budget spent, and exits with the time
//! it can go. A relay that closes its socket gets a new one for the next step: the command counts each of those dials,
//! each request and each refusal when the probe ends, and gives back the dials that reached nothing (`count`).
//! A host with no relay in the registry has no row to count in, as for a candidate of the census. The class goes to
//! the row of the relay unless a collect uses it (`in_use`). No `checks` row: a check counts for the health of a relay
//! only in a round of the census.

use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::net::IpAddr;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use bigbrotr_census::by_hand::{ByHand, Counts, Named, OnTor};
use bigbrotr_census::canary::{Canary, Probe as CanaryProbe};
use bigbrotr_census::checks::{Checks, Net};
use bigbrotr_census::installation::Installation;
use bigbrotr_core::asks::Asks;
use bigbrotr_core::doc::{
    CheckItem, CheckStatus, CheckType, Nip11Version, ProblemDoc, ProblemType, RelayState,
};
use bigbrotr_core::pace::{HOST_CONNS, RELAY_CONNS};
use bigbrotr_core::permit::Pool;
use bigbrotr_core::policy::LiveLists;
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::time::created;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_core::{Access, Class, EventId, KindPolicy, RelayId, SessionId, shell_word};
use bigbrotr_net::actor::status::ReqFilter;
use bigbrotr_net::actor::{self, Ids, Limits, OwnFault, Report, Shared, Stop, Stored};
use bigbrotr_net::addr::{Clock, LIVE_ONLY, NewConnection, Table, TokioClock};
use bigbrotr_net::auth::Identity;
use bigbrotr_net::dial::{DialError, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_net::neg::ListRoom;
use bigbrotr_net::probe::{End, Probed, Step};
use bigbrotr_net::socks::Proxy;
use bigbrotr_query::{Budget, ReadError, checks_by_hand};
use bigbrotr_store::chain::Wall;
use bigbrotr_store::coordination::{Coordination, RelayLookup, UrlRow};
use bigbrotr_store::pg::Probe;
use bigbrotr_store::pg::rows::relay_status;
use bigbrotr_store::writer::CheckKind;
use bigbrotr_store::{Error, Store, engine_hosts};
use schemars::JsonSchema;
use serde::Serialize;
use tokio::sync::{mpsc, watch};

use crate::census;
use crate::cli::{Class as Exit, Failure, Global, Out, Style};
use crate::collect::reach::offset_of;
use crate::collect::samples;
use crate::config::{self, MESSAGE_POOL, Relays};
use crate::date::{unix_ms, unix_s};
use crate::host::{Resolver, engine_addresses, no_address, tor_proxy};
use crate::key::identity_signer;
use crate::login::User;
use crate::render::checked;
use crate::render::form::{count, counted, day, second, span, word};
use crate::render::inert::inert_line;
use crate::render::mark::Mark;
use crate::render::screen::Screen;

/// A relay is probed again this long after its last probe (docs/spec/collect.md#class).
const AGAIN: Duration = Duration::from_secs(7 * 86_400);
/// And this long after one that left the broad filters open, when an early try can settle them (`row`; start value).
const AGAIN_UNSETTLED: Duration = Duration::from_secs(3_600);
/// The ids of `Popular` have a `created_at` at most this far before now: step 3 asked nothing newer
/// (docs/spec/collect.md#class).
const BEFORE_S: u64 = 3_600;
/// The ids of `Popular` (start value): five samples, so that a relay cannot know the ones that it is asked.
const POPULAR: usize = 100;
/// The time that the first read of them that found some holds, and each one before it (start value).
const POPULAR_FIRST: Duration = Duration::from_secs(5);
/// The longest one (start value).
const POPULAR_KEPT: Duration = Duration::from_secs(3_600);

/// The probe gives up after this long with no class (exit 1). A silent relay ends each step at its open timeout (10 s)
/// and silence (30 s), 160 s for four steps. A relay that keeps a step alive with bytes and never ends it, or a NIP-77
/// relay with many slow rounds (each round has its own silence), reaches it.
pub(crate) const DEADLINE: Duration = Duration::from_secs(180);
/// A stopped actor sends its goodbye within 1 s (`actor::GOODBYE_WAIT`); the command does not wait longer.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// The largest `max_event_size` of the file, its default (docs/spec/config.md#event-size): no step fails on an event
/// that a collect of any file admits.
pub(crate) const MAX_EVENT_SIZE: u32 = 512 * 1024;
/// The history pool of the one actor (docs/spec/flow.md#permits): room and credit for the largest NIP-77 message
/// (2 MiB) and the reservation of a step by 500 ids (1.25 MB) at once. The live pool is empty: no live part runs.
const HISTORY_BYTES: u64 = 16 << 20;
/// The reports of the actor wait in a channel of this many messages; the command reads them all.
const QUEUE: usize = 64;
/// The way forward when Tor reaches no relay.
const TOR_LOG: &str = "docker compose logs --tail 20 tor";

// docs/spec/collect.md#class.
/// `bigbrotr.relay.probe/1`: the result of the class probe of one relay.
#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ProbeDoc {
    pub(crate) format: ProbeFormat,
    /// A class was found.
    pub(crate) ok: bool,
    /// The canonical URL (URL rules v1).
    #[serde(rename = "relay")]
    pub(crate) url: String,
    /// The relay number; null for a URL that is no relay of the registry.
    pub(crate) relay_id: Option<u32>,
    /// The network that was tried.
    pub(crate) network: String,
    /// Every check of the census, made once now and not stored: `open`, `read`, `write`, `nip11`, `http`, `dns`, `ssl`,
    /// `net`, `geo`, in this order. `round` is 0. A check that did not run is a `skip`; after a canary that failed a
    /// failure with no answer of the relay is `unknown`.
    pub(crate) checks: Vec<CheckItem>,
    /// Since when each check that the census stored got this NIP-11 document; null when the last one got another one, or
    /// one between them did, or none is stored.
    pub(crate) nip11_since_ms: Option<i64>,
    /// The probe of the own network of this host, beside the checks.
    pub(crate) canary: CanaryDoc,
    /// The requests of steps 1 to 4 that went out, in the order they went out.
    pub(crate) steps: Vec<StepDoc>,
    /// `nip77`, `paged` or `live` (no history served); null when the probe gave none.
    pub(crate) class: Option<Class>,
    /// Why there is no class, as the problem that says it; null with a class.
    pub(crate) no_class: Option<ProblemDoc>,
    /// The class of the relay before this check; null when it had none.
    pub(crate) was: Option<Class>,
    /// The class, the access and the broad-filters flag are written, so the next collect starts with them.
    /// False for an `active` relay while a collect runs that can use it (it probes the relay itself), and for a URL that
    /// is no relay of the registry.
    pub(crate) stored: bool,
    /// When a collect probes the relay again; null when nothing was written, and for a relay that is not `active`, which
    /// no collect reads.
    pub(crate) next_probe_ms: Option<i64>,
    /// Step 1 got `CLOSED auth-required:` or `restricted:`; null with no class.
    pub(crate) auth_required: Option<bool>,
    /// Class `nip77`: the largest NIP-77 frame of the client, in bytes before hex, from the largest frame of step 2;
    /// `null` for the other classes.
    pub(crate) frame_limit_bytes: Option<u32>,
    /// `true`: step 4 served an id after an empty step 3, so the relay answers broad filters with nothing; `false`:
    /// it served none, or step 3 was not empty; `null`: one of the two was lost, or no id was there to ask.
    pub(crate) broad_filters_refused: Option<bool>,
}

/// The relays and the host names that prove the own network of this host.
#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct CanaryDoc {
    /// The network of this host works. False: it does not, or that is not known, and a failure of `checks` with no answer
    /// of the relay says nothing of it.
    pub(crate) ok: bool,
    /// The other relays asked. 0 where the relay itself answered, where each other one is blocked, paused, has no
    /// connection left or is no relay of the registry, and with `relays = []`.
    pub(crate) asked: u32,
    /// Those of them that answered.
    pub(crate) answered: u32,
    /// DNS answered; null when no name was asked for.
    pub(crate) dns: Option<bool>,
    /// Tor reached a relay, this one or another. False: the silence of a relay on Tor says nothing of it. Null for a
    /// relay that is not on Tor, or to which no connection went, and when `tor_asked` is 0.
    pub(crate) tor: Option<bool>,
    /// The other Tor relays asked, as this one was silent; 0: none could be asked, so it is not known whether Tor works.
    /// Null when this one was not silent, and when there was no Tor to ask over.
    pub(crate) tor_asked: Option<u32>,
}

/// One request of the probe that went out, and its answer.
#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct StepDoc {
    pub(crate) step: StepName,
    /// The kinds that the request asked: a relay that refuses every kind is asked the same step again with a list. Null
    /// for `ids`.
    pub(crate) kinds: Option<KindsWord>,
    /// `auth`: after the relay took the AUTH of the identity key.
    pub(crate) access: Access,
    /// Null for `ids`, a spot check of an empty `history`: it passes or fails nothing.
    pub(crate) passed: Option<bool>,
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
    /// `ids`: the ids asked.
    pub(crate) asked: Option<u32>,
    /// `ids`: the ids served, each with a valid event.
    pub(crate) served: Option<u32>,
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
    /// Step 4, `REQ` by ids that the relay should have, after an empty step 3.
    Ids,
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
        let empty = StepDoc {
            step: StepName::Live,
            kinds: None,
            access: Access::Anon,
            passed: None,
            ms: step.ms(),
            end: None,
            rounds: None,
            ids: None,
            largest_frame_bytes: None,
            events: None,
            above: None,
            created_at: None,
            asked: None,
            served: None,
        };
        match *step {
            Step::Live { asks, end, .. } => StepDoc {
                kinds: Some(asks.filter.into()),
                access: asks.access,
                passed: Some(end == End::Eose),
                end: Some(word(end)),
                ..empty
            },
            Step::Nip77 { asks, done, .. } => StepDoc {
                step: StepName::Nip77,
                kinds: Some(asks.filter.into()),
                passed: Some(done.is_some()),
                rounds: done.map(|d| d.rounds),
                ids: done.map(|d| d.ids),
                largest_frame_bytes: done.map(|d| d.largest),
                ..empty
            },
            Step::History {
                asks,
                end,
                events,
                below,
                above,
                created_at,
                ..
            } => StepDoc {
                step: StepName::History,
                kinds: Some(asks.filter.into()),
                access: asks.access,
                passed: Some(below > 0 && above == 0),
                end: Some(word(end)),
                events: Some(events),
                above: Some(above),
                created_at,
                ..empty
            },
            Step::Ids {
                asked, end, served, ..
            } => StepDoc {
                step: StepName::Ids,
                end: Some(word(end)),
                asked: Some(asked),
                served: Some(served),
                ..empty
            },
        }
    }
}

#[cfg_attr(test, derive(serde::Deserialize))]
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
    /// The Tor proxy of this installation does not answer.
    Proxy,
    /// The relay is silent, and so are the `asked` others that show whether Tor works: its silence says nothing of it.
    Tor { asked: usize },
    /// The connection failed, and the fault can be one of this host: the canary does not say that its network works.
    Unproved,
    /// The relay asks for a login, and the clock of this host is wrong, so no `AUTH` goes out.
    Clock,
    /// The probe measured nothing: a dial failed, or the socket closed before an answer was read.
    Nothing,
    /// A refusal paused the host for collect, the census and the CLI until this time.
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
    let config = match crate::config::alone(&global.config) {
        Ok(config) => config,
        Err(errors) => {
            return crate::file_error(global, &errors, "no relay is tested").print(out);
        }
    };
    let tor = match dials(&url, &config) {
        Ok(tor) => tor,
        Err(failure) => return failure.print(out),
    };
    // As collect: a relay that asks for AUTH gets the answer of the identity key.
    let signer = match config.auth.then(|| identity_signer(crate::env)).transpose() {
        Ok(signer) => signer.map(Arc::new),
        Err(why) => {
            return Failure::new(
                Exit::Usage,
                ProblemType::Config,
                "auth = \"on\" needs the identity key".into(),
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
    let result: Result<Result<ProbeDoc, (NoClass, bool)>, Fail> = runtime.block_on(async {
        // One wait for Ctrl-C from the first dial to the end, so none between two parts of the command is lost.
        let mut interrupted = pin!(interrupted());
        let Dialler { guard, resolver } = match Dialler::new(&url, &config, tor, (&ch, &pg)).await?
        {
            Ok(dialler) => dialler,
            Err(no) => return Ok(Err((no, false))),
        };
        let budget = Coordination::connect(&pg).await.map_err(Fail::Store)?;
        let store = Store::connect(&ch, &pg).await.map_err(Fail::Store)?;
        let here = Host {
            own: config.own_hosts.hold(&url),
            collects: config.collects(),
        };
        let now = SystemTime::now();
        let counts = match room(&budget, &url, now, here).await.map_err(Fail::Store)? {
            Ok(counts) => counts,
            Err(no) => return Ok(Err((no, false))),
        };
        let relay = counts.as_ref().and_then(|row| row.of(&url));
        let live = |row: &UrlRow| row.state == RelayState::Active;
        let is_active = relay.is_some() && counts.as_ref().is_some_and(live);
        let named = Named {
            url: url.clone(),
            counts: counts.as_ref().map(|row| Counts {
                relay: row.relay(),
                host: row.host(),
                live: live(row),
            }),
            write_probe: config.census.write_probe,
            seeds: census::first_relays(config::seeds::Seeds::load().as_ref(), &config.relays),
        };
        let engines = guard.clone();
        let on = (&store, (&ch[..], &pg[..]));
        let checked = checks(&config, on, engines, &named, interrupted.as_mut()).await?;
        let Some(checked) = checked else {
            return Ok(Err((NoClass::Interrupted, counts.is_some())));
        };
        let seed = RandomState::new().hash_one(url.as_str());
        let ids = step_ids((&store, &Popular::default()), relay, now, seed)
            .await
            .map_err(Fail::Store)?;
        let policy = config.kinds.policy();
        let kinds = store.record_kinds().await.map_err(Fail::Store)?;
        let roles = budget.role_statuses().await.map_err(Fail::Store)?;
        let asks = Asking {
            policy: Arc::new(policy.clone()),
            lists: LiveLists::of(policy, kinds),
            auth: signer.map(|s| Identity::new(s, watch::channel(offset_of(&roles, now)).1)),
        };
        let before = match budget.relay(&url).await.map_err(Fail::Store)? {
            RelayLookup::Row(row) => Some(row.tick),
            RelayLookup::NoRow | RelayLookup::NoRelay => None,
        };
        let was = before
            .and_then(|t| t.class.map(Class::from))
            .filter(|_| relay.is_some());
        let mut of = Checked {
            relay,
            was,
            ..checked
        };
        if let Some(no) = of.no_probe.take() {
            return Ok(Ok(without_class(&url, of, &no, counts.is_some())));
        }
        let row_of = match admitted(&budget, &url, SystemTime::now(), here)
            .await
            .map_err(Fail::Store)?
        {
            Ok(row_of) => row_of,
            Err(no) => return Ok(Ok(without_class(&url, of, &no, counts.is_some()))),
        };
        let asked = (url.clone(), asks);
        let (probed, sent) = probe(asked, guard, resolver, ids, DEADLINE, interrupted).await;
        let at = SystemTime::now();
        if let Some(row) = row_of {
            sent.count(&budget, (row, &url), at).await;
        }
        let probed = match probed {
            Ok(probed) => probed,
            Err(no @ NoClass::Interrupted) => return Ok(Err((no, row_of.is_some()))),
            Err(no) => return Ok(Ok(without_class(&url, of, &no, counts.is_some()))),
        };
        let written = match relay {
            // A collect that starts right here reads the class of this write or the one before it, and both are
            // measured: its next probe writes its own.
            Some(relay)
                if !(is_active && in_use(&store, global, &url).await.map_err(Fail::Store)?) =>
            {
                let row = row(&probed, at, config.provenance, false);
                store
                    .write_probe(relay, at, &row)
                    .await
                    .map_err(Fail::Store)?;
                next(&row)
            }
            _ => None,
        };
        let mut doc = document(&url, &probed, of, written);
        doc.next_probe_ms = doc.next_probe_ms.filter(|_| is_active);
        Ok(Ok(doc))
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
    Census(bigbrotr_census::Error),
    Read(ReadError),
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
            Fail::Census(e) => Failure::exit(e.problem(), e.exit_code()),
            Fail::Read(e) => Failure::read(e),
        }
    }
}

/// The Tor proxy of `config` when it dials the network of `url`; `Err`: nothing here dials it.
pub(crate) fn dials(url: &RelayUrl, config: &config::Config) -> Result<Option<Proxy>, Failure> {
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
        config: &config::Config,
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
/// holds the collect lock, and the file of `-c` says `"discovered"` or lists the relay. No file there says nothing
/// of the file that the collect read: the relay counts as in use.
async fn in_use(store: &Store, global: &Global, url: &RelayUrl) -> Result<bool, Error> {
    if !store.collect_locked().await? {
        return Ok(false);
    }
    let seeds = config::seeds::Seeds::load();
    let file = config::check(&global.config, crate::date::today(), seeds);
    Ok(file.sound().is_none_or(|(config, _)| match config.relays {
        Relays::Discovered => true,
        Relays::Listed(list) => list.contains(url),
    }))
}

/// The most replicated ids of the last 24 h, for every relay that gave nothing here (docs/spec/collect.md#class, step 4).
#[derive(Default)]
pub(crate) struct Popular(tokio::sync::Mutex<Option<PopularRead>>);

struct PopularRead {
    ids: Vec<samples::Known>,
    until: SystemTime,
    kept: Duration,
}

impl Popular {
    /// At most `SAMPLE` of the ids for one relay, drawn by `seed`. The first read with ids holds for `POPULAR_FIRST` and each
    /// later one for twice as long, up to `POPULAR_KEPT`: a young record has an id from few relays, and from many minutes
    /// later. A relay that is asked none waits `AGAIN_UNSETTLED` for its flag, so an empty read holds for `POPULAR_FIRST` alone.
    async fn sample(
        &self,
        store: &Store,
        now: SystemTime,
        seed: u64,
    ) -> Result<Vec<EventId>, Error> {
        let mut read = self.0.lock().await;
        // A clock that was set back makes it old too.
        let holds = |r: &&PopularRead| r.until > now && r.until <= now + POPULAR_KEPT;
        if read.as_ref().filter(holds).is_none() {
            let found = read.as_ref().filter(|r| !r.ids.is_empty());
            let kept = found.map_or(POPULAR_FIRST, |r| r.kept * 2);
            let kept = kept.min(POPULAR_KEPT);
            let window = samples::probe_window(unix_s(now).saturating_sub(BEFORE_S));
            let held = store.most_held(window, (POPULAR, u64::MAX), seed).await?;
            *read = Some(PopularRead {
                ids: samples::elsewhere(&held, window, seed),
                until: now + kept,
                kept,
            });
        }
        let ids = read.as_ref().map_or(&[][..], |r| &r.ids);
        let sample = samples::random(ids, seed).into_iter();
        Ok(sample.map(|k| k.id).collect())
    }
}

/// The ids that step 4 of a probe of `relay` at `now` asks (docs/spec/collect.md#class): those of `popular`, and before them
/// one that the relay gave here, when it gave any (a `relay` of `None` is not in the registry). Not that one alone: the
/// relay can have deleted it since, and an id that it does not serve would then pass for "it holds nothing". `seed` must be
/// one that the relay cannot guess.
pub(crate) async fn step_ids(
    (store, popular): (&Store, &Popular),
    relay: Option<RelayId>,
    now: SystemTime,
    seed: u64,
) -> Result<Vec<EventId>, Error> {
    let mut ids = popular.sample(store, now, seed).await?;
    if let Some(relay) = relay
        && let Some(id) = store.given_id(relay).await?
    {
        ids.retain(|other| *other != id);
        ids.insert(0, id);
    }
    Ok(ids)
}

/// When the probe after the one of this row is due; `None`: the relay was never probed.
pub(crate) fn next(p: &Probe) -> Option<SystemTime> {
    p.again_at.or_else(|| Some(p.probed_at? + AGAIN))
}

/// The fields of `relay_status` that the probe `p` gives at `at`. One that left the broad filters open is made again
/// early in two cases (docs/spec/collect.md#class). Step 4 had no id to ask: until there is one, by when the ids of a
/// first start are on many relays; with `provenance` off there never is. Or a step was lost at a relay that answered
/// another: once, so not after a probe that was `early` itself. A silent relay keeps the week.
pub(crate) fn row(p: &Probed, at: SystemTime, provenance: bool, early: bool) -> Probe {
    let no_id = matches!(p.steps.last(), Some(Step::History { end: End::Eose, .. }));
    let again = match p.broad_filters() {
        Some(_) => false,
        None if no_id => provenance,
        None => p.answered() && !early,
    };
    Probe {
        class: Some(p.probe.class),
        probed_at: Some(at),
        auth_required: Some(p.probe.auth_required),
        broad_filters_refused: p.broad_filters(),
        again_at: again.then(|| at + AGAIN_UNSETTLED),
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
struct Checked {
    items: Vec<CheckItem>,
    nip11_since_ms: Option<i64>,
    canary: CanaryDoc,
    /// Why the relay is not asked for its class: its `open` failed, or it refused, and no row holds the pause for that.
    no_probe: Option<NoClass>,
    /// The relay when the registry holds it, and its class before.
    relay: Option<RelayId>,
    was: Option<Class>,
}

/// Every check of the census on the relay of `named`, once, then the probe of the canary (`census::by_hand`). Its
/// connections count in the shared budget, as those of the census, and leave the live sockets the same ones. `None`:
/// `interrupted` ended them, and what went out is counted.
async fn checks(
    config: &config::Config,
    (store, (ch, pg)): (&Store, (&str, &str)),
    guard: Guard,
    named: &Named,
    interrupted: impl Future<Output = ()>,
) -> Result<Option<Checked>, Fail> {
    let clock: Arc<dyn Clock> = Arc::new(TokioClock::default());
    let table = Table::new(Arc::clone(&clock), &NetMetrics::default());
    let budget = Coordination::connect(pg).await.map_err(Fail::Store)?;
    let resolver = Resolver::new().map_err(Fail::Host)?;
    let net = Net::new(guard, resolver, table, clock, budget, Duration::ZERO)
        .with_own_hosts(config.own_hosts.clone())
        .beside_live(config.collects())
        .by_hand(named.counts);
    let of = Installation::read(store).await.map_err(Fail::Store)?;
    let mut checks = Checks::new(&net, of, None).with_places(census::places(config));
    let mut canary = Canary::new(&config.census.canary, &named.seeds, Box::new(Resolver::new))
        .off(!config.names_relays());
    let found = tokio::select! {
        found = Box::pin(checks.by_hand(store, &mut canary, named, &Wall)) => Some(found),
        () = interrupted => None,
    };
    net.write_asks().await;
    let Some(found) = found.transpose().map_err(Fail::Census)? else {
        return Ok(None);
    };
    let stored = (&found.docs[..], &found.certs[..], &found.infos[..]);
    let items = checks_by_hand(&found.rows, stored).map_err(Fail::Read)?;
    // Only a relay of the registry has versions, the last one that it gave first.
    let versions = async || {
        let core = crate::read::open(ch, pg, config).await?;
        match core.nip11(&named.url, 2, None, Budget::OPERATOR).await {
            Ok(versions) => Ok(versions.items),
            Err(ReadError::NoRelay { .. } | ReadError::RelayWaits { .. }) => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    };
    let gave = found.rows.iter().find_map(|r| r.doc).map(hex::encode);
    let nip11_since_ms = match &gave {
        Some(gave) => unbroken_since(gave, &versions().await.map_err(Fail::Read)?),
        None => None,
    };
    let number = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let canary = found.canary.as_ref();
    let (asked, answered) = canary.map_or((0, 0), CanaryProbe::relays);
    let (tor, tor_asked) = match found.tor {
        None => (None, None),
        Some(OnTor::NoProxy) => (Some(false), None),
        Some(OnTor::Silent { asked: 0 }) => (None, Some(0)),
        Some(OnTor::Silent { asked }) => (Some(false), Some(asked)),
        Some(OnTor::Reached { asked }) => (Some(true), Some(asked).filter(|n| *n > 0)),
    };
    Ok(Some(Checked {
        items,
        nip11_since_ms,
        canary: CanaryDoc {
            ok: canary.is_none_or(CanaryProbe::passed),
            asked: number(asked),
            answered: number(answered),
            dns: canary.and_then(CanaryProbe::dns),
            tor,
            tor_asked: tor_asked.map(number),
        },
        no_probe: no_probe(&found),
        relay: None,
        was: None,
    }))
}

/// Since when each stored check got the document `gave`, by the last two of the `versions` that the relay gave. A relay
/// that went to another document and back gave the other one after the first fetch of this one.
fn unbroken_since(gave: &str, versions: &[Nip11Version]) -> Option<i64> {
    let last = versions.first().filter(|v| v.sha256 == gave)?;
    let between = |other: &Nip11Version| other.last_fetched_ms > last.first_fetched_ms;
    (!versions.get(1).is_some_and(between)).then_some(last.first_fetched_ms)
}

/// Why the relay of the checks `found` is not asked for its class: its `open` failed, or it refused, and only these
/// checks know the pause of its host. An `open` that a pause or the budget held back is no answer: what reads the budget
/// before the probe says why.
fn no_probe(found: &ByHand) -> Option<NoClass> {
    let refused = |(refusal, retry_after_s)| NoClass::Refused {
        refusal,
        retry_after_s,
    };
    let open = found.rows.iter().find(|r| r.kind == CheckKind::Open)?;
    if matches!(open.status, CheckStatus::Ok | CheckStatus::Skip) {
        return found.refused.map(refused);
    }
    let status = open.http_status;
    let refusal = status.and_then(|s| Refusal::from_upgrade(s, open.retry_after.is_some()));
    Some(
        if open.reason_text == DialError::ProxyUnreachable.to_string() {
            NoClass::Proxy
        } else if let Some(refusal) = refusal {
            refused(found.refused.unwrap_or((refusal, None)))
        } else {
            match found.tor {
                Some(OnTor::Silent { asked }) => NoClass::Tor { asked },
                _ if open.status == CheckStatus::Unknown => NoClass::Unproved,
                _ => NoClass::Nothing,
            }
        },
    )
}

/// Ends at Ctrl-C. A handler that does not start leaves the probe to its deadline.
pub(crate) async fn interrupted() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// The document of a relay that got its checks and gave no class: `no`, after dials that are `counted` or not.
fn without_class(url: &RelayUrl, of: Checked, no: &NoClass, counted: bool) -> ProbeDoc {
    ProbeDoc {
        no_class: Some(*failure(url, no, counted).problem),
        format: ProbeFormat::V1,
        ok: false,
        url: url.to_string(),
        relay_id: of.relay.map(|r| r.0),
        network: url.network().as_str().to_owned(),
        checks: of.items,
        nip11_since_ms: of.nip11_since_ms,
        canary: of.canary,
        steps: Vec::new(),
        class: None,
        was: of.was,
        stored: false,
        next_probe_ms: None,
        auth_required: None,
        frame_limit_bytes: None,
        broad_filters_refused: None,
    }
}

/// The document of the probe `p` of `url` after its checks. `next`: the time of the next probe, when its class was written.
fn document(url: &RelayUrl, p: &Probed, of: Checked, next: Option<SystemTime>) -> ProbeDoc {
    ProbeDoc {
        ok: true,
        steps: p.steps.iter().map(StepDoc::of).collect(),
        class: Some(p.probe.class),
        no_class: None,
        stored: next.is_some(),
        next_probe_ms: next.map(unix_ms),
        auth_required: Some(p.probe.auth_required),
        frame_limit_bytes: (p.probe.class == Class::Nip77).then_some(p.probe.frame_limit),
        broad_filters_refused: p.broad_filters(),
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
/// which collect, the census and the CLI share; then the count of that dial. The row is that of the relay, or of the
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
    pub(crate) policy: Arc<KindPolicy>,
    /// The kinds that live lists.
    pub(crate) lists: Option<LiveLists>,
    pub(crate) auth: Option<Identity>,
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
            ids: Arc::new(LocalIds::default()),
            limits,
            // Room for the largest set of a window (`neg::SET_MAX`): this is the one reconciliation of the process.
            lists: ListRoom::of_rest(1 << 30),
            policy: asks.policy,
            live_lists: asks.lists.map(|l| watch::channel(Arc::new(l)).1),
            fingerprints: Arc::new(|_| None),
            verify: bigbrotr_net::verify::Verify::per_core(),
            bandwidth: None,
            samples: false,
            evidence: false,
            asks: Default::default(),
            auth: asks.auth,
        };
        let pool = Pool::new(0, HISTORY_BYTES, MESSAGE_POOL);
        pool.credit().set(HISTORY_BYTES);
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

/// The probe of `url` by the history part of an actor of its own, with `ids` for step 4, after `guarded`. Ends with a
/// class, or without one at a refusal, at a probe that measured nothing, after `deadline`, or when `interrupted`
/// ends. The actor stops before it returns. Also returns what went out to the relay, as the budget counts it.
pub(crate) async fn probe<R: Resolve + Send + Sync + 'static>(
    (url, asks): (RelayUrl, Asking),
    guard: Guard,
    resolver: R,
    ids: Vec<EventId>,
    deadline: Duration,
    interrupted: impl Future<Output = ()>,
) -> (Result<Probed, NoClass>, Sent) {
    let limits = Limits::start(MAX_EVENT_SIZE);
    let mut alone = Alone::start((url, Stored::default()), asks, (guard, resolver), limits);
    // The handle lives until the stop below: a dropped handle stops the history part, and the probe with it.
    let mut result = alone.handle.probe(ids);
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

/// Session ids that no row ever holds: `Shared` takes a source of ids, and the history part of a probe takes none.
#[derive(Default)]
struct LocalIds(AtomicU64);

impl Ids for LocalIds {
    fn next(&self) -> Pin<Box<dyn Future<Output = SessionId> + Send + '_>> {
        let id = self.0.fetch_add(1, Ordering::Relaxed) + 1;
        Box::pin(async move { SessionId(id) })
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
                "a refused answer paused every new connection of collect, the census and the CLI to this host; \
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
                    "collect, the census and the CLI share them{live}, and one comes back every {minutes} min; the \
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

/// The text of the document (docs/spec/cli.md#output): on a terminal the relay, a line for each check and each step, and
/// the class; in a pipe the result in one record, then a record for each check and each step, and `class` with the reason
/// where there is no class; with `-q` the class only.
pub(crate) fn text(doc: &ProbeDoc, style: &Style) -> String {
    let class = doc.class.map_or("-".to_owned(), |c| word(&c));
    if style.quiet {
        return format!("{class}\n");
    }
    let broad = match doc.broad_filters_refused {
        Some(true) => Some("refused"),
        Some(false) => Some("served"),
        None => None,
    };
    let url = inert_line(&doc.url);
    let was = doc.was.map(|c| word(&c));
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
                dash(broad.map(str::to_owned)),
                dash(was),
                if doc.stored { "written" } else { "not written" }.to_owned(),
            ]
            .join("\t"),
        );
        for (label, facts) in checked_lines(doc, style) {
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
    for (label, facts) in checked_lines(doc, style) {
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
    let class = match was {
        Some(was) => format!("{class} (was {was})"),
        None => class,
    };
    let access = if doc.auth_required == Some(true) {
        "auth required"
    } else {
        "access anon"
    };
    let mut result = vec![
        class,
        access.to_owned(),
        format!("broad filters {}", broad.unwrap_or("not checked")),
    ];
    result.extend(
        doc.next_probe_ms
            .map(|at| format!("next probe {}", day(at))),
    );
    s.row("  class", &[result]);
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

/// The line of each check, then `host`, that of the canary: whether the network of this host works.
fn checked_lines(doc: &ProbeDoc, style: &Style) -> Vec<(String, Vec<String>)> {
    let mut lines: Vec<(String, Vec<String>)> = Vec::new();
    for c in &doc.checks {
        let mut facts = checked::facts(style, c);
        if c.kind == CheckType::Nip11 {
            let since = |ms| format!("the same in each check since {}", day(ms));
            facts.extend(doc.nip11_since_ms.map(since));
        }
        lines.push((checked::name(c.kind), facts));
    }
    let canary = &doc.canary;
    let dns = match canary.dns {
        Some(true) => "and DNS answered",
        Some(false) => "answered, and DNS did not",
        None => "answered",
    };
    let (mark, said) = match (canary.ok, canary.asked) {
        (true, 0) => (
            Mark::Done,
            "this relay answered, so the network of this host works".to_owned(),
        ),
        (false, 0) => (
            Mark::Attention,
            "no well-known relay was asked: a failure can be one of this host".to_owned(),
        ),
        (ok, asked) => {
            let mark = if ok { Mark::Done } else { Mark::Refused };
            let relays = counted(style, asked.into(), "well-known relay", "well-known relays");
            (
                mark,
                format!("{} of {relays} {dns}", count(style, canary.answered.into())),
            )
        }
    };
    let mut host = vec![format!("{} {said}", mark.show(style))];
    host.extend(match (canary.tor, canary.tor_asked) {
        (None, None) => None,
        (Some(true), _) => Some("Tor reached a relay".to_owned()),
        (_, None) => Some("no Tor to ask over".to_owned()),
        (_, Some(0)) => {
            Some("no other Tor relay was asked: not known whether Tor works".to_owned())
        }
        (_, Some(others)) => {
            let others = counted(style, others.into(), "other Tor relay", "other Tor relays");
            Some(format!("Tor reached none of {others}"))
        }
    });
    lines.push(("host".to_owned(), host));
    lines
}

/// The label of a step, and its request with its answer.
fn step_facts(step: &StepDoc, style: &Style) -> (&'static str, Vec<String>) {
    let took = if step.ms < 1_000 {
        format!("{} ms", step.ms)
    } else {
        span(step.ms)
    };
    let kinds = match step.kinds {
        None | Some(KindsWord::All) => "",
        Some(KindsWord::Kept) => ", the kept kinds",
        Some(KindsWord::Known) => ", the known kinds",
        Some(KindsWord::Public) => ", the public kinds",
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
                None => format!("{ended}, no event in {took}"),
            };
            (
                "history",
                format!("REQ until now\u{2212}1h limit 1{kinds}{access}"),
                answer,
            )
        }
        StepName::Ids => (
            "by id",
            format!(
                "REQ {}",
                counted(style, step.asked.unwrap_or(0).into(), "id", "ids")
            ),
            format!(
                "{ended}, {} served in {took}",
                count(style, step.served.unwrap_or(0).into())
            ),
        ),
    };
    let mark = match (step.passed, step.served) {
        (Some(true), _) => Some(Mark::Done),
        (Some(false), _) => Some(Mark::Refused),
        // The relay has the event, and its empty answer to a broad filter did not say so.
        (None, Some(1..)) => Some(Mark::Attention),
        (None, _) => None,
    };
    let mark = mark.map_or(String::new(), |m| format!("{} ", m.show(style)));
    let mut facts = vec![format!("{mark}{asked} {} {answer}", Mark::To.show(style))];
    facts.extend(
        step.largest_frame_bytes
            .map(|b| format!("largest frame {} B", count(style, b))),
    );
    (label, facts)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeSet;
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Arc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use bigbrotr_core::pace::{Conns, HOST_CONNS, RELAY_CONNS};
    use bigbrotr_core::refusal::{RateWord, Refusal};
    use bigbrotr_core::sign::Signer;
    use bigbrotr_core::url::canonical;
    use bigbrotr_core::{Access, Class, Event, EventId, Kind, KindPolicy, Level, RelayId, unix_ms};
    use bigbrotr_net::actor::status::ReqFilter;
    use bigbrotr_net::auth::Identity;
    use bigbrotr_net::dial::{Dns, Guard, Resolve};
    use bigbrotr_net::probe::{End, Form, Probe, Probed, Reconciliation, Step};
    use bigbrotr_replay::fixtures::{self, synthetic_at};
    use bigbrotr_replay::{
        Class as ReplayClass, Config, Hostile, Over, Rate, Refusal as Mode, Server,
    };
    use bigbrotr_store::coordination::Coordination;
    use bigbrotr_store::testkit::TempDb;
    use serde_json::{Value, json};
    use tokio::sync::watch;
    use tokio::time::Instant;

    use super::{
        Asking, CanaryDoc, Checked, DEADLINE, Host, NoClass, POPULAR, Popular, ProbeDoc, Sent,
        admitted, document, guarded, probe, step_ids, without_class,
    };
    use crate::cli::Style;
    use crate::collect::history::tests::sightings_by_writer;
    use crate::date::unix_s;
    use crate::render::screens::{PIPE, Reference};
    use bigbrotr_core::doc::{CheckItem, Nip11Version};

    /// A step that asks every kind, before any `AUTH`.
    const OPEN: Form = Form {
        filter: ReqFilter::All,
        access: Access::Anon,
    };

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

    /// The defaults of a file with no list of kinds of the record.
    fn asking() -> Asking {
        Asking {
            policy: Arc::new(KindPolicy::all(Level::Full)),
            lists: None,
            auth: None,
        }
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
        let never = std::future::pending();
        let (got, sent) = probe((url.clone(), asking()), guard, at, ids, deadline, never).await;
        let doc = got.map(|probed| document(&url, &probed, checked_as(None, None), None));
        (doc, sent.dials)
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
        let failure = super::failure(&url, no, true);
        (failure.problem.kind, crate::exit_code(failure.class))
    }

    /// The text of `doc` in a pipe.
    fn piped(doc: &ProbeDoc) -> String {
        super::text(
            doc,
            &crate::cli::Style {
                tty: false,
                color: false,
                quiet: false,
                detail: false,
                cite: false,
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
            assert_eq!(got.class, Some(want));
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
        assert_eq!(got.class, Some(Class::Paged));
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
                assert_eq!(got.unwrap().class, Some(Class::Nip77));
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
        assert_eq!(full.class, Some(Class::Nip77));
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
        assert_eq!(got.class, Some(Class::Nip77));
        // An empty set gives small frames: the limit is the smallest the negentropy reference takes.
        assert_eq!(got.frame_limit_bytes, Some(4_096));
        assert_eq!(
            (got.auth_required, got.broad_filters_refused),
            (Some(false), Some(false))
        );

        let paged = relay(old(5), None, ReplayClass::Paged, Rate::off()).await;
        let got = run(&paged, Vec::new()).await.unwrap();
        assert_eq!(
            (got.class, got.frame_limit_bytes),
            (Some(Class::Paged), None)
        );

        let live = relay(Vec::new(), None, ReplayClass::Paged, Rate::off()).await;
        let got = run(&live, Vec::new()).await.unwrap();
        assert_eq!(
            (got.class, got.frame_limit_bytes),
            (Some(Class::Live), None)
        );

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
            (Some(Class::Live), Some(true))
        );
    }

    // Property: a relay that gave this installation only replaceable and addressable events, and that answers every broad
    // filter with an empty EOSE and serves by id, is flagged `broad filters refused`: step 4 asks an event that it
    // gave, whatever its kind, before the ids of other relays, which it does not hold. Not flagged, it would get live
    // sessions and walks that claim what it never sent. Source of truth: the replay mode `EmptyAnswer`, the ids of its
    // corpus and docs/spec/collect.md#class, step 4 ("an id that the relay gave here").
    #[tokio::test]
    async fn broad_filters_refused_with_versions_only() {
        let db = TempDb::new().await;
        let (other, key) = (old(3), &fixtures::keys()[0]);
        let start = other[0].created_at;
        let versions: Vec<Event> = (start..)
            .zip([0, 3, 10_002, 30_023])
            .map(|(at, k)| fixtures::signed(key, at, Kind(k), Vec::new(), String::new()))
            .collect();
        let mut relays = Vec::new();
        for url in ["wss://own.example.org", "wss://other.example.org"] {
            let url = canonical(url).unwrap();
            relays.push(db.store().relay_id(&url, "operator").await.unwrap());
        }
        let of_own = versions.iter().map(|e| (e, relays[0]));
        let of_other = other.iter().map(|e| (e, relays[1]));
        let copies: Vec<(&Event, RelayId)> = of_own.chain(of_other).collect();
        sightings_by_writer(&db, &copies).await;
        let store = db.store_as("collect").await;
        let popular = Popular::default();
        let asked = step_ids((&store, &popular), Some(relays[0]), SystemTime::now(), 7);
        let ids = asked.await.unwrap();
        let newest = versions[3].id;

        let hostile = Some(Hostile::EmptyAnswer);
        let net = relay(versions, hostile, ReplayClass::Paged, Rate::off()).await;
        let got = run(&net, ids.clone()).await.unwrap();
        assert_eq!(
            (got.class, got.broad_filters_refused),
            (Some(Class::Live), Some(true))
        );
        assert_eq!(ids[0], newest);
    }

    // Property: the relays that gave nothing here are asked 20 of the 100 most replicated ids of the last day, others for each
    // relay, from one read. A read holds for 5 s, the next for 10, then 20, up to an hour, so a record that fills is not asked
    // for its first ids alone; one from a later time than now, by a clock that was set back, is made again. Boundary: the
    // empty record of a first start, whose reads hold for 5 s however many they are, and the second at which a read is over.
    // Source of truth: docs/spec/collect.md#class (step 4), and the copies written here.
    #[tokio::test]
    async fn new_relays_share_one_read() {
        let db = TempDb::new().await;
        let mut of = Vec::new();
        for url in ["wss://a.example.org", "wss://b.example.org"] {
            let url = canonical(url).unwrap();
            of.push(db.store().relay_id(&url, "operator").await.unwrap());
        }
        let store = db.store_as("collect").await;
        let popular = Popular::default();
        let start = SystemTime::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let ask = async |s: u64, seed: u64| {
            step_ids((&store, &popular), None, at(s), seed)
                .await
                .unwrap()
        };
        for s in [0, 5, 10] {
            assert_eq!(ask(s, 1).await, []);
        }

        // 100 ids of two relays, and 50 of one
        let first = unix_s(start) - 7_200;
        let note = |n: u64| {
            let key = &fixtures::keys()[0];
            fixtures::signed(key, first + n, Kind(1), Vec::new(), n.to_string())
        };
        let events: Vec<Event> = (0..150).map(note).collect();
        let twice = events[..POPULAR].iter().map(|e| (e, of[1]));
        let copies: Vec<(&Event, RelayId)> =
            events.iter().map(|e| (e, of[0])).chain(twice).collect();
        sightings_by_writer(&db, &copies).await;
        assert_eq!(ask(14, 1).await, [], "an empty read holds");
        let most: BTreeSet<EventId> = events[..POPULAR].iter().map(|e| e.id).collect();
        let mut samples = BTreeSet::new();
        for seed in 1..=5 {
            let ids: BTreeSet<EventId> = ask(15, seed).await.into_iter().collect();
            assert!(ids.len() == 20 && ids.is_subset(&most), "{ids:?}");
            samples.insert(ids);
        }
        assert_eq!(samples.len(), 5, "each relay is asked others");

        let reads = async |n: usize| {
            let sql = "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
                       AND query LIKE '%groupArraySorted(100)%' AND query NOT LIKE '%query_log%'";
            db.query_log::<String>(sql, n).await.len()
        };
        assert_eq!(reads(4).await, 4);
        // The first read with ids holds for 5 s, the next for 10; then an hour is the most.
        let mut n = 4;
        for (s, is_read) in [
            (19, false),
            (20, true),
            (29, false),
            (30, true),
            (50, true),
            (90, true),
            (170, true),
            (330, true),
            (650, true),
            (1_290, true),
            (2_570, true),
            (2_570 + 2_559, false),
            (2_570 + 2_560, true),
            (5_130 + 3_599, false),
            (5_130 + 3_600, true),
            (0, true),
        ] {
            ask(s, 1).await;
            n += usize::from(is_read);
            assert_eq!(reads(n).await, n, "at {s} s");
        }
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

    // Property: a relay is probed again a week after its probe, and an hour after one that left the broad filters open
    // where an early try can settle them: each hour while the installation has no id to ask, and once after an answer that
    // was lost, however often it is lost again. A relay that answers nothing keeps the week. Source of truth:
    // docs/spec/collect.md#class; the steps by hand.
    #[test]
    fn only_an_open_probe_is_made_again_early() {
        const HOUR: u64 = 3_600;
        const WEEK: u64 = 7 * 24 * HOUR;
        let at = UNIX_EPOCH + Duration::from_secs(1_796_854_447);
        let live = |end| Step::Live {
            asks: OPEN,
            end,
            ms: 1,
        };
        let history = |end, events| Step::History {
            asks: OPEN,
            end,
            events,
            below: events,
            above: 0,
            created_at: None,
            ms: 1,
        };
        let ids = |end, served| Step::Ids {
            asked: 20,
            end,
            served,
            ms: 1,
        };
        let closed = End::Closed {
            access: false,
            blocked: false,
        };
        let (eose, lost) = (End::Eose, End::Lost);
        // The hours until the next probe: after a first one, after one that was early itself, and with `provenance` off.
        for (steps, first, early, no_provenance) in [
            (vec![live(eose), history(eose, 1)], WEEK, WEEK, WEEK),
            (vec![live(eose), history(closed, 0)], WEEK, WEEK, WEEK),
            (
                vec![live(eose), history(eose, 0), ids(eose, 0)],
                WEEK,
                WEEK,
                WEEK,
            ),
            (vec![live(eose), history(eose, 0)], HOUR, HOUR, WEEK),
            (vec![live(eose), history(lost, 0)], HOUR, WEEK, HOUR),
            (
                vec![live(lost), history(eose, 0), ids(lost, 0)],
                HOUR,
                WEEK,
                HOUR,
            ),
            (
                vec![live(eose), history(eose, 0), ids(closed, 0)],
                HOUR,
                WEEK,
                HOUR,
            ),
            (vec![live(lost), history(lost, 0)], WEEK, WEEK, WEEK),
        ] {
            let probed = Probed { steps, ..served() };
            for (provenance, was_early, want) in [
                (true, false, first),
                (true, true, early),
                (false, false, no_provenance),
            ] {
                let row = super::row(&probed, at, provenance, was_early);
                let next = super::next(&row).unwrap().duration_since(at).unwrap();
                assert_eq!(
                    next.as_secs(),
                    want,
                    "{was_early} {provenance}: {:?}",
                    probed.steps
                );
            }
        }
    }

    /// The probe of a relay that serves everything.
    fn served() -> Probed {
        Probed {
            probe: Probe {
                filter: ReqFilter::All,
                class: Class::Nip77,
                auth_required: false,
                frame_limit: 125_184,
                broad_filters_refused: false,
            },
            steps: vec![
                Step::Live {
                    asks: OPEN,
                    end: End::Eose,
                    ms: 212,
                },
                Step::Nip77 {
                    asks: OPEN,
                    done: Some(Reconciliation {
                        rounds: 3,
                        ids: 3_912,
                        largest: 125_184,
                    }),
                    ms: 1_400,
                },
                Step::History {
                    asks: OPEN,
                    end: End::Eose,
                    events: 1,
                    below: 1,
                    above: 0,
                    created_at: Some(1_796_850_847),
                    ms: 90,
                },
            ],
        }
    }

    /// The probe of a relay that passes no step.
    fn flagged() -> Probed {
        Probed {
            probe: Probe {
                filter: ReqFilter::All,
                class: Class::Live,
                auth_required: true,
                frame_limit: 4_096,
                broad_filters_refused: true,
            },
            steps: vec![
                Step::Live {
                    asks: OPEN,
                    end: End::Closed {
                        access: true,
                        blocked: false,
                    },
                    ms: 9_999,
                },
                Step::Nip77 {
                    asks: OPEN,
                    done: None,
                    ms: 30_000,
                },
                Step::History {
                    asks: OPEN,
                    end: End::Eose,
                    events: 0,
                    below: 0,
                    above: 0,
                    created_at: None,
                    ms: 40,
                },
                Step::Ids {
                    asked: 20,
                    end: End::Eose,
                    served: 7,
                    ms: 41,
                },
            ],
        }
    }

    /// The checks of a relay that answers all, as the page of its checks has them.
    const ANSWERS: &str = r#"[
        {"type":"open","status":"ok","ms":187,"family":"v4","ip":"203.0.113.45",
         "phases_ms":{"dns":18,"tcp":61,"tls":72,"upgrade":54}},
        {"type":"read","status":"ok","ms":243,"events":1},
        {"type":"write","status":"skip","reason":"disabled","reason_text":"write_probe = false"},
        {"type":"nip11","status":"ok","ms":211,"software":"git+https://github.com/hoytech/strfry.git",
         "version":"1.0.4","declared_nips":[1,2,4,9,11,22,28,40,70,77],
         "limitation":{"max_limit":500,"max_message_length":131072,"auth_required":false},
         "conformance_errors":[]},
        {"type":"http","status":"ok","http_status":101,"server":"nginx/1.26.2"},
        {"type":"dns","status":"ok","ms":18,"a":["203.0.113.45"],"aaaa":[]},
        {"type":"ssl","status":"ok","verify":"ok","issuer":"Let's Encrypt","not_after_ms":1801094400000},
        {"type":"net","status":"ok","ip":"203.0.113.45","asn":64500,"as_org":"Example Hosting","prefix":"203.0.113.0/24"},
        {"type":"geo","status":"skip","reason":"no-database"}
    ]"#;
    /// Those of a relay that is down.
    const DOWN: &str = r#"[
        {"type":"open","status":"fail","reason":"timeout","reason_text":"no TCP connect in 10 s","ms":10000},
        {"type":"read","status":"skip","reason":"dependency"},
        {"type":"write","status":"skip","reason":"disabled","reason_text":"write_probe = false"},
        {"type":"nip11","status":"fail","reason":"timeout","ms":10000},
        {"type":"http","status":"skip","reason":"dependency"},
        {"type":"dns","status":"ok","ms":18,"a":["203.0.113.45"],"aaaa":[]},
        {"type":"ssl","status":"fail","reason":"timeout","ms":10000},
        {"type":"net","status":"skip","reason":"no-database"},
        {"type":"geo","status":"skip","reason":"no-database"}
    ]"#;

    /// Those of a relay on Tor while Tor reaches no relay: what is not known, and what such a relay has not.
    const SILENT_TOR: &str = r#"[
        {"type":"open","status":"unknown","reason":"monitor","reason_text":"timeout","ms":30000},
        {"type":"read","status":"skip","reason":"dependency"},
        {"type":"write","status":"skip","reason":"disabled","reason_text":"write_probe = false"},
        {"type":"nip11","status":"unknown","reason":"monitor","ms":30000},
        {"type":"http","status":"skip","reason":"dependency"},
        {"type":"dns","status":"skip","reason":"not-applicable"},
        {"type":"ssl","status":"skip","reason":"not-applicable"},
        {"type":"net","status":"skip","reason":"not-applicable"},
        {"type":"geo","status":"skip","reason":"not-applicable"}
    ]"#;

    /// Those of a relay behind a CDN that asks for a login: each of them has something to say against it.
    const HARD: &str = r#"[
        {"type":"open","status":"ok","ms":187,"family":"v6","ip":"2001:db8::45","cdn":"cloudflare",
         "phases_ms":{"dns":18,"tcp":61,"tls":72,"upgrade":54}},
        {"type":"read","status":"fail","reason":"auth-required","reason_text":"auth-required: log in","ms":243,"events":0},
        {"type":"write","status":"fail","reason":"auth-required","reason_text":"auth-required: log in","ms":90},
        {"type":"nip11","status":"ok","ms":211,"software":"strfry","version":"1.0.4","declared_nips":null,
         "retention":[{"kinds":[0,[30000,39999]],"time":null},{"time":7776000,"count":1000}],
         "conformance_errors":["cors","long:supported_nips"]},
        {"type":"http","status":"ok","http_status":426,"server":"cloudflare"},
        {"type":"dns","status":"ok","ms":18,"a":["203.0.113.45"],"aaaa":["2001:db8::45"]},
        {"type":"ssl","status":"fail","reason":"tls","verify":"expired","issuer":"Let's Encrypt","not_after_ms":1796000000000},
        {"type":"net","status":"ok","ip":"2001:db8::45","asn":13335,"as_org":"Cloudflare","prefix":"2001:db8::/32","edge":true},
        {"type":"geo","status":"ok","country":"DE"}
    ]"#;

    /// The checks of `text`, each with the fields that it leaves out as null.
    fn items(text: &str) -> Vec<CheckItem> {
        // 2026-12-09 22:14:07 UTC.
        const AT: i64 = 1_796_854_447_000;
        let mut items: Vec<Value> = serde_json::from_str(text).unwrap();
        for i in &mut items {
            let i = i.as_object_mut().unwrap();
            i.insert("round".to_owned(), json!(0));
            i.insert("at_ms".to_owned(), json!(AT));
        }
        serde_json::from_value(items.into()).unwrap()
    }

    /// The canary of a relay that failed, with `asked` other relays, all of which answered.
    fn canary(asked: u32) -> CanaryDoc {
        CanaryDoc {
            ok: asked > 0,
            asked,
            answered: asked,
            dns: (asked > 0).then_some(true),
            tor: None,
            tor_asked: None,
        }
    }

    /// What the command knew before the probe: the checks of a relay that answers.
    fn checked_as(relay: Option<RelayId>, was: Option<Class>) -> Checked {
        Checked {
            items: items(ANSWERS),
            // 2026-11-02.
            nip11_since_ms: relay.map(|_| 1_793_577_600_000),
            canary: CanaryDoc {
                ok: true,
                ..canary(0)
            },
            no_probe: None,
            relay,
            was,
        }
    }

    /// The documents of `relay check`: a relay that is down, one that serves everything, one that passes no step while
    /// a collect uses it, one that sends invalid events, or newer ones than asked, with the largest numbers there are,
    /// one on Tor while Tor reaches no relay, and the same one where no other relay may be asked.
    fn checks() -> [ProbeDoc; 7] {
        // 2026-12-09 22:14:07 UTC.
        let at = UNIX_EPOCH + Duration::from_secs(1_796_854_447);
        let (url, known) = (canonical("wss://nos.lol").unwrap(), Some(RelayId(17)));
        let history = |above, created_at| Probed {
            steps: vec![Step::History {
                asks: OPEN,
                end: End::Eose,
                events: u32::MAX,
                below: 0,
                above,
                created_at,
                ms: 180_000,
            }],
            ..flagged()
        };
        let (newer, invalid) = (history(u32::MAX, Some(u64::MAX)), history(0, None));
        let last = Some(Class::Nip77);
        let refused = Checked {
            items: items(DOWN),
            nip11_since_ms: None,
            no_probe: None,
            canary: canary(3),
            relay: known,
            was: last,
        };
        let down = without_class(&url, refused, &NoClass::Nothing, true);
        let onion =
            canonical("ws://2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion")
                .unwrap();
        let silent = |canary, asked| {
            let of = Checked {
                items: items(SILENT_TOR),
                nip11_since_ms: None,
                canary,
                ..checked_as(known, last)
            };
            without_class(&onion, of, &NoClass::Tor { asked }, true)
        };
        let on_tor = CanaryDoc {
            tor: Some(false),
            tor_asked: Some(3),
            ..canary(3)
        };
        let alone = CanaryDoc {
            tor_asked: Some(0),
            ..canary(0)
        };
        let far = canonical(&format!("wss://nos.lol/{}", "a".repeat(180))).unwrap();
        [
            document(
                &url,
                &served(),
                checked_as(known, last),
                Some(at + super::AGAIN),
            ),
            document(
                &url,
                &flagged(),
                Checked {
                    items: items(HARD),
                    ..checked_as(known, None)
                },
                None,
            ),
            document(
                &far,
                &newer,
                checked_as(Some(RelayId(u32::MAX)), None),
                None,
            ),
            document(&url, &invalid, checked_as(None, None), None),
            down,
            silent(on_tor, 3),
            silent(alone, 0),
        ]
    }

    /// The reference screens of `relay check`.
    pub(crate) fn references() -> Vec<Reference> {
        let names = [
            "relay/check",
            "relay/check-failed",
            "relay/check-largest",
            "relay/check-invalid",
            "relay/check-down",
            "relay/check-tor",
            "relay/check-alone",
        ];
        let screens = names.into_iter().zip(checks());
        screens
            .map(|(name, doc)| {
                Reference::new(
                    name,
                    format!("bigbrotr relay check {}", doc.url),
                    &doc,
                    super::text,
                )
            })
            .collect()
    }

    // Property: in a pipe the result is one record of words and bare numbers, `-` for not measured, then one record for
    // each step; with `-q` the class only. Source of truth: the "Pipe" and `-q` rows of docs/spec/cli.md#output.
    #[test]
    fn text_in_a_pipe_and_quiet() {
        let [doc, _, _, invalid, down, ..] = checks();
        assert_eq!(
            super::text(&doc, &PIPE),
            "wss://nos.lol\t17\tclearnet\tnip77\tanon\t125184\tserved\tnip77\twritten\n\
             open\tok 187 ms\t203.0.113.45 v4\tdns 18\ttcp 61\ttls 72\tupgrade 54\n\
             read\tok 243 ms\t1 event\n\
             write\tnot run: write_probe = false\n\
             nip11\tok 211 ms\tstrfry 1.0.4\tdeclares NIPs 1 2 4 9 11 22 28 40 70 77\tat most 500 events an answer\tmessages up to 131072 B\tretention not stated\tthe same in each check since 2026-11-02\n\
             http\tok http 101\tserver nginx/1.26.2\n\
             dns\tok 18 ms\tA 203.0.113.45\tno AAAA\n\
             ssl\tok verify ok\tLet's Encrypt\texpires 2027-01-28\n\
             net\tok AS64500\tExample Hosting\t203.0.113.0/24\n\
             geo\tnot run: no address database is set\n\
             host\tok this relay answered, so the network of this host works\n\
             live\tok REQ {\"limit\":0} -> EOSE in 212 ms\n\
             nip-77\tok NEG-OPEN last 1 h, empty set -> 3 rounds, 3912 ids in 1.4 s\tlargest frame 125184 B\n\
             history\tok REQ until now\u{2212}1h limit 1 -> 1 event (2026-12-09 21:14:07)\n"
        );
        let quiet = Style {
            quiet: true,
            ..PIPE
        };
        assert_eq!(super::text(&doc, &quiet), "nip77\n");
        assert_eq!(
            super::text(&invalid, &PIPE).lines().next().unwrap(),
            "wss://nos.lol\t-\tclearnet\tlive\tauth\t-\tserved\t-\tnot written"
        );
        // with no class the last record says why, on one line with the way forward
        let down_said = super::text(&down, &PIPE);
        assert_eq!(
            down_said.lines().next().unwrap(),
            "wss://nos.lol\t17\tclearnet\t-\t-\t-\t-\tnip77\tnot written"
        );
        assert_eq!(
            down_said.lines().last().unwrap(),
            "class\twss://nos.lol gave no answer to measure\tthe connection failed or closed before an answer was read; \
             no class was written; its connections, requests and refusals are counted\tbigbrotr relay check \
             wss://nos.lol -v"
        );
        assert_eq!(super::text(&down, &quiet), "-\n");
    }

    // Property: the day since which the document of a relay is the same in each check is told only of the version that it
    // gives now, and not when it gave another one after the first check that had this one. Source of truth: the fetches
    // written here, against the field `nip11_since_ms` of docs/spec/census.md#checks.
    #[test]
    fn the_same_document_since() {
        let version = |sha256: &str, first_fetched_ms, last_fetched_ms| Nip11Version {
            sha256: sha256.to_owned(),
            first_fetched_ms,
            last_fetched_ms,
        };
        // The last one that the relay gave comes first, as the versions of a relay do.
        for (versions, since) in [
            (vec![], None),
            (vec![version("a", 1, 9)], Some(1)),
            (vec![version("a", 5, 9), version("b", 1, 4)], Some(5)),
            // a, then b, then a again
            (vec![version("a", 1, 9), version("b", 4, 6)], None),
            (vec![version("b", 1, 9), version("a", 5, 6)], None),
        ] {
            assert_eq!(super::unbroken_since("a", &versions), since, "{versions:?}");
        }
    }

    // Property: a silent relay on Tor whose silence nobody can weigh has a text that says so and does not send the reader
    // to the log of Tor, and one beside others that are silent too says how many. Source of truth:
    // docs/spec/census.md#checks, "One relay by hand": what was not asked is not known.
    #[test]
    fn nobody_knows_whether_tor_works() {
        let [.., beside, alone] = checks();
        let said = |doc: &ProbeDoc| {
            let text = super::text(doc, &PIPE);
            text.lines().rev().take(2).collect::<Vec<_>>().join("\n")
        };
        let (beside, alone) = (said(&beside), said(&alone));
        for (text, has, has_not) in [
            (
                &beside,
                [
                    "Tor reached none of 3 other Tor relays",
                    "docker compose logs",
                ],
                "not known",
            ),
            (
                &alone,
                [
                    "no well-known relay was asked: a failure can be one of this host",
                    "it is not known whether Tor works",
                ],
                "docker compose logs",
            ),
        ] {
            assert!(has.iter().all(|h| text.contains(h)), "{text}");
            assert!(!text.contains(has_not), "{text}");
        }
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
        let (got, sent) = probe(
            (url, asking()),
            Guard::default(),
            At(private),
            Vec::new(),
            DEADLINE,
            std::future::pending(),
        )
        .await;
        assert_eq!((got.unwrap_err(), sent.dials), (NoClass::Nothing, 0));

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
            (url, asking()),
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

    // Property: a relay that asks for a login gives no class while the clock of this host is wrong, and the problem
    // names the clock and not the relay. Source of truth: `AuthRead` of the replay relay;
    // docs/spec/collect.md#own-fault.
    #[tokio::test(start_paused = true)]
    async fn a_wrong_clock_is_named() {
        let hostile = Some(Hostile::AuthRead);
        let net = relay(old(5), hostile, ReplayClass::Paged, Rate::off()).await;
        let url = canonical(&format!("ws://relay.test:{}", net.addr(0).port())).unwrap();
        let signer = Arc::new(Signer::from_secret([200; 32]).unwrap());
        let asks = Asking {
            auth: Some(Identity::new(signer, watch::channel(Some(61)).1)),
            ..asking()
        };
        let (got, _) = probe(
            (url.clone(), asks),
            Guard::default(),
            At(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            Vec::new(),
            DEADLINE,
            std::future::pending(),
        )
        .await;
        let no = got.unwrap_err();
        assert_eq!(no, NoClass::Clock);
        let (kind, code) = outcome(&no);
        assert_eq!(
            (kind.as_str(), code),
            ("/docs/problems#relay-unreachable", 1)
        );
        let said = super::failure(&url, &no, true).problem;
        assert!(said.detail.contains("the clock of this host"), "{said:?}");
    }

    // Property: before the first dial of a command, `admitted` reads the pause of the host of the URL and the budgets of
    // `at`: a relay that has none of its 12 connections left, or a host none of its 60 over its relays, waits until the
    // next one is back, 5 min and 1 min later, with nothing counted; a pause of the host waits until its end, with
    // budget left; below both it counts the dial, and `Sent::count` the later dials of a probe less those that reached
    // nothing, in the row of the relay itself, also when another relay of its host has a lower id. A URL of no relay has
    // the 12 of the row that counts it. On a host of the user the budget of the host holds no dial. A host with no relay
    // has no row: the dial goes, with nothing written. Source of
    // truth: docs/spec/collect.md#limits (12 a relay, 60 a host; the pause wins) and the rows, read by
    // `Coordination::url_host`.
    #[tokio::test]
    async fn admitted_reads_and_counts_the_budget() {
        let db = TempDb::new().await;
        let c = Coordination::connect(&db.postgres_url()).await.unwrap();
        let at = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let after = |s: u64| at + Duration::from_secs(s);
        let url = |s: &str| canonical(s).unwrap();
        let relay = async |s: &str| db.store().relay_id(&url(s), "operator").await.unwrap();
        // The connections that are not back at a time: of the relay and of its host.
        let used = async |s: &str, at: SystemTime| {
            let (row, host) = c.url_host(&url(s), at).await.unwrap().unwrap();
            let used = |conns: Conns, full: Option<SystemTime>| {
                conns.used(full.map_or(0, unix_ms), unix_ms(at))
            };
            (
                used(RELAY_CONNS, row.conns_full),
                used(HOST_CONNS, host.conns_full),
            )
        };
        let spent = |s: u64, host: bool| {
            let until = after(s);
            Err(NoClass::Spent {
                until,
                host,
                kept: 0,
            })
        };

        assert_eq!(
            admitted(&c, &url("wss://nobody.test"), at, Host::default())
                .await
                .unwrap(),
            Ok(None)
        );
        let rows: i64 = db
            .postgres()
            .query_one("SELECT count(*) FROM relay_status", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(rows, 0);

        // The relay: 12 dials go, each counted, then the next is 5 min away.
        let name = "wss://one.test";
        let one = relay(name).await;
        for i in 0..12 {
            let got = admitted(&c, &url(name), at, Host::default()).await.unwrap();
            assert_eq!(got, Ok(Some(one)), "dial {i}");
        }
        assert_eq!(
            admitted(&c, &url(name), at, Host::default()).await.unwrap(),
            spent(300, false)
        );
        assert_eq!(used(name, at).await, (12, 12));
        assert_eq!(
            admitted(&c, &url(name), after(300), Host::default())
                .await
                .unwrap(),
            Ok(Some(one))
        );
        assert_eq!(used(name, after(300)).await, (12, 8));

        // The host: six relays with 10, 10, 10, 10, 10 and 9; the 60th goes, then the next is 1 min away, with 2 left
        // for the relay itself.
        let mut two = Vec::new();
        for i in 0..6 {
            let r = relay(&format!("wss://two.test/{i}")).await;
            for _ in 0..(if i == 5 { 9 } else { 10 }) {
                c.count_connection(r, at).await.unwrap();
            }
            two.push(r);
        }
        let last = url("wss://two.test/5");
        assert_eq!(
            admitted(&c, &last, at, Host::default()).await.unwrap(),
            Ok(Some(two[5]))
        );
        assert_eq!(
            admitted(&c, &last, at, Host::default()).await.unwrap(),
            spent(60, true)
        );
        assert_eq!(used("wss://two.test/5", at).await, (10, 60));
        let own = Host {
            own: true,
            ..Host::default()
        };
        // A host of the user has no budget of its own: this dial is the 61st, and the relay ends its 12 with the next.
        for _ in 0..2 {
            let got = admitted(&c, &last, at, own).await.unwrap();
            assert_eq!(got, Ok(Some(two[5])));
        }
        let got = admitted(&c, &last, at, own).await.unwrap();
        assert_eq!(got, spent(300, false));

        // A pause with budget left: no dial until its end, nothing counted; after it the dial goes.
        let name = "wss://three.test";
        let three = relay(name).await;
        let until = after(600);
        c.pause_host(three, at, until, 600).await.unwrap();
        assert_eq!(
            admitted(&c, &url(name), at, Host::default()).await.unwrap(),
            Err(NoClass::Paused(until))
        );
        assert_eq!(used(name, at).await, (0, 0));
        assert_eq!(
            admitted(&c, &url(name), until, Host::default())
                .await
                .unwrap(),
            Ok(Some(three))
        );

        // A probe of four dials, one of which reached nothing: two more.
        let sent = |dials, back| Sent {
            dials,
            back,
            ..Sent::default()
        };
        sent(4, 1).count(&c, (three, &url(name)), until).await;
        assert_eq!(used(name, until).await, (3, 3));
        // One whose name had no address any more: it dialled nothing.
        let got = admitted(&c, &url(name), until, Host::default())
            .await
            .unwrap();
        assert_eq!(got, Ok(Some(three)));
        sent(0, 0).count(&c, (three, &url(name)), until).await;
        assert_eq!(used(name, until).await, (3, 3));

        // Two relays of one host: the dials of the one with the higher id count in its own row, so its 13th waits
        // and the other keeps its budget.
        let low = relay("wss://four.test/a").await;
        let high = relay("wss://four.test/b").await;
        assert!(low.0 < high.0);
        let (a, b) = ("wss://four.test/a", "wss://four.test/b");
        for i in 0..12 {
            let got = admitted(&c, &url(b), at, Host::default()).await.unwrap();
            assert_eq!(got, Ok(Some(high)), "dial {i}");
        }
        assert_eq!(
            admitted(&c, &url(b), at, Host::default()).await.unwrap(),
            spent(300, false)
        );
        assert_eq!((used(b, at).await, used(a, at).await), ((12, 12), (0, 12)));
        let hour = after(3_600);
        sent(2, 0).count(&c, (high, &url(b)), hour).await;
        assert_eq!(used(b, hour).await, (1, 1));

        // A URL of no relay on a host that has relays: 12 dials go, in the row of the lowest relay of the host, and
        // the 13th waits, as for a relay; the host itself has budget left.
        let first = relay("wss://five.test/a").await;
        relay("wss://five.test/b").await;
        let unknown = url("wss://five.test/unknown");
        for i in 0..12 {
            let got = admitted(&c, &unknown, at, Host::default()).await.unwrap();
            assert_eq!(got, Ok(Some(first)), "dial {i}");
        }
        assert_eq!(
            admitted(&c, &unknown, at, Host::default()).await.unwrap(),
            spent(300, false)
        );
        assert_eq!(used("wss://five.test/a", at).await, (12, 12));
        assert_eq!(used("wss://five.test/b", at).await, (0, 12));
    }

    // Property: where collect runs, a command leaves an active relay its last 5 connections for the live socket, and says
    // so; a relay that is not active has no live socket, so a command takes all 12. Source of truth:
    // docs/spec/collect.md#limits, the row "of these, for live only", and the count by hand: 7 of 12 go, and the next one
    // 5 min later.
    #[tokio::test]
    async fn a_command_leaves_live_the_last_connections() {
        let db = TempDb::new().await;
        let c = Coordination::connect(&db.postgres_url()).await.unwrap();
        let at = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let here = Host {
            collects: true,
            ..Host::default()
        };
        let name = canonical("wss://live.test").unwrap();
        let relay = db.store().relay_id(&name, "operator").await.unwrap();
        let state = async |state: &str| {
            let to = format!("UPDATE relay SET state = '{state}'");
            db.postgres().batch_execute(&to).await.unwrap();
        };
        let taken = async || {
            let mut dials = 0;
            loop {
                match admitted(&c, &name, at, here).await.unwrap() {
                    Ok(row) => assert_eq!(row, Some(relay)),
                    Err(no) => return (dials, no),
                }
                dials += 1;
            }
        };
        c.count_connection(relay, at).await.unwrap();
        state("active").await;
        let spent = |kept| NoClass::Spent {
            until: at + Duration::from_secs(300),
            host: false,
            kept,
        };
        assert_eq!(taken().await, (6, spent(5)));
        let said = super::failure(&name, &spent(5), false).problem;
        assert!(said.title.ends_with("left for a command"), "{}", said.title);
        assert!(
            said.detail
                .contains("but for the last 5, which are for its live socket"),
            "{}",
            said.detail
        );
        state("dormant").await;
        assert_eq!(taken().await, (5, spent(0)));
    }

    // Property: the problem of a probe that dialled and gave no class names its counts only when `admitted` gave a
    // row; a host with no relay in the registry has none. Source of truth: `admitted`, which gives
    // `None` for such a host with no row written (`admitted_reads_and_counts_the_budget`).
    #[test]
    fn problem_names_only_a_written_count() {
        let url = canonical("wss://relay.test").unwrap();
        let refused = NoClass::Refused {
            refusal: Refusal::Notice(RateWord::Rate),
            retry_after_s: None,
        };
        for no in [
            refused,
            NoClass::Proxy,
            NoClass::Tor { asked: 0 },
            NoClass::Tor { asked: 1 },
            NoClass::Unproved,
            NoClass::Clock,
            NoClass::Nothing,
            NoClass::Deadline,
            NoClass::Interrupted,
        ] {
            let (counted, not) = (
                super::failure(&url, &no, true).problem.detail,
                super::failure(&url, &no, false).problem.detail,
            );
            let class = "; no class was written";
            let counts = "; its connections, requests and refusals are counted";
            assert!(counted.ends_with(&format!("{class}{counts}")), "{counted}");
            assert!(not.ends_with(class), "{not}");
        }
    }
}
