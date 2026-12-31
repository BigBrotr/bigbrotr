//! `bigbrotr relay sync <relay>` (docs/spec/collect.md#relay-sync): one window of `created_at` of one relay, before all
//! that history asks it by itself. The command queues a job row and collect asks the window. With `--dry-run` it asks the
//! relay itself, by one NIP-77 comparison through an actor of its own, what the window would bring, and asks no body: it
//! counts its connection and its requests in the shared budget, as `relay check`, and writes no other row.

use std::collections::BTreeSet;
use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_core::doc::{ProblemType, Provenance, RelayState};
use bigbrotr_core::policy::LiveLists;
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::session::Status;
use bigbrotr_core::time::DayOrMonth;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Class, RelayId, SessionId, Window, shell_word};
use bigbrotr_net::actor::{Limits, LocalSet, Next, Report, SessionEnd, Stored, Took};
use bigbrotr_net::walk::PAGE_START as REQUEST;
use bigbrotr_store::coordination::{Coordination, RelayLookup};
use bigbrotr_store::dedupe::known::known_ids;
use bigbrotr_store::{Error, Store};
use schemars::JsonSchema;
use serde::Serialize;

use super::with_coordination;
use crate::cli::{Class as Exit, Failure, Global, Out, RelaySyncArgs, Style, relay_reference};
use crate::collect::history::newest_set;

use crate::date::unix_s;
use crate::login::User;
use crate::probe::{self, Alone, Asking, Dialler, Fail, Host, NoClass};
use crate::render::form::{bytes, count, counted, day, second, secs_ms, span, word};
use crate::render::inert::{inert, inert_field};
use crate::render::screen::Screen;

/// The most ids of the local set that one comparison holds; a window with more is compared in parts, the newest first.
const SET_MOST: usize = bigbrotr_net::neg::SET_MAX;

// docs/spec/collect.md#relay-sync.
/// `bigbrotr.relay.sync/1`: the window that `relay sync` queued, or with `dry_run` what it would bring.
#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub(crate) struct SyncDoc {
    pub(crate) format: SyncFormat,
    pub(crate) ok: bool,
    /// The canonical URL.
    #[serde(rename = "relay")]
    pub(crate) url: String,
    /// The relay number.
    pub(crate) relay_id: u32,
    /// The class of the relay, which says how its window is asked; null before its first probe.
    pub(crate) class: Option<Class>,
    /// The window of `created_at`, `[t_from, t_to)`, Unix seconds.
    pub(crate) t_from: u64,
    pub(crate) t_to: u64,
    /// The job row that collect runs; null with `dry_run`.
    pub(crate) job: Option<i64>,
    /// False when the same window waited already, and with `dry_run`: nothing was written.
    pub(crate) changed: bool,
    pub(crate) dry_run: bool,
    /// What the relay has in the window and this installation did not see there, with `dry_run`; else null.
    pub(crate) plan: Option<SyncPlan>,
}

#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub(crate) enum SyncFormat {
    #[serde(rename = "bigbrotr.relay.sync/1")]
    V1,
}

// docs/spec/collect.md#nip77.
/// A comparison of the window by NIP-77.
#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Clone, Debug, Default, Serialize, JsonSchema)]
pub(crate) struct SyncPlan {
    /// The ids that this installation saw on the relay in the window, or with `provenance = "off"` all that it has there.
    pub(crate) local: u64,
    /// The time that the read of the `local` ids took, in milliseconds.
    pub(crate) local_ms: u64,
    /// The parts in which the relay compared the window, the newest first.
    pub(crate) windows: Vec<SyncWindow>,
    /// The ids of the relay in all parts.
    pub(crate) remote: u64,
    /// The ids that the relay has and this installation did not see there, in all parts.
    pub(crate) need: u64,
    /// Those of `need` whose event is stored already, in all parts: they get a sighting alone.
    pub(crate) known: u64,
    /// Those of `need` whose event is asked, in all parts.
    pub(crate) to_ask: u64,
    /// The ids seen there that the relay no longer has, in all parts; 0 with `provenance = "off"`.
    pub(crate) have: u64,
    /// The requests by id that bring the bodies of `to_ask`.
    pub(crate) requests: u64,
    /// The bytes that the relay sent for the comparison.
    pub(crate) bytes: u64,
}

