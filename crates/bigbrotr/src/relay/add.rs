//! `relay add <url>… [--file F|-]` (docs/spec/cli.md#relay): each address is asked now, in this process, with the first
//! question of collect (`collect::names`), and what it answers is written as collect writes it: an answer in words of
//! the protocol makes a relay of it, and any other address waits with those that events name, for its next turn.
//!
//! Pace: a list of more than one URL opens one connection every gap of the part of the host's pace that is not that of
//! collect, so a list of thousands of URLs never opens them at once; one URL waits for no turn. The URLs of one host go
//! one after the other, `GAP` apart, at most `PARALLEL` hosts at once.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::clock;
use bigbrotr_core::doc::RelayState;
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::url::{Network, RelayUrl, reference};
use bigbrotr_net::dial::{DialError, Guard, Resolve};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::APPLY;
use bigbrotr_store::{Error, engine_hosts};
use schemars::JsonSchema;
use serde::Serialize;
use tokio::sync::{Mutex, Semaphore};
use tokio::task::JoinSet;
use tokio::time::{Interval, MissedTickBehavior};

use super::check::{Host, Line, NoClass, admitted, refused};
use super::normalize::rejection;
use crate::cli::{COPY_OR_GIVE, Failure, Global, Out, RelayAddArgs, Style, out_of_sight};
use crate::collect::names::{self, Told};
use crate::date::unix_ms;
use crate::host::{Resolver, engine_addresses, in_cli_service, no_address, tor_proxy};
use crate::login::User;
use crate::render::form::{count, first_width, second, word};
use crate::render::inert::{inert, inert_line};
use crate::settings::value::Relays;

/// The hosts that are asked at once.
const PARALLEL: usize = 200;
/// Between two URLs of one host.
const GAP: Duration = Duration::from_secs(1);
/// Collect asks a URL that is being asked here so much later, if this process ends first.
const HOLD: Duration = Duration::from_secs(600);

/// `bigbrotr.relay.add/1`: the result of each URL, the counts, and the lines to add to a `[collect] relays` list.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct AddDoc {
    pub(crate) format: AddFormat,
    /// No URL was rejected by the URL rules.
    pub(crate) ok: bool,
    /// One item per URL given, in their order.
    pub(crate) items: Vec<AddItem>,
    /// How many URLs had each result.
    pub(crate) counts: Counts,
    /// With a list in `[collect] relays`, collect does not read the registry for new relays: the file and its list,
    /// and the URLs to add to it. Null with `"discovered"`.
    pub(crate) listed: Option<Listed>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum AddFormat {
    #[serde(rename = "bigbrotr.relay.add/1")]
    V1,
}

/// One URL of `relay add`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct AddItem {
    /// As given.
    pub(crate) input: String,
    /// The canonical form; null when rejected.
    #[serde(rename = "relay")]
    pub(crate) url: Option<String>,
    pub(crate) result: AddResult,
    /// The relay id of a URL that is a relay of the registry.
    pub(crate) relay_id: Option<u32>,
    /// `active` for an added relay; the state of a known one.
    pub(crate) state: Option<RelayState>,
    /// `rejected`: the URL rule and why; `failed`: how it failed; `waiting`: why it was not asked.
    pub(crate) reason: Option<String>,
    /// When collect asks it again, if it runs.
    pub(crate) next_attempt_ms: Option<i64>,
}

