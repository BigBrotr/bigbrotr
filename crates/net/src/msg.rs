//! The NIP-01 message codec of a relay socket (docs/spec/collect.md#live): the relay messages that the actor reads
//! and the client messages that it sends. Strict JSON for the frame; the event object is only delimited here, and
//! `core::verify::admit` reads it strictly. Every allocation holds bytes of the input, so the WebSocket message
//! limit bounds it (docs/spec/code.md#fuzz, `relay_msg`).

use std::fmt::Write as _;
use std::sync::Arc;

use bigbrotr_core::{EventId, Kind};

/// A frame that is not a JSON array of a message type and its elements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

/// A message from a relay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayMsg<'a> {
    /// `["EVENT", sub, event]`: `event` is the bytes of the third element as received, for `admit`.
    Event { sub: String, event: &'a [u8] },
    /// `["EOSE", sub]`.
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
    /// A frame of another type (`OK`, `AUTH`, `COUNT`, `NEG-*`, an unknown one): the actor counts it and drops
    /// it. Its elements are not read.
    Other,
}

impl<'a> RelayMsg<'a> {
    pub fn parse(raw: &'a [u8]) -> Result<Self, Malformed> {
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
                RelayMsg::Eose { sub: r.string()? }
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
            _ => return Ok(RelayMsg::Other),
        };
        r.token(b']')?;
        if r.next_is_end() {
            Ok(msg)
        } else {
            Err(Malformed)
        }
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

/// One NIP-01 filter of the live subscription and its recovery, and the asked window of a history session: no tag.
/// `kinds`: the kinds asked, `None` for every kind (docs/spec/collect.md#live, "The filter"). `since` and `until` are
/// both included.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub kinds: Option<Arc<[Kind]>>,
    pub since: Option<u64>,
    pub until: Option<u64>,
    pub limit: Option<u32>,
}

impl Filter {
    /// The members of the JSON object, with no braces: `REQ` sends them, and a session row writes them with its
    /// notes (docs/spec/collect.md#sessions).
    pub fn members(&self) -> String {
        let mut f = String::new();
        if let Some(kinds) = &self.kinds {
            f.push_str(r#""kinds":"#);
            write_kinds(&mut f, kinds.iter().map(|k| k.0));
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

/// `kinds` as a JSON array of numbers, at the end of `out`.
pub(crate) fn write_kinds(out: &mut String, kinds: impl Iterator<Item = u16>) {
    out.push('[');
    for (i, k) in kinds.enumerate() {
        let sep = if i == 0 { "" } else { "," };
        // Writing to a String does not fail.
        let _ = write!(out, "{sep}{k}");
    }
    out.push(']');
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
    /// A `REQ` by ids: the body fetch (docs/spec/collect.md#nip77) and the spot check
    /// (docs/spec/collect.md#spot-checks).
    ReqIds {
        sub: String,
        ids: Vec<EventId>,
    },
    Close {
        sub: String,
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
                let ids: Vec<String> = ids
                    .iter()
                    .map(|id| format!(r#""{}""#, hex::encode(id.0)))
                    .collect();
                format!(r#"["REQ","{sub}",{{"ids":[{}]}}]"#, ids.join(","))
            }
            ClientMsg::Close { sub } => format!(r#"["CLOSE","{sub}"]"#),
        }
    }
}

/// A cursor over one frame: strict JSON for the strings and integers of a frame; a value it only delimits.
pub(crate) struct Reader<'a> {
    pub(crate) raw: &'a [u8],
    pub(crate) at: usize,
}

impl<'a> Reader<'a> {
    fn skip_space(&mut self) {
        while matches!(self.raw.get(self.at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    pub(crate) fn next_is(&mut self, c: u8) -> bool {
        self.skip_space();
        self.raw.get(self.at) == Some(&c)
    }

    pub(crate) fn next_is_end(&mut self) -> bool {
        self.skip_space();
        self.at == self.raw.len()
    }

    pub(crate) fn token(&mut self, c: u8) -> Result<(), Malformed> {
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

    pub(crate) fn string(&mut self) -> Result<String, Malformed> {
        self.token(b'"')?;
        let mut out = Vec::new();
        loop {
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
                c if c < 0x20 => return Err(Malformed),
                c => out.push(c),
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
    pub(crate) fn uint(&mut self) -> Result<u64, Malformed> {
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

    /// The bytes of the next value, not read: a string to its closing quote, an object or array to the bracket that
    /// closes it (with no recursion, so no depth reaches the stack), anything else to the next `,`, `]`, `}` or
    /// space. Whether the value is valid JSON is the reader's question: `admit` for an event.
    pub(crate) fn value(&mut self) -> Result<&'a [u8], Malformed> {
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

pub(crate) fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}
