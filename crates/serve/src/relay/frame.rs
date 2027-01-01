//! The messages of a Nostr client and the answers to them (docs/spec/api.md#archive-relay). Every byte of a client is a
//! stranger's: what goes back of it is its subscription id and the id of its event, each only in its own form.

use bigbrotr_core::doc::{ProblemField, ProblemType};

use bigbrotr_core::Event;
use bigbrotr_core::filter::Filter;
use bigbrotr_query::{ReadError, ServedCount, invalid};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::http::Problem;

/// The largest message of a client (docs/spec/security.md#input-limits).
pub(super) const MAX_MESSAGE: usize = 128 * 1024;
/// The characters of a subscription id (NIP-01).
pub(super) const MAX_SUB: usize = 64;
/// The filters of one message: each is a read of its own (start value).
const MAX_FILTERS: usize = 10;
/// The characters of the reason of a refusal. The reasons of a filter repeat its field names.
const MAX_REASON: usize = 500;

/// What a relay that takes no events says to one.
const READ_ONLY: &str = "blocked: read-only archive";

/// A message that asks for something.
#[derive(Debug, PartialEq)]
pub(super) enum Frame {
    Req {
        sub: String,
        filters: Vec<Filter>,
    },
    Count {
        sub: String,
        filters: Vec<Filter>,
    },
    Close {
        sub: String,
    },
    /// An answer to the challenge of this relay (NIP-42).
    Auth(Box<Event>),
    NegOpen {
        sub: String,
        filter: Box<Filter>,
        text: Vec<u8>,
    },
    NegMsg {
        sub: String,
        text: Vec<u8>,
    },
    NegClose {
        sub: String,
    },
}

/// A message that asks for nothing that is served.
#[derive(Debug, PartialEq)]
pub(super) struct Refused {
    pub(super) answer: String,
    pub(super) ends: Ends,
}

/// What the client counts as closed after the answer.
#[derive(Debug, PartialEq)]
pub(super) enum Ends {
    Nothing,
    /// The subscription of this id.
    Sub(String),
    /// The session of NIP-77 of this id.
    Sync(String),
}

impl From<String> for Refused {
    fn from(answer: String) -> Refused {
        Refused {
            answer,
            ends: Ends::Nothing,
        }
    }
}

/// The message `text`, or the answer to one that asks for nothing that is served.
pub(super) fn parse(text: &str) -> Result<Frame, Refused> {
    let parts: Vec<&RawValue> = serde_json::from_str(text)
        .map_err(|_| notice("invalid: a message is a JSON array of at most 128 KiB"))?;
    let mut parts = parts.into_iter();
    let verb = parts.next().and_then(words).unwrap_or_default();
    let mut sub = || {
        let of = parts.next().and_then(words);
        let is_one = |sub: &String| (1..=MAX_SUB).contains(&sub.chars().count());
        let refused = "invalid: a subscription id is a text of 1 to 64 characters";
        of.filter(is_one).ok_or_else(|| notice(refused))
    };
    match verb.as_str() {
        "REQ" => {
            let sub = sub()?;
            let filters = filters(&sub, parts).map_err(|answer| Refused {
                answer,
                ends: Ends::Sub(sub.clone()),
            })?;
            Ok(Frame::Req { sub, filters })
        }
        "COUNT" => {
            let sub = sub()?;
            let filters = filters(&sub, parts)?;
            Ok(Frame::Count { sub, filters })
        }
        "CLOSE" => Ok(Frame::Close { sub: sub()? }),
        "EVENT" => {
            let id = parts.next().and_then(event_id);
            let answer = id.map_or_else(
                || notice("invalid: an EVENT holds an event with an id of 64 hex characters"),
                |id| ok(&id, false, READ_ONLY),
            );
            Err(answer.into())
        }
        "AUTH" => {
            let refused = "invalid: an AUTH holds a signed event";
            let raw = parts.next().ok_or_else(|| notice(refused))?;
            match bigbrotr_core::parse(raw.get().as_bytes()) {
                Ok(parsed) => Ok(Frame::Auth(Box::new(parsed.event))),
                Err(_) => {
                    let answer =
                        event_id(raw).map_or_else(|| notice(refused), |id| ok(&id, false, refused));
                    Err(answer.into())
                }
            }
        }
        "NEG-OPEN" => {
            let sub = sub()?;
            let (filter, text) = (parts.next(), parts.next());
            let filter = filter.ok_or_else(|| of_session(&sub, "invalid: no filter"))?;
            let filter = self::filter(filter);
            let filter = filter.map_err(|e| of_session(&sub, &reason(&e.into()).text))?;
            Ok(Frame::NegOpen {
                text: payload(&sub, text)?,
                filter: Box::new(filter),
                sub,
            })
        }
        "NEG-MSG" => {
            let sub = sub()?;
            let text = payload(&sub, parts.next())?;
            Ok(Frame::NegMsg { sub, text })
        }
        "NEG-CLOSE" => Ok(Frame::NegClose { sub: sub()? }),
        _ => Err(notice("invalid: this relay does not know the message").into()),
    }
}