/// What became of one URL. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AddResult {
    /// It answered as a relay does: it is one from now on.
    Added,
    /// A relay of the registry: nothing was written.
    Known,
    /// It was not asked, or the fault is one of this host (a pause, the budget of its host spent, a network that the
    /// file does not hold): collect asks it later.
    Waiting,
    /// It gave no answer of a relay: collect asks it again, ever more rarely.
    Failed,
    /// Refused by the URL rules: nothing was written.
    Rejected,
    /// The same canonical URL as an earlier item.
    Repeated,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct Counts {
    /// The URLs that are relays now.
    pub(crate) added: u64,
    /// The URLs that were relays already.
    pub(crate) known: u64,
    /// The URLs that wait for their check.
    pub(crate) waiting: u64,
    /// The URLs that gave no answer of a relay; they stay known, and collect asks them again.
    pub(crate) failed: u64,
    /// The URLs that the URL rules reject.
    pub(crate) rejected: u64,
    /// The URLs that were given twice.
    pub(crate) repeated: u64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct Listed {
    /// The file of `-c`.
    pub(crate) file: String,
    /// The URLs of its list.
    pub(crate) relays: u64,
    /// The URLs that entered the registry now and that the list does not hold.
    pub(crate) add: Vec<String>,
}

/// The command: exit 0, or 3 when at least one URL was rejected; 2 with an error in the settings or a
/// file of URLs that cannot be read, before any write or dial.
pub(crate) fn command(args: &RelayAddArgs, global: &Global, out: &Out) -> u8 {
    let (config, _) = match super::file(global, out, "relay add") {
        Ok(file) => file,
        Err(code) => return code,
    };
    let inputs = match inputs(args) {
        Ok(inputs) => inputs,
        Err(failure) => return failure.print(out),
    };
    let tor = match tor_proxy(&config) {
        Ok(tor) => tor,
        Err(failure) => return failure.print(out),
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(User::Reader, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let hosts = match engine_hosts(&ch, &pg) {
        Ok(hosts) => hosts,
        Err(e) => return Failure::store(&e).print(out),
    };
    let items = runtime.block_on(async {
        let resolver = Resolver::new().map_err(|e| {
            Failure::internal("the DNS resolver does not start".into(), e.to_string())
        })?;
        // Step 8 of the dial guard: no relay is dialled before every address of the engines is known.
        let engines = engine_addresses(&hosts, &resolver, Duration::ZERO)
            .await
            .map_err(|host| no_address(&host, "relay add"))?;
        let pg = Coordination::connect(&pg).await;
        let asks = Asks {
            guard: config.guard(engines, tor),
            resolver,
            pg: pg.map_err(|e| Failure::store(&e))?,
            own_hosts: config.machine.own_hosts.clone(),
            collects: config.collects(),
            pace: pace(
                inputs.len(),
                bigbrotr_core::path::census_gap(config.machine.new_connections_per_second.0),
            ),
        };
        run(&inputs, Arc::new(asks))
            .await
            .map_err(|e| Failure::store(&e))
    });
    let items = match items {
        Ok(items) => items,
        Err(failure) => return failure.print(out),
    };
    let doc = document(items, &config.collect.relays, &global.own());
    match out.document(&doc, |style| text(&doc, style)) {
        0 if !doc.ok => 3,
        code => code,
    }
}

/// What one run asks with.
pub(crate) struct Asks<R> {
    pub(crate) guard: Guard,
    pub(crate) resolver: R,
    pub(crate) pg: Coordination,
    pub(crate) own_hosts: OwnHosts,
    /// collect runs, and a URL whose host has a relay counts in the row of that relay, whose live socket keeps its part.
    pub(crate) collects: bool,
    /// The turns of a list; `None`: no turn.
    pub(crate) pace: Option<Mutex<Interval>>,
}

/// The turns of `urls` URLs, `gap` apart; one URL waits for none.
pub(crate) fn pace(urls: usize, gap: Duration) -> Option<Mutex<Interval>> {
    (urls > 1 && !gap.is_zero()).then(|| {
        let mut turns = tokio::time::interval(gap);
        turns.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Mutex::new(turns)
    })
}

/// The URLs of the arguments, then the lines of `--file` (`-`: stdin): one URL a line, blank lines and lines that
/// start with `#` left out, the text after the URL (a comment of a seed list) too.
pub(crate) fn inputs(args: &RelayAddArgs) -> Result<Vec<String>, Failure> {
    let mut all = args.urls.clone();
    if let Some(file) = &args.file {
        let text = read_file(file).map_err(|e| {
            Failure::usage(
                "the file of URLs cannot be read".into(),
                match out_of_sight(in_cli_service(), file, COPY_OR_GIVE) {
                    Some(why) => format!("{}: {e}; nothing was written\n{why}", file.display()),
                    None => format!("{}: {e}; nothing was written", file.display()),
                },
                vec!["give a readable UTF-8 file of URLs, one a line".into()],
            )
        })?;
        all.extend(
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .filter_map(|l| l.split_whitespace().next())
                .map(str::to_owned),
        );
    }
    if all.is_empty() {
        return Err(Failure::usage(
            "relay add got no URL".into(),
            "the file of URLs holds no URL; nothing was written".into(),
            vec!["bigbrotr relay add <url>…".into()],
        ));
    }
    Ok(all)
}

fn read_file(file: &Path) -> std::io::Result<String> {
    if file.as_os_str() == "-" {
        let mut text = String::new();
        std::io::stdin().lock().read_to_string(&mut text)?;
        Ok(text)
    } else {
        std::fs::read_to_string(file)
    }
}

/// Asks each URL of `inputs`: one item per input, in order. `Err` at the first write that fails; what was told before it
/// is written.
pub(crate) async fn run<R: Resolve + Send + Sync + 'static>(
    inputs: &[String],
    asks: Arc<Asks<R>>,
) -> Result<Vec<AddItem>, Error> {
    let mut items: Vec<Option<AddItem>> = vec![None; inputs.len()];
    let mut seen = HashSet::new();
    let mut by_host: BTreeMap<String, Vec<(usize, String, RelayUrl)>> = BTreeMap::new();
    for (i, input) in inputs.iter().enumerate() {
        match reference(input) {
            Err(e) => {
                items[i] = Some(AddItem {
                    reason: Some(rejection(e)),
                    ..item(input, None, AddResult::Rejected)
                });
            }
            Ok(url) if asks.guard.is_own(&url) => {
                items[i] = Some(AddItem {
                    reason: Some("the archive relay of this installation, [serve] url".into()),
                    ..item(input, Some(&url), AddResult::Rejected)
                });
            }
            Ok(url) if !seen.insert(url.as_str().to_owned()) => {
                items[i] = Some(item(input, Some(&url), AddResult::Repeated));
            }
            Ok(url) => {
                by_host
                    .entry(url.host().to_owned())
                    .or_default()
                    .push((i, input.clone(), url))
            }
        }
    }
    // A task per host, at most `PARALLEL` of them at work.
    let room = Arc::new(Semaphore::new(PARALLEL));
    let mut hosts = JoinSet::new();
    for urls in by_host.into_values() {
        let (asks, room) = (Arc::clone(&asks), Arc::clone(&room));
        hosts.spawn(async move {
            // The semaphore is never closed.
            let _place = room.acquire_owned().await;
            asks.host(urls).await
        });
    }
    while let Some(done) = hosts.join_next().await {
        let done = done.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));
        for (i, item) in done? {
            items[i] = Some(item);
        }
    }
    Ok(items.into_iter().flatten().collect())
}

