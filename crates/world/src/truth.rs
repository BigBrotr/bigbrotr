//! The oracle: what the product has to answer, computed from the script with plain loops. This file names no crate of ours,
//! no SQL and no number that the product gave. What the product chooses for itself, the oracle knows only within bounds.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::script::{Away, DAY_MS, Moment, Note, Script};

/// A question whose answer the script knows.
#[derive(Clone, Debug)]
pub enum Known {
    /// `event <id> --relays`: who has the event of this id, and when the product first had it from there.
    RelaysOf(String),
    /// `relay show <relay> --sessions`: the times in which the product listened to the relay of this place in the script.
    Heard(usize),
    /// `stats events`: how many events were written on each day that is over.
    EventsByDay,
    /// `stats arrival-spread`: how long an event took from the first relay to the last.
    Spread,
}

/// Which record is asked: the one that the roles wrote, or one that has it from there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Record {
    Collected,
    Restored,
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

    pub(crate) fn of(&self, question: &Known, record: Record) -> Value {
        match question {
            Known::RelaysOf(id) => self.relays_of(id),
            Known::Heard(relay) => self.heard(*relay, record),
            Known::EventsByDay => self.events_by_day(),
            Known::Spread => self.spread(),
        }
    }

    /// A relay hands an event on in the moment in which it gets it, and one that was away gives it once it is back.
    fn relays_of(&self, id: &str) -> Value {
        let mut items = Vec::new();
        for got in self.script.got.iter().filter(|got| got.note.id == id) {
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
    /// the relay, until the relay goes. A backup holds the time that ran then as one that was cut.
    fn heard(&self, relay: usize, record: Record) -> Value {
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
            let (ended, status) = match (end, record) {
                (Some(end), _) => (json!(end.0), "interrupted"),
                (None, Record::Collected) => (Value::Null, "open"),
                (None, Record::Restored) => (within(*from, self.now), "interrupted"),
            };
            items.push(json!({
                "started_ms": started, "ended_ms": ended, "found": found, "status": status,
            }));
        }
        items.reverse();
        json!({ "items": only("method", "live", &items) })
    }

    /// An event counts from the 8th day after the one on which it came first: 7 days are over then for a relay that is late.
    fn spread(&self) -> Value {
        let day = |at: i64| at.div_euclid(DAY_MS);
        let mut arrivals: BTreeMap<(Moment, &str), BTreeMap<usize, i64>> = BTreeMap::new();
        for got in &self.script.got {
            if self.script.away_at(got.relay, got.at).is_none() {
                let of = arrivals
                    .entry((got.note.created_at, &got.note.id))
                    .or_default();
                let at = of
                    .entry(self.script.counts_as(got.relay))
                    .or_insert(got.at.0);
                *at = got.at.0.min(*at);
            }
        }
        let mut items: BTreeMap<(String, i64), Vec<i64>> = BTreeMap::new();
        for ((created_at, _), of) in &arrivals {
            let first = of.values().copied().min().unwrap_or_default();
            let within: Vec<i64> = of
                .values()
                .map(|at| at - first)
                .filter(|ms| *ms <= 7 * DAY_MS)
                .collect();
            let relays = i64::try_from(within.len()).unwrap_or(i64::MAX);
            if relays >= 2 && day(first) + 8 < day(self.now.0) {
                let steps = [50, 20, 10, 5, 3, 2];
                let from = steps
                    .into_iter()
                    .find(|step| *step <= relays)
                    .unwrap_or_default();
                let of = items
                    .entry((created_at.date()[..7].to_owned(), from))
                    .or_default();
                of.push(within.into_iter().max().unwrap_or_default());
            }
        }
        // The steps of the time: under 1 ms, and then each twice the one before.
        let step = |ms: i64| {
            let mut to = 1;
            while to <= ms {
                to *= 2;
            }
            to
        };
        // The newest month first, and in it the most events.
        let mut items: Vec<((String, i64), Vec<i64>)> = items.into_iter().collect();
        items.sort_by(|((a, _), of_a), ((b, _), of_b)| (b, of_b.len()).cmp(&(a, of_a.len())));
        let row = |((month, from), mut times): ((String, i64), Vec<i64>)| {
            times.sort_unstable();
            let at = |percent: usize| step(times[(times.len() * percent).div_ceil(100) - 1]);
            let mut steps: BTreeMap<i64, usize> = BTreeMap::new();
            for ms in &times {
                *steps.entry(step(*ms)).or_default() += 1;
            }
            json!({ "month": month, "kind": 1, "relays_from": from, "events": times.len(),
                    "half_under_ms": at(50), "most_under_ms": at(95), "all_under_ms": at(100),
                    "steps": steps.into_iter().collect::<Vec<_>>() })
        };
        json!({ "rows": items.into_iter().map(row).collect::<Vec<_>>() })
    }

    fn events_by_day(&self) -> Value {
        let over = Moment(self.now.0 - DAY_MS);
        let mut notes: Vec<&Note> = self.script.got.iter().map(|got| &got.note).collect();
        notes.sort_by_key(|note| (note.created_at, &note.id));
        notes.dedup_by_key(|note| &note.id);
        let mut items: Vec<Value> = Vec::new();
        for day in notes
            .iter()
            .map(|note| note.created_at.date())
            .collect::<std::collections::BTreeSet<_>>()
        {
            let events = notes
                .iter()
                .filter(|note| note.created_at.date() == day)
                .count();
            if day <= over.date() {
                items.push(json!({ "start": day, "kind": 1, "events": events }));
            }
        }
        json!({ "complete_to": over.date(), "items": items })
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
