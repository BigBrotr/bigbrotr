//! The message codec of a relay socket: the relay messages that the actor reads and the client messages that it
//! sends, of NIP-01 (docs/spec/collect.md#live) and, inside a NIP-77 session, of NIP-45 and NIP-77
//! (docs/spec/collect.md#nip77). Strict JSON for the frame; the event object is only delimited here, and
//! `core::verify::admit` reads it strictly. Every allocation holds bytes of the input, so the WebSocket message
//! limit bounds it (docs/spec/code.md#fuzz, `relay_msg`).

use std::fmt::Write as _;
use std::sync::Arc;

use bigbrotr_core::{Event, EventId, Kind, PubKey};

use crate::neg::{MESSAGE_MAX, NegError};

/// A frame that is not a JSON array of a message type and its elements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

/// A message from a relay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayMsg<'a> {
    /// `["EVENT", sub, event]`: `event` is the bytes of the third element as received, for `admit`.
    Event { sub: String, event: &'a [u8] },
    /// `["EOSE", sub]`, or with a third element: the array of the hints of NIP-67, which are read past.
    Eose { sub: String },
    /// `["CLOSED", sub, message]` or `["CLOSED", sub, message, params]`. The message is relay text: read for its
    /// prefix, never logged. `params` is the fourth element of NIP-01 when it is a string (the milliseconds of
    /// `rate-limited:`); a fourth element of another type is read past and gives `None`.
    Closed {
        sub: String,
        message: String,
        params: Option<String>,
    },
    /// `["NOTICE", message]`. Relay text: never logged.
    Notice { message: String },
    /// `["COUNT", sub, {"count": n, …}]` (NIP-45). Members other than `count` and `approximate` (`hll`) are read
    /// past.
    Count {
        sub: String,
        count: u64,
        /// The relay marked the count `approximate`: any value of the member but `false`, so that a relay that
        /// writes it in another form is not taken at its word. An approximate count serves the cut of a window,
        /// never as proof of its size.
        approximate: bool,
    },
    /// `["NEG-MSG", sub, hex]` (NIP-77), the payload decoded.
    NegMsg { sub: String, payload: Vec<u8> },
    /// `["NEG-ERR", sub, reason]` (NIP-77), or with a 4th element: the largest set the relay serves
    /// (docs/spec/collect.md#nip77, "Windows").
    NegErr {
        sub: String,
        reason: String,
        max: Option<u64>,
    },
    /// A frame of another type (`OK`, `AUTH`, an unknown one; for `parse` also `COUNT` and `NEG-*`): the actor
    /// counts it and drops it. Its elements are not read.
    Other,
}

impl<'a> RelayMsg<'a> {
    /// A frame as a NIP-01 reader takes it: the live socket, a walk, a request by ids, the validation. No request
    /// of these has a `COUNT` or a `NEG-*` answer, so such a frame is `Other`, of any shape.
    pub fn parse(raw: &'a [u8]) -> Result<Self, Malformed> {
        Self::read(raw, false).map_err(|_| Malformed)
    }

    /// A frame as a NIP-77 session takes it: `parse`, and `COUNT`, `NEG-MSG` and `NEG-ERR` in strict JSON of their
    /// shape, each at most `MESSAGE_MAX` bytes; its length is checked before its elements are read.
    pub fn parse_neg(raw: &'a [u8]) -> Result<Self, NegError> {
        Self::read(raw, true)
    }

    /// The message type of a frame: the first string of its array, unchecked past it. `None`: no array that starts
    /// with a string. A NIP-77 session reads it to know which answer a frame that is not of its shape was.
    pub fn kind(raw: &[u8]) -> Option<String> {
        let mut r = Reader { raw, at: 0 };
        r.token(b'[').ok()?;
        r.string().ok()
    }

