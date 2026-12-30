//! One connection of the archive relay: one task that reads the messages of the client, runs its reads one after the
//! other, and writes. The client sets the pace: serve reads its next message and starts its next read only when it has
//! taken enough of what waits for it, so a client that stops reading holds one answer and no more.

use std::collections::{HashSet, VecDeque};
use std::future::{Future, pending};
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll, ready};
use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_core::EventId;
use bigbrotr_core::clock;
use bigbrotr_net::neg::{Room, ServerSet};
use bigbrotr_query::live::{Arrived, Lane, Watch};
use bigbrotr_query::{Filter, Lacks, Party, ServedCount};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;
use tokio::time::{Instant, interval, sleep_until, timeout};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error, Message};

use super::frame::{
    self, Ends, Frame, MAX_MESSAGE, Reason, Refused, closed, count, eose, neg_err, neg_msg, notice,
    ok, reason, sent,
};
use super::history::History;
use super::sync::{self, Answered, Ended, Rest, Sync};
use super::tail::{Batch, Batches, LATE_S, Walked};
use super::{Reader, auth};
use crate::http::{Open, Problem};

/// serve reads no message while more than this waits for the client.
const INPUT_ROOM: usize = 256 * 1024;
/// The messages of a client in its steady state, and the ones that it can send at once before (start values). Beyond
/// them they wait in the socket.
const MESSAGE_EVERY: Duration = Duration::from_millis(50);
const BURST: u32 = 100;
/// How often serve asks whether the client is there, and the longest time without a word from it.
const PING_EVERY: Duration = Duration::from_secs(30);
const SILENCE: Duration = Duration::from_secs(90);
/// The time of a close, which the client may never read.
const CLOSE_TIME: Duration = Duration::from_secs(2);
/// The bytes of live events that are in line for the socket: past them the rest of a batch stays with the tail (start
/// value).
const AHEAD: usize = 64 * 1024;
/// The most bytes of live events that wait for the end of a history: past them the connection takes no batch of the tail
/// (start value).
const TAIL_ROOM: usize = 1 << 20;
const SLOW: &str = "error: slow consumer";
/// An event that history gave can come with an epoch that was open then: the ids are kept until the walk of each lane is
/// past the end of history, by so much as the clock of collect can differ from this one (start value).
const SEAM_MS: u64 = 10_000;
/// Each of the ids takes this many records of the memory of the NIP-77 sessions: a set has up to half of its places free.
const GIVEN_ROOM: usize = 2;
/// The most distinct events of a `COUNT` of several filters: serve holds their ids to count each once (start value).
const COUNTED: usize = 100_000;
/// Each of them takes this many records of the memory of the NIP-77 sessions: the set, and the rows of the read that adds
/// to it.
const COUNTED_ROOM: usize = 3;

/// What waits for the client.
struct Item {
    what: What,
    /// The request that it answers, for `Out::forget`.
    of: u64,
    /// The place of that request among those of its address.
    _open: Option<Open>,
}

enum What {
    Message(Message),
    /// A live event of `bytes` for the subscription `sub`. Its text is made when it goes out: until then the tail alone
    /// holds it, once for all that wait for it.
    Live {
        sub: Arc<str>,
        event: Weak<Arrived>,
        bytes: usize,
    },
}

impl What {
    /// The bytes of an answer, and those of a live event, for which the client did not ask.
    fn bytes(&self) -> (usize, usize) {
        match self {
            What::Message(message) => (message.len(), 0),
            What::Live { bytes, .. } => (0, *bytes),
        }
    }
}

#[derive(Default)]
struct Out {
    items: VecDeque<Item>,
    /// The bytes of the answers.
    bytes: usize,
    /// Those of the live events.
    live: usize,
    /// The tail holds a live event no more that the client has still to get.
    has_lost: bool,
    /// The socket holds bytes that it has not sent.
    is_open: bool,
}

impl Out {
    fn push(&mut self, of: u64, text: String) {
        self.put(of, What::Message(Message::text(text)));
    }

