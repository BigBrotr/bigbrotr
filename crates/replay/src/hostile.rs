//! The hostile relay modes (docs/spec/code.md#replay): what each one holds, sends and shows to a connection,
//! built from `core` types and test keys. `lib.rs` applies them to the relay that plays the mode.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::time::Duration;

use bigbrotr_core::verify::admit;
use bigbrotr_core::{Event, EventId, Kind, KindPolicy, Level, PubKey};
use secp256k1::Keypair;
use serde_json::Value;
use tokio_tungstenite::tungstenite::handshake::server::ErrorResponse;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};

use crate::fixtures::{self, SYNTHETIC_BASE, SYNTHETIC_KINDS};
use crate::wire::{self, Filter};

/// The start value of `max_event_size` (docs/spec/config.md#event-size): the `too_large` case of `Malformed` is
/// one byte over it.
pub(crate) const MAX_EVENT_SIZE: usize = 512 << 10;

/// One hostile relay. `Config::hostile[j]` is played by relay `Config::relays + j`, after the normal relays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hostile {
    /// Also holds `months` months of 30 days of history before `fixtures::SYNTHETIC_BASE`, one event a day, and
    /// pushes new signed events live at `per_s` a second (`Pushed` has each one).
    Flood {
        months: u32,
        per_s: u32,
    },
    /// Answers each `REQ` first with one `EVENT` message of `bytes` bytes, a validly signed event.
    Huge {
        bytes: usize,
    },
    /// Pushes live at `per_s` a second new events whose id is right and whose signature is wrong.
    BadSigs {
        per_s: u32,
    },
    /// Sends each event of a `REQ` answer twice: valid, then with another, invalid signature.
    ForgedCopy,
    /// Answers each `REQ` first with one validly signed event of `kind` and `created_at` whose canonical size is
    /// one byte over the start value of `max_event_size` (512 KiB), twice: compact, as `Event::to_json` writes it,
    /// then with `\uXXXX` escapes in `content`, so the two messages differ in length and both fit the message limit
    /// (`max_event_size` + 1 KiB, docs/spec/collect.md#verification, step 5).
    OversizedTwoForms {
        kind: Kind,
        created_at: u64,
    },
    /// Writes its frames at `bytes_per_s` bytes a second of the tokio clock.
    Slow {
        bytes_per_s: usize,
    },
    /// Answers each `REQ` first with one message per reject reason of docs/spec/collect.md#verification and one
    /// with an unknown extra key, each made from the first stored event that matches the `REQ`.
    Malformed,
    /// Never answers a ping.
    NoPong,
    /// Answers a `REQ` with the stored events that match, and never with `EOSE`: the subscription gets the live
    /// events from the `REQ` on.
    NoEose,
    /// `NoEose` for the subscriptions whose id starts with `sub`; a normal relay for every other request.
    NoEoseOf {
        sub: &'static str,
    },
    Refuse(Refusal),
    /// Keeps at most `buffer` live events per connection that the socket has not taken, and skips the rest
    /// (`Counters::skipped`), like strfry for a client that does not read.
    DropWhenUnread {
        buffer: usize,
    },
    /// Also holds `events` signed events of one `created_at`, `SYNTHETIC_BASE - 1`, of the kinds of
    /// `fixtures::SYNTHETIC_KINDS` in turn.
    SameSecond {
        events: usize,
    },
    /// Also has `ids` kind 1 events of the test keys in its NIP-77 set, `ADVERTISED_PER_S` a second before
    /// `SYNTHETIC_BASE`. With `serve` they are signed at spawn and served like the corpus; without, their ids are
    /// made up, they are unsigned, and no `REQ` gets them.
    Advertise {
        ids: usize,
        serve: bool,
    },
    /// Has the corpus, the ids every normal relay holds, in its NIP-77 set, and serves none of them.
    AdvertisePopular,
    /// Has the events of `ids` in its NIP-77 set with the others it holds, and serves none of `ids`: real events, which
    /// another relay can serve.
    Withhold {
        ids: Vec<EventId>,
    },
    /// Leaves the events of `hidden` out of its NIP-77 set, and with `broad_req` out of the answers of a filter
    /// without `ids` too; a filter with `ids` gets them.
    HideFromSet {
        broad_req: bool,
    },
    /// A filter without `ids` matches nothing, in `REQ`, `COUNT` and the NIP-77 set: `REQ` gets an immediate
    /// `EOSE`. A filter with `ids` is served.
    EmptyAnswer,
    /// Does not agree with itself: a filter without `ids` matches a third of the events, another third at each `REQ` that
    /// the relay gets, in turn. A filter with `ids` is served.
    Shuffles,
    /// Sends an `AUTH` challenge on each connection. The restricted kinds (docs/spec/collect.md#restricted) go only
    /// to a connection authenticated as a party of the event: kind 4 its author or a `p`-tagged key, kind 1059 a
    /// `p`-tagged key, kinds 78 and 30078 its author.
    AuthorOnly,
    /// Ignores the `until` of a `REQ` filter, for the stored answer and the live events.
    IgnoreUntil,
    /// A filter without `ids` gets no event older than `days` days before the newest event held at spawn; a filter
    /// with `ids` gets every event.
    DepthLimit {
        days: u32,
    },
    /// Ends the answer to each `REQ` filter without `ids` at its newest `events` matching events, with or without
    /// `limit`, as strfry ends one at 500. A filter with `ids`, `COUNT`, the NIP-77 set and the live events are not
    /// cut.
    PageCap {
        events: usize,
    },
    /// Gives each connection at most `bodies` events in answer to `REQ`s whose filters all have `ids`, and closes it in
    /// place of the next one, with no `EOSE`. Every other request is served as a normal relay of its class serves it.
    CloseAfter {
        bodies: usize,
    },
    /// Answers a `REQ` that has a filter without `ids` and with an `until` below `before` with `CLOSED`
    /// `restricted:`, and no `EVENT` or `EOSE`; the subscription is not open after it. Every other request is
    /// served as a normal relay serves it.
    RefuseOld {
        before: u64,
    },
    /// Answers each `REQ` that has a filter without `ids`, `authors`, `kinds` and tags with `CLOSED` `blocked:`, and no
    /// `EVENT` or `EOSE`, as haven and wot-relay do; the subscription is not open after it. A `NEG-OPEN` with such a
    /// filter gets `NEG-ERR` `blocked:`. Every other request is
    /// served as a normal relay serves it.
    RefuseOpen,
    /// Answers each `REQ` whose filters all have `ids` with `CLOSED` `auth-required:`, and no `EVENT` or `EOSE`, as a
    /// relay answers a reader that did not authenticate; it sends no `AUTH` challenge, and the subscription is not open
    /// after it. Every other request is served as a normal relay of its class serves it. With `hide` its NIP-77 set
    /// and the answers of a filter without `ids` leave out the events of `hidden`, as `HideFromSet { broad_req: true }`
    /// does.
    AuthIds {
        hide: bool,
    },
    /// Sends an `AUTH` challenge on each connection and answers each `REQ` of a connection that did not authenticate
    /// with `CLOSED` `auth-required:`, and no `EVENT` or `EOSE`, as a relay for members answers an anonymous reader;
    /// the subscription is not open after it. A connection that authenticated, with any key, gets the answers of a
    /// normal relay of its class, and so does every other request.
    AuthRead,
    /// `AuthRead` for a `NEG-OPEN` too, which gets `NEG-ERR`; after the `AUTH` the restricted kinds go as with
    /// `AuthorOnly`.
    AuthReadOwn,
    /// Answers each `NEG-OPEN` with `NEG-ERR` `auth-required:` and serves every other request as a normal relay of its class,
    /// as a relay that keeps NIP-77 for its members.
    AuthNeg,
    /// An nginx-like proxy before the relay: at most `per_address` open connections per client address, a NIP-11
    /// GET too while it lives; a connection past the limit gets `over`, a GET too. The open ones are served as usual.
    /// A place is free before the answer of its GET or the close frame of its socket goes out, so a client that
    /// read one opens another connection at once.
    LimitConn {
        per_address: usize,
        over: Over,
    },
    /// Its host name has an IPv6 address on which nothing listens and an IPv4 address that serves
    /// (`Handle::broken_aaaa`). Only at spawn: the IPv6 port is held from then on.
    BrokenAaaa,
    /// Answers on every path of its host with the same events and NIP-77 set: a relay on its own listener never
    /// reads the path of an upgrade. With `nip11_root_only` a NIP-11 GET gets the document only at `/` and 404 on any other path; with
    /// `volatile_limit` the document has a `limitation.created_at_lower_limit` that is new on each GET.
    CatchAll {
        nip11_root_only: bool,
        volatile_limit: bool,
    },
    /// Also serves on a second listener (`Handle::second_addr`), with the same NIP-11 document.
    TwoPorts(Pair),
    /// The NIP-11 part of `Rebind`: a NIP-11 GET answers 302.
    Rebind(Redirect),
    /// Reads open; every `EVENT` gets `OK false` with `auth-required:`; the NIP-11 document has
    /// `limitation.auth_required: true`. With `challenge`, each connection gets an `AUTH` challenge and every read
    /// matches nothing: a `REQ` gets only `EOSE`.
    WriteAuth {
        challenge: bool,
    },
    /// Takes an `EVENT` of kind 1 and answers any other kind with `blocked:`; the NIP-11 document has
    /// `limitation.restricted_writes: false`.
    KindAllowList,
    /// Lists 42 in the `supported_nips` of its NIP-11 document and sends no `AUTH` challenge to a connection that
    /// only reads. `write` says when an `EVENT` is taken. With `serve` every connection gets the stored events; without,
    /// every read matches nothing: a `REQ` gets only `EOSE`.
    NoReadChallenge {
        write: WriteGate,
        serve: bool,
    },
    /// Reads open; every `EVENT` gets `OK false` with this text.
    RefuseWrites(&'static str),
    /// Takes an `EVENT` with `OK true` and serves it only from `Handle::index` on, as a relay whose readers find an
    /// event some time after it was taken.
    LateRead,
}