    fn read(raw: &'a [u8], neg: bool) -> Result<Self, NegError> {
        let mut r = Reader { raw, at: 0 };
        r.token(b'[')?;
        let kind = r.string()?;
        let msg = match kind.as_str() {
            "EVENT" => {
                r.token(b',')?;
                let sub = r.string()?;
                r.token(b',')?;
                let event = r.value()?;
                RelayMsg::Event { sub, event }
            }
            "EOSE" => {
                r.token(b',')?;
                let sub = r.string()?;
                if r.next_is(b',') {
                    r.token(b',')?;
                    if !r.next_is(b'[') {
                        return Err(NegError::Malformed);
                    }
                    r.value()?;
                }
                RelayMsg::Eose { sub }
            }
            "CLOSED" => {
                r.token(b',')?;
                let sub = r.string()?;
                r.token(b',')?;
                let message = r.string()?;
                let params = if r.next_is(b',') {
                    r.token(b',')?;
                    if r.next_is(b'"') {
                        Some(r.string()?)
                    } else {
                        r.value()?;
                        None
                    }
                } else {
                    None
                };
                RelayMsg::Closed {
                    sub,
                    message,
                    params,
                }
            }
            "NOTICE" => {
                r.token(b',')?;
                RelayMsg::Notice {
                    message: r.string()?,
                }
            }
            "COUNT" | "NEG-MSG" | "NEG-ERR" if neg => {
                if raw.len() > MESSAGE_MAX {
                    return Err(NegError::TooLarge);
                }
                r.token(b',')?;
                let sub = r.string()?;
                r.token(b',')?;
                match kind.as_str() {
                    "COUNT" => r.count(sub)?,
                    "NEG-MSG" => {
                        let hex = r.string()?;
                        // Not `hex::decode`: its iterator chain is compiled into this crate, and in a test build
                        // it takes ten times as long (measured on 75 MB: 8.4 s against 0.8 s).
                        let mut payload = vec![0; hex.len() / 2];
                        hex::decode_to_slice(&hex, &mut payload).map_err(|_| NegError::BadHex)?;
                        RelayMsg::NegMsg { sub, payload }
                    }
                    _ => {
                        let reason = r.string()?;
                        let max = if r.next_is(b',') {
                            r.token(b',')?;
                            Some(r.uint()?)
                        } else {
                            None
                        };
                        RelayMsg::NegErr { sub, reason, max }
                    }
                }
            }
            _ => return Ok(RelayMsg::Other),
        };
        r.token(b']')?;
        if r.next_is_end() {
            Ok(msg)
        } else {
            Err(NegError::Malformed)
        }
    }

    /// The `Reply` of a frame that `parse` gives as `Other`: `["AUTH", <string>]`, or `["OK", <id>, <boolean>,
    /// <string>]` with an id of 64 hex digits (NIP-01), also with no fourth element, as relays before NIP-01 wrote it.
    /// Strict JSON of that shape; `None` for every other frame, also an `AUTH` whose challenge is no string.
    pub fn reply(raw: &[u8]) -> Option<Reply> {
        let mut r = Reader { raw, at: 0 };
        r.token(b'[').ok()?;
        let kind = r.string().ok()?;
        r.token(b',').ok()?;
        let reply = match kind.as_str() {
            "AUTH" => Reply::Auth {
                challenge: r.string().ok()?,
            },
            "OK" => {
                let mut id = [0; 32];
                hex::decode_to_slice(r.string().ok()?, &mut id).ok()?;
                r.token(b',').ok()?;
                let accepted = match r.value().ok()? {
                    b"true" => true,
                    b"false" => false,
                    _ => return None,
                };
                let message = if r.next_is(b',') {
                    r.token(b',').ok()?;
                    r.string().ok()?
                } else {
                    String::new()
                };
                Reply::Ok {
                    id: EventId(id),
                    accepted,
                    message,
                }
            }
            _ => return None,
        };
        r.token(b']').ok()?;
        r.next_is_end().then_some(reply)
    }

    /// The subscription of an `EVENT` message whose first bytes are `head`; `None` for any other message, or when
    /// `head` ends before the subscription id does.
    pub fn event_sub(head: &[u8]) -> Option<String> {
        let mut r = Reader { raw: head, at: 0 };
        r.token(b'[').ok()?;
        if r.string().ok()? != "EVENT" {
            return None;
        }
        r.token(b',').ok()?;
        r.string().ok()
    }
}

