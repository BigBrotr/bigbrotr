//! One connection of the archive relay: one task that reads the messages of the client, runs its reads one after the
//! other, and writes. The client sets the pace: serve reads its next message and starts its next read only when it has
//! taken enough of what waits for it, so a client that stops reading holds one answer and no more.

use std::collections::{HashSet, VecDeque};
use std::future::{Future, pending};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_query::Filter;
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tokio::time::{Instant, interval, sleep_until, timeout};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error, Message};

use super::frame::{
    self, Frame, MAX_MESSAGE, Reason, closed, count, eose, neg_err, neg_msg, notice, ok, reason,
    sent,
};
use super::history::History;
use super::sync::{self, Answered, Ended, Rest, Sync};
use super::{Reader, auth};
use crate::http::Open;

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
/// A connection that has to prove a key and has not ends after this: a person may have to allow it (start value).
const AUTH_TIME: Duration = Duration::from_secs(120);
/// The answer to a filter of kinds that the installation keeps without their content.
const NOT_IN_FULL: &str = "unsupported: not stored in full here";
/// The most distinct events of a `COUNT` of several filters: serve holds their ids to count each once (start value).
const COUNTED: usize = 100_000;

/// What waits for the client.
struct Item {
    message: Message,
    /// The request that it answers, for `Out::forget`.
    of: u64,
    /// The place of that request among those of its address.
    _open: Option<Open>,
}

#[derive(Default)]
struct Out {
    items: VecDeque<Item>,
    bytes: usize,
    /// The socket holds bytes that it has not sent.
    is_open: bool,
}

impl Out {
    fn push(&mut self, of: u64, text: String) {
        self.bytes += text.len();
        self.put(Item {
            message: Message::text(text),
            of,
            _open: None,
        });
    }

    fn put(&mut self, item: Item) {
        self.is_open = true;
        self.items.push_back(item);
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
        self.bytes = self.items.iter().map(|i| i.message.len()).sum();
    }

