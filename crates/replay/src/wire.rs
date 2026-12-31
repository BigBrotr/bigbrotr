//! The own encoding of replay: WebSocket frames (RFC 6455, server side) and the NIP-01 messages a relay reads and
//! writes. It shares no code with `net`, so a framing or message bug in `net` cannot hide on both sides of a test
//! socket (rule 6 of docs/spec/code.md#dependency-rules). Only the HTTP upgrade comes from tokio-tungstenite.

use std::io;
use std::ops::Range;

use bigbrotr_core::{Event, EventId, Kind, PubKey};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};

/// The largest message replay reads from a client: the 2 MiB of a message inside a NIP-77 session, the largest a
/// client takes (docs/spec/collect.md#connections), so a client frame of 500,000 B in hex fits.
const MAX_MESSAGE: usize = 2 << 20;

const OP_CONTINUATION: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xa;
const FIN: u8 = 0x80;
/// The first byte of a text message in one frame.
pub(crate) const TEXT: u8 = FIN | OP_TEXT;

/// One complete message from the client.
pub(crate) enum Incoming {
    Text(Vec<u8>),
    Ping(Vec<u8>),
    Pong,
    Close,
}

/// Reads client frames: masked, text or control, a text message possibly split into continuation frames with
/// control frames between them.
pub(crate) struct FrameReader<R> {
    inner: R,
    partial: Option<Vec<u8>>,
}

impl<R: AsyncRead + Unpin> FrameReader<R> {
    pub(crate) fn new(inner: R) -> Self {
        Self {
            inner,
            partial: None,
        }
    }

    pub(crate) async fn next(&mut self) -> io::Result<Incoming> {
        loop {
            let mut head = [0u8; 2];
            self.inner.read_exact(&mut head).await?;
            let fin = head[0] & 0x80 != 0;
            let opcode = head[0] & 0x0f;
            if head[0] & 0x70 != 0 || head[1] & 0x80 == 0 {
                return Err(protocol("reserved bits set or frame not masked"));
            }
            let len = match head[1] & 0x7f {
                126 => u64::from(self.inner.read_u16().await?),
                127 => self.inner.read_u64().await?,
                n => u64::from(n),
            };
            let len = usize::try_from(len).map_err(|_| protocol("frame too long"))?;
            let held = self.partial.as_ref().map_or(0, Vec::len);
            if len > MAX_MESSAGE.saturating_sub(held) {
                return Err(protocol("message too long"));
            }
            let mut mask = [0u8; 4];
            self.inner.read_exact(&mut mask).await?;
            let mut payload = vec![0u8; len];
            self.inner.read_exact(&mut payload).await?;
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
            if opcode >= OP_CLOSE && (!fin || len > 125) {
                return Err(protocol("bad control frame"));
            }
            match (opcode, self.partial.take()) {
                (OP_PING, partial) => {
                    self.partial = partial;
                    return Ok(Incoming::Ping(payload));
                }
                // The FIN of a control frame ends only that frame, never the text message around it
                // (RFC 6455 section 5.4).
                (OP_PONG, partial) => {
                    self.partial = partial;
                    return Ok(Incoming::Pong);
                }
                (OP_CLOSE, _) => return Ok(Incoming::Close),
                (OP_TEXT, None) => self.partial = Some(payload),
                (OP_CONTINUATION, Some(mut message)) => {
                    message.extend_from_slice(&payload);
                    self.partial = Some(message);
                }
                _ => return Err(protocol("unexpected opcode")),
            }
            if fin && let Some(message) = self.partial.take() {
                return Ok(Incoming::Text(message));
            }
        }
    }
}