    fn put(&mut self, of: u64, what: What) {
        let (bytes, live) = what.bytes();
        self.bytes += bytes;
        self.live += live;
        self.is_open = true;
        self.items.push_back(Item {
            what,
            of,
            _open: None,
        });
    }

    /// `open` goes when the client has taken what waits now.
    fn hold(&mut self, open: Option<Open>) {
        if let Some(last) = self.items.back_mut() {
            last._open = open;
        }
    }

    /// Takes back what request `of` still sends.
    fn forget(&mut self, of: u64) {
        self.items.retain(|item| item.of != of);
        self.bytes = self.items.iter().map(|i| i.what.bytes().0).sum();
        self.live = self.items.iter().map(|i| i.what.bytes().1).sum();
    }

    /// Writes all of it, or up to a live event that is lost. A call that is dropped loses nothing, and the next one goes
    /// on.
    fn poll_write<S>(
        &mut self,
        socket: &mut WebSocketStream<S>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), Error>>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        loop {
            if self.items.is_empty() {
                ready!(socket.poll_flush_unpin(cx))?;
                self.is_open = false;
                return Poll::Ready(Ok(()));
            }
            ready!(socket.poll_ready_unpin(cx))?;
            if let Some(item) = self.items.pop_front() {
                let (bytes, live) = item.what.bytes();
                self.bytes -= bytes;
                self.live -= live;
                let message = match item.what {
                    What::Message(message) => message,
                    What::Live { sub, event, .. } => match event.upgrade() {
                        Some(event) => Message::text(sent(&sub, &event.json)),
                        None => {
                            self.has_lost = true;
                            return Poll::Ready(Ok(()));
                        }
                    },
                };
                socket.start_send_unpin(message)?;
            }
        }
    }
}

/// The pace of the messages of a client: each one costs `MESSAGE_EVERY`, and `BURST` of them can be ahead.
struct Pace(Instant);

impl Pace {
    fn count(&mut self) {
        self.0 = self.0.max(Instant::now()) + MESSAGE_EVERY;
    }

    /// When the next one may come.
    fn next(&self) -> Instant {
        let ahead = MESSAGE_EVERY * BURST;
        self.0.checked_sub(ahead).unwrap_or(self.0)
    }
}

/// A read that a client asked for.
struct Job {
    /// Its number, by which its answers are known.
    of: u64,
    sub: String,
    /// The keys that were proven when it was asked: a request is read for them from its start to its end.
    party: Party,
    ask: Ask,
}

enum Ask {
    Req(History),
    Count(Vec<Filter>),
    /// `None`: taken by the step.
    Sync(Option<Box<sync::Message>>),
}

/// What one step of a job says to the client.
#[derive(Default)]
struct Said {
    texts: Vec<String>,
    /// The events of a `REQ` among them that can arrive again.
    ids: Vec<EventId>,
    open: Option<Open>,
    /// The job has more to say.
    goes_on: bool,
    /// The request was refused: its subscription is over too.
    is_refused: bool,
    /// The session of NIP-77 after its answer.
    rest: Option<Rest>,
}

type Running = Pin<Box<dyn Future<Output = (Job, Said)> + Send>>;

impl Job {
    async fn step(mut self, reader: Reader) -> (Job, Said) {
        let sub = &self.sub;
        let refused = |text: String| Said {
            texts: vec![text],
            is_refused: true,
            ..Said::default()
        };
        let said = match &mut self.ask {
            Ask::Req(history) => match history.step(&reader).await {
                Ok(step) => {
                    let mut texts: Vec<String> =
                        step.events.iter().map(|e| sent(sub, &e.json)).collect();
                    texts.extend(step.end.map(|hint| eose(sub, hint)));
                    Said {
                        texts,
                        ids: step.ids,
                        open: step.open,
                        goes_on: step.end.is_none(),
                        ..Said::default()
                    }
                }
                Err(why) => refused(why.closed(sub)),
            },
            Ask::Count(filters) => match counted(&reader, filters).await {
                Ok((n, open)) => Said {
                    texts: vec![count(sub, n)],
                    open,
                    ..Said::default()
                },
                Err(why) => refused(why.closed(sub)),
            },
            Ask::Sync(message) => match message.take() {
                Some(message) => match sync::answer(*message, &reader).await {
                    Ok(Answered { rest, text, open }) => Said {
                        texts: vec![neg_msg(sub, &text)],
                        open,
                        rest: Some(rest),
                        ..Said::default()
                    },
                    Err(Ended { why, cap }) => refused(neg_err(sub, &why.text, cap)),
                },
                None => Said::default(),
            },
        };
        (self, said)
    }
}

