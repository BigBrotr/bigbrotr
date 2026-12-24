//! The relay commands of v0.3 (docs/spec/cli.md#relay): `relay list` and `relay show` read the query core and print
//! `bigbrotr.relays/1`, `bigbrotr.relay_counts/1`, `bigbrotr.relay/1` and the pages of its sessions, checks and NIP-11
//! versions; `relay add` validates in this process (`add`); `relay block`, `relay unblock` and `relay alias` (`alias`)
//! write the user transitions of the store
//! (docs/spec/census.md#registry-writes); `relay normalize` writes nothing.

mod add;
pub(crate) mod alias;
pub(crate) mod discover;
mod normalize;
#[cfg(test)]
mod tests;

use bigbrotr_core::doc::{self as d, RelayState, Sought};
use bigbrotr_core::shell_word;
use bigbrotr_core::time::{Axis, DayOrMonth};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_query::filter::DEFAULT_LIMIT;
use bigbrotr_query::{Budget, Query, ReadError};
use bigbrotr_store::Error;
use bigbrotr_store::chain::Wall;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::lookup::{self, CheckFilter, LookupError, RelayFilter, SessionFilter};
use bigbrotr_store::ops::page::Page;
use bigbrotr_store::pg::rows::relay_status;
use bigbrotr_store::registry::{Unblocked, Was};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub(crate) use add::{AddDoc, command as add};
pub(crate) use alias::{AliasDoc, command as alias};
pub(crate) use discover::{DiscoverDoc, command as discover};
pub(crate) use normalize::{NormalizeDoc, command as normalize};

use crate::cli::args::{
    CheckType, Health, Network, RelaysBy, Requires, Scope, Socket, Sort, State,
};
use crate::cli::{
    Action, Confirm, Failure, Global, Out, RelayBlockArgs, RelayListArgs, RelayShowArgs,
    RelaySyncArgs, Style, relay_reference,
};
use crate::config::{self, Relays};
use crate::login::User;
use crate::read::with_core;
use crate::render;
use crate::render::form::Listing;
use crate::render::inert::inert_line;
use crate::status::{self, CollectNow, RelayNow};

/// What the file of `-c` says of collect: whether it runs, and on which relays.
pub(crate) fn collect(config: &config::Config) -> lookup::Collect {
    lookup::Collect {
        runs: config.collects(),
        relays: match &config.relays {
            Relays::Discovered => lookup::Relays::Discovered,
            Relays::Listed(list) => lookup::Relays::List(list.clone()),
        },
    }
}

/// The file of `-c`, checked as `config check` checks it; `Err` is the exit code after the problem.
fn file(
    global: &Global,
    out: &Out,
    command: &str,
) -> Result<(config::Config, config::FromKeys), u8> {
    crate::checked_file(global, out, &format!("{command} does not run"))
}

/// `relay list`: the pages of `bigbrotr.relays/1` (docs/spec/api.md#res-relays), or those of `bigbrotr.candidates/1`.
pub(crate) fn list(args: &RelayListArgs, global: &Global, out: &Out) -> u8 {
    if args.candidates {
        return candidates(&args.page, out);
    }
    let is_csv = match args.file.is_csv(out.json()) {
        Ok(is_csv) => is_csv,
        Err(failure) => return failure.print(out),
    };
    if args.sort == Some(Sort::UnexplainedShare) {
        return Failure::unbuilt("relay list --sort unexplained_share").print(out);
    }
    let (config, _) = match file(global, out, "relay list") {
        Ok(file) => file,
        Err(code) => return code,
    };
    let filter = filter(args);
    if let Some(by) = args.count_by {
        return counts(&filter, by, &config, out);
    }
    // The two questions about the socket: what the filter of the socket gives, and why a relay is down.
    let text = if !args.socket.is_empty() || args.health == [Health::Down] {
        render::relay::sockets
    } else {
        render::relay::relays
    };
    with_core(&config, out, async |core| {
        let read = async |cursor: Option<&str>| {
            core.relays(&filter, limit(&args.page), cursor, Budget::OPERATOR)
                .await
                .map_err(|e| unread(&e))
        };
        if is_csv {
            return out.csv(&args.page, read, |page| page.next.as_ref()).await;
        }
        out.pages(&args.page, read, |page| page.next.as_ref(), text)
            .await
    })
}

