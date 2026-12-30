//! What the alias tests ask of the relays, on the dialer of the census. Each connection takes the turn of its host and
//! passes its budget (`validate::budget`) and the dial guard, as an attempt on a candidate does. It has no `checks` row:
//! a refused answer pauses the host for both roles, and no day counter of refusals, which stand beside those rows,
//! holds it.
//!
//! Hostile relays: an answer is read within the limits of `monitor::Reader` and of `net::fetch`. A redirect of a NIP-11
//! GET is followed on the host of the test only: a relay cannot send this host to another one.

use std::collections::{BTreeSet, HashSet};
use std::sync::PoisonError;

use bigbrotr_core::refusal::{Refusal, SPREAD_PERMILLE};
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_net::addr::{Kind, LIVE_PER_HOST, LIVE_PER_RELAY, RequestSlot};
use bigbrotr_net::dial::{self, DialError, Dialed, Failed, Resolve, Socket};
use bigbrotr_net::fetch::{DOCUMENT_MAX, Fail, Fetch, HttpUrl, NIP11, Step};
use bigbrotr_net::msg::Filter;
use bigbrotr_net::validate::{self as steps, Validation};
use bigbrotr_store::pg::rows::endpoint::Step1;
use tokio::time::timeout;

use super::{Answer, Asks, Document, EVENTS, Held, LIMIT, Path, Side, alike, shared};
use crate::catch_all::{access, reading};
use crate::checks::{CLOSE_WAIT, Net, ask, document, system_time};
use crate::monitor::{self, MESSAGE_MAX, NoDocument, Open, Read, ReadEnd, Reader, SUB};
use crate::part::{Share, Unit, Use};
use crate::validate::{self, Budget, Outcome};

impl<R: Resolve + Sync> Asks for Net<R> {
    fn dials(&self, network: Network) -> bool {
        self.guard.dials(network)
    }

    async fn attempt(&self, url: &RelayUrl, at_ms: i64) -> Outcome {
        validate::attempt(self, url, at_ms).await
    }

    async fn room(&self, url: &RelayUrl) -> Result<(), Held> {
        let at = system_time(self.clock.unix_ms());
        held(validate::room(self, url, at, (LIVE_PER_RELAY, LIVE_PER_HOST)).await)
    }

    async fn random(&self, url: &RelayUrl, until: i64) -> Result<Path, Held> {
        let side = Side {
            url,
            relay: None,
            twice: false,
        };
        let (open, asked) = match self.one(side, until).await? {
            Ok(asked) => (Open::default(), Some(asked)),
            Err(failed) => {
                let failed = *failed;
                let open = Open {
                    failure: Some(failed.reason),
                    kept: failed.kept,
                    ..Open::default()
                };
                (open, None)
            }
        };
        let read = asked.as_ref().map(|a| &a.read);
        if let Some(refused) = monitor::test_refusal(&open, read, self.clock.unix_ms()) {
            self.refused(url, refused).await;
        }
        let step1 = reading(&open, read).ok_or_else(|| self.paused(url))?;
        Ok(match (step1, asked) {
            (Step1::CatchAll(random), Some(asked)) => {
                self.table.on_success(url);
                Path::CatchAll(Answer {
                    access: random.access,
                    ids: asked.ids,
                    shuffles: false,
                })
            }
            (Step1::ByPath, _) => Path::ByPath,
            _ => Path::NoResult,
        })
    }

    async fn document(&self, url: &RelayUrl) -> Result<Document, Held> {
        let mut get = Fetch::new(HttpUrl::nip11(url), NIP11, DOCUMENT_MAX);
        let fetched = loop {
            let to = get.url().relay().clone();
            if to.host() != url.host() {
                return Ok(Document::None);
            }
            let turn = self.get_turn(&to).await;
            self.counted(&to).await?;
            let step = Box::pin(get.step(&self.guard, &self.resolver, &self.table));
            match turn.open(step).await.map_err(|_| Held::Late)? {
                Ok(Step::Done(got)) => break Ok(got),
                Ok(Step::Redirect { to, .. }) => get = to,
                Err(Fail::Dial(DialError::Paused(_))) => return Err(self.paused(url)),
                Err(e) => break Err(e),
            }
        };
        Ok(match document(fetched) {
            Ok((found, _)) => Document::Of(found.doc_norm),
            Err(NoDocument::Fetch(Fail::Http(status))) if status == 429 || status >= 500 => {
                Document::Unknown
            }
            Err(NoDocument::Fetch(Fail::Http(_) | Fail::Redirect { .. }))
            | Err(NoDocument::Body(_)) => Document::None,
            Err(NoDocument::Fetch(Fail::Dial(_) | Fail::TooLarge)) => Document::Unknown,
        })
    }