/// The number of the events that a `REQ` of `filters` sends with no `limit`. A filter with no condition has the events of
/// each one beside it.
async fn counted(
    reader: &Reader,
    filters: &[Filter],
) -> Result<(ServedCount, Option<Open>), Reason> {
    reader.admit(filters.iter()).await?;
    let of_all = filters.iter().find(|filter| filter.is_of_all());
    if let ([one], _) | (_, Some(one)) = (filters, of_all) {
        let read = reader.ask(async |core, budget| {
            let lacks = core.lacks_of_relay(one, &reader.party, budget).await?;
            let count = core.served_count(one, &reader.party, budget).await?;
            Ok((count, lacks))
        });
        let ((count, lacks), open) = read.await.map_err(|e| reason(&e))?;
        return Ok((known(count, &lacks)?, open));
    }
    let relay = reader.app.relay();
    let most = COUNTED.min(relay.limits.sessions.in_memory / COUNTED_ROOM);
    let room = relay.syncs.room(most * COUNTED_ROOM);
    let _room = room.map_err(|e| Reason::new(&e.to_string()))?;
    let mut ids = HashSet::new();
    let mut lacks = Lacks::default();
    let mut open = None;
    for filter in filters {
        drop(open.take());
        let party = &reader.party;
        let read = reader.ask(async |core, budget| {
            let lacks = core.lacks_of_relay(filter, party, budget).await?;
            let ids = core.served_ids(filter, party, most, budget).await?;
            Ok((ids, lacks))
        });
        let ((more, of_filter), place) = read.await.map_err(|e| reason(&e))?;
        open = place;
        lacks.join(of_filter);
        ids.extend(more.into_iter().map(|(_, id)| id));
        if ids.len() > most {
            let why = format!(
                "blocked: the filters have more than {most} events together; count them one by one"
            );
            return Err(Reason::new(&why));
        }
    }
    let count = ServedCount {
        count: u64::try_from(ids.len()).unwrap_or(u64::MAX),
        is_about: false,
    };
    Ok((known(count, &lacks)?, open))
}

/// `count` where `lacks` says what it can lack: NIP-45 has `approximate` for a number that is not exact, and none of
/// its members says "not known", so there a refusal stands in the place of 0.
fn known(count: ServedCount, lacks: &Lacks) -> Result<ServedCount, Reason> {
    match lacks.why() {
        None => Ok(count),
        Some(why) if count.count == 0 => Err(Reason::new(&format!("unsupported: {why}"))),
        Some(_) => Ok(ServedCount {
            is_about: true,
            ..count
        }),
    }
}

/// An open subscription.
struct Sub {
    name: Arc<str>,
    /// The number of the `REQ` that opened it.
    of: u64,
    /// One for each filter.
    watches: Vec<Watch>,
    /// The events of the lane `bulk` that it takes were created then or later: the lowest `since` of its filters, at most
    /// `LATE_S` before it began.
    since: Arc<u64>,
    given: Given,
    /// The watches whose filter got a whole floor set, with the date of its newest event: a copy that comes back from the
    /// relays to which the set was pushed can arrive hours later, and has that date or an earlier one.
    whole: Vec<(usize, u64)>,
    phase: Phase,
}

/// The events that history gave, while one of them can still arrive, and their room in the memory of the NIP-77 sessions.
#[derive(Default)]
struct Given {
    ids: HashSet<EventId>,
    rooms: Vec<Room>,
}