/// `relay list --count-by`: `bigbrotr.relay_counts/1` of the relays of the filter.
fn counts(filter: &RelayFilter, by: RelaysBy, config: &config::Config, out: &Out) -> u8 {
    let by = match by {
        RelaysBy::State => d::RelaysBy::State,
        RelaysBy::Health => d::RelaysBy::Health,
        RelaysBy::Network => d::RelaysBy::Network,
        RelaysBy::Country => d::RelaysBy::Country,
    };
    with_core(config, out, async |core| {
        let doc = core.relay_counts(filter, by, Budget::OPERATOR).await;
        let doc = doc.map_err(|e| unread(&e))?;
        Ok(out.document(&doc, |style| render::relay::counts(&doc, style)))
    })
}

/// `relay list --candidates`: the queue of the URLs that wait for validation.
fn candidates(page: &Page, out: &Out) -> u8 {
    crate::with_store(User::Reader, out, async |store| {
        out.pages(
            page,
            async |cursor| {
                lookup::candidates(&store, page.rows(), cursor)
                    .await
                    .map_err(|e| refused(&e, None))
            },
            |page| page.next.as_ref(),
            render::relay::candidates,
        )
        .await
    })
    .unwrap_or_else(|code| code)
}

/// The filter of the lookup from the arguments; `--aliases` lists the relays in state `alias` of the whole registry.
pub(crate) fn filter(args: &RelayListArgs) -> RelayFilter {
    let mut state: Vec<RelayState> = args.state.iter().map(|s| relay_state(*s)).collect();
    let mut scope = match args.scope {
        Some(Scope::Known) => lookup::Scope::Known,
        Some(Scope::Collected) | None => lookup::Scope::Collected,
    };
    if args.aliases {
        state = vec![RelayState::Alias];
        scope = lookup::Scope::Known;
    }
    RelayFilter {
        scope,
        state,
        health: args.health.iter().map(|h| health(*h)).collect(),
        socket: args.socket.iter().map(|s| socket(*s)).collect(),
        network: args.network.iter().map(|n| network(*n)).collect(),
        nip: args.nip,
        software: args.software.clone(),
        requires: args.requires.map(|r| match r {
            Requires::Auth => lookup::Requires::Auth,
            Requires::Payment => lookup::Requires::Payment,
        }),
        country: args.country.clone(),
        url: None,
        q: None,
        sort: match args.sort {
            // `list` refused `UnexplainedShare`.
            Some(Sort::Events30d | Sort::UnexplainedShare) | None => lookup::Sort::Events30d,
            Some(Sort::Url) => lookup::Sort::Url,
            Some(Sort::OpenP50Ms) => lookup::Sort::OpenP50Ms,
            Some(Sort::ReachableShare) => lookup::Sort::ReachableShare,
            Some(Sort::LastCheckMs) => lookup::Sort::LastCheckMs,
        },
    }
}

pub(crate) fn relay_state(s: State) -> RelayState {
    match s {
        State::Active => RelayState::Active,
        State::Dormant => RelayState::Dormant,
        State::Alias => RelayState::Alias,
        State::Blocked => RelayState::Blocked,
    }
}

fn health(h: Health) -> d::Health {
    match h {
        Health::Up => d::Health::Up,
        Health::Down => d::Health::Down,
        Health::Unknown => d::Health::Unknown,
    }
}

fn socket(s: Socket) -> relay_status::Socket {
    match s {
        Socket::Probe => relay_status::Socket::Probe,
        Socket::Connected => relay_status::Socket::Connected,
        Socket::Backoff => relay_status::Socket::Backoff,
        Socket::Refused => relay_status::Socket::Refused,
        Socket::Revisit => relay_status::Socket::Revisit,
    }
}

pub(crate) fn network(n: Network) -> d::Network {
    match n {
        Network::Clearnet => d::Network::Clearnet,
        Network::Tor => d::Network::Tor,
        Network::I2p => d::Network::I2p,
        Network::Loki => d::Network::Loki,
    }
}

/// `bigbrotr.relay/1` as `relay show` prints it: the resource of the API, and what collect does with the relay now.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RelayShown {
    #[serde(flatten)]
    pub(crate) relay: d::RelayDoc,
    /// What collect does with the relay now; null for a relay that is not collected, and while collect has written no row for it.
    pub(crate) now: Option<RelayNow>,
    /// The state of collect: `live` and `now` are of its last tick. Null for a relay that is not collected, and while no
    /// collect has given a tick.
    pub(crate) collect: Option<CollectNow>,
}

