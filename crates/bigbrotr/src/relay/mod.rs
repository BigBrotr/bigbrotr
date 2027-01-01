//! The relay commands of v0.3 (docs/spec/cli.md#relay): `relay list` and `relay show` read the query core and print
//! `bigbrotr.relays/1`, `bigbrotr.relay_counts/1`, `bigbrotr.relay/1` and the pages of its readings, checks and NIP-11
//! versions; `relay add` validates in this process (`add`); `relay block`, `relay unblock` and `relay alias` (`alias`)
//! write the user transitions of the store
//! (docs/spec/census.md#registry-writes); `relay normalize` writes nothing.

mod add;
pub(crate) mod alias;
pub(crate) mod check;
pub(crate) mod discover;
mod normalize;
pub(crate) mod sync;
#[cfg(test)]
mod tests;

use bigbrotr_core::clock;
use bigbrotr_core::doc::DEFAULT_LIMIT;
use bigbrotr_core::doc::{self as d, RelayState};
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::relay_state::BEING_CHECKED;
use bigbrotr_core::shell_word;
use bigbrotr_core::time::Axis;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_pages::things::Standing;
use bigbrotr_query::{Budget, Query, RelayAsked};
use bigbrotr_store::Error;
use bigbrotr_store::chain::Wall;
use bigbrotr_store::coordination::{Askers, Coordination};
use bigbrotr_store::lookup::{self, CheckFilter, ReadingFilter, RelayFilter};
use bigbrotr_store::ops::page::Page;
use bigbrotr_store::pg::rows::relay_status;
use bigbrotr_store::registry::{Unblocked, Was};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub(crate) use add::{AddDoc, command as add};
pub(crate) use alias::{AliasDoc, command as alias};
pub(crate) use discover::{DiscoverDoc, command as discover};
pub(crate) use normalize::{NormalizeDoc, command as normalize};
pub(crate) use sync::{SyncDoc, command as sync};

use crate::cli::args::{
    CheckType, Health, Network, RelaysBy, Requires, Scope, Socket, Sort, State, Written,
};
use crate::cli::{
    Action, Confirm, Failure, Global, Out, RelayBlockArgs, RelayCmd, RelayListArgs, RelayShowArgs,
    Style, relay_reference,
};
use crate::read::{from_core, with_core};
use crate::render;
use crate::render::form::Listing;
use crate::render::inert::inert_line;
use crate::settings::Settings;
use crate::settings::fit::Fit;
use crate::status::{self, CollectNow, RelayNow};

/// What the settings say of collect: whether it runs, and on which relays.
pub(crate) fn collect(config: &Settings) -> lookup::Collect {
    lookup::Collect {
        runs: config.collects(),
        relays: config.measured(),
        networks: config.collect.networks.clone(),
        own_hosts: config.machine.own_hosts.clone(),
    }
}

/// The commands that change what this installation does with a relay, and the old readings of the registry.
pub(crate) fn command(cmd: RelayCmd, global: &Global, out: &Out) -> u8 {
    match cmd {
        RelayCmd::List(args) => list(&args, global, out),
        RelayCmd::Show(args) => show(&args, global, out),
        RelayCmd::Add(args) => add(&args, global, out),
        RelayCmd::Alias(args) => alias(&args, out),
        RelayCmd::Block(args) => block(&args, out),
        RelayCmd::Unblock { relay } => unblock(&relay, global, out),
        RelayCmd::Check { relay } => check::command(&relay, global, out),
        RelayCmd::Sync(args) => sync(&args, global, out),
        RelayCmd::Normalize { urls } => normalize(&urls, out),
        RelayCmd::Discover(args) => discover(&args, global, out),
    }
}

/// The settings; `Err` is the exit code after the problem.
fn file(global: &Global, out: &Out, command: &str) -> Result<(Settings, Fit), u8> {
    crate::read_settings(global, out, &format!("{command} does not run"))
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
    let (config, _) = crate::settings_to_read(global);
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
                .map_err(|e| Failure::read(&e))
        };
        if is_csv {
            return out.csv(&args.page, read, |page| page.next.as_ref()).await;
        }
        let none = |_: &d::RelaysDoc| "no relay matches".to_owned();
        out.pages(&args.page, none, read, |page| page.next.as_ref(), text)
            .await
    })
}

/// `relay list --count-by`: `bigbrotr.relay_counts/1` of the relays of the filter.
fn counts(filter: &RelayFilter, by: RelaysBy, config: &Settings, out: &Out) -> u8 {
    let by = match by {
        RelaysBy::State => d::RelaysBy::State,
        RelaysBy::Health => d::RelaysBy::Health,
        RelaysBy::Network => d::RelaysBy::Network,
        RelaysBy::Country => d::RelaysBy::Country,
    };
    with_core(config, out, async |core| {
        let doc = core.relay_counts(filter, by, Budget::OPERATOR).await;
        let doc = doc.map_err(|e| Failure::read(&e))?;
        Ok(out.document(&doc, |style| render::relay::counts(&doc, style)))
    })
}

