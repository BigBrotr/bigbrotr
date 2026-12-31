//! The words in which a story is written, and how they are played.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bigbrotr_core::{Event, EventId, Kind, PubKey};
use bigbrotr_replay::{Config, Handle, Rate, Server};
use secp256k1::Keypair;
use tokio::sync::OnceCell;

use crate::close::AtTheEnd;
use crate::install::{Host, Installation, until};
use crate::proxy::{Shared, lock};
use crate::script::{Away, DAY_MS, DAY_ONE_MS, Got, Moment, Post, Script, sign};
use crate::truth::{self, Known, Truth};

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
    /// Since when it runs.
    runs: Mutex<Option<Instant>>,
    installation: OnceCell<Installation>,
    relays: Mutex<Vec<Arc<Handle>>>,
    authors: Mutex<u8>,
    pub(crate) seen: Shared,
    /// What the story asked and what is true, for the checks at its end.
    asked: Mutex<Vec<Asked>>,
    /// What is wrong, as the questions and the checks found it.
    found: Mutex<Vec<String>>,
    planted: Mutex<Vec<Planted>>,
    pub(crate) at_the_end: Mutex<Vec<AtTheEnd>>,
}

/// A fault that the story put into the installation.
struct Planted {
    what: &'static str,
    /// What one of the finds has to say.
    finds: String,
}

/// One row of an answer as a person expects it, in the terminal and on the page: cells that stand side by side, a tab
/// between two. `*` is a cell that nobody can know before.
#[derive(Clone, Copy)]
pub struct Says {
    pub line: &'static str,
    pub page: &'static str,
}

/// `text` has a line with the cells of `row` side by side. A cell that tells more after a comma or a dot begins with its
/// own.
pub(crate) fn has(text: &str, row: &str) -> bool {
    let row: Vec<&str> = row.split('\t').collect();
    let is = |(cell, own): (&&str, &&str)| {
        let more = cell.strip_prefix(own);
        *own == "*"
            || more.is_some_and(|m| m.is_empty() || m.starts_with(", ") || m.starts_with(" · "))
    };
    text.lines().any(|line| {
        let cells: Vec<&str> = line.split('\t').collect();
        let mut runs = cells.windows(row.len());
        runs.any(|run| run.iter().zip(&row).all(is))
    })
}

/// A question of the story: the arguments of the command, what the script knows, and the words of a person.
#[derive(Clone)]
pub(crate) struct Asked {
    pub(crate) args: Vec<String>,
    pub(crate) known: Known,
    pub(crate) says: Says,
}