/// What `relay show` read: the relay document, or a page of its sessions, of its checks or of its NIP-11 versions.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum Shown {
    Relay(Box<RelayShown>),
    Sessions(Box<d::SessionsDoc>),
    Checks(Box<d::ChecksDoc>),
    Nip11(Box<d::Nip11VersionsDoc>),
}

/// `relay show <relay>`: `bigbrotr.relay/1`, or with `--sessions`, `--checks` and `--nip11` a page under the relay
/// (docs/spec/api.md#res-relay). A URL that the registry does not hold exits 4.
pub(crate) fn show(args: &RelayShowArgs, global: &Global, out: &Out) -> u8 {
    let url = match relay_reference(&args.relay, out) {
        Ok(url) => url,
        Err(code) => return code,
    };
    // The file says which relays collect reads and the quota of one: only the relay document has them.
    let (config, of_file) = if args.sessions || args.checks || args.nip11 {
        (config::Config::default(), None)
    } else {
        let file = crate::estimated_file(global, out, "relay show does not run");
        let read = file.and_then(|(config, derived)| {
            let postgres_url = crate::postgres_url().map_err(|failure| failure.print(out))?;
            let of_file = OfFile {
                cold_per_relay: derived.collect.cold_per_relay,
                postgres_url,
            };
            Ok((config, Some(of_file)))
        });
        match read {
            Ok(read) => read,
            Err(code) => return code,
        }
    };
    with_core(&config, out, async |core| {
        // The relay document is a list of one page: clap takes the page flags with the flag of a page only.
        out.pages(
            &args.page,
            async |cursor| shown(&core, &url, args, of_file.as_ref(), cursor).await,
            Shown::next,
            Shown::text,
        )
        .await
    })
}

impl Shown {
    fn next(&self) -> Option<&String> {
        match self {
            Shown::Relay(_) => None,
            Shown::Sessions(page) => page.next.as_ref(),
            Shown::Checks(page) => page.next.as_ref(),
            Shown::Nip11(page) => page.next.as_ref(),
        }
    }

    pub(crate) fn text(&self, style: &Style, listing: &mut Listing) -> String {
        match self {
            Shown::Relay(doc) => render::relay::relay(doc, style),
            Shown::Sessions(page) => render::relay::sessions(page, style, listing),
            Shown::Checks(page) => render::relay::checks(page, style, listing),
            Shown::Nip11(page) => render::relay::nip11(page, style, listing),
        }
    }
}

/// What the relay document takes from the file of `-c`, and the address of its status row.
pub(crate) struct OfFile {
    cold_per_relay: u64,
    postgres_url: String,
}

/// The document of `relay show` with `args`; `file` is for the relay document, `cursor` the place of the page.
pub(crate) async fn shown(
    core: &Query,
    url: &RelayUrl,
    args: &RelayShowArgs,
    file: Option<&OfFile>,
    cursor: Option<&str>,
) -> Result<Shown, Failure> {
    let (limit, budget) = (limit(&args.page), Budget::OPERATOR);
    if let Some(file) = file {
        let relay = match core.relay(url, budget).await {
            Err(ReadError::NoRelay { .. }) => return Err(no_relay(&file.postgres_url, url).await),
            relay => relay.map_err(|e| unread(&e))?,
        };
        let (collect, now) = if relay.live.is_some() {
            let now_ms = crate::date::now_ms();
            status::relay_now(&file.postgres_url, url, file.cold_per_relay, now_ms)
                .await
                .map_err(|e| Failure::store(&e))?
        } else {
            (None, None)
        };
        return Ok(Shown::Relay(Box::new(RelayShown {
            relay,
            now,
            collect,
        })));
    }
    let shown = if args.sessions {
        let filter = SessionFilter::default();
        core.sessions(url, &filter, limit, cursor, budget)
            .await
            .map(|p| Shown::Sessions(Box::new(p)))
    } else if args.checks {
        // A later page has the window of page 1, which was in order: now a span can count back to after a date.
        if cursor.is_none() {
            let now_ms = crate::date::now_ms();
            let [since, until] =
                [args.since, args.until].map(|t| Some(t?.resolve(Axis::Clock, now_ms)));
            crate::read::in_order(since, until, ["since", "until"])?;
        }
        let filter = CheckFilter {
            kind: args.check_type.map(|t| match t {
                CheckType::Open => d::CheckType::Open,
                CheckType::Read => d::CheckType::Read,
            }),
            since: args.since,
            until: args.until,
        };
        core.checks(url, &filter, limit, cursor, budget)
            .await
            .map(|p| Shown::Checks(Box::new(p)))
    } else {
        core.nip11(url, limit, cursor, budget)
            .await
            .map(|p| Shown::Nip11(Box::new(p)))
    };
    shown.map_err(|e| unread(&e))
}