/// `relay list --candidates`: the queue of the URLs that wait for validation. Which relays collect reads says nothing of
/// it, so the file is not needed.
fn candidates(page: &Page, out: &Out) -> u8 {
    with_core(&Settings::default(), out, async |core| {
        out.pages(
            page,
            |_| "no URL waits for validation".to_owned(),
            async |cursor| {
                core.candidates(limit(page), cursor, Budget::OPERATOR)
                    .await
                    .map_err(|e| Failure::read(&e))
            },
            |page| page.next.as_ref(),
            render::relay::candidates,
        )
        .await
    })
}

/// The filter of the lookup from the arguments.
pub(crate) fn filter(args: &RelayListArgs) -> RelayFilter {
    RelayFilter {
        scope: args.scope.map(|s| match s {
            Scope::Known => lookup::Scope::Known,
            Scope::Collected => lookup::Scope::Collected,
        }),
        state: args.state.iter().map(|s| relay_state(*s)).collect(),
        health: args.health.iter().map(|h| health(*h)).collect(),
        socket: args.socket.iter().map(|s| socket(*s)).collect(),
        network: args.network.iter().map(|n| network(*n)).collect(),
        nip: args.nip,
        software: args.software.clone(),
        requires: args.requires.map(|r| match r {
            Requires::Auth => d::Asks::Auth,
            Requires::Payment => d::Asks::Payment,
        }),
        writes: args.writes.iter().map(|w| written(*w)).collect(),
        country: args.country.clone(),
        url: None,
        q: args.q.clone(),
        sort: args.sort.map(|s| match s {
            Sort::Events30d => lookup::Sort::Events30d,
            Sort::Events => lookup::Sort::Events,
            Sort::Relay => lookup::Sort::Relay,
            Sort::OpenP50Ms => lookup::Sort::OpenP50Ms,
            Sort::ReachableShare => lookup::Sort::ReachableShare,
            Sort::LastCheckMs => lookup::Sort::LastCheckMs,
            Sort::UnexplainedShare => lookup::Sort::UnexplainedShare,
        }),
    }
}

fn relay_state(s: State) -> RelayState {
    match s {
        State::Active => RelayState::Active,
        State::Dormant => RelayState::Dormant,
        State::Alias => RelayState::Alias,
        State::Excluded => RelayState::Excluded,
    }
}

fn written(w: Written) -> d::Written {
    match w {
        Written::Refused => d::Written::Refused,
        Written::NoAnswer => d::Written::NoAnswer,
        Written::Accepted => d::Written::Accepted,
        Written::Stored => d::Written::Stored,
        Written::NotReadableYet => d::Written::NotReadableYet,
        Written::Kept => d::Written::Kept,
        Written::Gone => d::Written::Gone,
        Written::ReadableLate => d::Written::ReadableLate,
        Written::NotReadable => d::Written::NotReadable,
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
        Socket::Spent => relay_status::Socket::Spent,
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
    /// `[collect] auth` of the file: collect answers a relay that asks for a login with the identity key.
    pub(crate) auth: bool,
}

/// What `relay show` read: the relay document, or a page of its readings, of its checks or of its NIP-11 versions.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum Shown {
    Relay(Box<RelayShown>),
    Readings(Box<d::ReadingsDoc>),
    Checks(Box<d::ChecksDoc>),
    Nip11(Box<d::Nip11VersionsDoc>),
}

/// `relay show <relay>`: `bigbrotr.relay/1`, or with `--readings`, `--checks` and `--nip11` a page under the relay
/// (docs/spec/api.md#res-relay). A URL that the registry does not hold exits 4.
pub(crate) fn show(args: &RelayShowArgs, global: &Global, out: &Out) -> u8 {
    let url = match relay_reference(&args.relay, out) {
        Ok(url) => url,
        Err(code) => return code,
    };
    // The file says which relays collect reads: only the relay document has it.
    let (config, of_file) = if args.readings || args.checks || args.nip11 {
        (Settings::default(), None)
    } else {
        let (config, _) = crate::settings_to_read(global);
        let of_file = OfFile {
            auth: config.collect.log_in,
            own_hosts: config.machine.own_hosts.clone(),
            postgres_url: match crate::postgres_url() {
                Ok(url) => url,
                Err(failure) => return failure.print(out),
            },
        };
        (config, Some(of_file))
    };
    with_core(&config, out, async |core| {
        // The relay document is a list of one page: clap takes the page flags with the flag of a page only.
        out.pages(
            &args.page,
            |shown| shown.none().to_owned(),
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
            Shown::Readings(page) => page.next.as_ref(),
            Shown::Checks(page) => page.next.as_ref(),
            Shown::Nip11(page) => page.next.as_ref(),
        }
    }

    /// What to say where the list has nothing.
    fn none(&self) -> &'static str {
        match self {
            Shown::Relay(_) => "",
            Shown::Readings(_) => "no reading of this relay yet",
            Shown::Checks(_) => "no check of this relay in this time",
            Shown::Nip11(_) => "no NIP-11 document of this relay yet",
        }
    }

    pub(crate) fn text(&self, style: &Style, listing: &mut Listing) -> String {
        match self {
            Shown::Relay(doc) => render::relay::relay(doc, style),
            Shown::Readings(page) => render::relay::readings(page, style, listing),
            Shown::Checks(page) => render::relay::checks(page, style, listing),
            Shown::Nip11(page) => render::relay::nip11(page, style, listing),
        }
    }
}