/// When a `NoReadChallenge` relay takes an `EVENT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteGate {
    /// Without AUTH and without a challenge.
    Open,
    /// Only on a connection that authenticated: before that, an `EVENT` gets `OK false` with `auth-required:`,
    /// after the one challenge of the connection, sent with its first such `EVENT`.
    AfterAuth,
}

/// The two listeners of `TwoPorts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pair {
    /// One relay: the same events, answers and NIP-77 set on both.
    Same,
    /// Two relays with other events: the first listener serves the events whose id starts with an even byte, the
    /// second the others.
    Split,
    /// One relay that sends an `AUTH` challenge on the second listener only.
    AuthSecond,
}

/// Where the NIP-11 GET of `Rebind` goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Redirect {
    /// 302 to this `Location`, from every path.
    To(String),
    /// `n` redirects on this server: a path that is not `/hop/<k>` goes to `/hop/1`, `/hop/<k>` to `/hop/<k + 1>`,
    /// and `/hop/<n>` gets the document.
    Chain(u32),
}

/// What a `Hostile::LimitConn` proxy does with a connection past its limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Over {
    /// HTTP 503 without `Retry-After`, as the `limit_conn` of nginx answers.
    Http503,
    /// Accepts the TCP connection and never sends a byte.
    Drop,
}