impl Given {
    /// Keeps `ids` where `syncs` has room for them. Without it one of them can come a second time.
    fn keep(&mut self, ids: Vec<EventId>, syncs: &ServerSet) {
        if !ids.is_empty()
            && let Ok(room) = syncs.room(ids.len() * GIVEN_ROOM)
        {
            self.ids.extend(ids);
            self.rooms.push(room);
        }
    }
}

enum Phase {
    /// History is on its way: what arrives waits for its end.
    Stored {
        held: Vec<Weak<Arrived>>,
        bytes: usize,
    },
    /// What was stored up to this time can be among the events that history gave.
    Live { seam_ms: u64 },
}

impl Sub {
    fn held(&self) -> usize {
        match self.phase {
            Phase::Stored { bytes, .. } => bytes,
            Phase::Live { .. } => 0,
        }
    }

    /// Takes an event that arrived in `lane`.
    fn arrive(&mut self, lane: Lane, event: &Arc<Arrived>, out: &mut Out) {
        if lane == Lane::Live || event.created_at() >= *self.since {
            self.take(event, out);
        }
    }

    /// The events of each lane up to `walked` have come: lets the ids that history gave go once both are past the seam.
    fn pass(&mut self, walked: &Walked) {
        if let Phase::Live { seam_ms } = self.phase
            && walked.both().iter().all(|at| **at > Some(seam_ms))
        {
            self.given = Given::default();
        }
    }

    /// Sends `event`, or keeps it until history ends.
    fn take(&mut self, event: &Arc<Arrived>, out: &mut Out) {
        if !self.watches.iter().any(|watch| watch.takes(event)) {
            return;
        }
        match &mut self.phase {
            Phase::Stored { held, bytes } => {
                *bytes += event.json.len();
                held.push(Arc::downgrade(event));
            }
            Phase::Live { .. } if self.given.ids.contains(&event.id()) => {}
            Phase::Live { .. }
                if self.whole.iter().any(|(i, newest)| {
                    event.created_at() <= *newest && self.watches[*i].takes(event)
                }) => {}
            Phase::Live { .. } => {
                let live = What::Live {
                    sub: Arc::clone(&self.name),
                    event: Arc::downgrade(event),
                    bytes: event.json.len(),
                };
                out.put(self.of, live);
            }
        }
    }

    /// History has ended.
    fn go_live(&mut self, out: &mut Out) {
        let now_ms = u64::try_from(now_ms()).unwrap_or(0);
        let seam_ms = now_ms.saturating_add(SEAM_MS);
        let live = Phase::Live { seam_ms };
        if let Phase::Stored { held, .. } = std::mem::replace(&mut self.phase, live) {
            for event in &held {
                match event.upgrade() {
                    Some(event) => self.take(&event, out),
                    None => out.has_lost = true,
                }
            }
        }
    }
}

/// The state of a connection.
struct Session {
    reader: Reader,
    most_subs: usize,
    out: Out,
    subs: Vec<Sub>,
    /// What arrives, while a subscription is open.
    tail: Option<Batches>,
    walked: watch::Receiver<Walked>,
    /// The batch that goes out, and how many of its events the subscriptions have.
    batch: Option<(Weak<Batch>, usize)>,
    /// The sessions of NIP-77.
    syncs: Vec<Sync>,
    /// What the client signs to prove a key. Each connection gets it at its start; in `public` mode, and with a token, no
    /// answer is asked for.
    challenge: String,
    conn: u64,
    /// The reads that wait, and the one that runs or waits for its client.
    jobs: VecDeque<Job>,
    running: Option<Running>,
    of_running: Option<u64>,
    /// The request whose client holds one of the places of the floor sets, and when it must have taken what waits for it.
    page_by: Option<(u64, Instant)>,
    asked: u64,
}