fn protocol(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// One frame with the first byte `first` (RFC 6455, section 5.2). A client masks each one with a key, and a server never
/// does (section 5.1).
pub(crate) fn frame(first: u8, mask: Option<[u8; 4]>, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(first);
    let masked = if mask.is_some() { 0x80 } else { 0 };
    let n = payload.len();
    if let Ok(small @ 0..=125) = u8::try_from(n) {
        out.push(masked | small);
    } else if let Ok(mid) = u16::try_from(n) {
        out.push(masked | 126);
        out.extend_from_slice(&mid.to_be_bytes());
    } else {
        out.push(masked | 127);
        out.extend_from_slice(&u64::try_from(n).unwrap_or(u64::MAX).to_be_bytes());
    }
    match mask {
        Some(key) => {
            out.extend_from_slice(&key);
            out.extend(payload.iter().zip(key.iter().cycle()).map(|(b, k)| b ^ k));
        }
        None => out.extend_from_slice(payload),
    }
    out
}

/// The place of the payload in the frame that starts `bytes`, and its key: zeros with no mask. `None`: its head is not
/// whole yet.
pub(crate) fn extent(bytes: &[u8]) -> Option<(Range<usize>, [u8; 4])> {
    let second = *bytes.get(1)?;
    let (length, at) = match second & 0x7f {
        126 => (u64::from(u16::from_be_bytes(array(bytes, 2)?)), 4),
        127 => (u64::from_be_bytes(array(bytes, 2)?), 10),
        n => (u64::from(n), 2),
    };
    let (mask, start) = if second & 0x80 == 0 {
        ([0; 4], at)
    } else {
        (array(bytes, at)?, at + 4)
    };
    let end = start.saturating_add(usize::try_from(length).unwrap_or(usize::MAX));
    Some((start..end, mask))
}

fn array<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at + N)?.try_into().ok()
}

pub(crate) fn text_frame(text: &[u8]) -> Vec<u8> {
    frame(TEXT, None, text)
}

pub(crate) fn ping_frame() -> Vec<u8> {
    frame(FIN | OP_PING, None, &[])
}

pub(crate) fn pong_frame(payload: &[u8]) -> Vec<u8> {
    frame(FIN | OP_PONG, None, payload)
}

pub(crate) fn close_frame() -> Vec<u8> {
    frame(FIN | OP_CLOSE, None, &[])
}

/// A NIP-01 filter of the fields replay serves. An absent field matches every event; a present list matches the
/// events whose field is in it, so an empty list matches none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub ids: Option<Vec<EventId>>,
    pub authors: Option<Vec<PubKey>>,
    pub kinds: Option<Vec<Kind>>,
    pub since: Option<u64>,
    pub until: Option<u64>,
    /// The `#<letter>` fields: an event matches each one by a tag of that name whose value is in its list.
    pub tags: Vec<(String, Vec<String>)>,
    /// Caps the stored events of the answer; live events are not capped (NIP-01).
    pub limit: Option<usize>,
}

impl Filter {
    /// It names no event: a time window and a `limit` at most.
    pub(crate) fn is_open(&self) -> bool {
        self.ids.is_none() && self.authors.is_none() && self.kinds.is_none() && self.tags.is_empty()
    }

    pub fn matches(&self, e: &Event) -> bool {
        self.ids.as_ref().is_none_or(|ids| ids.contains(&e.id))
            && self.authors.as_ref().is_none_or(|a| a.contains(&e.pubkey))
            && self.kinds.as_ref().is_none_or(|k| k.contains(&e.kind))
            && self.since.is_none_or(|t| e.created_at >= t)
            && self.until.is_none_or(|t| e.created_at <= t)
            && self.tags.iter().all(|(name, values)| {
                e.tags.iter().any(|t| {
                    t.first() == Some(name) && t.get(1).is_some_and(|v| values.contains(v))
                })
            })
    }
}

/// One message from a client that replay acts on.
pub(crate) enum ClientMsg {
    Req {
        sub: String,
        filters: Vec<Filter>,
    },
    Close {
        sub: String,
    },
    Count {
        sub: String,
        filters: Vec<Filter>,
    },
    /// The negentropy message is decoded from hex.
    NegOpen {
        sub: String,
        filter: Filter,
        msg: Vec<u8>,
    },
    NegMsg {
        sub: String,
        msg: Vec<u8>,
    },
    NegClose {
        sub: String,
    },
    /// NIP-42: the event as JSON, and its `id` as sent, for the `OK` answer.
    Auth {
        id: String,
        event: Vec<u8>,
    },
    /// A write: the event as JSON, and its `id` as sent, for the `OK` answer.
    Event {
        id: String,
        event: Vec<u8>,
    },
}

