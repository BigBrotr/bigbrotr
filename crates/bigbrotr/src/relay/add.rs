//! `relay add <url>… [--file F|-]` (docs/spec/cli.md#relay, docs/spec/census.md#validation): each URL becomes a
//! candidate with source `operator` (`Coordination::relay_add`), then its first attempt runs in this process with the
//! one validation of the census (`bigbrotr_census::validate::attempt`: the shared budget, then steps 1 to 3), and
//! its result is written as the census writes it (`Coordination::relay_added`). The census makes every later attempt.
//!
//! Pace: a list of more than one URL opens its connections one every census gap of `[resources]
//! new_connections_per_second` (`Net::new` paces the one table of the process, docs/spec/census.md#pace, rule 6), so
//! a list of thousands of URLs never opens them at once beside collect and the census; one URL waits for no turn. The
//! URLs of one host go one after the other, `CLI_GAP` apart, at most `PARALLEL` hosts at once, as in a pass of the
//! census. The wait for a turn is outside the timeouts of an attempt (`net::dial`), so no attempt fails for it.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_census::checks::{CLI_GAP, Net, PARALLEL};
use bigbrotr_census::validate::{self, Outcome};
use bigbrotr_core::clock;
use bigbrotr_core::doc::RelayState;
use bigbrotr_core::path::census_gap;
use bigbrotr_core::url::{Network, RelayUrl, reference};
use bigbrotr_jobs::io::in_cli_service;
use bigbrotr_net::addr::{Clock, Table, TokioClock};
use bigbrotr_net::dial::{Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_store::chain::{self, Wall};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::APPLY;
use bigbrotr_store::registry::{ADD_HOLD, Added, Validation};
use bigbrotr_store::{Error, engine_hosts};
use schemars::JsonSchema;
use serde::Serialize;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::normalize::rejection;
use crate::cli::{COPY_OR_GIVE, Failure, Global, Out, RelayAddArgs, Style, out_of_sight};
use crate::config::Relays;
use crate::date::unix_ms;
use crate::host::{Resolver, engine_addresses, no_address, tor_proxy};
use crate::login::User;
use crate::render::form::{count, first_width, second, word};
use crate::render::inert::{inert, inert_line};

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
    /// `rejected`: the URL rule and why; `failed`: the reason word of the attempt, as `last_reason`; `waiting`: why
    /// the attempt did not count.
    pub(crate) reason: Option<String>,
    /// When the census makes the next attempt, when this process knows it.
    pub(crate) next_attempt_ms: Option<i64>,
}

/// What became of one URL. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AddResult {
    /// The attempt passed: the relay is `active`, health `unknown`.
    Added,
    /// A relay of the registry: nothing was written.
    Known,
    /// A candidate whose attempt did not count (a refused answer, a pause, the budget of its host spent, a
    /// network that the file does not hold): the census tries it later.
    Waiting,
    /// A candidate whose attempt failed: the census tries it again on the ladder.
    Failed,
    /// Refused by the URL rules: nothing was written.
    Rejected,
    /// The same canonical URL as an earlier item.
    Repeated,
    /// Another writer changed the URL during the attempt (`relay block`, a listed URL), or a census attempt counted
    /// meanwhile: the attempt wrote nothing.
    Taken,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct Counts {
    /// The URLs that are relays now.
    pub(crate) added: u64,
    /// The URLs that were relays already.
    pub(crate) known: u64,
    /// The URLs that wait for their check.
    pub(crate) waiting: u64,
    /// The URLs whose check failed; they stay candidates.
    pub(crate) failed: u64,
    /// The URLs that the URL rules reject.
    pub(crate) rejected: u64,
    /// The URLs that were given twice.
    pub(crate) repeated: u64,
    /// The URLs that another command is checking.
    pub(crate) taken: u64,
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

/// The command: exit 0, or 3 when at least one URL was rejected; 2 with a file of `-c` that `config check` refuses or
/// a file of URLs that cannot be read, before any write or dial (docs/spec/cli.md#exit-codes).
pub(crate) fn command(args: &RelayAddArgs, global: &Global, out: &Out) -> u8 {
    let (config, derived) = match super::file(global, out, "relay add") {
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
        let clock: Arc<dyn Clock> = Arc::new(TokioClock::default());
        let connect = |pg: String| async move {
            Coordination::connect(&pg)
                .await
                .map_err(|e| Failure::store(&e))
        };
        let coordination = connect(pg.clone()).await?;
        // The path carries both roles and this command.
        let kept = coordination.path(clock::now_ms()).await;
        let pace = kept
            .map_err(|e| Failure::store(&e))?
            .pace(derived.new_connections_per_second);
        let net = net(
            config.guard(engines, tor),
            resolver,
            clock,
            coordination,
            (inputs.len(), census_gap(pace), derived.collects),
        )
        .with_own_hosts(config.own_hosts.clone());
        let writes = connect(pg).await?;
        run(&inputs, Arc::new(net), Arc::new(writes), Arc::new(Wall))
            .await
            .map_err(|e| Failure::store(&e))
    });
    let items = match items {
        Ok(items) => items,
        Err(failure) => return failure.print(out),
    };
    let doc = document(items, &config.relays, &global.config);
    match out.document(&doc, |style| text(&doc, style)) {
        0 if !doc.ok => 3,
        code => code,
    }
}

