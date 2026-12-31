//! The words in which a story is written, and how they are played.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bigbrotr_core::questions::COUNTS;
use bigbrotr_core::{Event, EventId, Kind, PubKey};
use bigbrotr_replay::{Config, Handle, Rate, Server};
use secp256k1::Keypair;
use serde_json::Value;
use tokio::sync::OnceCell;

use crate::install::{Host, Installation, until, until_each};
use crate::proxy::{Cuts, Shared, lock};
use crate::script::{Away, DAY_MS, DAY_ONE_MS, Got, Moment, Note, Script, note};
use crate::truth::{self, Known, Record, Truth};

/// Where the relays listen: the dial guard of collect refuses the address of the engines, 127.0.0.1.
const RELAYS_AT: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);
/// The longest jump of the clock with nothing heard: a session that hears nothing for longer has slept, and is over.
const STEP_MS: i64 = 120_000;
const HOUR_MS: i64 = 3_600_000;

pub struct World {
    program: PathBuf,
    script: Mutex<Script>,
    /// The time of the product: it stands while the story is played, and runs from the end of each `until`.
    now: Mutex<Moment>,
    installation: OnceCell<Installation>,
    relays: Mutex<Vec<Arc<Handle>>>,
    authors: Mutex<u8>,
    seen: Shared,
    /// What the story asked and what is true, for the checks at its end.
    asked: Mutex<Vec<Asked>>,
}

/// A question of the story: the arguments of the command, what the script knows, and the words of a person.
#[derive(Clone)]
pub(crate) struct Asked {
    pub(crate) args: Vec<String>,
    pub(crate) known: Known,
    pub(crate) says: &'static str,
}

/// A relay of the world.
#[derive(Clone, Copy)]
pub struct Relay<'w> {
    world: &'w World,
    pub index: usize,
}

/// One who writes events.
pub struct Author(Keypair);

impl World {
    pub(crate) fn new(program: &str, start: &str) -> World {
        World {
            program: program.into(),
            script: Mutex::new(Script {
                start: start.into(),
                relays: Vec::new(),
                got: Vec::new(),
                away: Vec::new(),
                second: Vec::new(),
            }),
            now: Mutex::new(start.into()),
            installation: OnceCell::new(),
            relays: Mutex::default(),
            authors: Mutex::new(0),
            seen: Shared::default(),
            asked: Mutex::default(),
        }
    }

    /// A new relay, which the installation collects. All come before the first event.
    pub async fn relay(&self, name: &str) -> Relay<'_> {
        assert!(
            !self.installation.initialized(),
            "{name}: the relays come before the events"
        );
        let config = Config {
            corpus: Vec::new(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        };
        let relay = Server::spawn_on(RELAYS_AT, config).await;
        let relay = relay.unwrap_or_else(|e| panic!("the relay {name}: {e}"));
        let url = format!("ws://{name}.relay.test:{}", relay.addr(0).port());
        let mut relays = lock(&self.relays);
        relays.push(Arc::new(relay));
        lock(&self.script).relays.push(url);
        Relay {
            world: self,
            index: relays.len() - 1,
        }
    }

    pub fn author(&self) -> Author {
        let mut made = lock(&self.authors);
        *made += 1;
        let key = Keypair::from_secret_bytes([*made; 32]);
        Author(key.unwrap_or_else(|e| panic!("author {made}: {e}")))
    }

    /// The installation, made at the first event of the story.
    pub(crate) async fn installation(&self) -> &Installation {
        self.installation
            .get_or_init(async || {
                let (urls, at) = (self.script().relays, *lock(&self.now));
                let (address, seen) = (RELAYS_AT.to_string(), Arc::clone(&self.seen));
                let host = Host::new(&self.program, urls.clone(), address, at, seen);
                let made = Installation::empty(&Arc::new(host)).await;
                let made = made.made_by(&["migrate"]).await;
                made.start("collect").await;
                made.start("serve").await;
                for relay in 0..urls.len() {
                    self.connected(relay).await;
                }
                made
            })
            .await
    }