/// A NIP-42 challenge, or the `OK` of an `EVENT` or an `AUTH` (`RelayMsg::reply`): the frames that `parse` gives as
/// `Other`, read by the NIP-42 state of a socket (`crate::auth`) and by `crate::publish`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// `["AUTH", challenge]`. Relay text: copied into the answer as it came, never logged.
    Auth { challenge: String },
    /// `["OK", id, accepted, message]`. The message is relay text: read for its prefix, never logged.
    Ok {
        id: EventId,
        accepted: bool,
        message: String,
    },
}

/// One NIP-01 filter of the live subscription and its recovery, and the asked window of a history session: no tag.
/// `kinds`: the kinds asked, `None` for every kind (docs/spec/collect.md#live-filter). `since` and `until` are
/// both included.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub kinds: Option<Arc<[Kind]>>,
    pub since: Option<u64>,
    pub until: Option<u64>,
    pub limit: Option<u32>,
}

/// The kinds of `Filter::newest`: the profile, the notes, the follows and the relay list that most clients ask for
/// (docs/spec/census.md#read-filter).
const CLIENT_KINDS: [Kind; 4] = [Kind(0), Kind(1), Kind(3), Kind(10002)];

impl Filter {
    /// The newest `limit` events that a client asks for: the filter of a check, of a validation and of the alias test
    /// (docs/spec/census.md#read-filter). A filter with no kinds is refused by relays that answer every client.
    pub fn newest(limit: u32) -> Filter {
        Filter {
            kinds: Some(CLIENT_KINDS.into()),
            limit: Some(limit),
            ..Filter::default()
        }
    }