/// The dialer of `relay add` for `urls` URLs: a table paced at `census_gap` (the census part of the pace of the host) for
/// a list, and with no pace for one URL, which waits for no turn. `collects`: collect runs, and a URL whose host has a
/// relay counts in the row of that relay, whose live socket keeps its part.
pub(crate) fn net<R: Resolve>(
    guard: Guard,
    resolver: R,
    clock: Arc<dyn Clock>,
    coordination: Coordination,
    (urls, census_gap, collects): (usize, Duration, bool),
) -> Net<R> {
    let gap = if urls > 1 { census_gap } else { Duration::ZERO };
    let table = Table::new(Arc::clone(&clock), &NetMetrics::default());
    Net::new(guard, resolver, table, clock, coordination, gap).beside_live(collects)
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

/// The first attempt of each URL of `inputs` on `net`, written with `writes`, at the times of `clock`: one item per
/// input, in order. `Err` at the first write that fails; the attempts that ended before it are written.
pub(crate) async fn run<R: Resolve + Send + Sync + 'static>(
    inputs: &[String],
    net: Arc<Net<R>>,
    writes: Arc<Coordination>,
    clock: Arc<dyn chain::Clock>,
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
            Ok(url) if net.is_own(&url) => {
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
        let (net, writes, clock, room) = (
            Arc::clone(&net),
            Arc::clone(&writes),
            Arc::clone(&clock),
            Arc::clone(&room),
        );
        hosts.spawn(async move {
            // The semaphore is never closed.
            let _place = room.acquire_owned().await;
            host(&net, &writes, clock.as_ref(), urls).await
        });
    }
    while let Some(done) = hosts.join_next().await {
        let done = done.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));
        for (i, item) in done? {
            items[i] = Some(item);
        }
    }
    net.write_asks().await;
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

/// The URLs of one host, one after the other, `CLI_GAP` apart after an attempt that dialled.
async fn host<R: Resolve + Sync>(
    net: &Net<R>,
    writes: &Coordination,
    clock: &dyn chain::Clock,
    urls: Vec<(usize, String, RelayUrl)>,
) -> Result<Vec<(usize, AddItem)>, Error> {
    let mut done = Vec::with_capacity(urls.len());
    let mut dialed = false;
    for (i, input, url) in urls {
        if dialed {
            let gap = i64::try_from(CLI_GAP.as_millis()).unwrap_or(i64::MAX);
            clock.until(clock.now_ms().saturating_add(gap)).await;
        }
        let (item, dial) = one(net, writes, clock, &input, &url).await?;
        dialed = dial;
        done.push((i, item));
    }
    Ok(done)
}