fn words(raw: &RawValue) -> Option<String> {
    serde_json::from_str(raw.get()).ok()
}

/// The message inside a message of NIP-77, or the `NEG-ERR` of its session `sub`.
fn payload(sub: &str, raw: Option<&RawValue>) -> Result<Vec<u8>, Refused> {
    let bytes = raw.and_then(words).and_then(|text| hex::decode(text).ok());
    bytes.ok_or_else(|| of_session(sub, "invalid: the message is not hex of whole bytes"))
}

/// The `NEG-ERR` of the session `sub`, which ends it (NIP-77).
fn of_session(sub: &str, why: &str) -> Refused {
    Refused {
        answer: neg_err(sub, why, None),
        ends: Ends::Sync(sub.to_owned()),
    }
}

/// The id of an event, whatever else it holds.
fn event_id(raw: &RawValue) -> Option<String> {
    #[derive(Deserialize)]
    struct Event {
        id: String,
    }
    let Event { id } = serde_json::from_str(raw.get()).ok()?;
    let is_hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    (id.len() == 64 && id.bytes().all(is_hex)).then_some(id)
}

fn filter(raw: &RawValue) -> Result<Filter, ReadError> {
    let Ok(object) = serde_json::from_str(raw.get()) else {
        let reason = "a filter is a JSON object".to_owned();
        return Err(invalid(vec![ProblemField::new("", reason)]));
    };
    Filter::nostr(&object).map_err(invalid)
}

/// The filters after the subscription id `sub`, or the `CLOSED` of it.
fn filters<'r>(
    sub: &str,
    parts: impl ExactSizeIterator<Item = &'r RawValue>,
) -> Result<Vec<Filter>, String> {
    let refused = |why: &str| closed(sub, why, None);
    match parts.len() {
        0 => return Err(refused("invalid: the message has no filter")),
        n if n > MAX_FILTERS => {
            let why = format!("blocked: {n} filters, limit {MAX_FILTERS}");
            return Err(refused(&why));
        }
        _ => {}
    }
    let filters: Result<Vec<Filter>, _> = parts.map(filter).collect();
    filters.map_err(|e| reason(&e.into()).closed(sub))
}

/// Why a read is refused, as a `CLOSED` says it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Reason {
    /// With its prefix (NIP-01).
    pub(super) text: String,
    /// How long a client waits before it asks again.
    pub(super) wait_ms: Option<u64>,
}

impl Reason {
    pub(super) fn new(text: &str) -> Reason {
        Reason {
            text: text.to_owned(),
            wait_ms: None,
        }
    }

    pub(super) fn closed(&self, sub: &str) -> String {
        closed(sub, &self.text, self.wait_ms)
    }
}

