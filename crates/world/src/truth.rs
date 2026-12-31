//! The oracle: what the product has to answer, computed from the script with plain loops. This file names no crate of ours,
//! no SQL and no number that the product gave. What the product chooses for itself, the oracle knows only within bounds.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::script::{Away, DAY_MS, Moment, Script};

/// A question whose answer the script knows.
#[derive(Clone, Debug)]
pub enum Known {
    /// `event <id> --relays`: who has the event, and when the product first had it from there.
    RelaysOf(String),
    /// `query` for the events of the author with this key: each with the mark of a request to delete it.
    PostsOf(String),
    /// `relay show <relay> --sessions`: the times in which the product listened to the relay of this place in the script.
    Heard(usize),
    /// `stats events`: how many events were written on each day that is over.
    EventsByDay,
}

pub(crate) struct Truth {
    script: Script,
    /// When the record was written last, at the latest.
    now: Moment,
}

/// The answer has a number from `from` to `to`.
fn within(from: Moment, to: Moment) -> Value {
    json!({ "within": [from.0, to.0] })
}

/// Of the items of the answer, those with `value` in `field` are `items`, in this order.
fn only(field: &str, value: &str, items: &[Value]) -> Value {
    json!({ "only": { "field": field, "value": value, "are": items } })
}

impl Truth {
    pub(crate) fn new(script: Script, now: Moment) -> Truth {
        Truth { script, now }
    }

    fn away(&self, relay: usize) -> Vec<Away> {
        let mut times: Vec<Away> = self
            .script
            .away
            .iter()
            .filter(|a| a.relay == relay)
            .copied()
            .collect();
        times.sort_by_key(|a| a.from);
        times
    }

    pub(crate) fn of(&self, question: &Known) -> Value {
        match question {
            Known::RelaysOf(id) => self.relays_of(id),
            Known::PostsOf(author) => self.posts_of(author),
            Known::Heard(relay) => self.heard(*relay),
            Known::EventsByDay => self.events_by_day(),
        }
    }

    /// A relay hands an event on in the moment in which it gets it, and one that was away gives it once it is back.
    fn relays_of(&self, id: &str) -> Value {
        let mut items = Vec::new();
        for got in self.script.got.iter().filter(|got| got.post.id == id) {
            let first_seen = match self.script.away_at(got.relay, got.at) {
                None => json!(got.at.0),
                Some(away) => within(away.to, self.now),
            };
            let relay = &self.script.relays[got.relay];
            items
                .push(json!({ "relay": relay, "presence": "served", "first_seen_ms": first_seen }));
        }
        items.sort_by_key(|item| item["relay"].to_string());
        let presence = json!({ "served": items.len(), "relays": self.script.relays.len() });
        json!({ "presence": presence, "items": only("presence", "served", &items) })
    }

    /// The newest time first, with how many events the product heard in it. It listens from its start, or from the return of
    /// the relay, until the relay goes.
    fn heard(&self, relay: usize) -> Value {
        let away = self.away(relay);
        let first = self
            .script
            .got
            .iter()
            .map(|got| got.at)
            .min()
            .unwrap_or(self.now);
        let mut starts = vec![(self.script.start, within(self.script.start, first))];
        starts.extend(away.iter().map(|a| (a.to, json!(a.to.0))));
        let mut items = Vec::new();
        for (n, (from, started)) in starts.iter().enumerate() {
            let end = away.get(n).map(|a| a.from);
            let heard = |at: Moment| *from <= at && end.is_none_or(|end| at < end);
            let found = self
                .script
                .got
                .iter()
                .filter(|got| got.relay == relay && heard(got.at))
                .count();
            let (ended, status) = match end {
                Some(end) => (json!(end.0), "interrupted"),
                None => (Value::Null, "open"),
            };
            items.push(json!({
                "started_ms": started, "ended_ms": ended, "found": found, "status": status,
            }));
        }
        items.reverse();
        json!({ "items": only("method", "live", &items) })
    }

    /// The newest first.
    fn posts_of(&self, author: &str) -> Value {
        let posts = self.script.posts();
        let mut items = Vec::new();
        for post in posts.iter().rev().filter(|post| post.by == author) {
            let is_deleted = posts
                .iter()
                .any(|by| by.by == post.by && by.deletes.as_ref() == Some(&post.id));
            items.push(json!({
                "event": { "id": post.id }, "marks": { "deletion_requested": is_deleted },
            }));
        }
        json!({ "items": items })
    }

    /// By day, then by kind.
    /// The answer to a question that names no days: the last 30 that are over.
    fn events_by_day(&self) -> Value {
        let ago = |days: i64| Moment(self.now.0 - days * DAY_MS).date();
        let (first, over) = (ago(30), ago(1));
        let mut events: BTreeMap<(String, u16), u64> = BTreeMap::new();
        for post in self.script.posts() {
            let day = post.created_at.date();
            if (&first..=&over).contains(&&day) {
                *events.entry((day, post.kind)).or_default() += 1;
            }
        }
        let item = |((day, kind), events)| json!({ "start": day, "kind": kind, "events": events });
        let items: Vec<Value> = events.into_iter().map(item).collect();
        json!({ "complete_to": over, "items": items })
    }
}

/// Where `doc` does not say what `truth` says. A field that only `doc` has is not judged.
pub(crate) fn wrong(truth: &Value, doc: &Value) -> Vec<String> {
    let mut found = Vec::new();
    look("", truth, doc, &mut found);
    found
}

fn look(at: &str, truth: &Value, doc: &Value, found: &mut Vec<String>) {
    if let Some(bounds) = truth.get("within").and_then(Value::as_array) {
        let says = doc.as_i64();
        if !says.is_some_and(|says| {
            Some(says) >= bounds[0].as_i64() && Some(says) <= bounds[1].as_i64()
        }) {
            found.push(format!(
                "{at} is {doc}, not from {} to {}",
                bounds[0], bounds[1]
            ));
        }
        return;
    }
    if let Some(only) = truth.get("only") {
        let is_one =
            |item: &&Value| item[only["field"].as_str().unwrap_or_default()] == only["value"];
        let items: Vec<Value> = doc
            .as_array()
            .into_iter()
            .flatten()
            .filter(is_one)
            .cloned()
            .collect();
        return look(
            &format!("{at} ({})", only["value"]),
            &only["are"],
            &Value::from(items),
            found,
        );
    }
    match (truth, doc) {
        (Value::Object(fields), Value::Object(_)) => {
            for (name, truth) in fields {
                look(&format!("{at}/{name}"), truth, &doc[name], found);
            }
        }
        (Value::Array(truths), Value::Array(docs)) => {
            if truths.len() != docs.len() {
                found.push(format!(
                    "{at} has {} items, not {}",
                    docs.len(),
                    truths.len()
                ));
            }
            for (n, (truth, doc)) in truths.iter().zip(docs).enumerate() {
                look(&format!("{at}/{n}"), truth, doc, found);
            }
        }
        _ if truth == doc => {}
        _ => found.push(format!("{at} is {doc}, not {truth}")),
    }
}