/// The response headers that a v0.3 `open` row keeps beside `Retry-After` (docs/spec/census.md#check-result).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Header {
    Server,
    CfMitigated,
    Via,
}

impl Header {
    fn name(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::CfMitigated => "cf-mitigated",
            Self::Via => "via",
        }
    }
}

/// The answers of the refused class, and its neighbour (docs/spec/collect.md#backoff).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The upgrade gets HTTP `status` (400 to 599) instead of 101, with `Retry-After` when set and each header of
    /// `headers` (for example `cf-mitigated: challenge`). A value must be a valid HTTP header value.
    Upgrade {
        status: u16,
        retry_after_s: Option<u32>,
        headers: Vec<(Header, String)>,
    },
    /// A request (`REQ`, `COUNT`, `NEG-OPEN`) after `per_minute` requests in the last 60 s of the tokio clock gets
    /// `CLOSED` (`NEG-ERR` for `NEG-OPEN`) with `rate-limited:`. Every request counts, the refused ones too.
    RateLimited { per_minute: usize },
    /// A `REQ` whose filters all have `ids` gets `CLOSED` with `rate-limited:`, and `retry_ms` as the fourth
    /// element (NIP-01: the wait in milliseconds, a string) when set; the subscription is not open after it. Every
    /// other request is served.
    RateLimitedIds { retry_ms: Option<u64> },
    /// Answers every request with a `NOTICE` of this text, and nothing else.
    Notice(&'static str),
}

pub(crate) const RATE_LIMITED: &str = "rate-limited: more than the requests allowed in a minute";
pub(crate) const RATE_LIMITED_IDS: &str = "rate-limited: too many requests by id";
pub(crate) const RESTRICTED_OLD: &str = "restricted: old events are for members";
pub(crate) const BLOCKED_OPEN: &str = "blocked: a filter needs kinds, authors, ids or tags";
pub(crate) const AUTH_IDS: &str = "auth-required: reads by id are for authenticated users";
pub(crate) const AUTH_READ: &str = "auth-required: this relay is for members";
/// The text of a `NOTICE` about the rate.
pub const RATE_NOTICE: &str = "rate limit: slow down";
pub(crate) const MINUTE: Duration = Duration::from_secs(60);