/// Why a message was not acted on: the answer is `NEG-ERR` for a `NEG-*` message, else `CLOSED` with a
/// subscription id, else `NOTICE`.
pub(crate) struct Refused {
    pub(crate) sub: Option<String>,
    pub(crate) neg: bool,
    pub(crate) reason: String,
}

pub(crate) fn parse_client(text: &[u8]) -> Result<ClientMsg, Refused> {
    let refused = |sub: Option<&str>, reason: &str| Refused {
        sub: sub.map(str::to_owned),
        neg: false,
        reason: reason.to_owned(),
    };
    let Ok(Value::Array(parts)) = serde_json::from_slice::<Value>(text) else {
        return Err(refused(None, "error: not a JSON array"));
    };
    if let [Value::String(verb), event @ Value::Object(fields)] = &parts[..]
        && (verb == "AUTH" || verb == "EVENT")
    {
        let id = fields
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let event = serde_json::to_vec(event).unwrap_or_default();
        return Ok(if verb == "AUTH" {
            ClientMsg::Auth { id, event }
        } else {
            ClientMsg::Event { id, event }
        });
    }
    let (Some(Value::String(verb)), Some(Value::String(sub))) = (parts.first(), parts.get(1))
    else {
        return Err(refused(None, "error: no verb and subscription id"));
    };
    let filters = || {
        parts[2..]
            .iter()
            .map(parse_filter)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|reason| refused(Some(sub), &reason))
    };
    let neg = |reason: &str| Refused {
        neg: true,
        ..refused(Some(sub), reason)
    };
    let hex_at = |i: usize| {
        parts
            .get(i)
            .and_then(Value::as_str)
            .and_then(unhex)
            .ok_or_else(|| neg("error: no negentropy message in hex"))
    };
    let sub = sub.clone();
    match verb.as_str() {
        "REQ" | "COUNT" if parts.len() < 3 => Err(refused(
            Some(&sub),
            &format!("error: {verb} without a filter"),
        )),
        "REQ" => Ok(ClientMsg::Req {
            filters: filters()?,
            sub,
        }),
        "COUNT" => Ok(ClientMsg::Count {
            filters: filters()?,
            sub,
        }),
        "CLOSE" => Ok(ClientMsg::Close { sub }),
        "NEG-OPEN" => {
            let filter = parts.get(2).ok_or_else(|| neg("error: no filter"));
            let filter = parse_filter(filter?).map_err(|reason| neg(&reason))?;
            Ok(ClientMsg::NegOpen {
                msg: hex_at(3)?,
                filter,
                sub,
            })
        }
        "NEG-MSG" => Ok(ClientMsg::NegMsg {
            msg: hex_at(2)?,
            sub,
        }),
        "NEG-CLOSE" => Ok(ClientMsg::NegClose { sub }),
        _ => Err(refused(
            None,
            "error: replay serves EVENT, REQ, CLOSE, COUNT, NEG-* and AUTH only",
        )),
    }
}

fn parse_filter(value: &Value) -> Result<Filter, String> {
    let Value::Object(fields) = value else {
        return Err("error: a filter is not an object".to_owned());
    };
    let mut f = Filter::default();
    for (key, v) in fields {
        let bad = || format!("error: bad filter field {key}");
        match key.as_str() {
            "ids" => f.ids = Some(list(v, |s| hex32(s).map(EventId)).ok_or_else(bad)?),
            "authors" => f.authors = Some(list(v, |s| hex32(s).map(PubKey)).ok_or_else(bad)?),
            "kinds" => {
                let kinds = v.as_array().ok_or_else(bad)?.iter().map(|k| {
                    k.as_u64()
                        .and_then(|k| u16::try_from(k).ok())
                        .map(Kind)
                        .ok_or_else(bad)
                });
                f.kinds = Some(kinds.collect::<Result<_, _>>()?);
            }
            "since" => f.since = Some(v.as_u64().ok_or_else(bad)?),
            "until" => f.until = Some(v.as_u64().ok_or_else(bad)?),
            "limit" => {
                let limit = v.as_u64().and_then(|n| usize::try_from(n).ok());
                f.limit = Some(limit.ok_or_else(bad)?);
            }
            tag if tag.len() == 2
                && tag.starts_with('#')
                && tag.as_bytes()[1].is_ascii_alphabetic() =>
            {
                let values = list(v, |s| Some(s.to_owned())).ok_or_else(bad)?;
                f.tags.push((tag[1..].to_owned(), values));
            }
            // Search and other fields are not served: a broader answer would pass a wrong client test.
            _ => return Err(format!("unsupported: filter field {key}")),
        }
    }
    Ok(f)
}