impl Asked {
    pub(crate) fn args(&self) -> Vec<&str> {
        self.args.iter().map(String::as_str).collect()
    }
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
            }),
            now: Mutex::new(start.into()),
            runs: Mutex::default(),
            installation: OnceCell::new(),
            relays: Mutex::default(),
            authors: Mutex::new(0),
            seen: Shared::default(),
            asked: Mutex::default(),
            found: Mutex::default(),
            planted: Mutex::default(),
            at_the_end: Mutex::default(),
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
                let migrated = made.run("cli", &["migrate"]).await;
                migrated.unwrap_or_else(|e| panic!("{e}"));
                made.start("collect").await;
                made.start("serve").await;
                for relay in 0..urls.len() {
                    self.connected(&made, relay, 0).await;
                }
                made
            })
            .await
    }

    /// A copy, so that no lock is held while the story waits.
    pub(crate) fn script(&self) -> Script {
        lock(&self.script).clone()
    }

    fn handle(&self, relay: usize) -> Arc<Handle> {
        Arc::clone(&lock(&self.relays)[relay])
    }

    /// The time stands until collect has begun a live session with `relay`, after the first `before` of them. Its own word
    /// says that, for a probe subscribes at the relay as a live session does.
    async fn connected(&self, installation: &Installation, relay: usize, before: usize) {
        let url = lock(&self.script).relays[relay].clone();
        until(&format!("a live session with {url}"), async || {
            installation.sessions(relay) > before
        })
        .await;
    }

    /// The time stands at `at`, and every relay that can be reached has been heard there.
    async fn step(&self, installation: &Installation, at: Moment) {
        installation.host.clock.stand(at);
        *lock(&self.now) = at;
        let script = self.script();
        let is_there = |relay: &usize| script.away_at(*relay, at).is_none();
        self.heard((0..script.relays.len()).filter(is_there)).await;
    }

    /// Collect has read all that `relays` sent.
    async fn heard(&self, relays: impl Iterator<Item = usize>) {
        let relays: Vec<Arc<Handle>> = relays.map(|relay| self.handle(relay)).collect();
        for relay in &relays {
            relay.ping(0);
        }
        let all = async || relays.iter().all(|relay| relay.answered(0));
        let at = *lock(&self.now);
        until(&format!("the answers to a ping at {at:?}"), all).await;
    }

    /// Plays the time up to `to`: each relay goes and comes back at its moment.
    async fn go(&self, to: Moment) {
        let installation = self.installation().await;
        for role in ["maintain", "census"] {
            let ended = installation.stop(role).await;
            ended.unwrap_or_else(|e| panic!("{e}"));
        }
        if let Some(since) = lock(&self.runs).take() {
            let ran = i64::try_from(since.elapsed().as_millis()).unwrap_or(i64::MAX);
            lock(&self.now).0 += ran;
        }
        let now = *lock(&self.now);
        assert!(
            to >= now,
            "the time of the story is {now:?} already, after {to:?}"
        );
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
                    let closed = || installation.closed(away.relay);
                    let before = closed();
                    self.handle(away.relay).kill(0).await;
                    until("collect sees that a relay is gone", async || {
                        closed() > before
                    })
                    .await;
                }
                if away.to == next {
                    let before = installation.sessions(away.relay);
                    let back = self.handle(away.relay).restart(0).await;
                    back.unwrap_or_else(|e| panic!("a relay does not come back: {e}"));
                    self.connected(installation, away.relay, before).await;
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
        *lock(&self.runs) = Some(Instant::now());
        let got = self.script().got;
        for of in &got {
            let id = of.post.event.id.to_bytes();
            let holders = got.iter().filter(|g| g.post.id == of.post.id).count();
            let stored = async || {
                lock(&self.seen)
                    .sighted
                    .get(&id)
                    .is_some_and(|n| *n >= holders)
            };
            until(
                &format!("{} from {holders} relays in the record", of.post.id),
                stored,
            )
            .await;
        }
        installation.start("census").await;
        installation.start("maintain").await;
        self.counted(installation).await;
    }

    /// `installation` has counted the days that are over.
    pub(crate) async fn counted(&self, installation: &Installation) {
        let over = Moment(lock(&self.now).0 - DAY_MS);
        if over.0 >= DAY_ONE_MS {
            installation.counted(&over.date()).await;
        }
    }

    /// What the script says is true. The time runs from the last `until` on, for an hour at most.
    pub(crate) fn truth(&self) -> Truth {
        Truth::new(self.script(), Moment(lock(&self.now).0 + HOUR_MS))
    }

    /// The product answers `args` in the terminal and in its document. The document says what the script knows, and the
    /// terminal `says` a row that a person worked out, against a mistake that the oracle and the product share. At the end
    /// of the story the question is asked again, in every other way.
    pub async fn asks<const N: usize>(&self, args: [&str; N], known: Known, says: Says) {
        let asked = Asked {
            args: args.map(str::to_owned).to_vec(),
            known,
            says,
        };
        for wrong in self.wrong(self.installation().await, &asked).await {
            self.finds(wrong);
        }
        lock(&self.asked).push(asked);
    }

    pub(crate) fn asked(&self) -> Vec<Asked> {
        lock(&self.asked).clone()
    }

    pub(crate) fn finds(&self, wrong: String) {
        eprintln!("{wrong}");
        lock(&self.found).push(wrong);
    }

    /// Puts the fault `what` into ClickHouse, as the state that it leaves or that a reader sees while it lasts. One of the
    /// finds has to say `finds`. What the story asked before has to be right.
    pub async fn plant(&self, what: &'static str, sql: &[String], finds: &str) {
        assert_eq!(*lock(&self.found), [""; 0], "before a fault is planted");
        let installation = self.installation().await;
        for sql in sql {
            installation.changes(sql).await;
        }
        let finds = finds.to_owned();
        lock(&self.planted).push(Planted { what, finds });
    }

    /// The story proves `checks` too, beside what every story does at its end.
    pub fn at_the_end(&self, checks: &[AtTheEnd]) {
        lock(&self.at_the_end).extend(checks);
    }

    /// Nothing was found, or each fault that the story planted was.
    pub(crate) fn is_right(&self) {
        let (found, planted) = (lock(&self.found).join("\n"), lock(&self.planted));
        if planted.is_empty() {
            assert!(found.is_empty(), "{found}");
        }
        for of in planted.iter() {
            assert!(
                found.contains(&of.finds),
                "nothing finds {}: no {:?} in\n{found}",
                of.what,
                of.finds
            );
        }
    }

    /// Asks `of` one installation in both ways, and gives where the answer is wrong.
    pub(crate) async fn wrong(&self, of: &Installation, asked: &Asked) -> Vec<String> {
        let args = asked.args();
        let (text, mut found) = tokio::join!(
            of.run("read", &args),
            self.wrong_document(of, &args, &asked.known)
        );
        match text {
            Ok(text) if has(&text, asked.says.line) => {}
            Ok(text) => found.push(format!(
                "bigbrotr {} has no line {:?}:\n{text}",
                args.join(" "),
                asked.says.line
            )),
            Err(e) => found.push(e),
        }
        found
    }

    /// Where the document of `args` does not say what the script knows.
    pub(crate) async fn wrong_document(
        &self,
        of: &Installation,
        args: &[&str],
        known: &Known,
    ) -> Vec<String> {
        let wrong = match of.doc("read", args).await {
            Ok(doc) => truth::wrong(&self.truth().of(known), &doc),
            Err(e) => return vec![e],
        };
        let said = wrong
            .iter()
            .map(|w| format!("bigbrotr {}: {w}", args.join(" ")));
        said.collect()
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
    pub fn note(&self, at: &str, text: &str) -> Post {
        sign(&self.0, at.into(), text, None)
    }

    /// Asks at `at` for the deletion of `post`; a relay has the request once it gets it.
    pub fn deletes(&self, post: &Post, at: &str) -> Post {
        sign(&self.0, at.into(), "", Some(post))
    }
}

impl Relay<'_> {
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

    /// The relay gets `post` at `at`, and hands it on to who listens.
    pub async fn gets(&self, post: &Post, at: &str) {
        let (world, at) = (self.world, Moment::from(at));
        world.go(at).await;
        let event = sent(&post.event);
        lock(&world.seen).sighted.entry(event.id.0).or_default();
        let got = Got {
            relay: self.index,
            post: post.clone(),
            at,
        };
        lock(&world.script).got.push(got);
        world.handle(self.index).publish(0, event);
        if lock(&world.script).away_at(self.index, at).is_none() {
            world.heard([self.index].into_iter()).await;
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