/// The answer of a `Refusal::Upgrade`; `None` for a status outside 400 to 599 or a header value that HTTP does not
/// allow, which `Server::spawn` and `Handle::set_hostile` refuse.
pub(crate) fn upgrade_refusal(
    status: u16,
    retry_after_s: Option<u32>,
    kept: &[(Header, String)],
) -> Option<ErrorResponse> {
    let status = StatusCode::from_u16(status)
        .ok()
        .filter(|s| s.is_client_error() || s.is_server_error())?;
    let mut answer = ErrorResponse::new(None);
    *answer.status_mut() = status;
    let headers = answer.headers_mut();
    if let Some(s) = retry_after_s {
        headers.insert("retry-after", HeaderValue::from(s));
    }
    for (header, value) in kept {
        headers.append(header.name(), HeaderValue::from_str(value).ok()?);
    }
    headers.insert("content-length", HeaderValue::from_static("0"));
    headers.insert("connection", HeaderValue::from_static("close"));
    Some(answer)
}

/// The 503 of `Over::Http503` and of a stopped backend (`Handle::stop_backend`): no `Retry-After`.
pub(crate) fn unavailable() -> Option<ErrorResponse> {
    upgrade_refusal(503, None, &[])
}

/// The answer of the relay playing `mode` to a `REQ` of `filters` for `sub` on a connection that has `authed` or not,
/// instead of its stored answer, when it refuses the `REQ`.
pub(crate) fn refused_req(
    mode: Option<&Hostile>,
    authed: bool,
    sub: &str,
    filters: &[Filter],
) -> Option<Vec<u8>> {
    match mode {
        Some(Hostile::AuthRead | Hostile::AuthReadOwn) if !authed => {
            Some(wire::closed_msg(sub, AUTH_READ))
        }
        Some(Hostile::RefuseOld { before })
            if filters
                .iter()
                .any(|f| f.ids.is_none() && f.until.is_some_and(|u| u < *before)) =>
        {
            Some(wire::closed_msg(sub, RESTRICTED_OLD))
        }
        _ if filters.iter().any(|f| refuses_open(mode, f)) => {
            Some(wire::closed_msg(sub, BLOCKED_OPEN))
        }
        // The parse refuses a `REQ` without a filter, so `all` never holds for an empty list here.
        Some(Hostile::Refuse(Refusal::RateLimitedIds { retry_ms }))
            if filters.iter().all(|f| f.ids.is_some()) =>
        {
            Some(wire::closed_wait_msg(sub, RATE_LIMITED_IDS, *retry_ms))
        }
        Some(Hostile::AuthIds { .. }) if filters.iter().all(|f| f.ids.is_some()) => {
            Some(wire::closed_msg(sub, AUTH_IDS))
        }
        _ => None,
    }
}

/// Whether the relay playing `mode` refuses `filter` for what it does not name.
fn refuses_open(mode: Option<&Hostile>, filter: &Filter) -> bool {
    matches!(mode, Some(Hostile::RefuseOpen)) && filter.is_open()
}

/// `refused_req` for a `NEG-OPEN` with `filter`: the reason of the `NEG-ERR`.
pub(crate) fn refused_neg(
    mode: Option<&Hostile>,
    authed: bool,
    filter: &Filter,
) -> Option<&'static str> {
    match mode {
        Some(Hostile::AuthReadOwn) if !authed => Some(AUTH_READ),
        Some(Hostile::AuthNeg) => Some(AUTH_READ),
        _ => refuses_open(mode, filter).then_some(BLOCKED_OPEN),
    }
}

/// The most events the relay playing `mode` sends for filter `f` of a `REQ`.
pub(crate) fn page(mode: Option<&Hostile>, f: &Filter) -> usize {
    let limit = f.limit.unwrap_or(usize::MAX);
    match mode {
        Some(Hostile::PageCap { events }) if f.ids.is_none() => limit.min(*events),
        _ => limit,
    }
}

/// Why `mode` cannot be played, if it cannot.
pub(crate) fn invalid(mode: &Hostile) -> Option<String> {
    match mode {
        Hostile::Refuse(Refusal::Upgrade {
            status,
            retry_after_s,
            headers,
        }) if upgrade_refusal(*status, *retry_after_s, headers).is_none() => Some(format!(
            "upgrade refusal status {status} is not 400 to 599, or a header value is not valid HTTP"
        )),
        _ => None,
    }
}

/// The made-up ids of `Advertise` without `serve` share each second with this many others.
const ADVERTISED_PER_S: usize = 1_000;

/// The `created_at` of `SameSecond`.
const SAME_SECOND: u64 = SYNTHETIC_BASE - 1;

/// What a relay holds at spawn.
pub(crate) struct Holding {
    /// Served, sorted newest first, one copy per id.
    pub(crate) stored: Vec<Event>,
    /// In the NIP-77 set beside `stored` and never served; an event of it may be unsigned or made up.
    pub(crate) announced: Vec<Event>,
    /// `DepthLimit`: the oldest `created_at` a filter without `ids` gets.
    pub(crate) depth_from: u64,
}