fn item(input: &str, url: Option<&RelayUrl>, result: AddResult) -> AddItem {
    AddItem {
        input: input.to_owned(),
        url: url.map(|u| u.as_str().to_owned()),
        result,
        relay_id: None,
        state: None,
        reason: None,
        next_attempt_ms: None,
    }
}

impl<R: Resolve + Sync> Asks<R> {
    /// The URLs of one host, one after the other, `GAP` apart after one that was dialled.
    async fn host(
        &self,
        urls: Vec<(usize, String, RelayUrl)>,
    ) -> Result<Vec<(usize, AddItem)>, Error> {
        let mut done = Vec::with_capacity(urls.len());
        let mut dialed = false;
        for (i, input, url) in urls {
            if dialed {
                tokio::time::sleep(GAP).await;
            }
            let (item, dial) = self.one(&input, &url).await?;
            dialed = dial;
            done.push((i, item));
        }
        Ok(done)
    }

    /// One URL, and whether it was dialled.
    async fn one(&self, input: &str, url: &RelayUrl) -> Result<(AddItem, bool), Error> {
        let base = |result| item(input, Some(url), result);
        let now = clock::now();
        if let Some((row, _)) = self.pg.url_host(url, now).await?
            && let Some(relay) = row.of(url)
        {
            let known = AddItem {
                relay_id: Some(relay.0),
                state: Some(row.state),
                ..base(AddResult::Known)
            };
            return Ok((known, false));
        }
        let held = now + HOLD;
        let waits = |reason: &str| AddItem {
            reason: Some(reason.to_owned()),
            next_attempt_ms: Some(unix_ms(held)),
            ..base(AddResult::Waiting)
        };
        let due = self.pg.name_by_hand(url, now, held).await?;
        // The URL reads back as it is, so it has a row.
        let Some(due) = due else {
            return Ok((waits("it was taken away meanwhile"), false));
        };
        if let Some(pace) = &self.pace {
            pace.lock().await.tick().await;
        }
        let here = Host {
            own: self.own_hosts.hold(url),
            collects: self.collects,
        };
        let row = match admitted(&self.pg, url, clock::now(), here).await? {
            Ok(row) => row,
            Err(NoClass::Paused(_)) => {
                return Ok((waits("no dial: its host is in a pause"), false));
            }
            Err(_) => {
                let why = "no dial: the budget of new connections of its host is spent";
                return Ok((waits(why), false));
            }
        };
        let line = Line::new();
        let look = line.look(url, &self.guard, &self.resolver).await;
        if let Some(row) = row {
            let refused = refused(&look).map(|(refusal, _)| refusal);
            line.count(&self.pg, (row, url), refused).await;
        }
        let item = match names::told(&self.pg, &due, &look, clock::now()).await? {
            Told::Relay(relay) => AddItem {
                relay_id: Some(relay.0),
                state: Some(RelayState::Active),
                ..base(AddResult::Added)
            },
            Told::Waits { reason, next_at } => AddItem {
                reason: Some(reason),
                next_attempt_ms: Some(unix_ms(next_at)),
                ..base(AddResult::Failed)
            },
            Told::Nothing => match look.outcome.as_ref().err().map(|u| &u.reason) {
                Some(DialError::NotApplicable) => {
                    let why = match url.network() {
                        Network::Tor => "no dial: [collect] networks does not hold \"tor\"",
                        _ => "no dial: this network comes with a later release",
                    };
                    return Ok((waits(why), false));
                }
                _ => waits("it was not reached, and the fault is one of this host"),
            },
        };
        Ok((item, true))
    }
}

