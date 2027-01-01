//! The one sender of the events that this installation signed, those about relays and those of the ranking: one line for
//! each relay that the user named, on one connection that stays open. It reads what is due from the table alone, so a
//! start goes on where the last run stopped, with the same bytes.

use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::clock;
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::said::clean;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_net::addr::Kind;
use bigbrotr_net::dial::Resolve;
use bigbrotr_net::publish::{self, Answer, Opened, Outgoing};
use bigbrotr_store::Store;
use bigbrotr_store::pg::rows::own_events::{Publication, Send, Try};

use tokio::time::Instant;

use super::{Way, time};

const POLL: Duration = Duration::from_secs(10);
/// The events of one batch, and the time between two: a relay gets ten a second at most.
const BATCH: i64 = 500;
const GAP: Duration = Duration::from_millis(100);
/// The waits after tries in vain, of an event, of a relay, and of all that is of one publication.
const STEPS_MS: [i64; 4] = [60_000, 240_000, 1_500_000, 1_800_000];

/// A wait that grows with each try in vain.
#[derive(Clone, Copy, Debug, Default)]
struct Rest {
    vain: usize,
    until_ms: i64,
}

impl Rest {
    fn grow(&mut self, now_ms: i64) {
        self.until_ms = now_ms + step_ms(self.vain);
        self.vain += 1;
    }
}

fn step_ms(vain: usize) -> i64 {
    STEPS_MS[vain.min(STEPS_MS.len() - 1)]
}