/// The reason of `problem`: the words of HTTP, under a prefix of NIP-01.
pub(super) fn reason(problem: &Problem) -> Reason {
    let doc = problem.doc("");
    let is = |kind| doc.is(kind);
    let prefix = if is(ProblemType::InvalidFilter) {
        "invalid"
    } else if is(ProblemType::TokenRequired) {
        "auth-required"
    } else if is(ProblemType::RateLimited) || is(ProblemType::Busy) {
        "rate-limited"
    } else if is(ProblemType::SearchUnavailable) {
        "unsupported"
    } else if doc.status < 500 {
        "blocked"
    } else {
        "error"
    };
    if prefix == "auth-required" {
        return Reason::new(
            "auth-required: this relay needs a token, or an AUTH by a key that its operator has listed",
        );
    }
    let is_wait = prefix == "rate-limited";
    // the estimate of the core counts rows of events that this reader does not get
    let detail = match is(ProblemType::QueryTooBroad) {
        true => "the filter reads more than one request may",
        false => &doc.detail,
    };
    let mut text = format!("{prefix}: {detail}");
    let ways: Vec<String> = doc
        .fix
        .into_iter()
        .filter(|way| is_for_a_relay(way))
        .collect();
    if !is_wait && !ways.is_empty() {
        text.push_str("; ");
        text.push_str(&ways.join(", "));
    }
    Reason {
        text: text.chars().take(MAX_REASON).collect(),
        wait_ms: doc
            .retry_after_s
            .filter(|_| is_wait)
            .map(|s| u64::from(s) * 1_000),
    }
}

/// Whether a client of the relay can take this way on: the others are of HTTP.
fn is_for_a_relay(way: &str) -> bool {
    ![
        "log in",
        "send Authorization",
        "wait for Retry-After",
        "use SQL",
    ]
    .iter()
    .any(|of_http| way.starts_with(of_http))
}

fn text(message: &impl Serialize) -> String {
    // A list of texts and numbers is always one.
    serde_json::to_string(message).unwrap_or_default()
}

pub(super) fn notice(why: &str) -> String {
    text(&("NOTICE", why))
}

pub(super) fn ok(id: &str, is_taken: bool, why: &str) -> String {
    text(&("OK", id, is_taken, why))
}

/// `wait_ms`: the 4th element, a decimal text (NIP-01).
pub(super) fn closed(sub: &str, why: &str, wait_ms: Option<u64>) -> String {
    match wait_ms {
        Some(ms) => text(&("CLOSED", sub, why, ms.to_string())),
        None => text(&("CLOSED", sub, why)),
    }
}

/// `event`: the JSON object of an event.
pub(super) fn sent(sub: &str, event: &str) -> String {
    format!(r#"["EVENT",{},{event}]"#, text(&sub))
}

/// `approximate` (NIP-45) stands only beside a number that is not exact, as one that can be too low.
pub(super) fn count(sub: &str, n: ServedCount) -> String {
    #[derive(Serialize)]
    struct Count {
        count: u64,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        approximate: bool,
    }
    let count = Count {
        count: n.count,
        approximate: n.is_about,
    };
    text(&("COUNT", sub, count))
}

/// `cap`: the 4th element (NIP-77).
pub(super) fn neg_err(sub: &str, why: &str, cap: Option<usize>) -> String {
    match cap {
        Some(cap) => text(&("NEG-ERR", sub, why, cap)),
        None => text(&("NEG-ERR", sub, why)),
    }
}

pub(super) fn neg_msg(sub: &str, message: &[u8]) -> String {
    text(&("NEG-MSG", sub, hex::encode(message)))
}

pub(super) fn auth(challenge: &str) -> String {
    text(&("AUTH", challenge))
}

/// What NIP-67 says at the end of the stored events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hint {
    /// Each one was sent.
    Finish,
    /// A limit ended the answer.
    More,
    /// The client asked for none.
    None,
}