/// The items of one page, as the core takes them.
fn limit(page: &Page) -> u16 {
    page.limit.unwrap_or(DEFAULT_LIMIT)
}

/// The failure of a read of the core.
fn unread(e: &ReadError) -> Failure {
    match e {
        ReadError::NoRelay { url } => refused(&LookupError::NoRelay, Some(url)),
        e => Failure::read(e),
    }
}

/// The failure for a URL of no relay: one that waits for its validation is a relay only after it, so to add it again
/// changes nothing.
async fn no_relay(postgres_url: &str, url: &RelayUrl) -> Failure {
    let waits = async {
        let c = Coordination::connect(postgres_url).await?;
        c.waits_for_validation(url).await
    };
    match waits.await {
        Ok(false) => refused(&LookupError::NoRelay, Some(url)),
        Ok(true) => Failure::not_found(
            Sought::Relay,
            "not found: the census has not checked this URL yet".into(),
            format!(
                "{} waits for its first check, and collect reads a relay after it",
                inert_line(url.as_str())
            ),
            vec![format!("bigbrotr relay check {}", shell_word(url.as_str()))],
        ),
        Err(e) => Failure::store(&e),
    }
}

/// The failure of a lookup; `url` is the relay that the command named.
fn refused(e: &LookupError, url: Option<&RelayUrl>) -> Failure {
    match e {
        LookupError::NoRelay => Failure::not_found(
            Sought::Relay,
            "not found: no relay with this URL in the registry".into(),
            url.map_or_else(String::new, |u| {
                format!("{} is no relay of the registry", inert_line(u.as_str()))
            }),
            vec![match url {
                Some(u) => format!("bigbrotr relay add {}", shell_word(u.as_str())),
                None => "bigbrotr relay list --scope known".into(),
            }],
        ),
        LookupError::Cursor | LookupError::NoCursor => Failure::cursor(),
        LookupError::Store(e) => Failure::store(e),
        _ => Failure::internal("a lookup gave no document".into(), e.to_string()),
    }
}

/// Runs `work` on a coordination connection of `BIGBROTR_POSTGRES_URL`: a user transition writes PostgreSQL only.
fn with_coordination<T, F, Fut>(out: &Out, work: F) -> Result<T, u8>
where
    F: FnOnce(Coordination) -> Fut,
    Fut: std::future::Future<Output = Result<T, Error>>,
{
    let pg = crate::postgres_url().map_err(|failure| failure.print(out))?;
    let runtime = crate::runtime(out)?;
    runtime
        .block_on(async { work(Coordination::connect(&pg).await?).await })
        .map_err(|e| Failure::store(&e).print(out))
}

/// `bigbrotr.relay.block/1`: the relay that `relay block` wrote, and what it was; with `dry_run`, what it would end.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct BlockDoc {
    pub(crate) format: BlockFormat,
    pub(crate) ok: bool,
    /// The canonical URL that was blocked.
    pub(crate) url: String,
    /// The relay number; null with `dry_run` for a URL that is no relay yet.
    pub(crate) relay_id: Option<u32>,
    /// `active`, `dormant`, `alias` or `blocked` for a relay; `candidate` for a candidate that the blocked relay
    /// replaced; `unknown` for a URL that had no row, and with `dry_run` for each URL that is no relay.
    pub(crate) was: String,
    /// False when the relay was `blocked` already, and with `dry_run`: nothing was written.
    pub(crate) changed: bool,
    pub(crate) dry_run: bool,
    /// What the block ends, with `dry_run`; null for a URL that is no relay, and once the relay is blocked.
    pub(crate) plan: Option<BlockPlan>,
}

/// The facts of `bigbrotr.relay/1` that the question of `relay block` prints.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub(crate) struct BlockPlan {
    /// Null while the census does not run.
    pub(crate) health: Option<d::Health>,
    /// The sockets that collect has open to the relay, live and history.
    pub(crate) sockets: u32,
    /// The events that the relay sent in all its sessions: they stay in the record.
    pub(crate) received: u64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum BlockFormat {
    #[serde(rename = "bigbrotr.relay.block/1")]
    V1,
}

