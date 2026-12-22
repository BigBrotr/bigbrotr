//! The relay commands of v0.3 (docs/spec/cli.md#relay): `relay list` and `relay show` read `store::lookup` and print
//! `bigbrotr.relays/1`, `bigbrotr.relay/1` and the pages of its sessions and checks; `relay add` validates in this
//! process (`add`); `relay block` and `relay unblock` write the user transitions of the store
//! (docs/spec/census.md#registry-writes); `relay normalize` writes nothing.

mod add;
mod normalize;
#[cfg(test)]
mod tests;

use bigbrotr_core::doc::{self as d, RelayState};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_store::chain::Wall;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::lookup::{self, CheckFilter, LookupError, RelayFilter, SessionFilter};
use bigbrotr_store::registry::{Unblocked, Was};
use bigbrotr_store::{Error, Store};
use schemars::JsonSchema;
use serde::Serialize;

pub(crate) use add::{AddDoc, command as add};
pub(crate) use normalize::{NormalizeDoc, command as normalize};

use crate::cli::args::{CheckType, Health, Network, Scope, Sort, State};
use crate::cli::{
    Action, Class, Confirm, Failure, Global, Out, RelayAliasArgs, RelayBlockArgs, RelayListArgs,
    RelayShowArgs, RelaySyncArgs, Style, relay_reference, shell_word,
};
use crate::config::{self, Relays};
use crate::render;
use crate::render::inert::inert_line;

/// The rows of a page when `--limit` is not given (docs/spec/api.md#conventions).
const PAGE: usize = 100;

/// What `[collect] relays` of the file of `-c` says of the relays: collect runs in every v0.3 installation (a
/// monitor-only installation comes with v0.5, docs/spec/census.md#scope).
fn collect(relays: &Relays) -> lookup::Collect {
    lookup::Collect {
        runs: true,
        relays: match relays {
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
) -> Result<(config::Config, config::Derived), u8> {
    crate::checked_file(
        global,
        config::seeds::Seeds::load(),
        out,
        &format!("{command} does not run"),
    )
}

/// `relay list`: one page of `bigbrotr.relays/1` (docs/spec/api.md#res-relays). The flags that this command
/// does not map to the lookup yet (`--socket`, `--requires`, `--candidates`) refuse, so no list says less than it was
/// asked.
pub(crate) fn list(args: &RelayListArgs, global: &Global, out: &Out) -> u8 {
    let unread = [
        (!args.socket.is_empty(), "relay list --socket"),
        (args.requires.is_some(), "relay list --requires"),
        (args.candidates, "relay list --candidates"),
    ];
    if let Some((_, what)) = unread.iter().find(|(asked, _)| *asked) {
        return Failure::unbuilt(what).print(out);
    }
    let (config, _) = match file(global, out, "relay list") {
        Ok(file) => file,
        Err(code) => return code,
    };
    let filter = filter(args);
    let limit = args.page.limit.map_or(PAGE, usize::from);
    let read = with_store(out, |store| async move {
        let doc = lookup::relays(
            &store,
            &collect(&config.relays),
            &filter,
            limit,
            args.page.cursor.as_deref(),
            crate::date::now_ms(),
        )
        .await
        .map_err(|e| refused(&e, None))?;
        Ok(doc)
    });
    match read {
        Ok(doc) => out.document(&doc, |style| render::relay::relays(&doc, style)),
        Err(code) => code,
    }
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
        socket: Vec::new(),
        network: args.network.iter().map(|n| network(*n)).collect(),
        nip: args.nip,
        software: args.software.clone(),
        requires: None,
        q: None,
        sort: match args.sort {
            Some(Sort::Events30d) | None => lookup::Sort::Events30d,
            Some(Sort::Url) => lookup::Sort::Url,
            Some(Sort::OpenMsP50) => lookup::Sort::OpenMsP50,
            Some(Sort::LastCheck) => lookup::Sort::LastCheck,
        },
    }
}

fn relay_state(s: State) -> RelayState {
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
        Health::Flaky => d::Health::Flaky,
        Health::Down => d::Health::Down,
        Health::Unknown => d::Health::Unknown,
    }
}

fn network(n: Network) -> d::Network {
    match n {
        Network::Clearnet => d::Network::Clearnet,
        Network::Tor => d::Network::Tor,
        Network::I2p => d::Network::I2p,
        Network::Loki => d::Network::Loki,
    }
}