/// One part of a window.
#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub(crate) struct SyncWindow {
    pub(crate) t_from: u64,
    pub(crate) t_to: u64,
    /// The `COUNT` of the relay; null for a relay that gives none.
    pub(crate) count: Option<u64>,
    /// The ids of the relay in the part.
    pub(crate) remote: u64,
    /// The ids that this installation saw there in the part.
    pub(crate) local: u64,
    /// The ids that the relay has and this installation did not see there.
    pub(crate) need: u64,
    /// Those of `need` whose event is stored already: they get a sighting alone.
    pub(crate) known: u64,
    /// Those of `need` whose event is asked.
    pub(crate) to_ask: u64,
    /// The ids seen there that the relay no longer has; 0 with `provenance = "off"`.
    pub(crate) have: u64,
    /// The time that the comparison of the part took, in milliseconds.
    pub(crate) ms: u64,
}

/// What the registry says of the relay.
struct Known {
    relay: RelayId,
    state: RelayState,
    class: Option<Class>,
    broad_filters_refused: bool,
}

/// The command: exit 0 with the window queued or planned; 4 for a relay that the registry does not hold; 2 for a window or
/// a relay that cannot be asked; 1 when the relay cannot be asked now.
pub(crate) fn command(args: &RelaySyncArgs, global: &Global, out: &Out) -> u8 {
    let window = match window(args, SystemTime::now()) {
        Ok(window) => window,
        Err(failure) => return failure.print(out),
    };
    let url = match relay_reference(&args.relay, out) {
        Ok(url) => url,
        Err(code) => return code,
    };
    let made = match args.dry_run {
        true => dry_run(&url, window, global, out),
        false => queue(&url, window, out),
    };
    match made {
        Ok(doc) => out.document(&doc, |style| text(&doc, style)),
        Err(code) => code,
    }
}

/// The window of the arguments, which ends in the past: `[first second, last second + 1)`.
fn window(args: &RelaySyncArgs, now: SystemTime) -> Result<Window, Failure> {
    let (since, until) = args.window().unzip();
    let ends = (since.map(DayOrMonth::first), until.map(DayOrMonth::last));
    crate::read::in_order(ends.0, ends.1, ["since", "until"])?;
    let second = |days: i64| u64::try_from(days.saturating_mul(86_400)).unwrap_or(0);
    let (first, last) = ends
        .0
        .zip(ends.1)
        .map_or((0, -1), |(first, last)| (first.days(), last.days()));
    let window = Window {
        t_from: second(first),
        t_to: second(last.saturating_add(1)),
    };
    let today = unix_s(now) / 86_400 * 86_400;
    if window.t_to > today {
        let until = created_day(today.saturating_sub(1));
        return Err(Failure::usage(
            "the window does not end in the past".into(),
            "relay sync asks whole days that have ended; live and the revisits bring what is newer"
                .into(),
            vec![format!("end it with --until {until} or before")],
        ));
    }
    if window.is_empty() {
        return Err(Failure::usage(
            "the window is empty".into(),
            "a created_at starts at 1970-01-01".into(),
            vec!["give a later --until".into()],
        ));
    }
    Ok(window)
}

/// `url` in the registry; `Err`: no relay has it.
async fn known(c: &Coordination, url: &RelayUrl) -> Result<Result<Known, Failure>, Error> {
    let row = c
        .url_host(url, SystemTime::now())
        .await?
        .map(|(row, _)| row);
    let Some((relay, state)) = row.and_then(|row| Some((row.of(url)?, row.state))) else {
        return Ok(Err(Failure::no_relay(url)));
    };
    let tick = match c.relay(url).await? {
        RelayLookup::Row(row) => Some(row.tick),
        RelayLookup::NoRow | RelayLookup::NoRelay => None,
    };
    Ok(Ok(Known {
        relay,
        state,
        class: tick.as_ref().and_then(|t| t.class).map(Class::from),
        broad_filters_refused: tick.is_some_and(|t| t.broad_filters_refused == Some(true)),
    }))
}