    /// A copy, so that no lock is held while the story waits.
    fn script(&self) -> Script {
        lock(&self.script).clone()
    }

    fn handle(&self, relay: usize) -> Arc<Handle> {
        Arc::clone(&lock(&self.relays)[relay])
    }

    async fn connected(&self, relay: usize) {
        let handle = self.handle(relay);
        let url = lock(&self.script).relays[relay].clone();
        let addresses = self.addresses(relay).len();
        until(&format!("a live subscription at {url}"), async || {
            handle.live_subscriptions(0) >= addresses
        })
        .await;
    }

    /// All addresses of the relay that listens at the address `relay`.
    fn addresses(&self, relay: usize) -> Vec<usize> {
        let relays = lock(&self.relays);
        let is_one = |at: &usize| Arc::ptr_eq(&relays[*at], &relays[relay]);
        (0..relays.len()).filter(is_one).collect()
    }

    /// The time stands at `at`, and every relay that can be reached has been heard there.
    async fn step(&self, installation: &Installation, at: Moment) {
        installation.host.clock.stand(at);
        *lock(&self.now) = at;
        let script = self.script();
        let is_there = |relay: &usize| script.away_at(*relay, at).is_none();
        let relays: Vec<usize> = (0..script.relays.len()).filter(is_there).collect();
        self.heard(&relays).await;
    }

    /// Collect has read all that `relays` sent.
    async fn heard(&self, relays: &[usize]) {
        let relays: Vec<_> = relays.iter().map(|relay| self.handle(*relay)).collect();
        for relay in &relays {
            relay.ping(0);
        }
        let all = async || relays.iter().all(|relay| relay.answered(0));
        // A day has 720 steps, so this wait is most of the time of a story.
        until_each(Duration::from_millis(1), "the answers to a ping", all).await;
    }

    /// Plays the time up to `to`: each relay goes and comes back at its moment.
    async fn go(&self, to: Moment) {
        let installation = self.installation().await;
        installation.stop("maintain").await;
        // What ran since the last `until` is over.
        let ran = installation.host.clock.now().max(*lock(&self.now));
        *lock(&self.now) = ran;
        loop {
            let now = *lock(&self.now);
            let changes: Vec<Moment> = lock(&self.script)
                .away
                .iter()
                .flat_map(|a| [a.from, a.to])
                .collect();
            let change = changes
                .into_iter()
                .filter(|at| *at > now && *at <= to)
                .min();
            let next = change.unwrap_or(to).min(Moment(now.0 + STEP_MS));
            if next <= now {
                return;
            }
            self.step(installation, next).await;
            for away in self.script().away {
                if away.from == next {
                    // The end of a session is the moment in which collect sees it: the time waits for that.
                    let closed = || installation.logged("collect", "\"socket closed\"");
                    let before = closed();
                    self.handle(away.relay).kill(0).await;
                    until("collect sees that a relay is gone", async || {
                        closed() > before
                    })
                    .await;
                }
                if away.to == next {
                    let back = self.handle(away.relay).restart(0).await;
                    back.unwrap_or_else(|e| panic!("a relay does not come back: {e}"));
                    self.connected(away.relay).await;
                }
            }
        }
    }