/// What `relay show` read: the relay document, or a page of its sessions or of its checks.
#[derive(Debug)]
pub(crate) enum Shown {
    Relay(Box<d::RelayDoc>),
    Sessions(Box<d::SessionsDoc>),
    Checks(Box<d::ChecksDoc>),
}

/// `relay show <relay>`: `bigbrotr.relay/1`, or with `--sessions` and `--checks` a page under the relay
/// (docs/spec/api.md#res-relay). A URL that the registry does not hold exits 4.
pub(crate) fn show(args: &RelayShowArgs, global: &Global, out: &Out) -> u8 {
    let url = match relay_reference(&args.relay, out) {
        Ok(url) => url,
        Err(code) => return code,
    };
    // The file says which relays collect reads: only the relay document has that field.
    let relays = if args.sessions || args.checks {
        None
    } else {
        match file(global, out, "relay show") {
            Ok((config, _)) => Some(config.relays),
            Err(code) => return code,
        }
    };
    let read = with_store(out, |store| async move {
        shown(&store, &url, args, relays.as_ref(), crate::date::now_ms()).await
    });
    match read {
        Ok(shown) => print_shown(&shown, out),
        Err(code) => code,
    }
}

/// The document of `relay show` with `args`, at `now_ms`; `relays` is `[collect] relays` for the relay document.
pub(crate) async fn shown(
    store: &Store,
    url: &RelayUrl,
    args: &RelayShowArgs,
    relays: Option<&Relays>,
    now_ms: i64,
) -> Result<Shown, Failure> {
    let limit = args.page.limit.map_or(PAGE, usize::from);
    let cursor = args.page.cursor.as_deref();
    // No check is older than 1970.
    let second = |ms: i64| u64::try_from(ms.div_euclid(1000)).unwrap_or(0);
    let shown = if args.sessions {
        lookup::sessions(store, url, &SessionFilter::default(), limit, cursor)
            .await
            .map(|p| Shown::Sessions(Box::new(p)))
    } else if args.checks {
        let filter = CheckFilter {
            kind: args.check_type.map(|t| match t {
                CheckType::Open => d::CheckType::Open,
                CheckType::Read => d::CheckType::Read,
            }),
            since: args.since.map(|t| second(t.first_ms(now_ms))),
            until: args.until.map(|t| second(t.last_ms(now_ms))),
        };
        lookup::checks(store, url, &filter, limit, cursor)
            .await
            .map(|p| Shown::Checks(Box::new(p)))
    } else {
        let relays = relays.unwrap_or(&Relays::Discovered);
        lookup::relay(store, url, &collect(relays), now_ms)
            .await
            .map(|r| Shown::Relay(Box::new(r)))
    };
    shown.map_err(|e| refused(&e, Some(url)))
}

pub(crate) fn print_shown(shown: &Shown, out: &Out) -> u8 {
    match shown {
        Shown::Relay(doc) => out.document(doc.as_ref(), |style| render::relay::relay(doc, style)),
        Shown::Sessions(doc) => {
            out.document(doc.as_ref(), |style| render::relay::sessions(doc, style))
        }
        Shown::Checks(doc) => out.document(doc.as_ref(), |style| render::relay::checks(doc, style)),
    }
}

/// The failure of a lookup; `url` is the relay that the command named.
fn refused(e: &LookupError, url: Option<&RelayUrl>) -> Failure {
    match e {
        LookupError::NoRelay => Failure::not_found(
            "not found: no relay with this URL in the registry".into(),
            url.map_or_else(String::new, |u| {
                format!("{} is no relay of the registry", inert_line(u.as_str()))
            }),
            vec![match url {
                Some(u) => format!("bigbrotr relay add {}", shell_word(u.as_str())),
                None => "bigbrotr relay list --scope known".into(),
            }],
        ),
        LookupError::Cursor => Failure::new(
            Class::Usage,
            "cursor-filter-mismatch",
            "the cursor is not one of this list".into(),
            400,
            "a cursor holds the filter of its list: give the filters of the page that printed it"
                .into(),
            vec!["run the command again without --cursor".into()],
        ),
        LookupError::Store(e) => Failure::store(e),
        _ => Failure::internal("a lookup gave no document".into(), e.to_string()),
    }
}

/// Runs `work` on a store of the engines of the environment; `Err` is the exit code after the problem.
fn with_store<T, F, Fut>(out: &Out, work: F) -> Result<T, u8>
where
    F: FnOnce(Store) -> Fut,
    Fut: std::future::Future<Output = Result<T, Failure>>,
{
    let ((ch, pg), runtime) = crate::engines_and_runtime(out)?;
    runtime
        .block_on(async {
            let store = Store::connect(&ch, &pg)
                .await
                .map_err(|e| Failure::store(&e))?;
            work(store).await
        })
        .map_err(|failure| failure.print(out))
}