    /// Writes all of it. A call that is dropped loses nothing, and the next one goes on.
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
                self.bytes -= item.message.len();
                socket.start_send_unpin(item.message)?;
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
                    let mut texts: Vec<String> = step.events.iter().map(|e| sent(sub, e)).collect();
                    texts.extend(step.end.map(|hint| eose(sub, hint)));
                    Said {
                        texts,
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

/// The number of the events that a `REQ` of `filters` sends with no `limit`.
async fn counted(reader: &Reader, filters: &[Filter]) -> Result<(u64, Option<Open>), Reason> {
    if let [one] = filters {
        let read = reader.ask(async |core, budget| core.served_count(one, budget).await);
        return read.await.map_err(|e| reason(&e));
    }
    let mut ids = HashSet::new();
    let mut open = None;
    for filter in filters {
        drop(open.take());
        let read = reader.ask(async |core, budget| core.served_ids(filter, COUNTED, budget).await);
        let (more, place) = read.await.map_err(|e| reason(&e))?;
        open = place;
        ids.extend(more.into_iter().map(|(_, id)| id));
        if ids.len() > COUNTED {
            let why = format!(
                "blocked: the filters have more than {COUNTED} events together; count them one by one"
            );
            return Err(Reason::new(&why));
        }
    }
    Ok((u64::try_from(ids.len()).unwrap_or(u64::MAX), open))
}

/// The state of a connection.
struct Session {
    reader: Reader,
    most_subs: usize,
    out: Out,
    /// The open subscriptions, each with the number of the `REQ` that opened it.
    subs: Vec<(String, u64)>,
    /// The sessions of NIP-77.
    syncs: Vec<Sync>,
    /// What the client signs to prove a key; `None` where nobody has to.
    challenge: Option<String>,
    conn: u64,
    /// The reads that wait, and the one that runs or waits for its client.
    jobs: VecDeque<Job>,
    running: Option<Running>,
    of_running: Option<u64>,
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
    let auth_by = Instant::now() + AUTH_TIME;
    let mut ping = interval(PING_EVERY);
    let mut heard = Instant::now();
    let mut pace = Pace(heard);
    let goodbye = loop {
        session.start_next();
        let takes_input = session.out.bytes <= INPUT_ROOM;
        let event = tokio::select! {
            // The sender lives as long as the app, so an error is a stop too.
            _ = stop.wait_for(|stop| *stop) => break Some((CloseCode::Away, "serve stops")),
            event = next_event(&mut socket, &mut session.out, takes_input.then(|| pace.next())) => event,
            (job, said) = step(&mut session.running) => {
                session.say(job, said);
                continue;
            }
            () = sleep_until(auth_by), if session.waits_for_auth() => {
                break Some((CloseCode::Policy, "no AUTH came"));
            }
            _ = ping.tick() => {
                session.end_syncs();
                if takes_input && heard.elapsed() > SILENCE {
                    break None;
                }
                session.out.put(Item { message: Message::Ping(Vec::new().into()), of: 0, _open: None });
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

impl Session {
    fn new(reader: Reader, conn: u64) -> Session {
        let is_nobody = reader.ticket.is_none() && !reader.app.is_public();
        let challenge = is_nobody.then(auth::challenge);
        let mut out = Out::default();
        if let Some(challenge) = &challenge {
            out.push(0, frame::auth(challenge));
        }
        Session {
            most_subs: reader.app.relay().limits.subscriptions,
            reader,
            out,
            subs: Vec::new(),
            syncs: Vec::new(),
            challenge,
            conn,
            jobs: VecDeque::new(),
            running: None,
            of_running: None,
            asked: 0,
        }
    }

    /// Starts the next step of a read once the client has taken the last answer.
    fn start_next(&mut self) {
        if self.running.is_some() || self.out.is_open {
            return;
        }
        if let Some(job) = self.jobs.pop_front() {
            self.of_running = Some(job.of);
            self.running = Some(Box::pin(job.step(self.reader.clone())));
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
            self.subs.retain(|(_, of)| *of != job.of);
            self.syncs.retain(|sync| sync.of != job.of);
        }
        if let Some(sync) = self.syncs.iter_mut().find(|sync| sync.of == job.of) {
            sync.at_rest = said.rest;
        }
        if said.goes_on {
            self.jobs.push_front(job);
        }
    }

    /// Answers one message.
    fn hear(&mut self, text: &str) {
        match frame::parse(text, now_ms()) {
            Err(answer) => self.out.push(0, answer),
            Ok(Frame::Close { sub }) => self.close(&sub),
            Ok(Frame::Req { sub, filters }) => {
                self.close(&sub);
                if let Some(of) = self.admit(&sub, &filters) {
                    self.subs.push((sub.clone(), of));
                    let ask = Ask::Req(History::new(filters));
                    self.jobs.push_back(Job { of, sub, ask });
                }
            }
            Ok(Frame::Count { sub, filters }) => {
                if let Some(of) = self.admit(&sub, &filters) {
                    let ask = Ask::Count(filters);
                    self.jobs.push_back(Job { of, sub, ask });
                }
            }
            Ok(Frame::Auth(event)) => {
                let now_s = u64::try_from(now_ms() / 1_000).unwrap_or(0);
                let challenge = self.challenge.as_deref();
                let proved = auth::proved(&self.reader.app, challenge, &event, now_s);
                let why = proved.as_ref().err().copied().unwrap_or_default();
                self.out
                    .push(0, ok(&hex::encode(event.id.0), proved.is_ok(), why));
                self.reader.ticket = proved.ok().or(self.reader.ticket.take());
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

    fn waits_for_auth(&self) -> bool {
        self.challenge.is_some() && self.reader.ticket.is_none()
    }

    /// Takes the places of a new session before anything is read for it.
    fn open_sync(&mut self, sub: &str, filter: Box<Filter>, text: Vec<u8>) -> Result<(), String> {
        let app = Arc::clone(&self.reader.app);
        let relay = app.relay();
        if app.stores_none(std::slice::from_ref(&*filter)) {
            return Err(NOT_IN_FULL.to_owned());
        }
        let most = relay.limits.sessions_per_address;
        let place = relay.sync_places.take(self.reader.address, most);
        let place = place.ok_or_else(|| {
            format!("rate-limited: this address has {most} sessions, the most of one")
        })?;
        let seat = relay.syncs.seat(self.conn).map_err(|e| e.to_string())?;
        let of = self.number();
        self.syncs.push(Sync::new(sub.to_owned(), of, place));
        self.jobs.push_back(Job {
            of,
            sub: sub.to_owned(),
            ask: Ask::Sync(Some(Box::new(sync::Message::Open { seat, filter, text }))),
        });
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
                self.jobs.push_back(Job { of, sub, ask });
                return;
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

    fn number(&mut self) -> u64 {
        self.asked += 1;
        self.asked
    }

    /// The number of a new read of `filters`; `None` for one that is refused before any read.
    fn admit(&mut self, sub: &str, filters: &[Filter]) -> Option<u64> {
        let counts = |job: &&Job| matches!(job.ask, Ask::Count(_));
        let open = self.subs.len() + self.jobs.iter().filter(counts).count() + 1;
        let why = if open > self.most_subs {
            let most = self.most_subs;
            Some(format!("blocked: {open} subscriptions, limit {most}"))
        } else if self.reader.app.stores_none(filters) {
            Some(NOT_IN_FULL.to_owned())
        } else {
            None
        };
        let Some(why) = why else {
            return Some(self.number());
        };
        self.out.push(0, closed(sub, &why, None));
        None
    }

    /// Ends the subscription `sub`.
    fn close(&mut self, sub: &str) {
        let Some(i) = self.subs.iter().position(|(open, _)| open == sub) else {
            return;
        };
        let (_, of) = self.subs.swap_remove(i);
        self.stop(of);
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

fn now_ms() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    i64::try_from(since.unwrap_or_default().as_millis()).unwrap_or(i64::MAX)
}