impl Known {
    /// Why no window of the relay can be asked: collect does not read it, or it serves no history. The next probe can
    /// give it another class.
    fn asked(&self, url: &RelayUrl) -> Result<(), Failure> {
        let command =
            |command: &str| format!("bigbrotr relay {command} {}", shell_word(url.as_str()));
        if self.state != RelayState::Active {
            let state = word(&self.state);
            let fix = match self.state {
                RelayState::Blocked => command("unblock"),
                _ => command("show"),
            };
            return Err(Failure::usage(
                format!("{url} is {state}"),
                "collect asks only an active relay; nothing was queued".into(),
                vec![fix],
            ));
        }
        let by_pages = self.class == Some(Class::Paged);
        if self.class == Some(Class::Live) || by_pages && self.broad_filters_refused {
            return Err(Failure::usage(
                format!("{url} serves no history"),
                "its last probe found that it gives new events alone; nothing was queued".into(),
                vec![command("check")],
            ));
        }
        Ok(())
    }

    fn doc(&self, url: &RelayUrl, window: Window) -> SyncDoc {
        SyncDoc {
            format: SyncFormat::V1,
            ok: true,
            url: url.as_str().to_owned(),
            relay_id: self.relay.0,
            class: self.class,
            t_from: window.t_from,
            t_to: window.t_to,
            job: None,
            changed: false,
            dry_run: false,
            plan: None,
        }
    }
}

/// Queues the window for collect.
fn queue(url: &RelayUrl, window: Window, out: &Out) -> Result<SyncDoc, u8> {
    let of = url.clone();
    let queued = with_coordination(out, |c| async move {
        let known = match known(&c, &of).await? {
            Ok(known) => known,
            Err(failure) => return Ok(Err(failure)),
        };
        if let Err(failure) = known.asked(&of) {
            return Ok(Err(failure));
        }
        let (job, changed) = c.queue_sync(known.relay, window).await?;
        Ok(Ok(SyncDoc {
            job: Some(job),
            changed,
            ..known.doc(&of, window)
        }))
    })?;
    queued.map_err(|failure| failure.print(out))
}