/// Runs `work` on a coordination connection of `BIGBROTR_POSTGRES_URL`: a user transition writes PostgreSQL only.
fn with_coordination<T, F, Fut>(out: &Out, work: F) -> Result<T, u8>
where
    F: FnOnce(Coordination) -> Fut,
    Fut: std::future::Future<Output = Result<T, Error>>,
{
    let ((_, pg), runtime) = crate::engines_and_runtime(out)?;
    runtime
        .block_on(async { work(Coordination::connect(&pg).await?).await })
        .map_err(|e| out.problem(&crate::store_problem(&e), crate::store_exit(&e)))
}

/// `bigbrotr.relay.block/1`: the relay that `relay block` wrote, and what it was; with `dry_run`, what it would end.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct BlockDoc {
    pub(crate) format: BlockFormat,
    pub(crate) ok: bool,
    pub(crate) url: String,
    /// The relay number; null with `dry_run` for a URL that is no relay yet.
    pub(crate) relay: Option<u32>,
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
    pub(crate) health: d::Health,
    /// The sockets that collect has open to the relay, live and history.
    pub(crate) sockets: u32,
    /// The copies that the relay sent in all its sessions: they stay in the record.
    pub(crate) copies: u64,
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
    pub(crate) relay: u32,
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

/// `relay alias <url> --of <url>|--none`: the user's decision on an address. This build reads its URLs and does not
/// write the decision yet.
pub(crate) fn alias(args: &RelayAliasArgs) -> Result<u8, Failure> {
    crate::cli::relay_url(&args.url)?;
    args.of.as_deref().map(crate::cli::relay_url).transpose()?;
    Err(Failure::unbuilt("relay alias"))
}

/// `relay sync <relay>` with one window: this build reads its arguments and does not queue the job yet.
pub(crate) fn sync(args: &RelaySyncArgs, out: &Out) -> u8 {
    let (since, until) = args.window().unzip();
    if let Err(failure) = crate::read::starts_before_end(since, until, ["since", "until"]) {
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
        let asked = action.ask(out, |_| question(&plan), "Type the host to confirm: ");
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
        relay: Some(b.relay.0),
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
    with_store(out, |store| async move {
        // Which relays collect reads says nothing of a socket that is open now, so the file is not needed.
        let collect = collect(&Relays::Discovered);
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
            relay: relay.as_ref().map(|r| r.relay_id),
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
                copies: r.copies.total,
            }),
        })
    })
}

/// The lines above the prompt of `relay block` (docs/spec/cli.md#relay).
fn question(doc: &BlockDoc) -> String {
    let url = inert_line(&doc.url);
    let (Some(relay), Some(plan)) = (doc.relay, doc.plan) else {
        return format!(
            "Block {url} (no relay of the registry)?\nIt enters the registry as blocked, so discovery skips it.\n"
        );
    };
    // The health words are of an active relay only.
    let state = if doc.was == render::form::word(&RelayState::Active) {
        format!("{}, {}", doc.was, render::form::word(&plan.health))
    } else {
        doc.was.clone()
    };
    let sockets = match plan.sockets {
        0 => "collect has no socket to it".to_owned(),
        1 => "collect closes its socket at its next registry read".to_owned(),
        n => format!("collect closes its {n} sockets at its next registry read"),
    };
    format!(
        "Block {url} (relay {relay}, {state})?\n{sockets}.\ncensus stops checking it; nothing new is stored from it.\n\
         Its {} copies in all sessions stay in the record.\n",
        render::form::thousands(plan.copies)
    )
}

fn block_text(doc: &BlockDoc, style: &Style) -> String {
    let relay = relay_line(&doc.url, doc.relay);
    if doc.was == BLOCKED {
        return format!(
            "{} {relay} · blocked already: nothing changed\n",
            style.ok()
        );
    }
    let command = shell_word(&doc.url);
    if doc.dry_run {
        return format!(
            "{}dry run: nothing was changed. To block it: bigbrotr relay block {command}\n",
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
        relay: relay.0,
        state,
        changed,
    };
    out.document(&doc, |style| unblocked_text(&doc, style))
}

fn unblocked_text(doc: &UnblockDoc, style: &Style) -> String {
    let relay = relay_line(&doc.url, Some(doc.relay));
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