pub(super) fn eose(sub: &str, hint: Hint) -> String {
    match hint {
        Hint::Finish => text(&("EOSE", sub, ["finish"])),
        Hint::More => text(&("EOSE", sub, ["more"])),
        Hint::None => text(&("EOSE", sub)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "5e0b5e0b5e0b5e0b5e0b5e0b5e0b5e0b5e0b5e0b5e0b5e0b5e0b5e0b5e0b5e0b";

    // Property: what is no message that this relay answers gets the one answer that the specification names for it, and
    // no other bytes of the client than a subscription id or an event id. Source of truth: docs/spec/api.md#archive-relay
    // ("What a wrong request gets", the message table) and NIP-01 (the messages, a subscription id of 1 to 64 characters).
    #[test]
    fn refused_messages() {
        let long = "é".repeat(65);
        let many = ["{}"; 11].join(",");
        for (message, answer) in [
            ("", r#"["NOTICE","invalid: "#),
            ("{}", r#"["NOTICE","invalid: "#),
            ("[]", r#"["NOTICE","invalid: "#),
            ("[1]", r#"["NOTICE","invalid: "#),
            (r#"["SECRET","x"]"#, r#"["NOTICE","invalid: "#),
            (r#"["REQ"]"#, r#"["NOTICE","invalid: "#),
            (r#"["REQ","",{}]"#, r#"["NOTICE","invalid: "#),
            (r#"["REQ",7,{}]"#, r#"["NOTICE","invalid: "#),
            (
                &format!(r#"["REQ","{long}",{{}}]"#),
                r#"["NOTICE","invalid: "#,
            ),
            (r#"["REQ","a"]"#, r#"["CLOSED","a","invalid: "#),
            (r#"["COUNT","a",[]]"#, r#"["CLOSED","a","invalid: "#),
            (r#"["REQ","a",{"kinds":[]}]"#, r#"["CLOSED","a","invalid: "#),
            (
                &format!(r#"["REQ","a",{many}]"#),
                r#"["CLOSED","a","blocked: 11 filters, limit 10"]"#,
            ),
            (r#"["AUTH"]"#, r#"["NOTICE","invalid: "#),
            (r#"["AUTH","challenge"]"#, r#"["NOTICE","invalid: "#),
            (
                &format!(r#"["AUTH",{{"id":"{ID}","kind":22242}}]"#),
                &format!(r#"["OK","{ID}",false,"invalid: "#),
            ),
            (r#"["NEG-OPEN","n"]"#, r#"["NEG-ERR","n","invalid: "#),
            (
                r#"["NEG-OPEN","n",{"kinds":[]},"61"]"#,
                r#"["NEG-ERR","n","invalid: "#,
            ),
            (r#"["NEG-OPEN","n",{},"6"]"#, r#"["NEG-ERR","n","invalid: "#),
            (r#"["NEG-MSG","n",61]"#, r#"["NEG-ERR","n","invalid: "#),
            (r#"["NEG-CLOSE"]"#, r#"["NOTICE","invalid: "#),
            (r#"["EVENT",{"id":"short"}]"#, r#"["NOTICE","invalid: "#),
            (
                &format!(r#"["EVENT",{{"id":"{}"}}]"#, ID.to_uppercase()),
                r#"["NOTICE","invalid: "#,
            ),
            (
                &format!(r#"["EVENT",{{"id":"{ID}","kind":1}}]"#),
                &format!(r#"["OK","{ID}",false,"blocked: read-only archive"]"#),
            ),
        ] {
            let got = parse(message).unwrap_err().answer;
            assert!(got.starts_with(answer), "{message} got {got}");
            assert!(!got.contains("SECRET"), "{got}");
        }
        // A field of a filter comes back, cut.
        let field = "k".repeat(100_000);
        let got = parse(&format!(r#"["REQ","a",{{"{field}":1}}]"#)).unwrap_err();
        assert!(got.answer.len() < 600, "{}", got.answer.len());
    }

    // Property: the longest subscription id and the most filters of a message pass, whatever its characters are.
    // Source of truth: NIP-01 and docs/spec/api.md#archive-relay.
    #[test]
    fn the_largest_messages() {
        let sub = "é\"\\".repeat(22).chars().take(64).collect::<String>();
        let many = [r#"{"limit":900}"#; 10].join(",");
        let quoted = serde_json::to_string(&sub).unwrap();
        let Ok(Frame::Req { sub: got, filters }) = parse(&format!(r#"["REQ",{quoted},{many}]"#))
        else {
            panic!("no REQ");
        };
        assert_eq!((got, filters.len()), (sub.clone(), 10));
        assert_eq!(filters[0].limit, Some(500));
        assert_eq!(
            eose(&sub, Hint::More),
            format!(r#"["EOSE",{quoted},["more"]]"#)
        );
    }
}