    async fn answer(&self, side: Side<'_>, until: i64) -> Result<Option<Answer>, Held> {
        match self.one(side, until).await? {
            Ok(asked) => self.said(side, asked).await,
            Err(failed) => self.half(side.url, Err(failed)).await.map_or(Ok(None), Err),
        }
    }

    async fn content(&self, sides: [Side<'_>; 2], until: i64) -> Result<Option<[Answer; 2]>, Held> {
        let urls = sides.map(|s| s.url);
        let turn = self.pair_turn(urls).await;
        // The reference first: one that finds it at its limit counts nothing.
        let [url, reference] = urls;
        self.counted(reference).await?;
        if let Err(held) = self.counted(url).await {
            turn.undialled(reference);
            return Err(held);
        }
        // The turn holds to the end of the answers, not of the opens as that of a check: a check that opened beside
        // them would be a third connection of the census to the host (docs/spec/census.md#pace, rule 2).
        turn.open(Box::pin(self.pair(sides, until)))
            .await
            .map_err(|_| Held::Late)?
    }

    fn unit(&self, host: &str, what: Use) -> Option<Unit> {
        self.parts.unit(host, what, self.clock.unix_ms())
    }

    fn full(&self) -> Vec<String> {
        self.parts.full(self.clock.unix_ms())
    }

    fn changed(&self) -> HashSet<u32> {
        std::mem::take(&mut *self.changed.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// What one connection of a comparison read.
struct Asked {
    read: Read,
    ids: BTreeSet<[u8; 32]>,
    shuffles: bool,
}

impl<R: Resolve + Sync> Net<R> {
    /// The budget of one dial to `url`, counted now.
    async fn counted(&self, url: &RelayUrl) -> Result<(), Held> {
        let at = system_time(self.clock.unix_ms());
        held(validate::budget(self, url, at, Share::Unit).await)
    }

    /// The end of a test that the pause of the host of `url` stopped.
    fn paused(&self, url: &RelayUrl) -> Held {
        self.table
            .paused(url)
            .map_or(Held::Late, |p| Held::Later(system_time(p.until_ms)))
    }

    /// Pauses the host of `url` for both roles after a refused answer, with the wait that the relay named.
    async fn refused(&self, url: &RelayUrl, (refusal, own): (Refusal, Option<u32>)) -> Held {
        let spread = rand::random_range(-SPREAD_PERMILLE..=SPREAD_PERMILLE);
        self.table.refused(url, refusal, own, spread);
        validate::write_pause(self, url, system_time(self.clock.unix_ms())).await;
        self.paused(url)
    }

    async fn dial(&self, url: &RelayUrl) -> Result<Dialed, Box<Failed>> {
        let (guard, table) = (&self.guard, &self.table);
        dial::dial(url, guard, &self.resolver, table, Kind::Other, MESSAGE_MAX).await
    }

    /// One connection to `side` with its `REQ`s, in the turn of its host. `Err` in it: the dial failed.
    async fn one(&self, side: Side<'_>, until: i64) -> Result<Result<Asked, Box<Failed>>, Held> {
        let turn = self.turn(side.url).await;
        self.counted(side.url).await?;
        // On the heap: the future of a dial is large, and each caller would hold it.
        let dialed = turn.open(Box::pin(self.dial(side.url))).await;
        let mut socket = match dialed.map_err(|_| Held::Late)? {
            Ok(dialed) => dialed.socket,
            Err(failed) => return Ok(Err(failed)),
        };
        let slot = self.table.request(side.url).await;
        let asked = match slot {
            Ok(slot) => self.ask_side(side, &mut socket, slot, until).await,
            Err(_) => Asked {
                read: Reader::default().read(ReadEnd::Paused),
                ids: BTreeSet::new(),
                shuffles: false,
            },
        };
        closed(&mut socket).await;
        Ok(Ok(asked))
    }

    /// The `REQ` of a comparison to `side` with its request `slot`, and the second one that says whether it shuffles. The
    /// first answer counts whatever comes of the second.
    async fn ask_side(
        &self,
        side: Side<'_>,
        socket: &mut Socket,
        slot: RequestSlot,
        until: i64,
    ) -> Asked {
        let filter = Filter {
            until: u64::try_from(until).ok(),
            ..Filter::newest(LIMIT)
        };
        let sent = || {
            if let Some(relay) = side.relay {
                self.asks.request(relay, self.clock.unix_ms());
            }
        };
        let mut reader = Reader::keeping(SUB, LIMIT);
        let read = ask(socket, slot, filter.clone(), &mut reader, sent).await;
        let mut asked = Asked {
            read,
            ids: reader.into_ids(),
            shuffles: false,
        };
        if side.twice
            && asked.read.end == ReadEnd::Eose
            && asked.ids.len() >= EVENTS
            && let Ok(slot) = self.table.request(side.url).await
        {
            let mut reader = Reader::keeping(SUB, LIMIT);
            let read = ask(socket, slot, filter, &mut reader, sent).await;
            if let Some(refused) = monitor::read_refusal(&read, self.clock.unix_ms()) {
                self.refused_by(side, refused).await;
            }
            let ids = reader.into_ids();
            asked.shuffles = ids.len() >= EVENTS && !alike(shared(&asked.ids, &ids));
        }
        asked
    }

    /// What `side` answered; `None`: no valid answer. A refused one holds the test.
    async fn said(&self, side: Side<'_>, asked: Asked) -> Result<Option<Answer>, Held> {
        if let Some(refused) = monitor::read_refusal(&asked.read, self.clock.unix_ms()) {
            return Err(self.refused_by(side, refused).await);
        }
        if asked.read.end == ReadEnd::Paused {
            return Err(self.paused(side.url));
        }
        Ok(access(&asked.read).map(|access| {
            self.table.on_success(side.url);
            Answer {
                access: access.to_owned(),
                ids: asked.ids,
                shuffles: asked.shuffles,
            }
        }))
    }

    /// `refused`, of a URL that can be a relay: its day counts it.
    async fn refused_by(&self, side: Side<'_>, refused: (Refusal, Option<u32>)) -> Held {
        if let Some(relay) = side.relay {
            self.asks.refusal(relay, self.clock.unix_ms(), refused.0);
        }
        self.refused(side.url, refused).await
    }

    /// The two connections of a comparison, their `REQ`s and their answers (`Asks::content`).
    async fn pair(&self, sides: [Side<'_>; 2], until: i64) -> Result<Option<[Answer; 2]>, Held> {
        let urls = sides.map(|s| s.url);
        let both = Box::pin(async {
            // Never closed, so a permit always comes.
            let _opens = self.pairs.acquire().await;
            tokio::join!(self.dial(urls[0]), self.dial(urls[1]))
        });
        let [mut one, mut two] = match both.await {
            (Ok(url), Ok(reference)) => [url.socket, reference.socket],
            (url, reference) => {
                let held = [
                    self.half(urls[0], url).await,
                    self.half(urls[1], reference).await,
                ];
                return held.into_iter().flatten().next().map_or(Ok(None), Err);
            }
        };
        // Both slots before the first `REQ` goes out.
        let slots = self.table.request_pair(urls[0]).await;
        let asked = match slots {
            Ok([first, second]) => Ok(tokio::join!(
                self.ask_side(sides[0], &mut one, first, until),
                self.ask_side(sides[1], &mut two, second, until)
            )),
            Err(pause) => Err(Held::Later(system_time(pause.until_ms))),
        };
        tokio::join!(closed(&mut one), closed(&mut two));
        let (url, reference) = asked?;
        // Each refused answer pauses the host and counts, also when the other side held the test already.
        let (url, reference) = (
            self.said(sides[0], url).await,
            self.said(sides[1], reference).await,
        );
        Ok(url?
            .zip(reference?)
            .map(|(url, reference)| [url, reference]))
    }

    /// One side of a comparison of which a side did not open: a socket closes, and a failed dial that its host refused
    /// or paused holds the test.
    async fn half(&self, url: &RelayUrl, dialed: Result<Dialed, Box<Failed>>) -> Option<Held> {
        let failed = match dialed {
            Ok(mut dialed) => {
                closed(&mut dialed.socket).await;
                return None;
            }
            Err(failed) => failed,
        };
        match steps::dial_failed(url, &self.table, &failed) {
            Validation::Refused(..) => {
                validate::write_pause(self, url, system_time(self.clock.unix_ms())).await;
                Some(self.paused(url))
            }
            Validation::Paused(pause) => Some(Held::Later(system_time(pause.until_ms))),
            Validation::Pass | Validation::Fail(_) => None,
        }
    }
}

fn held(budget: Budget) -> Result<(), Held> {
    match budget {
        Budget::Dial => Ok(()),
        Budget::Paused(until) => Err(Held::Later(until)),
        Budget::Late => Err(Held::Late),
    }
}

async fn closed(socket: &mut Socket) {
    let _ = timeout(CLOSE_WAIT, socket.ws.close(None)).await;
}