/// Asks the relay what the window would bring.
fn dry_run(url: &RelayUrl, window: Window, global: &Global, out: &Out) -> Result<SyncDoc, u8> {
    let config = crate::config::alone(&global.config)
        .map_err(|errors| crate::file_error(global, &errors, "no relay is asked").print(out))?;
    let tor = probe::dials(url, &config).map_err(|failure| failure.print(out))?;
    let ((ch, pg), runtime) = crate::engines_and_runtime(User::Reader, out)?;
    let days = [window.t_from, window.t_to.saturating_sub(1)].map(created_day);
    let relay = shell_word(url.as_str());
    let again = format!(
        "bigbrotr relay sync {relay} --since {} --until {} --dry-run",
        days[0], days[1]
    );
    let made: Result<Result<SyncDoc, Failure>, Fail> = runtime.block_on(async {
        let mut interrupted = pin!(probe::interrupted());
        let Dialler { guard, resolver } = match Dialler::new(url, &config, tor, (&ch, &pg)).await? {
            Ok(dialler) => dialler,
            Err(no) => return Ok(Err(probe::failure_of(url, &no, false, &again))),
        };
        let budget = Coordination::connect(&pg).await.map_err(Fail::Store)?;
        let store = Store::connect(&ch, &pg).await.map_err(Fail::Store)?;
        let store = store.ending_dropped_reads();
        let known = match known(&budget, url).await.map_err(Fail::Store)? {
            Ok(known) => known,
            Err(failure) => return Ok(Err(failure)),
        };
        if let Err(failure) = known.asked(url).and_then(|()| known.compares(url)) {
            return Ok(Err(failure));
        }
        let here = Host {
            own: config.own_hosts.hold(url),
            collects: config.collects(),
        };
        let probed = store
            .probes(&[known.relay])
            .await
            .map_err(Fail::Store)?
            .pop();
        let kinds = store.record_kinds().await.map_err(Fail::Store)?;
        let admitted = probe::admitted(&budget, url, SystemTime::now(), here).await;
        let row = match admitted.map_err(Fail::Store)? {
            Ok(row) => row,
            Err(no) => return Ok(Err(probe::failure_of(url, &no, false, &again))),
        };
        let policy = config.kinds.policy();
        let asks = Asking {
            policy: Arc::new(policy.clone()),
            lists: LiveLists::of(policy, kinds),
            // A NIP-77 session answers no challenge.
            auth: None,
        };
        let stored = Stored {
            broad_filters_refused: probed.as_ref().and_then(|p| p.probe.broad_filters_refused),
            history_filter: probed
                .and_then(|p| p.probe.history_filter)
                .map(probe::filter_of),
            ..Stored::default()
        };
        // The relay's own `COUNT` and limits alone cut the window: no body is asked, so no pace is to be held.
        let limits = Limits {
            visit: Duration::MAX,
            piece_first: u64::MAX,
            ..Limits::start(probe::MAX_EVENT_SIZE)
        };
        let mut alone = Alone::start((url.clone(), stored), asks, (guard, resolver), limits);
        let mut compare = Compare {
            store: &store,
            relay: known.relay,
            provenance: config.provenance,
            plan: SyncPlan::default(),
            refused: Vec::new(),
        };
        let ended = tokio::select! {
            ended = compare.window(&mut alone, window) => ended,
            () = &mut interrupted => Ok(Err(None)),
        };
        let Compare { plan, refused, .. } = compare;
        let ours = alone.handle.own_fault();
        let refusals: Vec<Refusal> = refused.iter().map(|(refusal, _)| *refusal).collect();
        let sent = alone.stop(refusals).await;
        if let Some(row) = row {
            sent.count(&budget, (row, url), SystemTime::now()).await;
        }
        Ok(match ended.map_err(Fail::Store)? {
            Ok(()) => Ok(SyncDoc {
                dry_run: true,
                plan: Some(plan),
                ..known.doc(url, window)
            }),
            Err(None) => Err(stopped(url)),
            Err(Some(status)) => Err(no_plan(
                url,
                status,
                probe::no_answer(refused.first(), ours),
                &again,
            )),
        })
    });
    match made {
        Ok(Ok(doc)) => Ok(doc),
        Ok(Err(failure)) => Err(failure.print(out)),
        Err(fail) => Err(fail.failure("the plan").print(out)),
    }
}

impl Known {
    /// Only a relay of class `nip77` tells what it has without the events.
    fn compares(&self, url: &RelayUrl) -> Result<(), Failure> {
        if self.class == Some(Class::Nip77) {
            return Ok(());
        }
        let title = match self.class {
            Some(_) => format!("{url} does not serve NIP-77"),
            None => format!("{url} has no class yet"),
        };
        let relay = shell_word(url.as_str());
        Err(Failure::usage(
            title,
            "a plan compares the ids of the window by NIP-77; without --dry-run collect asks the window by its class"
                .into(),
            vec![format!("bigbrotr relay check {relay}")],
        ))
    }
}

/// Ctrl-C.
fn stopped(url: &RelayUrl) -> Failure {
    Failure::new(
        Exit::Interrupted,
        ProblemType::Interrupted,
        "the plan was interrupted".into(),
        format!(
            "Ctrl-C stopped it; nothing was written but the connection and the requests to {url}"
        ),
        Vec::new(),
    )
}