    /// Plays the story up to `at`, and waits until the product has stored what it could get and has counted the days that
    /// are over. From here on the time runs.
    pub async fn until(&self, at: &str) {
        let at = Moment::from(at);
        self.go(at).await;
        let installation = self.installation().await;
        installation.host.clock.run(at);
        let got = self.script().got;
        for of in &got {
            let id = of.note.event.id.to_bytes();
            let holders = got.iter().filter(|g| g.note.id == of.note.id).count();
            let stored = async || {
                lock(&self.seen)
                    .sighted
                    .get(&id)
                    .is_some_and(|n| *n >= holders)
            };
            until(
                &format!("{} from {holders} relays in the record", of.note.id),
                stored,
            )
            .await;
        }
        installation.start("maintain").await;
        if at.0 < DAY_ONE_MS + DAY_MS {
            return;
        }
        let over = Moment(at.0 - DAY_MS).date();
        // Each second address is in the relay map, and a reader sees each count of the day that is over, by the newest map.
        let tables: Vec<&str> = COUNTS.iter().map(|count| count.table).collect();
        let counted = format!(
            "SELECT ifNull((SELECT uniqExact(relay) FROM relay_canon WHERE relay != canonical) = {} AND \
               countIf(state = 'ok' AND toDate(done_ins) = '{over}' AND \
                       canon = (SELECT max(version) FROM relay_canon)) = {}, 0) \
             FROM derived_state FINAL WHERE tbl IN ('{}')",
            self.script().second.len(),
            tables.len(),
            tables.join("', '"),
        );
        until(&format!("the statistics of {over}"), async || {
            if lock(&self.seen).cuts.now {
                installation.kill("maintain");
                lock(&self.seen).cuts.now = false;
                installation.start("maintain").await;
            }
            let ch = installation.db.clickhouse();
            let counted = ch.query(&counted).fetch_one::<u8>().await;
            if !counted.is_ok_and(|counted| counted == 1) {
                return false;
            }
            let meta = installation.get("/v1/meta").await;
            let meta: Value = serde_json::from_str(&meta).unwrap_or_default();
            meta["statistics"]["complete_to"] == over.as_str()
        })
        .await;
    }

    /// `until`, and maintain is killed once at each statement that writes into ClickHouse and has one of `words`: the engine
    /// has done it, and maintain has no answer. How many times it was killed.
    pub async fn until_killed_at(&self, words: &'static [&'static str], at: &str) -> usize {
        lock(&self.seen).cuts = Cuts {
            at: words,
            ..Cuts::default()
        };
        self.until(at).await;
        std::mem::take(&mut lock(&self.seen).cuts).done.len()
    }

    /// A person runs `args`.
    async fn runs<const N: usize>(&self, args: [&str; N]) -> String {
        self.installation().await.runs("cli", &args).await
    }

    /// A person moves the start of the record to the month `month`, `2026-03`, and removes the events before it.
    pub async fn removes_before(&self, month: &str) {
        let installation = self.installation().await;
        installation.collects_since(&format!("{month}-01"));
        installation.stop("collect").await;
        installation.start("collect").await;
        for relay in 0..self.script().relays.len() {
            self.connected(relay).await;
        }
        let confirm = format!("--confirm={month}");
        self.runs(["prune", "--before", month, &confirm]).await;
    }

    /// What the script says is true. The time runs from the last `until` on, for an hour at most.
    pub(crate) fn truth(&self) -> Truth {
        Truth::new(self.script(), Moment(lock(&self.now).0 + HOUR_MS))
    }

    /// The product answers `args` in the terminal and in its document. The document says what the script knows, and the
    /// terminal has `says`: values that a person worked out, a tab between two, against a mistake that the oracle and the
    /// product share. At the end of the story the question is asked again, in every other way.
    pub async fn asks<const N: usize>(&self, args: [&str; N], known: Known, says: &'static str) {
        let asked = self.ask(&args, known, says).await;
        lock(&self.asked).push(asked);
    }

    /// `asks` for an answer that another one follows: it is not asked again at the end.
    pub async fn asks_now<const N: usize>(
        &self,
        args: [&str; N],
        known: Known,
        says: &'static str,
    ) {
        self.ask(&args, known, says).await;
    }

    async fn ask(&self, args: &[&str], known: Known, says: &'static str) -> Asked {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect();
        let asked = Asked { args, known, says };
        self.answered(self.installation().await, &asked, Record::Collected)
            .await;
        asked
    }

    pub(crate) fn asked(&self) -> Vec<Asked> {
        lock(&self.asked).clone()
    }

    /// Asks `of` one installation, and holds the answer against the script. The document of the answer.
    pub(crate) async fn answered(&self, of: &Installation, asked: &Asked, record: Record) -> Value {
        let args: Vec<&str> = asked.args.iter().map(String::as_str).collect();
        let (text, doc) = (of.runs("read", &args).await, of.doc("read", &args).await);
        let command = format!("bigbrotr {} ({record:?})", args.join(" "));
        let wrong = truth::wrong(&self.truth().of(&asked.known, record), &doc);
        assert!(
            wrong.is_empty(),
            "{command}:\n{}\n{doc:#}",
            wrong.join("\n")
        );
        for value in asked.says.split('\t') {
            assert!(
                text.contains(value),
                "{command} does not say {value:?}:\n{text}"
            );
        }
        doc
    }

    /// What a person needs to see of a story that failed.
    pub(crate) fn tell(&self) {
        if let Some(installation) = self.installation.get() {
            installation.tell();
        }
    }

    /// Removes what the story left outside of its processes, folders and databases.
    pub(crate) async fn clear(&self) {
        if let Some(installation) = self.installation.get() {
            installation.host.clear().await;
        }
        if let Some(file) = std::env::var_os("BB_WORLD_STATEMENTS") {
            let written = lock(&self.seen).write(file.as_ref());
            written.unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        }
    }
}