    /// The members of the JSON object, with no braces: `REQ` sends them, and a session row writes them with its
    /// notes (docs/spec/collect.md#sessions).
    pub fn members(&self) -> String {
        let mut f = String::new();
        if let Some(kinds) = &self.kinds {
            let kinds: Vec<String> = kinds.iter().map(|k| k.0.to_string()).collect();
            f = format!(r#""kinds":[{}]"#, kinds.join(","));
        }
        for (key, value) in [
            ("since", self.since),
            ("until", self.until),
            ("limit", self.limit.map(u64::from)),
        ] {
            if let Some(v) = value {
                let sep = if f.is_empty() { "" } else { "," };
                // Writing to a String does not fail.
                let _ = write!(f, r#"{sep}"{key}":{v}"#);
            }
        }
        f
    }
}

/// A message to a relay. The subscription ids are the actor's own: digits, letters and `-` only, so `encode`
/// writes them with no JSON escape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientMsg {
    Req {
        sub: String,
        filter: Filter,
    },
    /// One page of a REQ walk (docs/spec/collect.md#req-walk): the same subscription id replaces the page before.
    ReqPage {
        sub: String,
        filter: crate::walk::Filter,
    },
    /// A `REQ` by ids, with `limit` their number (docs/spec/collect.md#class, "Limits from measurement"): the body
    /// fetch (docs/spec/collect.md#nip77) and the spot check (docs/spec/collect.md#spot-checks).
    ReqIds {
        sub: String,
        ids: Vec<EventId>,
    },
    /// A `REQ` of one address (NIP-01: kind, author, `d`): the read of a probe event (`crate::read_back`).
    ReqAddress {
        sub: String,
        kind: Kind,
        author: PubKey,
        /// Text of this installation that needs no JSON escape.
        d: &'static str,
    },
    Close {
        sub: String,
    },
    /// `COUNT` (NIP-45) of the window of `filter`: the size of a window before its `NEG-OPEN`, with the same filter
    /// (docs/spec/collect.md#nip77, "Windows").
    Count {
        sub: String,
        filter: Filter,
    },
    /// `NEG-OPEN` of the window of `filter`, with the kinds of the history sessions when they are listed
    /// (docs/spec/config.md#filters).
    NegOpen {
        sub: String,
        filter: Filter,
        payload: Vec<u8>,
    },
    NegMsg {
        sub: String,
        payload: Vec<u8>,
    },
    NegClose {
        sub: String,
    },
    /// The NIP-42 answer to a challenge (`crate::auth::event`).
    Auth {
        event: Event,
    },
    /// A signed event to store: its JSON as the caller has it (`crate::publish`).
    Event {
        json: String,
    },
}

impl ClientMsg {
    /// The JSON text of the message.
    pub fn encode(&self) -> String {
        match self {
            ClientMsg::Req { sub, filter } => {
                format!(r#"["REQ","{sub}",{{{}}}]"#, filter.members())
            }
            ClientMsg::ReqPage { sub, filter } => {
                let mut f = format!(r#"{{"since":{},"until":{}"#, filter.since, filter.until);
                if let Some(kinds) = &filter.kinds {
                    let kinds: Vec<String> = kinds.iter().map(|k| k.0.to_string()).collect();
                    let _ = write!(f, r#","kinds":[{}]"#, kinds.join(","));
                }
                let _ = write!(f, r#","limit":{}}}"#, filter.limit);
                format!(r#"["REQ","{sub}",{f}]"#)
            }
            ClientMsg::ReqIds { sub, ids } => {
                let limit = ids.len();
                let ids: Vec<String> = ids
                    .iter()
                    .map(|id| format!(r#""{}""#, hex::encode(id.0)))
                    .collect();
                format!(
                    r#"["REQ","{sub}",{{"ids":[{}],"limit":{limit}}}]"#,
                    ids.join(",")
                )
            }
            ClientMsg::ReqAddress {
                sub,
                kind,
                author,
                d,
            } => format!(
                r##"["REQ","{sub}",{{"kinds":[{}],"authors":["{}"],"#d":["{d}"]}}]"##,
                kind.0,
                hex::encode(author.0)
            ),
            ClientMsg::Close { sub } => format!(r#"["CLOSE","{sub}"]"#),
            ClientMsg::Count { sub, filter } => {
                format!(r#"["COUNT","{sub}",{{{}}}]"#, filter.members())
            }
            ClientMsg::NegOpen {
                sub,
                filter,
                payload,
            } => format!(
                r#"["NEG-OPEN","{sub}",{{{}}},"{}"]"#,
                filter.members(),
                hex::encode(payload)
            ),
            ClientMsg::NegMsg { sub, payload } => {
                format!(r#"["NEG-MSG","{sub}","{}"]"#, hex::encode(payload))
            }
            ClientMsg::NegClose { sub } => format!(r#"["NEG-CLOSE","{sub}"]"#),
            // `to_json` writes JSON, which is UTF-8.
            ClientMsg::Auth { event } => {
                format!(r#"["AUTH",{}]"#, String::from_utf8_lossy(&event.to_json()))
            }
            ClientMsg::Event { json } => format!(r#"["EVENT",{json}]"#),
        }
    }
}

/// A cursor over one frame: strict JSON for the strings and integers of a frame; a value it only delimits.
struct Reader<'a> {
    raw: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn skip_space(&mut self) {
        while matches!(self.raw.get(self.at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn next_is(&mut self, c: u8) -> bool {
        self.skip_space();
        self.raw.get(self.at) == Some(&c)
    }

    fn next_is_end(&mut self) -> bool {
        self.skip_space();
        self.at == self.raw.len()
    }

    fn token(&mut self, c: u8) -> Result<(), Malformed> {
        if self.next_is(c) {
            self.at += 1;
            Ok(())
        } else {
            Err(Malformed)
        }
    }

    fn byte(&mut self) -> Result<u8, Malformed> {
        let c = *self.raw.get(self.at).ok_or(Malformed)?;
        self.at += 1;
        Ok(c)
    }

    fn string(&mut self) -> Result<String, Malformed> {
        self.token(b'"')?;
        let mut out = Vec::new();
        loop {
            // The bytes up to the next quote, escape or control byte go over in one copy: a `NEG-MSG` payload is
            // up to 1 MB of such bytes (in a test build, 150 MB took 1.8 s byte by byte and 0.3 s so).
            let rest = self.raw.get(self.at..).ok_or(Malformed)?;
            let plain = rest
                .iter()
                .position(|c| matches!(c, b'"' | b'\\' | 0..0x20))
                .ok_or(Malformed)?;
            out.extend_from_slice(&rest[..plain]);
            self.at += plain;
            match self.byte()? {
                b'"' => break,
                b'\\' => {
                    let c = match self.byte()? {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => self.code_point()?,
                        _ => return Err(Malformed),
                    };
                    out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                }
                // A control byte.
                _ => return Err(Malformed),
            }
        }
        String::from_utf8(out).map_err(|_| Malformed)
    }

    /// The character of a `\u` escape whose `\u` is read; a surrogate only as a high and low pair.
    fn code_point(&mut self) -> Result<char, Malformed> {
        let first = self.hex4()?;
        let code = match first {
            0xD800..=0xDBFF => {
                if self.byte()? != b'\\' || self.byte()? != b'u' {
                    return Err(Malformed);
                }
                let low = self.hex4()?;
                if !(0xDC00..=0xDFFF).contains(&low) {
                    return Err(Malformed);
                }
                0x10000 + ((first - 0xD800) << 10) + (low - 0xDC00)
            }
            _ => first,
        };
        char::from_u32(code).ok_or(Malformed)
    }

    fn hex4(&mut self) -> Result<u32, Malformed> {
        let mut n = 0;
        for _ in 0..4 {
            n = (n << 4) | u32::from(nibble(self.byte()?).ok_or(Malformed)?);
        }
        Ok(n)
    }

    /// A JSON integer ≥ 0 that fits a u64: no sign, fraction or exponent, no leading zero.
    fn uint(&mut self) -> Result<u64, Malformed> {
        self.skip_space();
        let start = self.at;
        let mut n: u64 = 0;
        while let Some(c) = self.raw.get(self.at).filter(|c| c.is_ascii_digit()) {
            n = n
                .checked_mul(10)
                .and_then(|n| n.checked_add(u64::from(c - b'0')))
                .ok_or(Malformed)?;
            self.at += 1;
        }
        let digits = self.at - start;
        if digits == 0 || (digits > 1 && self.raw[start] == b'0') {
            return Err(Malformed);
        }
        Ok(n)
    }

    /// The object of a `COUNT` answer of `sub` (NIP-45), through its `}`: its `count` once.
    fn count(&mut self, sub: String) -> Result<RelayMsg<'a>, Malformed> {
        self.token(b'{')?;
        let mut count = None;
        let mut approximate = false;
        if !self.next_is(b'}') {
            loop {
                let key = self.string()?;
                self.token(b':')?;
                if key == "count" && count.is_none() {
                    count = Some(self.uint()?);
                } else if key == "count" {
                    return Err(Malformed);
                } else if key == "approximate" {
                    approximate |= self.value()? != b"false";
                } else {
                    self.value()?;
                }
                if !self.next_is(b',') {
                    break;
                }
                self.token(b',')?;
            }
        }
        self.token(b'}')?;
        Ok(RelayMsg::Count {
            sub,
            count: count.ok_or(Malformed)?,
            approximate,
        })
    }

    /// The bytes of the next value, not read: a string to its closing quote, an object or array to the bracket that
    /// closes it (with no recursion, so no depth reaches the stack), anything else to the next `,`, `]`, `}` or
    /// space. Whether the value is valid JSON is the reader's question: `admit` for an event.
    fn value(&mut self) -> Result<&'a [u8], Malformed> {
        self.skip_space();
        let start = self.at;
        match self.raw.get(self.at) {
            None => return Err(Malformed),
            Some(b'"') => {
                self.at += 1;
                self.skip_string()?;
            }
            Some(b'{' | b'[') => {
                let mut depth: usize = 0;
                loop {
                    match self.byte()? {
                        b'"' => self.skip_string()?,
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some(_) => {
                while !matches!(
                    self.raw.get(self.at),
                    None | Some(b',' | b']' | b'}' | b' ' | b'\t' | b'\n' | b'\r')
                ) {
                    self.at += 1;
                }
                if self.at == start {
                    return Err(Malformed);
                }
            }
        }
        Ok(&self.raw[start..self.at])
    }

    /// The rest of a string whose opening quote is read, through its closing quote.
    fn skip_string(&mut self) -> Result<(), Malformed> {
        loop {
            match self.byte()? {
                b'"' => return Ok(()),
                b'\\' => {
                    self.byte()?;
                }
                _ => {}
            }
        }
    }
}

fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}