/// The comparison ended with `status`, and `no` says why the relay gave no answer.
fn no_plan(url: &RelayUrl, status: Status, no: NoClass, again: &str) -> Failure {
    let kept = "nothing was written but its connection, requests and refusals";
    let (kind, title, why) = match (status, no) {
        (Status::RefusedAge, _) => (
            ProblemType::RelayRefused,
            format!("{url} does not compare a window of this age"),
            "it answered NEG-ERR for the age of the window".to_owned(),
        ),
        (Status::RefusedAuth, _) => (
            ProblemType::RelayRefused,
            format!("{url} asks for a login"),
            "a NIP-77 session answers no challenge".to_owned(),
        ),
        (Status::RefusedSize, _) => (
            ProblemType::RelayRefused,
            format!("{url} does not compare a set of this size"),
            "it refused one hour of the window too".to_owned(),
        ),
        (_, NoClass::Refused { retry_after_s, .. }) => (
            ProblemType::RelayRefused,
            format!("{url} refused this installation"),
            retry_after_s.map_or("it asked to wait".to_owned(), |s| {
                format!("it asked to wait {s} s")
            }),
        ),
        (_, NoClass::Proxy) => (
            ProblemType::RelayUnreachable,
            format!("{url} is not reached"),
            bigbrotr_net::dial::DialError::ProxyUnreachable.to_string(),
        ),
        _ => (
            ProblemType::RelayUnreachable,
            format!("{url} did not end the comparison"),
            "the connection failed or closed, or the relay was silent".to_owned(),
        ),
    };
    Failure::new(
        Exit::Runtime,
        kind,
        title,
        format!("{why}; {kept}"),
        vec![format!("try again later: {again}")],
    )
}

/// The comparison of a window through the actor of the command.
struct Compare<'a> {
    store: &'a Store,
    relay: RelayId,
    provenance: bool,
    plan: SyncPlan,
    refused: Vec<(Refusal, Option<u32>)>,
}

impl Compare<'_> {
    /// Compares `window`, in parts when the local set is large. `Ok(Err)`: the end that is no `ok`.
    async fn window(
        &mut self,
        alone: &mut Alone,
        window: Window,
    ) -> Result<Result<(), Option<Status>>, Error> {
        let mut left = window;
        let mut sessions = 1..;
        while !left.is_empty() {
            let asks = alone.handle.asks();
            let (first, kinds) = (Instant::now(), asks.kinds());
            let set = newest_set(
                self.store,
                left,
                self.relay,
                self.provenance,
                kinds,
                SET_MOST,
            )
            .await?;
            self.plan.local_ms = self.plan.local_ms.saturating_add(ms(first));
            let part = Window {
                t_from: left.t_from.max(set.from),
                ..left
            };
            let local = LocalSet {
                asks: Some(asks),
                ..LocalSet::from(set.ids)
            };
            let session = SessionId(sessions.next().unwrap_or(0));
            alone.handle.audit(part, session, local);
            let Some(end) = self.reports(alone).await? else {
                return Ok(Err(Some(Status::Interrupted)));
            };
            self.plan.bytes = self.plan.bytes.saturating_add(end.bytes);
            if end.status != Status::Ok {
                return Ok(Err(Some(end.status)));
            }
            // `ok` stops above an hour that the relay refuses for its size: the next session begins there and says so.
            let below = end.window.t_from.max(part.t_from);
            if end.window.is_empty() || below >= left.t_to {
                return Ok(Err(Some(Status::Interrupted)));
            }
            left.t_to = below;
        }
        self.plan.sums();
        Ok(Ok(()))
    }

    /// The reports of one session, to its end; `None`: the actor ended.
    async fn reports(&mut self, alone: &mut Alone) -> Result<Option<SessionEnd>, Error> {
        let provenance = match self.provenance {
            true => Provenance::All,
            false => Provenance::Off,
        };
        let mut first = Instant::now();
        let mut sizes = (0, 0, 0);
        while let Some(report) = alone.reports.recv().await {
            match report {
                Report::Need {
                    window,
                    remote_ids,
                    local,
                    ids,
                    reply,
                    ..
                } => {
                    let known = known_ids(self.store, provenance, window, &ids).await?;
                    let known: BTreeSet<_> = known.iter().map(|k| k.id()).collect();
                    sizes = (remote_ids, local, of(known.len()));
                    // No body is asked, so the piece is done with its lists.
                    let _ = reply.send(Took {
                        taken: true,
                        wanted: 0,
                        room: u64::MAX,
                        full: false,
                    });
                }
                Report::Piece {
                    window,
                    count,
                    need,
                    have,
                    ..
                } => {
                    let (remote, local, known) = sizes;
                    self.plan.windows.push(SyncWindow {
                        t_from: window.t_from,
                        t_to: window.t_to,
                        count,
                        remote,
                        local,
                        need,
                        known,
                        to_ask: need.saturating_sub(known),
                        // Without sightings, what the relay does not have was never seen there.
                        have: if self.provenance { have } else { 0 },
                        ms: ms(first),
                    });
                    first = Instant::now();
                }
                Report::SessionEnd(end) => return Ok(Some(end)),
                Report::Bodies { reply, .. } => {
                    // It wants the lists alone.
                    let _ = reply.send(Next::Listed);
                }
                report => probe::note(&mut self.refused, report),
            }
        }
        Ok(None)
    }
}