/// Runs the connection on `io` until the client goes away or `stop` turns true.
pub(super) async fn run<S>(io: S, reader: Reader, conn: u64, mut stop: watch::Receiver<bool>)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let mut socket = WebSocketStream::from_raw_socket(io, Role::Server, Some(config)).await;
    let mut session = Session::new(reader, conn);
    let auth_by = Instant::now() + session.reader.app.relay().limits.auth_time;
    let mut ping = interval(PING_EVERY);
    let mut heard = Instant::now();
    let mut pace = Pace(heard);
    let goodbye = loop {
        session.start_next();
        session.hand_out();
        session.pass();
        if session.out.has_lost {
            session.end_subs(SLOW);
        }
        let takes_input = session.out.bytes <= INPUT_ROOM;
        if !takes_input {
            // what the client says now waits in its socket, so this time is no silence of the client
            heard = Instant::now();
        }
        let event = tokio::select! {
            // The sender lives as long as the app, so an error is a stop too.
            _ = stop.wait_for(|stop| *stop) => break Some((CloseCode::Away, "serve stops")),
            event = next_event(&mut socket, &mut session.out, takes_input.then(|| pace.next())) => event,
            (job, said) = step(&mut session.running) => {
                session.say(job, said);
                continue;
            }
            batch = arrived(&mut session.tail), if session.takes_batch() => {
                match batch {
                    Some(batch) => session.arrive(batch),
                    None => session.end_subs(SLOW),
                }
                continue;
            }
            // the sender lives as long as the app
            Ok(()) = session.walked.changed(), if !session.subs.is_empty() => continue,
            () = until(session.page_by), if session.page_by.is_some() => {
                session.end_floor_set();
                continue;
            }
            () = sleep_until(auth_by), if session.waits_for_auth() => {
                break Some((CloseCode::Policy, "no AUTH came"));
            }
            _ = ping.tick() => {
                session.end_syncs();
                if heard.elapsed() > SILENCE {
                    break None;
                }
                session.out.put(0, What::Message(Message::Ping(Vec::new().into())));
                continue;
            }
        };
        match event {
            Event::Written => {}
            Event::Read(Some(Ok(message))) => {
                heard = Instant::now();
                pace.count();
                match message {
                    Message::Text(text) => session.hear(&text),
                    Message::Binary(_) => {
                        let why = "invalid: a message is a text, not binary";
                        session.out.push(0, notice(why));
                    }
                    Message::Close(_) => break None,
                    Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                }
            }
            Event::Read(Some(Err(Error::Capacity(_)))) => {
                break Some((CloseCode::Size, "a message is at most 128 KiB"));
            }
            Event::Read(None | Some(Err(_))) | Event::Lost => break None,
        }
    };
    let frame = goodbye.map(|(code, why)| CloseFrame {
        code,
        reason: why.into(),
    });
    let _ = timeout(CLOSE_TIME, socket.close(frame)).await;
}

enum Event {
    Written,
    Read(Option<Result<Message, Error>>),
    /// A write failed.
    Lost,
}

/// What the socket does next: it has taken all of `out`, or it has a message, which is read from the instant `read` on.
async fn next_event<S>(
    socket: &mut WebSocketStream<S>,
    out: &mut Out,
    read: Option<Instant>,
) -> Event
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let wait = async {
        match read {
            Some(at) => sleep_until(at).await,
            None => pending().await,
        }
    };
    let mut wait = std::pin::pin!(wait);
    let mut may_read = false;
    std::future::poll_fn(|cx| {
        if out.is_open {
            match out.poll_write(socket, cx) {
                Poll::Ready(Ok(())) => return Poll::Ready(Event::Written),
                Poll::Ready(Err(_)) => return Poll::Ready(Event::Lost),
                Poll::Pending => {}
            }
        }
        may_read = may_read || wait.as_mut().poll(cx).is_ready();
        if may_read {
            return socket.poll_next_unpin(cx).map(Event::Read);
        }
        Poll::Pending
    })
    .await
}

/// The end of the step that runs.
async fn step(running: &mut Option<Running>) -> (Job, Said) {
    match running {
        Some(step) => step.await,
        None => pending().await,
    }
}

async fn until(by: Option<(u64, Instant)>) {
    match by {
        Some((_, by)) => sleep_until(by).await,
        None => pending().await,
    }
}

