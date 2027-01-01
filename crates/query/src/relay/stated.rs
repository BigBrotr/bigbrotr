//! What a relay states of itself (NIP-11), from the document as it sent it, and what changed between two of them. A field of
//! another type than the NIP gives it is not stated.

use bigbrotr_core::doc::{KindRange, RetentionEntry, software_name};
use bigbrotr_pages::relay::{Change, Stated};
use bigbrotr_pages::say;
use serde_json::{Map, Value};

use crate::reader::whole;

const REACTION: u16 = 7;
const DAY: u64 = 86_400;
/// The characters of a text that are shown, and of a description.
const TEXT: usize = 200;
const LONG: usize = 2_000;
/// Some relays compute them again at each request.
const VOLATILE: [&str; 2] = ["created_at_lower_limit", "created_at_upper_limit"];

/// A document as the history has it.
pub(crate) enum Kept {
    Whole(Map<String, Value>),
    /// It had so many bytes, and the history keeps no such long one.
    TooLong(u64),
}

impl Kept {
    /// Of the value of a fact; what was no document states nothing.
    pub(crate) fn of(value: &str) -> Option<Kept> {
        let value: Value = serde_json::from_str(value).ok()?;
        Some(match value.get("too_long").and_then(Value::as_u64) {
            Some(bytes) => Kept::TooLong(bytes),
            None => {
                let doc = value.get("doc").and_then(Value::as_object);
                Kept::Whole(doc.cloned().unwrap_or_default())
            }
        })
    }

    fn in_short(&self) -> String {
        match self {
            Kept::Whole(document) => say::many(whole(fields(document).len()), "field", "fields"),
            Kept::TooLong(bytes) => format!("{}, too long to keep", say::size(*bytes)),
        }
    }
}

fn words(value: Option<&Value>, most: usize) -> Option<String> {
    let text = value?.as_str()?.trim();
    (!text.is_empty()).then(|| text.chars().take(most).collect())
}

/// What `document` states.
pub(crate) fn stated(document: &Map<String, Value>) -> Stated {
    let text = |name: &str| words(document.get(name), TEXT);
    let limit = |name: &str| document.get("limitation")?.get(name);
    let is = |name: &str| limit(name)?.as_bool();
    let number = |name: &str| limit(name)?.as_u64();
    let nips = document.get("supported_nips").and_then(Value::as_array);
    let mut nips: Vec<u16> = nips
        .into_iter()
        .flatten()
        .filter_map(|nip| nip.as_u64()?.try_into().ok())
        .collect();
    nips.sort_unstable();
    nips.dedup();
    let software = text("software").map(|software| {
        let version = text("version").map_or(String::new(), |version| format!(" {version}"));
        format!("{}{version}", software_name(&software))
    });
    let is_key = |key: &String| key.len() == 64 && hex::decode(key).is_ok();
    Stated {
        name: text("name"),
        description: words(document.get("description"), LONG),
        pubkey: text("pubkey").map(|key| key.to_lowercase()).filter(is_key),
        contact: text("contact"),
        writes: writes([
            is("payment_required"),
            is("auth_required"),
            is("restricted_writes"),
        ])
        .map(str::to_owned),
        payment_required: is("payment_required"),
        fees: document.get("fees").and_then(fees),
        auth_required: is("auth_required"),
        max_message_length: number("max_message_length"),
        max_limit: number("max_limit"),
        max_subscriptions: number("max_subscriptions"),
        reactions_kept_days: document.get("retention").and_then(reactions_kept),
        nips,
        software,
        seen_at: 0,
    }
}

/// Who may write, of what it states on payment, on authentication and on other conditions.
fn writes([payment, auth, restricted]: [Option<bool>; 3]) -> Option<&'static str> {
    match (payment, auth, restricted) {
        (None, None, None) => None,
        (Some(true), ..) => Some("payment required"),
        (_, Some(true), _) => Some("auth required"),
        (.., Some(true)) => Some("restricted"),
        _ => Some("open"),
    }
}