/// One URL: the candidate, its attempt at the time of `clock`, its write; and whether the attempt dialled.
async fn one<R: Resolve + Sync>(
    net: &Net<R>,
    writes: &Coordination,
    clock: &dyn chain::Clock,
    input: &str,
    url: &RelayUrl,
) -> Result<(AddItem, bool), Error> {
    let base = |result| item(input, Some(url), result);
    let added = writes.relay_add(url, clock).await?;
    let attempts = match added {
        Added::Known { relay, state } => {
            let known = AddItem {
                relay_id: Some(relay.0),
                state: Some(state),
                ..base(AddResult::Known)
            };
            return Ok((known, false));
        }
        Added::New => 0,
        // Read under the URL lock: a failure is written on it, and `relay_added` writes none if another attempt
        // counted meanwhile.
        Added::Candidate { attempts, .. } => attempts,
    };
    let at_ms = clock.now_ms();
    let outcome = validate::attempt(net, url, at_ms).await;
    let dialed = matches!(outcome, Outcome::Passed | Outcome::Failed(_));
    let written = validate::written(attempts, None, &outcome, at_ms);
    if let Some(v) = &written
        && !writes.relay_added(url, clock, v).await?
    {
        return Ok((base(AddResult::Taken), dialed));
    }
    let item = match (outcome, &written) {
        (Outcome::Passed, _) => AddItem {
            state: Some(RelayState::Active),
            ..base(AddResult::Added)
        },
        (Outcome::Failed(f), written) => AddItem {
            reason: Some(validate::reason(&f)),
            next_attempt_ms: match written {
                Some(Validation::Failed(a)) => a.next_attempt_at.map(unix_ms),
                _ => None,
            },
            ..base(AddResult::Failed)
        },
        (Outcome::Later(until), _) => AddItem {
            reason: Some("no attempt counted: a refused answer, a pause of the host, or a fault of this host".into()),
            next_attempt_ms: Some(unix_ms(until)),
            ..base(AddResult::Waiting)
        },
        (Outcome::NotDialled, _) => AddItem {
            reason: Some(match url.network() {
                Network::Tor => "no dial: [collect] networks does not hold \"tor\"",
                _ => "no dial: this network comes with a later release",
            }.into()),
            ..base(AddResult::Waiting)
        },
        (Outcome::Late, _) => AddItem {
            reason: Some("no dial: the budget of new connections of its host is spent, or it was not read".into()),
            next_attempt_ms: Some(at_ms.saturating_add(i64::try_from(ADD_HOLD.as_millis()).unwrap_or(0))),
            ..base(AddResult::Waiting)
        },
    };
    Ok((item, dialed))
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
            AddResult::Taken => &mut counts.taken,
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
                    "" => "candidate (operator) · validation passed · active, health unknown".to_owned(),
                    _ => format!("candidate (operator) · validation passed · the census measures it{unread}"),
                },
            ),
            AddResult::Known => (
                "·".to_owned(),
                format!(
                    "already known: relay {}, {}{}{unread}",
                    i.relay_id.unwrap_or_default(),
                    i.state.map(|s| word(&s)).unwrap_or_default(),
                    if i.state == Some(RelayState::Excluded) {
                        " (bigbrotr relay unblock to measure it again)"
                    } else {
                        ""
                    }
                ),
            ),
            AddResult::Waiting => ("·".to_owned(), format!("waiting: {reason} · {}", next("next attempt"))),
            AddResult::Failed => (style.fail(), format!("validation failed: {reason} · {}", next("the census tries it again"))),
            AddResult::Rejected => (style.fail(), format!("rejected: {reason}")),
            AddResult::Repeated => ("·".to_owned(), "repeated: the same URL as a line before".to_owned()),
            AddResult::Taken => (
                "·".to_owned(),
                "changed meanwhile by another writer (relay block, a listed URL) or a census attempt counted \
                 meanwhile: the attempt wrote nothing"
                    .to_owned(),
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
        (c.taken, "changed meanwhile"),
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