/// The next batch of the tail; `None`: the connection is too far behind it.
async fn arrived(tail: &mut Option<Batches>) -> Option<Weak<Batch>> {
    let Some(batches) = tail else {
        return pending().await;
    };
    match batches.recv().await {
        Ok(batch) => Some(batch),
        Err(RecvError::Lagged(_)) => None,
        // the sender lives as long as the app
        Err(RecvError::Closed) => pending().await,
    }
}

impl Session {
    fn new(reader: Reader, conn: u64) -> Session {
        let challenge = auth::challenge();
        let mut out = Out::default();
        out.push(0, frame::auth(&challenge));
        Session {
            most_subs: reader.app.relay().limits.subscriptions,
            walked: reader.app.relay().tail.walked(),
            reader,
            out,
            subs: Vec::new(),
            tail: None,
            batch: None,
            syncs: Vec::new(),
            challenge,
            conn,
            jobs: VecDeque::new(),
            running: None,
            of_running: None,
            page_by: None,
            asked: 0,
        }
    }

    /// Starts the next step of a read once the client has taken the last answer.
    fn start_next(&mut self) {
        if self.running.is_some() || self.out.is_open {
            return;
        }
        self.page_by = None;
        if let Some(job) = self.jobs.pop_front() {
            self.of_running = Some(job.of);
            let reader = Reader {
                party: job.party.clone(),
                ..self.reader.clone()
            };
            self.running = Some(Box::pin(job.step(reader)));
        }
    }

    /// Sends what a step said. A read with more to say goes on before the ones that wait.
    fn say(&mut self, job: Job, said: Said) {
        self.running = None;
        self.of_running = None;
        for text in said.texts {
            self.out.push(job.of, text);
        }
        self.out.hold(said.open);
        if said.is_refused {
            self.subs.retain(|sub| sub.of != job.of);
            self.syncs.retain(|sync| sync.of != job.of);
            self.leave_tail();
        }
        if let Some(sub) = self.subs.iter_mut().find(|sub| sub.of == job.of) {
            sub.given.keep(said.ids, &self.reader.app.relay().syncs);
            if !said.goes_on {
                if let Ask::Req(history) = &job.ask {
                    sub.whole = history.whole();
                }
                sub.go_live(&mut self.out);
            }
        }
        if let Some(sync) = self.syncs.iter_mut().find(|sync| sync.of == job.of) {
            sync.at_rest = said.rest;
        }
        if said.goes_on {
            if let Ask::Req(history) = &job.ask
                && let Some(by) = history.ends_by()
            {
                let page = Instant::now() + self.reader.app.relay().limits.floor_set_page;
                self.page_by = Some((job.of, page.min(by)));
            }
            self.jobs.push_front(job);
        }
    }

    /// Ends the answer of a floor set whose client takes too long for a page or for all of it: others wait for its place.
    fn end_floor_set(&mut self) {
        let of = self.page_by.take().map(|(of, _)| of);
        if let Some(i) = self.subs.iter().position(|sub| Some(sub.of) == of) {
            let sub = self.subs.swap_remove(i);
            self.stop(sub.of);
            self.out.push(0, closed(&sub.name, SLOW, None));
            self.leave_tail();
        }
    }

    /// Takes the next batch.
    fn arrive(&mut self, batch: Weak<Batch>) {
        // a token can end while its connection is open
        if let Err(why) = self.reader.is_known() {
            return self.end_subs(&why.text);
        }
        self.batch = Some((batch, 0));
    }

    /// Whether it takes the next batch: the last one is in line, and what waits for the end of a history is little.
    fn takes_batch(&self) -> bool {
        self.batch.is_none() && self.subs.iter().map(Sub::held).sum::<usize>() <= TAIL_ROOM
    }

    /// Gives the subscriptions the next events of the batch, `AHEAD` of the socket: the tail holds the others.
    fn hand_out(&mut self) {
        while self.out.live <= AHEAD
            && let Some((batch, next)) = &mut self.batch
        {
            let Some(batch) = batch.upgrade() else {
                self.out.has_lost = true;
                return;
            };
            if let Some(event) = batch.events.get(*next) {
                *next += 1;
                for sub in &mut self.subs {
                    sub.arrive(batch.lane, event, &mut self.out);
                }
            } else {
                self.batch = None;
            }
        }
    }