impl SyncPlan {
    /// The sums over the parts.
    fn sums(&mut self) {
        let sum = |of: fn(&SyncWindow) -> u64| self.windows.iter().map(of).sum();
        let (remote, need, known) = (sum(|w| w.remote), sum(|w| w.need), sum(|w| w.known));
        self.local = sum(|w| w.local);
        let (to_ask, have) = (sum(|w| w.to_ask), sum(|w| w.have));
        (self.remote, self.need, self.known) = (remote, need, known);
        (self.to_ask, self.have) = (to_ask, have);
        self.requests = to_ask.div_ceil(of(REQUEST));
    }
}

fn of(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

fn ms(first: Instant) -> u64 {
    u64::try_from(first.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The day of a `created_at`.
fn created_day(t: u64) -> String {
    day(secs_ms(t))
}

/// `[t_from, t_to)` as its first and its last day, or second when it does not hold whole days.
fn range(t_from: u64, t_to: u64) -> String {
    let form = match t_from.is_multiple_of(86_400) && t_to.is_multiple_of(86_400) {
        true => day,
        false => second,
    };
    let last = t_to.saturating_sub(1);
    format!("{} → {}", form(secs_ms(t_from)), form(secs_ms(last)))
}

/// The column of the facts.
const AT: usize = 10;

/// The parts of a plan that the text has; `--json` has each.
const PARTS: usize = 12;

fn text(doc: &SyncDoc, style: &Style) -> String {
    let mut s = Screen::new(style, AT);
    let url = inert_field(style, &doc.url);
    let window = range(doc.t_from, doc.t_to);
    let class = doc.class.as_ref().map_or("no class yet".to_owned(), word);
    let mut relay = vec![format!("relay {}", doc.relay_id), class];
    let Some(plan) = &doc.plan else {
        s.done(
            true,
            &match doc.changed {
                true => format!("{url} is asked for its events of {window}"),
                false => format!("{url} is asked already for its events of {window}"),
            },
        );
        s.row("relay", &[relay]);
        let job = doc.job.map_or_else(String::new, |job| format!("job {job}"));
        let next = "collect asks it before the other history of the relay";
        s.row("next", &[vec![job, next.to_owned()]]);
        let shown = format!(
            "bigbrotr relay show {} --sessions",
            inert(&shell_word(&doc.url))
        );
        s.row("progress", &[vec![shown]]);
        return s.end();
    };
    let ids = |n: u64| counted(style, n, "id", "ids");
    let gone = |n: u64| format!("{} no longer there", count(style, n));
    let new = |need: u64, known: u64| {
        let known = count(style, known);
        format!("{} new here, {known} of them stored already", ids(need))
    };
    let bodies = counted(style, plan.to_ask, "body", "bodies");
    let has = ids(plan.need);
    let answer = format!("The relay has {has} that are new here: {bodies} to ask.");
    s.answer::<&str>(&answer, &[]);
    relay.insert(0, url);
    s.row("relay", &[relay]);
    s.row("window", &[vec![format!("created {window}")]]);
    let read = format!("read in {}", span(plan.local_ms));
    s.row("here", &[vec![ids(plan.local), read]]);
    for (n, w) in (1..).zip(plan.windows.iter().take(PARTS)) {
        let mut sizes = vec![range(w.t_from, w.t_to)];
        sizes.extend(w.count.map(|n| format!("COUNT {}", count(style, n))));
        sizes.push(format!("{} there", ids(w.remote)));
        sizes.push(format!("{} here", count(style, w.local)));
        sizes.push(span(w.ms));
        let ask = format!("{} to ask", count(style, w.to_ask));
        s.row(
            &format!("{n}/{}", plan.windows.len()),
            &[sizes, vec![new(w.need, w.known), ask, gone(w.have)]],
        );
    }
    let more = plan.windows.len().saturating_sub(PARTS);
    if more > 0 {
        s.row("", &[vec![format!("… {more} more parts, all in --json")]]);
    }
    let requests = counted(style, plan.requests, "request", "requests");
    s.row(
        "total",
        &[
            vec![
                format!("{} there", ids(plan.remote)),
                new(plan.need, plan.known),
            ],
            vec![format!("{bodies} to ask in {requests}"), gone(plan.have)],
            vec![format!("{} came for the comparison", bytes(plan.bytes))],
        ],
    );
    s.line("Nothing was written: dry run. Without --dry-run collect asks the window.");
    s.end()
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::render::screens::Reference;

    /// The plan of docs/spec/collect.md#relay-sync, the same window queued, and a plan with the largest numbers and
    /// more parts than the text has.
    pub(crate) fn references() -> Vec<Reference> {
        const NOV: u64 = 1_793_491_200;
        const DAY: u64 = 86_400;
        let doc = SyncDoc {
            format: SyncFormat::V1,
            ok: true,
            url: "wss://nos.lol".into(),
            relay_id: 17,
            class: Some(Class::Nip77),
            t_from: NOV,
            t_to: NOV + 30 * DAY,
            job: Some(412),
            changed: true,
            dry_run: false,
            plan: None,
        };
        let part = |(t_from, t_to), remote, local, need, to_ask, have| SyncWindow {
            t_from,
            t_to,
            count: Some(remote),
            remote,
            local,
            need,
            known: need - to_ask,
            to_ask,
            have,
            ms: 1_400,
        };
        let plan = |windows: Vec<SyncWindow>| {
            let mut compare = SyncPlan {
                local: windows.iter().map(|w| w.local).sum(),
                local_ms: 3_100,
                windows,
                bytes: 26_400_000,
                ..SyncPlan::default()
            };
            compare.sums();
            compare
        };
        let half = NOV + 14 * DAY + 45_296;
        let month = plan(vec![
            part((half, NOV + 30 * DAY), 370_905, 306_018, 64_902, 861, 15),
            part((NOV, half), 380_610, 320_114, 60_507, 1_817, 11),
        ]);
        let first = NOV - 900 * DAY;
        let largest = plan(
            (0..30)
                .map(|n| (first + 30 * n * DAY, first + 30 * (n + 1) * DAY))
                .map(|w| part(w, 4_999_999, 4_999_998, 4_999_999, 4_999_999, 4_999_998))
                .collect(),
        );
        let typed = "bigbrotr relay sync wss://nos.lol --month 2026-11";
        let again = SyncDoc {
            changed: false,
            class: None,
            ..doc.clone()
        };
        let planned = |plan: SyncPlan| SyncDoc {
            job: None,
            changed: false,
            dry_run: true,
            t_from: plan.windows.iter().map(|w| w.t_from).min().unwrap(),
            t_to: plan.windows.iter().map(|w| w.t_to).max().unwrap(),
            plan: Some(plan),
            ..doc.clone()
        };
        let years =
            "bigbrotr relay sync wss://nos.lol --since 2024-05-15 --until 2026-10-31 --dry-run";
        vec![
            Reference::new("relay/sync", typed, &doc, text),
            Reference::new("relay/sync-waits", typed, &again, text),
            Reference::new(
                "relay/sync-plan",
                format!("{typed} --dry-run"),
                &planned(month),
                text,
            ),
            Reference::new("relay/sync-largest", years, &planned(largest), text),
        ]
    }
}