/// As the record writes it.
fn word(reason: CheckReason) -> String {
    let word = serde_json::to_value(reason).ok();
    word.and_then(|w| w.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// What goes to one relay.
pub(super) struct Line<R> {
    store: Arc<Store>,
    way: Arc<Way<R>>,
    url: RelayUrl,
    /// In their order: an event about a relay is of use for some hours, and a first ranking takes hours to send.
    lanes: Vec<(Publication, Rest)>,
    open: Option<Opened>,
    rest: Rest,
}

/// One line for each relay of `routes`.
pub(super) fn lines<R>(
    store: &Arc<Store>,
    way: &Arc<Way<R>>,
    routes: &[(Publication, Vec<RelayUrl>)],
) -> Vec<Line<R>> {
    let mut out: Vec<Line<R>> = Vec::new();
    for (publication, relays) in routes {
        for url in relays {
            let lane = (*publication, Rest::default());
            match out.iter_mut().find(|line| line.url == *url) {
                Some(line) => line.lanes.push(lane),
                None => out.push(Line {
                    store: Arc::clone(store),
                    way: Arc::clone(way),
                    url: url.clone(),
                    lanes: vec![lane],
                    open: None,
                    rest: Rest::default(),
                }),
            }
        }
    }
    out
}

impl<R: Resolve + std::marker::Send + Sync> Line<R> {
    pub(super) async fn run(mut self) {
        loop {
            while self.pass(clock::now_ms()).await {}
            let wait = tokio::time::sleep(POLL);
            match &mut self.open {
                None => wait.await,
                Some(open) => tokio::select! {
                    () = wait => {}
                    () = open.ended() => self.open = None,
                },
            }
        }
    }

    /// Sends one batch of what is due at `now_ms`; whether there was one.
    ///
    /// A relay that gives no connection or no answer, or asks for less, rests before it gets more of anything. One that
    /// answers and takes nothing of a batch gets one event of that publication alone after each rest, until it takes one:
    /// a first ranking has 80,000 events, and who refuses them all is not asked 80,000 times.
    pub(super) async fn pass(&mut self, now_ms: i64) -> bool {
        if now_ms < self.rest.until_ms {
            return false;
        }
        let Some((lane, due)) = self.due(now_ms).await else {
            return false;
        };
        let (sends, events): (Vec<Send>, Vec<Outgoing>) = due.into_iter().unzip();
        let mut open = match self.opened().await {
            Ok(open) => open,
            Err(Answer::Paused(pause)) => {
                self.rest.until_ms = pause.until_ms;
                return false;
            }
            Err(answer) => {
                for send in &sends {
                    self.answered(send, &answer, now_ms).await;
                }
                self.rest.grow(now_ms);
                return false;
            }
        };
        let (mut answers, mut taken, mut is_heard, mut is_slower) = (0, 0, false, false);
        let begun = Instant::now();
        let at_ms = || now_ms + i64::try_from(begun.elapsed().as_millis()).unwrap_or(0);
        let mut batch = open.send_all(&events, GAP, &self.url, &self.way.table);
        while let Some((i, answer)) = batch.next().await {
            answers += 1;
            taken += usize::from(self.answered(&sends[i], &answer, at_ms()).await);
            if let Answer::Ok { accepted, message } = &answer {
                is_heard = true;
                is_slower |= !accepted && Closed::parse(message) == Closed::RateLimited;
            }
        }
        // A connection that gave no answer can be dead without a word of it.
        let stays = batch.stays() && is_heard;
        self.open = stays.then_some(open);
        let now_ms = at_ms();
        let lane = &mut self.lanes[lane].1;
        if taken > 0 {
            (self.rest.vain, lane.vain) = (0, 0);
        }
        if is_slower || !is_heard || answers < sends.len() {
            self.rest.grow(now_ms);
        } else if taken == 0 {
            lane.grow(now_ms);
        }
        true
    }

    /// The next batch, and the place of its publication in `lanes`.
    async fn due(&self, now_ms: i64) -> Option<(usize, Vec<(Send, Outgoing)>)> {
        for (i, (publication, rest)) in self.lanes.iter().enumerate() {
            if now_ms < rest.until_ms {
                continue;
            }
            let most = if rest.vain == 0 { BATCH } else { 1 };
            let url = self.url.as_str();
            let due = self.store.due_sends(time(now_ms), url, *publication, most);
            match due.await {
                Ok(due) if due.is_empty() => {}
                Ok(due) => {
                    let event = |s: Send| Some((Outgoing::of(&s.event).ok()?, s));
                    let due = due.into_iter().filter_map(event);
                    return Some((i, due.map(|(event, send)| (send, event)).collect()));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "what is due to another relay is not read: read again soon");
                    return None;
                }
            }
        }
        None
    }

    async fn opened(&mut self) -> Result<Opened, Answer> {
        if let Some(open) = self.open.take() {
            return Ok(open);
        }
        let Way {
            guard,
            resolver,
            table,
        } = &*self.way;
        publish::open(&self.url, Kind::Live, guard, &**resolver, table).await
    }

    /// Writes the answer to one try of `send` at `now_ms`; whether the relay has the event.
    async fn answered(&self, send: &Send, answer: &Answer, now_ms: i64) -> bool {
        let (is_taken, text) = match answer {
            Answer::Ok { accepted, message } => (
                *accepted || Closed::parse(message) == Closed::Duplicate,
                match message.as_str() {
                    "" if *accepted => "ok".to_owned(),
                    "" => "no reason".to_owned(),
                    said => clean(&said.replace(char::is_control, " ")),
                },
            ),
            Answer::Failed(failure) => (false, word(failure.reason)),
            Answer::Refused(refusal, _) => (false, refusal.key().to_owned()),
            Answer::Paused(_) => return false,
        };
        let vain = usize::try_from(send.attempts).unwrap_or(0);
        let outcome = match is_taken {
            true => Try::Sent(time(now_ms)),
            false => Try::Again(time(now_ms + step_ms(vain))),
        };
        let url = self.url.as_str();
        // A newer event can have its address by now: then there is nothing to write.
        if let Err(e) = self.store.tried_send(&send.id, url, &text, outcome).await {
            tracing::warn!(error = %e, "the answer of another relay is not written: the event goes out again");
        }
        is_taken
    }
}