    /// Tells the subscriptions how far the tail is, when they have every batch of it.
    fn pass(&mut self) {
        // before the look at the batches: those up to here are sent already
        let walked = *self.walked.borrow_and_update();
        if self.batch.is_none() && self.tail.as_ref().is_some_and(Batches::is_empty) {
            for sub in &mut self.subs {
                sub.pass(&walked);
            }
        }
    }

    /// Ends every subscription: `why` is all that the client still gets of them.
    fn end_subs(&mut self, why: &str) {
        for sub in std::mem::take(&mut self.subs) {
            self.stop(sub.of);
            self.out.push(0, closed(&sub.name, why, None));
        }
        self.out.has_lost = false;
        self.leave_tail();
    }

    fn leave_tail(&mut self) {
        if self.subs.is_empty() {
            self.tail = None;
            self.batch = None;
        }
    }

    /// Answers one message.
    fn hear(&mut self, text: &str) {
        match frame::parse(text, now_ms()) {
            Err(Refused { answer, ends }) => {
                match ends {
                    Ends::Nothing => {}
                    Ends::Sub(sub) => self.close(&sub),
                    Ends::Sync(sub) => self.end_sync(&sub),
                }
                self.out.push(0, answer);
            }
            Ok(Frame::Close { sub }) => self.close(&sub),
            Ok(Frame::Req { sub, filters }) => {
                self.close(&sub);
                if let Some(of) = self.admit(&sub, &filters) {
                    let party = &self.reader.party;
                    let watch = |filter: &Filter| Watch::new(filter.clone(), party.clone());
                    let watches: Result<Vec<Watch>, _> = filters.iter().map(watch).collect();
                    let watches = match watches {
                        Ok(watches) => watches,
                        Err(e) => {
                            let why = reason(&Problem::from(e));
                            return self.out.push(0, why.closed(&sub));
                        }
                    };
                    let app = &self.reader.app;
                    let tail = &app.relay().tail;
                    self.tail.get_or_insert_with(|| tail.join(app));
                    let since = watches.iter().map(|w| w.since().unwrap_or(0)).min();
                    let late = now_s().saturating_sub(LATE_S);
                    self.subs.push(Sub {
                        name: sub.as_str().into(),
                        of,
                        watches,
                        since: tail.take_from(since.unwrap_or(0).max(late)),
                        given: Given::default(),
                        whole: Vec::new(),
                        phase: Phase::Stored {
                            held: Vec::new(),
                            bytes: 0,
                        },
                    });
                    self.ask(of, sub, Ask::Req(History::new(filters)));
                }
            }
            Ok(Frame::Count { sub, filters }) => {
                if let Some(of) = self.admit(&sub, &filters) {
                    self.ask(of, sub, Ask::Count(filters));
                }
            }
            Ok(Frame::Auth(event)) => {
                let proved = auth::proved(&self.reader.app, &self.challenge, &event, now_s());
                let added = proved
                    .map_err(str::to_owned)
                    .and_then(|key| auth::add(&mut self.reader, key));
                let why = added.as_ref().err().map_or("", String::as_str);
                self.out
                    .push(0, ok(&hex::encode(event.id.0), added.is_ok(), why));
            }
            Ok(Frame::NegOpen { sub, filter, text }) => {
                self.end_sync(&sub);
                if let Err(refused) = self.open_sync(&sub, filter, text) {
                    self.out.push(0, neg_err(&sub, &refused, None));
                }
            }
            Ok(Frame::NegMsg { sub, text }) => self.go_on(sub, text),
            Ok(Frame::NegClose { sub }) => self.end_sync(&sub),
        }
    }

    /// Nobody reads here before a key is proven. In `public` mode a client may leave the challenge without an answer.
    fn waits_for_auth(&self) -> bool {
        self.reader.ticket.is_none() && !self.reader.app.is_public()
    }