/// The document of `items` for the file `file` whose `[collect] relays` is `relays`.
pub(crate) fn document(items: Vec<AddItem>, relays: &Relays, file: &Path) -> AddDoc {
    let mut counts = Counts::default();
    for i in &items {
        let n = match i.result {
            AddResult::Added => &mut counts.added,
            AddResult::Known => &mut counts.known,
            AddResult::Waiting => &mut counts.waiting,
            AddResult::Failed => &mut counts.failed,
            AddResult::Rejected => &mut counts.rejected,
            AddResult::Repeated => &mut counts.repeated,
        };
        *n += 1;
    }
    let listed = match relays {
        Relays::Discovered => None,
        Relays::Listed(list) => Some(Listed {
            file: file.display().to_string(),
            relays: u64::try_from(list.len()).unwrap_or(u64::MAX),
            add: items
                .iter()
                .filter(|i| match i.result {
                    AddResult::Added => true,
                    AddResult::Known => i.state != Some(RelayState::Excluded),
                    _ => false,
                })
                .filter_map(|i| i.url.clone())
                .filter(|u| !list.iter().any(|l| l.as_str() == u))
                .collect(),
        }),
    };
    AddDoc {
        format: AddFormat::V1,
        ok: counts.rejected == 0,
        items,
        counts,
        listed,
    }
}