/// What the relay playing `mode` holds, given the sorted corpus.
pub(crate) fn hold(mode: Option<&Hostile>, corpus: &[Event]) -> Holding {
    let mut stored = corpus.to_vec();
    let mut announced = Vec::new();
    let mut depth_from = 0;
    match mode {
        Some(Hostile::Flood { months, .. }) => stored.extend(flood_history(*months)),
        Some(Hostile::SameSecond { events }) => stored.extend(same_second(*events)),
        Some(Hostile::Advertise { ids, serve: true }) => stored.extend(advertised(*ids, true)),
        Some(Hostile::Advertise { ids, serve: false }) => announced = advertised(*ids, false),
        Some(Hostile::AdvertisePopular) => announced = std::mem::take(&mut stored),
        Some(Hostile::Withhold { ids }) => {
            announced = stored.extract_if(.., |e| ids.contains(&e.id)).collect();
        }
        Some(Hostile::DepthLimit { days }) => {
            let newest = corpus.iter().map(|e| e.created_at).max().unwrap_or(0);
            depth_from = newest.saturating_sub(u64::from(*days) * 86_400);
        }
        _ => {}
    }
    stored.sort_by_key(crate::newest_first);
    stored.dedup_by_key(|e| e.id);
    Holding {
        stored,
        announced,
        depth_from,
    }
}

/// The events of `SameSecond`.
fn same_second(events: usize) -> Vec<Event> {
    let keys = fixtures::keys();
    (0..events)
        .map(|n| {
            let kind = Kind(SYNTHETIC_KINDS[n % SYNTHETIC_KINDS.len()]);
            let content = format!("same second {n}");
            fixtures::signed(
                &keys[n % keys.len()],
                SAME_SECOND,
                kind,
                Vec::new(),
                content,
            )
        })
        .collect()
}

/// The `ids` entries of `Advertise`, newest first from `SYNTHETIC_BASE - 1`. A made-up one is kind 1 of a test key
/// with a random id and no signature: a million real ones would take minutes to sign.
fn advertised(ids: usize, signed: bool) -> Vec<Event> {
    let keys = fixtures::keys();
    let pubkeys: Vec<PubKey> = keys
        .iter()
        .map(|k| PubKey(k.x_only_public_key().0.to_byte_array()))
        .collect();
    let mut seed = 0xad5e_u64;
    (0..ids)
        .map(|n| {
            let at = SYNTHETIC_BASE - 1 - u64::try_from(n / ADVERTISED_PER_S).unwrap_or(0);
            if signed {
                let content = format!("advertised {n}");
                return fixtures::signed(&keys[n % keys.len()], at, Kind(1), Vec::new(), content);
            }
            let mut id = [0u8; 32];
            for chunk in id.chunks_mut(8) {
                chunk.copy_from_slice(&fixtures::splitmix64(&mut seed).to_be_bytes());
            }
            Event {
                id: EventId(id),
                pubkey: pubkeys[n % pubkeys.len()],
                created_at: at,
                kind: Kind(1),
                tags: Vec::new(),
                content: String::new(),
                sig: [0; 64],
            }
        })
        .collect()
}

/// The events `HideFromSet` hides: those whose id starts with an even byte, about half.
pub(crate) fn hidden(e: &Event) -> bool {
    e.id.0[0].is_multiple_of(2)
}

/// How a filter reaches an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    /// A `REQ` (its stored answer and its live events) or a `COUNT`.
    Req,
    /// The NIP-77 set of a `NEG-OPEN`.
    Set,
}

/// What one connection of a relay may get.
pub(crate) struct View<'a> {
    pub(crate) mode: Option<&'a Hostile>,
    pub(crate) depth_from: u64,
    /// The keys the connection authenticated by NIP-42.
    pub(crate) authed: &'a [PubKey],
    /// The listener of the connection: 1 for the second listener of `TwoPorts`, else 0.
    pub(crate) port: usize,
    /// The `REQ`s that the relay got so far.
    pub(crate) reqs: usize,
}