/// `5,000 sats one time; 100 sats an event of kind 4`
fn fees(fees: &Value) -> Option<String> {
    let of = |name: &str| fees.get(name)?.as_array();
    let fee = |fee: &Value, what: &dyn Fn(&Value) -> String| {
        let amount = fee.get("amount")?.as_u64()?;
        let amount = match fee.get("unit")?.as_str()? {
            "msats" => format!("{} sats", say::count(amount / 1_000)),
            unit => {
                let unit: String = unit.chars().take(10).collect();
                format!("{} {unit}", say::count(amount))
            }
        };
        Some(format!("{amount} {}", what(fee)))
    };
    let once = |_: &Value| "one time".to_owned();
    let each = |fee: &Value| match fee.get("period").and_then(Value::as_u64) {
        Some(period) => format!("each {}", say::many(period / DAY, "day", "days")),
        None => "each period".to_owned(),
    };
    let event = |fee: &Value| {
        let kinds = fee.get("kinds").and_then(Value::as_array);
        let kinds: Vec<String> = kinds
            .into_iter()
            .flatten()
            .filter_map(|kind| Some(kind.as_u64()?.to_string()))
            .collect();
        match kinds.as_slice() {
            [] => "an event".to_owned(),
            kinds => format!("an event of kind {}", kinds.join(", ")),
        }
    };
    let admission = of("admission").into_iter().flatten();
    let subscription = of("subscription").into_iter().flatten();
    let publication = of("publication").into_iter().flatten();
    let all: Vec<String> = admission
        .filter_map(|one| fee(one, &once))
        .chain(subscription.filter_map(|one| fee(one, &each)))
        .chain(publication.filter_map(|one| fee(one, &event)))
        .take(6)
        .collect();
    (!all.is_empty()).then(|| all.join("; "))
}

/// The days that it keeps reactions, by the first entry that is about them or about every kind.
fn reactions_kept(retention: &Value) -> Option<u64> {
    let entries: Vec<RetentionEntry> = serde_json::from_value(retention.clone()).ok()?;
    let holds = |range: &KindRange| match range {
        KindRange::One(kind) => *kind == REACTION,
        KindRange::Range([first, last]) => (*first..=*last).contains(&REACTION),
    };
    let of_all = |entry: &&RetentionEntry| entry.kinds.is_none();
    let of_it = |entry: &&RetentionEntry| entry.kinds.iter().flatten().any(holds);
    let entry = entries.iter().find(of_it);
    let entry = entry.or_else(|| entries.iter().find(of_all))?;
    entry.time.flatten().map(|seconds| seconds / DAY)
}

/// What changed from each document to the next one; the newest first, as `documents`, each with its first second.
pub(crate) fn changes(documents: &[(u64, Kept)]) -> Vec<Change> {
    let mut all = Vec::new();
    for pair in documents.windows(2) {
        let [(at, after), (_, before)] = pair else {
            continue;
        };
        let (Kept::Whole(after), Kept::Whole(before)) = (after, before) else {
            all.push(Change {
                at: *at,
                field: "document".to_owned(),
                before: before.in_short(),
                after: after.in_short(),
            });
            continue;
        };
        let (after, before) = (fields(after), fields(before));
        let mut names: Vec<&String> = after.keys().chain(before.keys()).collect();
        names.sort_unstable();
        names.dedup();
        all.extend(names.into_iter().filter_map(|name| {
            let (before, after) = (before.get(name), after.get(name));
            (before != after).then(|| Change {
                at: *at,
                field: name.chars().take(TEXT).collect(),
                before: written(before),
                after: written(after),
            })
        }));
    }
    all
}

/// The fields of a document, those of its limits beside the others.
fn fields(document: &Map<String, Value>) -> Map<String, Value> {
    let mut all = document.clone();
    if let Some(Value::Object(limits)) = all.remove("limitation") {
        let fixed = limits
            .into_iter()
            .filter(|(name, _)| !VOLATILE.contains(&name.as_str()));
        all.extend(fixed);
    }
    all.retain(|_, value| !value.is_null());
    all
}

fn written(value: Option<&Value>) -> String {
    let text = match value {
        None => return "not stated".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(value) => value.to_string(),
    };
    text.chars().take(TEXT).collect()
}