impl Author {
    /// Writes a note at `at`; a relay has it once it gets it.
    pub fn note(&self, at: &str, text: &str) -> Note {
        note(&self.0, at.into(), text)
    }
}

impl<'w> Relay<'w> {
    /// Another address of this relay, which the installation collects as if it were a relay of its own.
    pub fn second_address(&self, path: &str) -> Relay<'w> {
        let (world, url) = (self.world, format!("{}{path}", self.url()));
        assert!(
            !world.installation.initialized(),
            "{url}: the relays come before the events"
        );
        let relay = world.handle(self.index);
        let mut relays = lock(&world.relays);
        relays.push(relay);
        lock(&world.script).relays.push(url);
        Relay {
            world,
            index: relays.len() - 1,
        }
    }

    /// A person finds that this is a second address of `of`.
    pub async fn is_the_same_as(&self, of: &Relay<'_>) {
        let (url, target) = (self.url(), of.url());
        let confirm = format!("--confirm={url}");
        self.world
            .runs(["relay", "alias", &url, "--of", &target, &confirm])
            .await;
        lock(&self.world.script).second.push((self.index, of.index));
    }

    pub fn url(&self) -> String {
        lock(&self.world.script).relays[self.index].clone()
    }

    /// Nobody of ours reaches the relay from `from` to `to`; its own clients do.
    pub fn away(&self, from: &str, to: &str) {
        let away = Away {
            relay: self.index,
            from: from.into(),
            to: to.into(),
        };
        lock(&self.world.script).away.push(away);
    }

    /// The relay gets `note` at `at`, and hands it on to who listens.
    pub async fn gets(&self, note: &Note, at: &str) {
        let (world, at) = (self.world, Moment::from(at));
        world.go(at).await;
        let event = sent(&note.event);
        lock(&world.seen).sighted.entry(event.id.0).or_default();
        // Who listens at two addresses of a relay hears it twice.
        for relay in world.addresses(self.index) {
            let note = note.clone();
            lock(&world.script).got.push(Got { relay, note, at });
        }
        world.handle(self.index).publish(0, event);
        if lock(&world.script).away_at(self.index, at).is_none() {
            world.heard(&[self.index]).await;
        }
    }
}

/// `event` as the relays send it.
fn sent(event: &nostr::prelude::Event) -> Event {
    Event {
        id: EventId(event.id.to_bytes()),
        pubkey: PubKey(event.pubkey.to_bytes()),
        created_at: event.created_at.as_secs(),
        kind: Kind(event.kind.as_u16()),
        tags: event
            .tags
            .iter()
            .map(|tag| tag.as_slice().to_vec())
            .collect(),
        content: event.content.clone(),
        sig: event.sig.to_bytes(),
    }
}