impl View<'_> {
    /// Whether a held event reaches the connection by the filter.
    pub(crate) fn shows(&self, f: &Filter, e: &Event, access: Access) -> bool {
        let by_ids = f.ids.is_some();
        f.matches(e)
            && match self.mode {
                Some(Hostile::HideFromSet { broad_req }) => match access {
                    Access::Set => !hidden(e),
                    Access::Req => by_ids || !broad_req || !hidden(e),
                },
                Some(Hostile::AuthIds { hide }) => {
                    !hide || !hidden(e) || (by_ids && access == Access::Req)
                }
                Some(Hostile::EmptyAnswer) => by_ids,
                Some(Hostile::Shuffles) => by_ids || usize::from(e.id.0[0]) % 3 == self.reqs % 3,
                Some(Hostile::AuthorOnly | Hostile::AuthReadOwn) => {
                    !e.kind.is_restricted() || self.party(e)
                }
                Some(Hostile::DepthLimit { .. }) => by_ids || e.created_at >= self.depth_from,
                Some(Hostile::TwoPorts(Pair::Split)) => usize::from(e.id.0[0] % 2) == self.port,
                Some(Hostile::WriteAuth { challenge }) => !challenge,
                Some(Hostile::NoReadChallenge { serve, .. }) => *serve,
                _ => true,
            }
    }

    /// Whether an authenticated key is a party of a restricted event (docs/spec/collect.md#restricted).
    fn party(&self, e: &Event) -> bool {
        let author = self.authed.contains(&e.pubkey);
        let tagged = || {
            e.tags.iter().any(|t| {
                t.first().is_some_and(|n| n == "p")
                    && t.get(1)
                        .is_some_and(|k| self.authed.iter().any(|a| wire::hex(&a.0) == *k))
            })
        };
        match e.kind.0 {
            4 => author || tagged(),
            1059 => tagged(),
            _ => author,
        }
    }
}

/// The key of a NIP-42 `AUTH` event for the connection's challenge: the event passes `core`'s admission (id and
/// signature), is kind 22242 and carries the challenge. The `relay` tag is not compared: the challenge is new on each
/// connection, so it already ties the event to this one, and clients write the URL in more than one form.
pub(crate) fn authenticate(raw: &[u8], challenge: &str) -> Result<PubKey, &'static str> {
    let e = verified(raw).ok_or("invalid: the AUTH event does not verify")?;
    if e.kind != Kind(22242) {
        return Err("invalid: the AUTH event is not kind 22242");
    }
    let tag = |t: &Vec<String>| {
        t.first().is_some_and(|n| n == "challenge") && t.get(1).is_some_and(|c| c == challenge)
    };
    if !e.tags.iter().any(tag) {
        return Err("invalid: the AUTH event does not carry the challenge");
    }
    Ok(e.pubkey)
}

/// The event, when it passes `core`'s admission (id and signature).
fn verified(raw: &[u8]) -> Option<Event> {
    let r = fixtures::received(raw.to_vec())?;
    let max = u32::try_from(MAX_EVENT_SIZE).unwrap_or(u32::MAX);
    let admitted = admit(&r, &KindPolicy::all(Level::Full), max, |_| None).ok()?;
    Some(admitted.event().clone())
}

/// Whether the relay playing `mode` refuses an `EVENT` for want of AUTH on a connection that has `authed` or not,
/// and so sends the connection its challenge with the first such `EVENT`.
pub(crate) fn wants_auth_to_write(mode: Option<&Hostile>, authed: bool) -> bool {
    let gated = matches!(
        mode,
        Some(Hostile::NoReadChallenge {
            write: WriteGate::AfterAuth,
            ..
        })
    );
    gated && !authed
}

/// The event of an `EVENT` write that the relay playing `mode` takes on a connection that has `authed` or not, or
/// the text of its `OK false`.
pub(crate) fn admit_write(
    mode: Option<&Hostile>,
    authed: bool,
    raw: &[u8],
) -> Result<Event, &'static str> {
    if let Some(Hostile::WriteAuth { .. }) = mode {
        return Err("auth-required: this relay takes writes only after AUTH");
    }
    if let Some(Hostile::RefuseWrites(text)) = mode {
        return Err(text);
    }
    if wants_auth_to_write(mode, authed) {
        return Err("auth-required: authenticate to write here");
    }
    let e = verified(raw).ok_or("invalid: the event does not verify")?;
    if mode == Some(&Hostile::KindAllowList) && e.kind != Kind(1) {
        return Err("blocked: this relay takes kind 1 only");
    }
    Ok(e)
}

/// Whether the relay playing `mode` sends an `AUTH` challenge on a new connection of listener `port`.
pub(crate) fn challenges(mode: Option<&Hostile>, port: usize) -> bool {
    match mode {
        Some(
            Hostile::AuthorOnly
            | Hostile::AuthRead
            | Hostile::AuthReadOwn
            | Hostile::WriteAuth { challenge: true },
        ) => true,
        Some(Hostile::TwoPorts(Pair::AuthSecond)) => port == 1,
        _ => false,
    }
}