/// What the relay document takes from the file of `-c`, and the address of its status row.
pub(crate) struct OfFile {
    auth: bool,
    own_hosts: OwnHosts,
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
        let relay = core
            .relay(url, budget)
            .await
            .map_err(|e| Failure::read(&e))?;
        let (collect, now) = if relay.live.is_some() {
            let now_ms = clock::now_ms();
            let own = file.own_hosts.hold(url);
            status::relay_now(&file.postgres_url, url, own, now_ms)
                .await
                .map_err(|e| Failure::store(&e))?
        } else {
            (None, None)
        };
        return Ok(Shown::Relay(Box::new(RelayShown {
            relay,
            now,
            collect,
            auth: file.auth,
        })));
    }
    let shown = if args.readings {
        let filter = ReadingFilter::default();
        core.readings(url, &filter, limit, cursor, budget)
            .await
            .map(|p| Shown::Readings(Box::new(p)))
    } else if args.checks {
        // A later page has the window of page 1, which was in order: now a span can count back to after a date.
        if cursor.is_none() {
            let now_ms = clock::now_ms();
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
    shown.map_err(|e| Failure::read(&e))
}

/// The items of one page, as the core takes them.
fn limit(page: &Page) -> u16 {
    page.limit.unwrap_or(DEFAULT_LIMIT)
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
    #[serde(rename = "relay")]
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

/// What the question of `relay block` prints of a relay.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub(crate) struct BlockPlan {
    /// How it stands by its last connection.
    pub(crate) now: Standing,
    /// Collect has a connection to it now.
    pub(crate) connected: bool,
    /// The events that it gave, by the count of the last night: they stay in the record. Null when they are not counted, and
    /// for an alias, whose events count under its relay.
    pub(crate) events: Option<u64>,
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
    #[serde(rename = "relay")]
    pub(crate) url: String,
    /// The number of the relay.
    pub(crate) relay_id: u32,
    /// `active` when the relay was so before its block, else `dormant`; the state that the relay kept when it was not
    /// `blocked`.
    pub(crate) state: RelayState,
    /// False when the relay was not `blocked`: nothing was written.
    pub(crate) changed: bool,
    /// What asks the relay next; null when nothing was written.
    pub(crate) next: Option<NextAsk>,
}

/// What asks a relay after its unblock. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NextAsk {
    /// Collect connects to it at its next read of the registry.
    Collect,
    /// The census checks it, within about a minute.
    Census,
    /// Nothing: `[collect] relays` is a list without it.
    NotListed,
    /// Nothing: `[collect] networks` does not hold its network.
    NetworkOff,
    /// Nothing: the role that would ask it does not run.
    NotRunning,
}