    /// Takes the places of a new session before anything is read for it.
    fn open_sync(&mut self, sub: &str, filter: Box<Filter>, text: Vec<u8>) -> Result<(), String> {
        let may_ask = self.reader.may_ask(std::slice::from_ref(&filter));
        may_ask.map_err(|why| why.text)?;
        let app = Arc::clone(&self.reader.app);
        let relay = app.relay();
        let most = relay.limits.sessions_per_address;
        let place = relay.sync_places.take(self.reader.address, most);
        let place = place.ok_or_else(|| {
            format!("rate-limited: this address has {most} sessions, the most of one")
        })?;
        let seat = relay.syncs.seat(self.conn).map_err(|e| e.to_string())?;
        let of = self.number();
        self.syncs.push(Sync::new(sub.to_owned(), of, place));
        let ask = Ask::Sync(Some(Box::new(sync::Message::Open { seat, filter, text })));
        self.ask(of, sub.to_owned(), ask);
        Ok(())
    }

    /// The next message of the session `sub`.
    fn go_on(&mut self, sub: String, text: Vec<u8>) {
        let of = self.number();
        let sync = self.syncs.iter_mut().find(|sync| sync.sub == sub);
        let why = match sync.map(|sync| (sync.at_rest.take(), sync)) {
            Some((Some(rest), sync)) => {
                sync.of = of;
                let ask = Ask::Sync(Some(Box::new(sync::Message::Next { rest, text })));
                return self.ask(of, sub, ask);
            }
            Some((None, _)) => "invalid: a message came before the answer to the last one",
            None => "closed: this connection has no such session",
        };
        self.end_sync(&sub);
        self.out.push(0, neg_err(&sub, why, None));
    }

    /// Ends the session `sub`, also in the middle of an answer.
    fn end_sync(&mut self, sub: &str) {
        if let Some(i) = self.syncs.iter().position(|sync| sync.sub == sub) {
            let of = self.syncs.swap_remove(i).of;
            self.stop(of);
        }
    }

    /// Ends the sessions whose client has forgotten them.
    fn end_syncs(&mut self) {
        for sync in self.syncs.extract_if(.., |sync| sync.is_forgotten()) {
            let why = "closed: no message came for a minute";
            self.out.push(0, neg_err(&sync.sub, why, None));
        }
    }

    fn ask(&mut self, of: u64, sub: String, ask: Ask) {
        self.jobs.push_back(Job {
            of,
            sub,
            party: self.reader.party.clone(),
            ask,
        });
    }

    fn number(&mut self) -> u64 {
        self.asked += 1;
        self.asked
    }

    /// The number of a new read of `filters` for `sub`; `None` when the connection has too many, or has to prove a key first.
    fn admit(&mut self, sub: &str, filters: &[Filter]) -> Option<u64> {
        let counts = |job: &&Job| matches!(job.ask, Ask::Count(_));
        let open = self.subs.len() + self.jobs.iter().filter(counts).count() + 1;
        let most = self.most_subs;
        let refused = if open > most {
            Reason::new(&format!("blocked: {open} subscriptions, limit {most}"))
        } else {
            match self.reader.may_ask(filters) {
                Ok(()) => return Some(self.number()),
                Err(why) => why,
            }
        };
        self.out.push(0, refused.closed(sub));
        None
    }

    /// Ends the subscription `sub`.
    fn close(&mut self, sub: &str) {
        if let Some(i) = self.subs.iter().position(|open| *open.name == *sub) {
            let of = self.subs.swap_remove(i).of;
            self.stop(of);
            self.leave_tail();
        }
    }

    /// Stops the read number `of`, and takes back what waits for the client of it.
    fn stop(&mut self, of: u64) {
        self.jobs.retain(|job| job.of != of);
        self.out.forget(of);
        if self.of_running == Some(of) {
            self.running = None;
            self.of_running = None;
        }
    }
}

pub(super) fn now_s() -> u64 {
    u64::try_from(now_ms() / 1_000).unwrap_or(0)
}

pub(super) fn now_ms() -> i64 {
    let since = clock::now().duration_since(UNIX_EPOCH);
    i64::try_from(since.unwrap_or_default().as_millis()).unwrap_or(i64::MAX)
}
