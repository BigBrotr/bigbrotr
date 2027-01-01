//! The relay commands (docs/spec/cli.md#relay): `relay add` validates in this process (`add`); `relay block`, `relay unblock` and `relay alias` (`alias`)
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
use bigbrotr_core::doc::RelayState;
use bigbrotr_core::relay_state::BEING_CHECKED;
use bigbrotr_core::shell_word;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_pages::things::Standing;
use bigbrotr_query::{Budget, RelayAsked};
use bigbrotr_store::Error;
use bigbrotr_store::chain::Wall;
use bigbrotr_store::coordination::{Askers, Coordination};
use bigbrotr_store::lookup;
use bigbrotr_store::registry::{Unblocked, Was};
use schemars::JsonSchema;
use serde::Serialize;

pub(crate) use add::{AddDoc, command as add};
pub(crate) use alias::{AliasDoc, command as alias};
pub(crate) use discover::{DiscoverDoc, command as discover};
pub(crate) use normalize::{NormalizeDoc, command as normalize};
pub(crate) use sync::{SyncDoc, command as sync};

use crate::cli::{
    Action, Confirm, Failure, Global, Out, RelayBlockArgs, RelayCmd, Style, relay_reference,
};
use crate::read::from_core;
use crate::render;
use crate::render::inert::inert_line;
use crate::settings::Settings;
use crate::settings::fit::Fit;

/// What the settings say of collect: whether it runs, and on which relays.
pub(crate) fn collect(config: &Settings) -> lookup::Collect {
    lookup::Collect {
        runs: config.collects(),
        relays: config.measured(),
        networks: config.collect.networks.clone(),
        own_hosts: config.machine.own_hosts.clone(),
    }
}

/// The commands that change what this installation does with a relay.
pub(crate) fn command(cmd: RelayCmd, global: &Global, out: &Out) -> u8 {
    match cmd {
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