/// The NIP-11 document of the relay playing `mode`: `base`, the one of `Handle::set_nip11`, with the `limitation`
/// fields of the mode, or 42 in `supported_nips` for `NoReadChallenge`; a mode with such fields serves a document also without `base`. `gets` counts the GETs that
/// got a document, this one included.
pub(crate) fn document(mode: Option<&Hostile>, base: Option<&Value>, gets: u64) -> Option<Value> {
    let empty = || Value::Object(Default::default());
    if let Some(Hostile::NoReadChallenge { .. }) = mode {
        let mut doc = base.cloned().unwrap_or_else(empty);
        if let Some(d) = doc.as_object_mut() {
            let nips = d
                .entry("supported_nips")
                .or_insert_with(|| Value::Array(Vec::new()));
            match nips {
                Value::Array(list) if list.contains(&Value::from(42)) => {}
                Value::Array(list) => list.push(Value::from(42)),
                other => *other = Value::Array(vec![Value::from(42)]),
            }
        }
        return Some(doc);
    }
    let field = match mode {
        Some(Hostile::CatchAll {
            volatile_limit: true,
            ..
        }) => ("created_at_lower_limit", Value::from(SYNTHETIC_BASE + gets)),
        Some(Hostile::WriteAuth { .. }) => ("auth_required", Value::Bool(true)),
        Some(Hostile::KindAllowList) => ("restricted_writes", Value::Bool(false)),
        _ => return base.cloned(),
    };
    let mut doc = base.cloned().unwrap_or_else(empty);
    if let Some(Value::Object(limitation)) = doc
        .as_object_mut()
        .map(|d| d.entry("limitation").or_insert_with(empty))
    {
        limitation.insert(field.0.to_owned(), field.1);
    }
    Some(doc)
}

/// The `Location` of the 302 that `redirect` gives a NIP-11 GET of `route` on the listener `local`; `None`: the GET
/// gets the document.
pub(crate) fn location(redirect: &Redirect, route: &str, local: SocketAddr) -> Option<String> {
    match redirect {
        Redirect::To(location) => Some(location.clone()),
        Redirect::Chain(n) => {
            let hop = route
                .strip_prefix("/hop/")
                .and_then(|k| k.parse::<u32>().ok())
                .unwrap_or(0);
            (hop < *n).then(|| format!("http://{local}/hop/{}", hop + 1))
        }
    }
}

/// The history of `Flood`: one event a day for `months` × 30 days before `SYNTHETIC_BASE`, newest first.
fn flood_history(months: u32) -> Vec<Event> {
    let keys = fixtures::keys();
    (1..=u64::from(months) * 30)
        .map(|day| {
            let key = &keys[usize::try_from(day).unwrap_or(0) % keys.len()];
            let at = SYNTHETIC_BASE.saturating_sub(day * 86_400);
            fixtures::signed(key, at, Kind(1), Vec::new(), format!("flood history {day}"))
        })
        .collect()
}

/// Live event `n` of `Flood` or `BadSigs`: its `created_at` is the second of `SYNTHETIC_BASE` at which a push at
/// `per_s` sends it. `BadSigs` gets the right id and, as signature, the id twice: not a Schnorr signature of it.
pub(crate) fn streamed(keys: &[Keypair], n: u64, per_s: u32, valid: bool) -> Event {
    let key = &keys[usize::try_from(n).unwrap_or(0) % keys.len()];
    let at = SYNTHETIC_BASE + n / u64::from(per_s.max(1));
    if valid {
        return fixtures::signed(key, at, Kind(1), Vec::new(), format!("flood {n}"));
    }
    // Not signed: `BadSigs` sends thousands a second, and a signature would be thrown away.
    let mut event = Event {
        id: EventId([0; 32]),
        pubkey: PubKey(key.x_only_public_key().0.to_byte_array()),
        created_at: at,
        kind: Kind(1),
        tags: Vec::new(),
        content: format!("bad signature {n}"),
        sig: [0; 64],
    };
    event.id = event.computed_id();
    event.sig[..32].copy_from_slice(&event.id.0);
    event.sig[32..].copy_from_slice(&event.id.0);
    event
}

/// The signed event of `Huge` whose `EVENT` message for `sub` has `bytes` bytes, or the smallest such message when
/// `bytes` is below it.
pub(crate) fn huge(bytes: usize, sub: &str) -> Event {
    let smallest = fixtures::sized_at(0, SYNTHETIC_BASE);
    let frame = wire::event_msg(sub, &smallest).len() - smallest.to_json().len();
    fixtures::sized_at(bytes.saturating_sub(frame), SYNTHETIC_BASE)
}