/// `bigbrotr.relay.unblock/1`: the state of the relay after `relay unblock`.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct UnblockDoc {
    pub(crate) format: UnblockFormat,
    pub(crate) ok: bool,
    pub(crate) url: String,
    /// The number of the relay.
    pub(crate) relay_id: u32,
    /// `dormant` after an unblock; the state that the relay kept when it was not `blocked`.
    pub(crate) state: RelayState,
    /// False when the relay was not `blocked`: nothing was written.
    pub(crate) changed: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum UnblockFormat {
    #[serde(rename = "bigbrotr.relay.unblock/1")]
    V1,
}

/// `relay sync <relay>` with one window: this build reads its arguments and does not queue the job yet.
pub(crate) fn sync(args: &RelaySyncArgs, out: &Out) -> u8 {
    let (since, until) = args.window().unzip();
    let ends = (since.map(DayOrMonth::first), until.map(DayOrMonth::last));
    if let Err(failure) = crate::read::in_order(ends.0, ends.1, ["since", "until"]) {
        return failure.print(out);
    }
    match relay_reference(&args.relay, out) {
        Ok(_) => Failure::unbuilt("relay sync").print(out),
        Err(code) => code,
    }
}

/// `relay block <relay>`: after the host is typed on a terminal, or the host or the URL given by `--confirm`, the relay
/// is `blocked` (docs/spec/census.md#life-cycle); without the confirmation nothing is written (exit 2). `--dry-run`
/// prints the lines of the question alone. Those lines read both engines; a block that `--confirm` names writes
/// PostgreSQL and reads nothing else, so it works while ClickHouse does not answer.
pub(crate) fn block(args: &RelayBlockArgs, out: &Out) -> u8 {
    let url = match relay_reference(&args.relay, out) {
        Ok(url) => url,
        Err(code) => return code,
    };
    let command = format!("bigbrotr relay block {}", shell_word(url.as_str()));
    let action = Action {
        title: "relay block",
        effect: "changes what is collected",
        command: &command,
        name: url.host(),
        also: Some(url.as_str()),
        asks: "the host",
    };
    let ask = match action.confirm(args.confirm.as_deref()) {
        _ if args.dry_run => false,
        Ok(confirm) => confirm == Confirm::Ask,
        Err(failure) => return failure.print(out),
    };
    if ask || args.dry_run {
        let plan = match planned(&url, args.dry_run, out) {
            Ok(plan) => plan,
            Err(code) => return code,
        };
        if args.dry_run || plan.was == BLOCKED {
            return out.document(&plan, |style| block_text(&plan, style));
        }
        let asked = action.ask(out, |_| question(&plan));
        if let Err(failure) = asked {
            return failure.print(out);
        }
    }
    let blocked = with_coordination(out, |c| async move {
        c.relay_block(&url, &Wall).await.map(|b| (url, b))
    });
    let (url, b) = match blocked {
        Ok(done) => done,
        Err(code) => return code,
    };
    let was = match b.was {
        Was::Relay(state) => render::form::word(&state),
        Was::Candidate => "candidate".to_owned(),
        Was::Unknown => UNKNOWN.to_owned(),
    };
    let doc = BlockDoc {
        format: BlockFormat::V1,
        ok: true,
        url: url.as_str().to_owned(),
        relay_id: Some(b.relay.0),
        changed: b.was != Was::Relay(RelayState::Blocked),
        was,
        dry_run: false,
        plan: None,
    };
    out.document(&doc, |style| block_text(&doc, style))
}

/// `was` of a relay that is blocked already, the word of `RelayState::Blocked`.
const BLOCKED: &str = "blocked";
/// `was` of a URL with no row.
const UNKNOWN: &str = "unknown";