fn list<T>(v: &Value, item: impl Fn(&str) -> Option<T>) -> Option<Vec<T>> {
    v.as_array()?
        .iter()
        .map(|s| s.as_str().and_then(&item))
        .collect()
}

/// 32 bytes from exactly 64 lower-case hex digits, the form NIP-01 gives ids and keys.
fn hex32(s: &str) -> Option<[u8; 32]> {
    unhex(s)?.try_into().ok()
}

/// The bytes of an even count of lower-case hex digits.
fn unhex(s: &str) -> Option<Vec<u8>> {
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let (pairs, odd) = s.as_bytes().as_chunks::<2>();
    if !odd.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|p| Some(digit(p[0])? << 4 | digit(p[1])?))
        .collect()
}

/// Lower-case hex, the form NIP-01 gives ids and NIP-77 negentropy messages.
pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

fn quoted(s: &str) -> Vec<u8> {
    serde_json::to_vec(s).unwrap_or_default()
}

pub(crate) fn event_msg(sub: &str, e: &Event) -> Vec<u8> {
    event_json_msg(sub, &e.to_json())
}

/// `EVENT` with the JSON of the event as given: a history store holds `Event::to_json` of each event.
pub(crate) fn event_json_msg(sub: &str, json: &[u8]) -> Vec<u8> {
    let mut out = b"[\"EVENT\",".to_vec();
    out.extend_from_slice(&quoted(sub));
    out.push(b',');
    out.extend_from_slice(json);
    out.push(b']');
    out
}

pub(crate) fn eose_msg(sub: &str) -> Vec<u8> {
    [&b"[\"EOSE\","[..], &quoted(sub), b"]"].concat()
}

pub(crate) fn closed_msg(sub: &str, text: &str) -> Vec<u8> {
    verb_sub_text("CLOSED", sub, text)
}

/// `CLOSED` with the wait of NIP-01 as a fourth element, a string of milliseconds, when `retry_ms` is set.
pub(crate) fn closed_wait_msg(sub: &str, text: &str, retry_ms: Option<u64>) -> Vec<u8> {
    match retry_ms {
        Some(ms) => serde_json::to_vec(&serde_json::json!(["CLOSED", sub, text, ms.to_string()]))
            .unwrap_or_default(),
        None => closed_msg(sub, text),
    }
}

pub(crate) fn notice_msg(text: &str) -> Vec<u8> {
    [&b"[\"NOTICE\","[..], &quoted(text), b"]"].concat()
}

pub(crate) fn count_msg(sub: &str, count: usize) -> Vec<u8> {
    [
        &b"[\"COUNT\","[..],
        &quoted(sub),
        format!(",{{\"count\":{count}}}]").as_bytes(),
    ]
    .concat()
}

pub(crate) fn auth_msg(challenge: &str) -> Vec<u8> {
    [&b"[\"AUTH\","[..], &quoted(challenge), b"]"].concat()
}

/// NIP-01 `OK`: `["OK", id, accepted, text]`.
pub(crate) fn ok_msg(id: &str, accepted: bool, text: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!(["OK", id, accepted, text])).unwrap_or_default()
}

pub(crate) fn neg_msg(sub: &str, msg: &[u8]) -> Vec<u8> {
    verb_sub_text("NEG-MSG", sub, &hex(msg))
}

pub(crate) fn neg_err_msg(sub: &str, reason: &str) -> Vec<u8> {
    verb_sub_text("NEG-ERR", sub, reason)
}

/// `[verb, sub, text]`, the shape of `CLOSED`, `NEG-MSG` and `NEG-ERR`.
fn verb_sub_text(verb: &str, sub: &str, text: &str) -> Vec<u8> {
    [
        b"[",
        &quoted(verb)[..],
        b",",
        &quoted(sub),
        b",",
        &quoted(text),
        b"]",
    ]
    .concat()
}