/// The start of the content of `OversizedTwoForms`: the characters with a short JSON escape that NIP-01 names,
/// one that needs no escape, one of two UTF-8 bytes and one above U+FFFF, which UTF-16 writes as a surrogate pair.
const TWO_FORMS_HEAD: &str = "\"\\\n\t\u{8}\u{c}\r/ \u{e9}\u{1f600}";

/// The event of `OversizedTwoForms`: `TWO_FORMS_HEAD`, then `x` up to a canonical size of `MAX_EVENT_SIZE + 1`.
pub(crate) fn oversized(kind: Kind, created_at: u64) -> Event {
    let keys = fixtures::keys();
    let content = TWO_FORMS_HEAD.to_owned();
    let base = fixtures::signed(&keys[0], created_at, kind, Vec::new(), content.clone());
    let pad = (MAX_EVENT_SIZE + 1).saturating_sub(base.canonical_size());
    fixtures::signed(
        &keys[0],
        created_at,
        kind,
        Vec::new(),
        content + &"x".repeat(pad),
    )
}

/// The `EVENT` message of `e` for `sub` with each character of `content` that is not an ASCII letter or digit
/// written as `\uXXXX` in upper-case hex, a character above U+FFFF as its surrogate pair; the rest is the compact
/// form.
pub(crate) fn escaped_msg(sub: &str, e: &Event) -> Vec<u8> {
    let mut content = String::with_capacity(e.content.len() + 64);
    for c in e.content.chars() {
        if c.is_ascii_alphanumeric() {
            content.push(c);
            continue;
        }
        for unit in c.encode_utf16(&mut [0u16; 2]) {
            let _ = write!(content, "\\u{unit:04X}");
        }
    }
    let tags = serde_json::to_string(&e.tags).unwrap_or_default();
    let event = format!(
        "{{\"id\":\"{}\",\"pubkey\":\"{}\",\"created_at\":{},\"kind\":{},\"tags\":{tags},\"content\":\"{content}\",\"sig\":\"{}\"}}",
        wire::hex(&e.id.0),
        wire::hex(&e.pubkey.0),
        e.created_at,
        e.kind.0,
        wire::hex(&e.sig),
    );
    let mut out = b"[\"EVENT\",".to_vec();
    out.extend_from_slice(&serde_json::to_vec(sub).unwrap_or_default());
    out.push(b',');
    out.extend_from_slice(event.as_bytes());
    out.push(b']');
    out
}

/// The copy of `ForgedCopy`: the same event with the first signature byte changed.
pub(crate) fn forged(e: &Event) -> Event {
    let mut copy = e.clone();
    copy.sig[0] ^= 1;
    copy
}

/// The `EVENT` messages of `Malformed` for `sub`, built from `base`: one per reject reason, in the order of the
/// chain, then the valid copy of `base` with an unknown extra key.
pub(crate) fn malformed(sub: &str, base: &Event) -> (Vec<Vec<u8>>, Vec<u8>) {
    let msg = |event: &[u8]| {
        let mut m = b"[\"EVENT\",".to_vec();
        m.extend_from_slice(&serde_json::to_vec(sub).unwrap_or_default());
        m.push(b',');
        m.extend_from_slice(event);
        m.push(b']');
        m
    };
    let json = base.to_json();
    let object =
        || serde_json::from_slice::<serde_json::Map<String, Value>>(&json).unwrap_or_default();
    let with = |change: &dyn Fn(&mut serde_json::Map<String, Value>)| {
        let mut o = object();
        change(&mut o);
        serde_json::to_vec(&o).unwrap_or_default()
    };
    // bad_json: a string where the event object goes.
    let bad_json = b"\"not an event\"".to_vec();
    // duplicate_key: `kind` once more, before the canonical members.
    let duplicate = [
        format!("{{\"kind\":{},", base.kind.0).as_bytes(),
        &json[1..],
    ]
    .concat();
    let missing = with(&|o| {
        o.remove("sig");
    });
    let bad_field = with(&|o| {
        o.insert("kind".to_owned(), Value::String(base.kind.0.to_string()));
    });
    let mut large = base.clone();
    large.content = String::new();
    large.content = "x".repeat((MAX_EVENT_SIZE + 1).saturating_sub(large.canonical_size()));
    let mut bad_id = base.clone();
    bad_id.content.push_str(" changed");
    let extra = with(&|o| {
        o.insert("extra".to_owned(), Value::from(1));
    });
    let rejected = [
        bad_json,
        duplicate,
        missing,
        bad_field,
        large.to_json(),
        bad_id.to_json(),
        forged(base).to_json(),
    ];
    (rejected.iter().map(|c| msg(c)).collect(), msg(&extra))
}

#[cfg(test)]
mod tests;