impl NextAsk {
    /// Of the relay `url` that is now `state`, by the `config` of this installation and the roles that run.
    fn of(url: &RelayUrl, state: RelayState, config: &Settings, askers: Askers) -> NextAsk {
        let is_listed = match config.measured() {
            lookup::Relays::Discovered => true,
            lookup::Relays::List(list) => list.contains(url),
        };
        if !is_listed {
            NextAsk::NotListed
        } else if !config.collect.networks.contains(&url.network()) {
            NextAsk::NetworkOff
        } else if state == RelayState::Active && config.collects() && askers.collect {
            NextAsk::Collect
        } else if askers.census {
            NextAsk::Census
        } else {
            NextAsk::NotRunning
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum UnblockFormat {
    #[serde(rename = "bigbrotr.relay.unblock/1")]
    V1,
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
        if args.dry_run || plan.was == EXCLUDED {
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
        changed: b.was != Was::Relay(RelayState::Excluded),
        was,
        dry_run: false,
        plan: None,
    };
    out.document(&doc, |style| block_text(&doc, style))
}

/// `was` of a relay that is blocked already, the word of `RelayState::Excluded`.
const EXCLUDED: &str = "excluded";
/// `was` of a URL with no row.
const UNKNOWN: &str = "unknown";

/// What `relay block` would end for `url`: nothing is written.
fn planned(url: &RelayUrl, dry_run: bool, out: &Out) -> Result<BlockDoc, u8> {
    // Which relays collect reads says nothing of a socket that is open now, so the file is not needed.
    from_core(&Settings::default(), out, async |core| {
        // a URL that waits for its first answer is no relay yet, and a person can block it
        let found = core.address(url, Budget::OPERATOR).await;
        let relay = found.map_err(|e| Failure::read(&e))?;
        let events = match &relay {
            Some(relay) if relay.state != RelayState::Alias => {
                let asked = RelayAsked::default();
                let all = core.one_relay(url, &asked, Budget::OPERATOR);
                let all = all.await.map_err(|e| Failure::read(&e))?;
                all.events.map(|events| events.total)
            }
            _ => None,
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
                now: r.now,
                connected: r.is_connected,
                events,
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
    // what nobody asks has no last answer
    let is_active = doc.was == render::form::word(&RelayState::Active);
    let state = match is_active {
        true => format!("{}, {}", doc.was, plan.now.state.words()),
        false => doc.was.clone(),
    };
    let sockets = match plan.connected {
        true => "collect closes its connections within a minute",
        false => "collect has no connection to it now",
    };
    let events = match plan.events {
        Some(events) => format!("Its {} events stay", render::form::thousands(events)),
        None => "What it gave stays".to_owned(),
    };
    format!(
        "Block {url} (relay {relay}, {state})?\n{sockets}.\nNobody asks it any more, and nothing new is stored from it.\n\
         {events} in the record.\n"
    )
}

fn block_text(doc: &BlockDoc, style: &Style) -> String {
    let relay = relay_line(&doc.url, doc.relay_id);
    if doc.was == EXCLUDED {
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
        "{} {relay} · blocked (was {})\n  collect closes its connections within a minute\n  undo: bigbrotr relay \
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

/// `relay unblock <relay>`: a `blocked` relay goes back, `active` when it was so before the block and else `dormant`,
/// with the same id, and is asked again at once, by the role that runs; a relay in another state is not written; a URL
/// that is no relay exits 4.
pub(crate) fn unblock(input: &str, global: &Global, out: &Out) -> u8 {
    let url = match relay_reference(input, out) {
        Ok(url) => url,
        Err(code) => return code,
    };
    let done = with_coordination(out, |c| async move {
        let unblocked = c.relay_unblock(&url, &Wall).await?;
        let askers = c.askers(clock::now()).await?;
        Ok((url, unblocked, askers))
    });
    let (url, unblocked, askers) = match done {
        Ok(done) => done,
        Err(code) => return code,
    };
    let (relay, state, changed) = match unblocked {
        Unblocked::Back(relay, state) => (relay, state, true),
        Unblocked::NotBlocked { relay, state } => (relay, state, false),
        Unblocked::NoRelay => return Failure::no_relay(&url).print(out),
    };
    let (config, _) = crate::settings_to_read(global);
    let doc = UnblockDoc {
        format: UnblockFormat::V1,
        ok: true,
        next: changed.then(|| NextAsk::of(&url, state, &config, askers)),
        url: url.as_str().to_owned(),
        relay_id: relay.0,
        state,
        changed,
    };
    out.document(&doc, |style| unblocked_text(&doc, style))
}

fn unblocked_text(doc: &UnblockDoc, style: &Style) -> String {
    let relay = relay_line(&doc.url, Some(doc.relay_id));
    let state = render::form::word(&doc.state);
    let (is, next) = match doc.next {
        None => {
            let ok = style.ok();
            return format!("{ok} {relay} · {state}, not blocked: nothing changed\n");
        }
        Some(NextAsk::Collect) => (
            BEING_CHECKED,
            "collect connects to it at its next read of the registry, within a minute",
        ),
        Some(NextAsk::Census) => (
            BEING_CHECKED,
            "the census checks it within about a minute, and its state is known a few minutes later",
        ),
        Some(NextAsk::NotListed) => (
            "unblocked",
            "nothing asks it: [collect] relays of bigbrotr.toml is a list without it",
        ),
        Some(NextAsk::NetworkOff) => (
            "unblocked",
            "nothing asks it: [collect] networks of bigbrotr.toml does not hold its network",
        ),
        Some(NextAsk::NotRunning) => (
            "unblocked",
            "it is checked once the census runs: bigbrotr status says why it does not",
        ),
    };
    format!("{} {relay} · {state} · {is}\n  {next}\n", style.ok())
}