/// What `relay block` would end for `url`: nothing is written. The sockets and the copies are those that `relay show`
/// prints.
fn planned(url: &RelayUrl, dry_run: bool, out: &Out) -> Result<BlockDoc, u8> {
    crate::with_store(User::Reader, out, async |store| {
        // Which relays collect reads says nothing of a socket that is open now, so the file is not needed.
        let collect = collect(&config::Config::default());
        let read = lookup::relay(&store, url, &collect, crate::date::now_ms()).await;
        let relay = match read {
            Ok(relay) => Some(relay),
            Err(LookupError::NoRelay) => None,
            Err(e) => return Err(refused(&e, Some(url))),
        };
        Ok(BlockDoc {
            format: BlockFormat::V1,
            ok: true,
            url: url.as_str().to_owned(),
            relay_id: relay.as_ref().map(|r| r.relay_id),
            was: relay
                .as_ref()
                .map_or_else(|| UNKNOWN.to_owned(), |r| render::form::word(&r.state)),
            changed: false,
            dry_run,
            plan: relay.map(|r| BlockPlan {
                health: r.health,
                sockets: r.live.map_or(0, |live| {
                    u32::from(live.sockets.live) + u32::from(live.sockets.history)
                }),
                received: r.received.total,
            }),
        })
    })
}

/// The lines above the prompt of `relay block` (docs/spec/cli.md#relay).
fn question(doc: &BlockDoc) -> String {
    let url = inert_line(&doc.url);
    let (Some(relay), Some(plan)) = (doc.relay_id, doc.plan) else {
        return format!(
            "Block {url} (no relay of the registry)?\nIt enters the registry as blocked, so discovery skips it.\n"
        );
    };
    // The health words are of an active relay only.
    let is_active = doc.was == render::form::word(&RelayState::Active);
    let state = match plan.health.filter(|_| is_active) {
        Some(health) => format!("{}, {}", doc.was, render::form::word(&health)),
        None => doc.was.clone(),
    };
    let sockets = match plan.sockets {
        0 => "collect has no socket to it".to_owned(),
        1 => "collect closes its socket at its next registry read".to_owned(),
        n => format!("collect closes its {n} sockets at its next registry read"),
    };
    format!(
        "Block {url} (relay {relay}, {state})?\n{sockets}.\ncensus stops checking it; nothing new is stored from it.\n\
         Its {} copies in all sessions stay in the record.\n",
        render::form::thousands(plan.received)
    )
}

fn block_text(doc: &BlockDoc, style: &Style) -> String {
    let relay = relay_line(&doc.url, doc.relay_id);
    if doc.was == BLOCKED {
        return format!(
            "{} {relay} · blocked already: nothing changed\n",
            style.ok()
        );
    }
    let command = shell_word(&doc.url);
    if doc.dry_run {
        return format!(
            "{}dry run: nothing was changed; to block it:\n  bigbrotr relay block {command}\n",
            question(doc)
        );
    }
    format!(
        "{} {relay} · blocked (was {})\n  collect closes its sockets at its next registry read\n  undo: bigbrotr relay \
         unblock {command}\n",
        style.ok(),
        doc.was
    )
}

/// How an answer about one relay starts: its URL and its number (docs/spec/cli.md#grammar).
fn relay_line(url: &str, relay: Option<u32>) -> String {
    let url = inert_line(url);
    relay.map_or(url.clone(), |relay| format!("{url} · relay {relay}"))
}

/// `relay unblock <relay>`: a `blocked` relay becomes `dormant` with the same id, and the census checks it at once; a
/// relay in another state is not written; a URL that is no relay exits 4.
pub(crate) fn unblock(input: &str, out: &Out) -> u8 {
    let url = match relay_reference(input, out) {
        Ok(url) => url,
        Err(code) => return code,
    };
    let done = with_coordination(out, |c| async move {
        c.relay_unblock(&url, &Wall).await.map(|u| (url, u))
    });
    let (url, unblocked) = match done {
        Ok(done) => done,
        Err(code) => return code,
    };
    let (relay, state, changed) = match unblocked {
        Unblocked::Dormant(relay) => (relay, RelayState::Dormant, true),
        Unblocked::NotBlocked { relay, state } => (relay, state, false),
        Unblocked::NoRelay => return refused(&LookupError::NoRelay, Some(&url)).print(out),
    };
    let doc = UnblockDoc {
        format: UnblockFormat::V1,
        ok: true,
        url: url.as_str().to_owned(),
        relay_id: relay.0,
        state,
        changed,
    };
    out.document(&doc, |style| unblocked_text(&doc, style))
}

fn unblocked_text(doc: &UnblockDoc, style: &Style) -> String {
    let relay = relay_line(&doc.url, Some(doc.relay_id));
    if doc.changed {
        format!(
            "{} {relay} · dormant · the census checks it again now\n",
            style.ok()
        )
    } else {
        format!(
            "{} {relay} · {}, not blocked: nothing changed\n",
            style.ok(),
            render::form::word(&doc.state)
        )
    }
}