/// One line per URL, the counts, and the lines to add to a `[collect] relays` list.
pub(crate) fn text(doc: &AddDoc, style: &Style) -> String {
    let mut s = String::new();
    let shown = doc
        .items
        .iter()
        .map(|i| i.url.as_deref().unwrap_or(&i.input));
    let width = first_width(shown, style);
    for i in &doc.items {
        let shown = match &i.url {
            Some(url) => inert_line(url),
            None => inert(&i.input),
        };
        let next = |what: &str| {
            i.next_attempt_ms.map_or_else(
                || format!("{what} later"),
                |t| format!("{what} at {} UTC", second(t)),
            )
        };
        let reason = i.reason.as_deref().map(inert_line).unwrap_or_default();
        let unread = doc
            .listed
            .as_ref()
            .is_some_and(|l| l.add.iter().any(|u| i.url.as_ref() == Some(u)));
        let unread = if unread {
            " · not read: the file names its relays"
        } else {
            ""
        };
        let (mark, said) = match i.result {
            AddResult::Added => (
                style.ok(),
                match unread {
                    "" => format!("it answers: relay {}", i.relay_id.unwrap_or_default()),
                    _ => format!(
                        "it answers: relay {}{unread}",
                        i.relay_id.unwrap_or_default()
                    ),
                },
            ),
            AddResult::Known => (
                "·".to_owned(),
                format!(
                    "already known: relay {}, {}{}{unread}",
                    i.relay_id.unwrap_or_default(),
                    i.state.map(|s| word(&s)).unwrap_or_default(),
                    if i.state == Some(RelayState::Excluded) {
                        " (bigbrotr relay unblock to read it again)"
                    } else {
                        ""
                    }
                ),
            ),
            AddResult::Waiting => (
                "·".to_owned(),
                format!("waiting: {reason} · {}", next("next attempt")),
            ),
            AddResult::Failed => (
                style.fail(),
                format!(
                    "no answer of a relay: {reason} · {}",
                    next("collect asks it again")
                ),
            ),
            AddResult::Rejected => (style.fail(), format!("rejected: {reason}")),
            AddResult::Repeated => (
                "·".to_owned(),
                "repeated: the same URL as a line before".to_owned(),
            ),
        };
        if style.tty {
            s.push_str(&format!("{mark} {shown:<width$} {said}\n"));
        } else {
            s.push_str(&format!("{shown}\t{}\t{said}\n", word(&i.result)));
        }
    }
    if !style.tty {
        return s;
    }
    let c = &doc.counts;
    let mut parts = vec![
        format!("{} added", count(style, c.added)),
        format!("{} known", count(style, c.known)),
    ];
    for (n, what) in [
        (c.waiting, "waiting"),
        (c.failed, "failed"),
        (c.repeated, "repeated"),
    ] {
        if n > 0 {
            parts.push(format!("{} {what}", count(style, n)));
        }
    }
    parts.push(format!("{} rejected", count(style, c.rejected)));
    s.push_str(&parts.join(" · "));
    s.push('\n');
    if let Some(l) = doc.listed.as_ref().filter(|l| !l.add.is_empty()) {
        let (noun, line) = if l.add.len() == 1 {
            ("this relay", "this line")
        } else {
            ("these relays", "these lines")
        };
        s.push_str(&format!(
            "{} collect reads [collect] relays in {}, a list of {} URLs. To collect {noun},\n  add {line} to \
             that list:\n",
            style.attention(),
            inert_line(&l.file),
            count(style, l.relays)
        ));
        for url in &l.add {
            s.push_str(&format!("    \"{}\",\n", inert_line(url)));
        }
        s.push_str(&format!("  then: {APPLY}\n"));
    }
    s
}
