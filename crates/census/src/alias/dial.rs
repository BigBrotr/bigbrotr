//! What the alias tests ask of the relays, on the dialer of the census. Each connection takes the turn of its host and
//! passes its budget (`validate::budget`) and the dial guard, as an attempt on a candidate does. It has no `checks` row:
//! a refused answer pauses the host for both roles, and no day counter of refusals, which stand beside those rows,
//! holds it.
//!
//! Hostile relays: an answer is read within the limits of `monitor::Reader` and of `net::fetch`. A redirect of a NIP-11
//! GET is followed on the host of the test only: a relay cannot send this host to another one.

use std::collections::HashSet;
use std::sync::PoisonError;

use bigbrotr_core::refusal::{Refusal, SPREAD_PERMILLE};
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_net::addr::{Kind, LIVE_PER_HOST, LIVE_PER_RELAY};
use bigbrotr_net::dial::{self, DialError, Dialed, Failed, Resolve, Socket};
use bigbrotr_net::fetch::{DOCUMENT_MAX, Fail, Fetch, HttpUrl, NIP11, Step};
use bigbrotr_net::msg::Filter;
use bigbrotr_net::validate::{self as steps, Validation};
use bigbrotr_store::pg::rows::endpoint::Step1;
use tokio::time::timeout;

use super::{Answer, Asks, Held, LIMIT, Side};
use crate::catch_all::{access, reading};
use crate::checks::{CLOSE_WAIT, Net, ask, document, system_time};
use crate::monitor::{self, MESSAGE_MAX, Read, Reader, SUB};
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

    async fn random(&self, url: &RelayUrl) -> Result<Step1, Held> {
        let turn = self.turn(url).await;
        self.counted(url).await?;
        // On the heap: the future of a dial is large, and each caller would hold it.
        let asked = Box::pin(self.open_read(turn, (url, None), 0)).await;
        let (open, read) = asked.ok_or(Held::Late)?;
        if let Some(refused) = monitor::test_refusal(&open, read.as_ref(), self.clock.unix_ms()) {
            self.refused(url, refused).await;
        }
        let Some(step1) = reading(&open, read.as_ref()) else {
            return Err(self.paused(url));
        };
        let Step1::CatchAll(mut random) = step1 else {
            return Ok(step1);
        };
        self.table.on_success(url);
        random.doc_norm = self.document(url).await?;
        Ok(Step1::CatchAll(random))
    }

    async fn document(&self, url: &RelayUrl) -> Result<Option<[u8; 32]>, Held> {
        let mut get = Fetch::new(HttpUrl::nip11(url), NIP11, DOCUMENT_MAX);
        let fetched = loop {
            let to = get.url().relay().clone();
            if to.host() != url.host() {
                return Ok(None);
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
        Ok(document(fetched).ok().map(|(found, _)| found.doc_norm))
    }

    async fn content(&self, sides: [Side<'_>; 2], until: i64) -> Result<Option<[Answer; 2]>, Held> {
        let urls = sides.map(|s| s.url);
        let turn = self.pair_turn(urls).await;
        // The reference first: most tests of a host go to it, and one that finds it at its limit counts nothing.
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

    /// The two connections of a comparison, their `REQ`s and their answers (`Asks::content`).
    async fn pair(&self, sides: [Side<'_>; 2], until: i64) -> Result<Option<[Answer; 2]>, Held> {
        let urls = sides.map(|s| s.url);
        let open = |url| {
            dial::dial(
                url,
                &self.guard,
                &self.resolver,
                &self.table,
                Kind::Other,
                MESSAGE_MAX,
            )
        };
        let both = Box::pin(async {
            // Never closed, so a permit always comes.
            let _opens = self.pairs.acquire().await;
            tokio::join!(open(urls[0]), open(urls[1]))
        });
        let mut sockets = match both.await {
            (Ok(url), Ok(reference)) => [url.socket, reference.socket],
            (url, reference) => {
                let held = [
                    self.half(urls[0], url).await,
                    self.half(urls[1], reference).await,
                ];
                return held.into_iter().flatten().next().map_or(Ok(None), Err);
            }
        };
        let mut readers = [(); 2].map(|()| Reader::keeping(SUB, LIMIT));
        let asked = self
            .ask_both(sides, &mut sockets, &mut readers, until)
            .await;
        let [url, reference] = &mut sockets;
        tokio::join!(closed(url), closed(reference));
        let mut held = None;
        let mut answers = [None, None];
        for (i, (read, reader)) in asked?.into_iter().zip(readers).enumerate() {
            let at_ms = self.clock.unix_ms();
            if let Some(refused) = monitor::read_refusal(&read, at_ms) {
                if let Some(relay) = sides[i].relay {
                    self.asks.refusal(relay, at_ms, refused.0);
                }
                held = Some(self.refused(urls[i], refused).await);
            } else if let Some(access) = access(&read) {
                self.table.on_success(urls[i]);
                answers[i] = Some(Answer {
                    access: access.to_owned(),
                    ids: reader.into_ids(),
                });
            }
        }
        match (held, answers) {
            (Some(held), _) => Err(held),
            (None, [Some(url), Some(reference)]) => Ok(Some([url, reference])),
            _ => Ok(None),
        }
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

    /// The two `REQ`s of a comparison, with both request slots taken before the first goes out, and what each side
    /// answered.
    async fn ask_both(
        &self,
        sides: [Side<'_>; 2],
        [url, reference]: &mut [Socket; 2],
        [of_url, of_reference]: &mut [Reader; 2],
        until: i64,
    ) -> Result<[Read; 2], Held> {
        let slots = self.table.request_pair(sides[0].url).await;
        let [slot, other] = slots.map_err(|pause| Held::Later(system_time(pause.until_ms)))?;
        let filter = Filter {
            until: u64::try_from(until).ok(),
            ..Filter::newest(LIMIT)
        };
        let counts = |side: Side<'_>| {
            let relay = side.relay;
            move || {
                if let Some(relay) = relay {
                    self.asks.request(relay, self.clock.unix_ms());
                }
            }
        };
        let [one, two] = sides.map(counts);
        let (a, b) = tokio::join!(
            ask(url, slot, filter.clone(), of_url, one),
            ask(reference, other, filter, of_reference, two)
        );
        Ok([a, b])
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
