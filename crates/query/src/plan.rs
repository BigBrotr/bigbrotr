//! The read path of a filter (docs/spec/api.md#read-paths): every table that can lead to the events of the filter, the
//! conditions that each path leaves to the body or to the sightings, and the rows that a path costs, from the estimate
//! of each of its tables. Pure: `walk` asks the engine for the estimates and reads the cheapest path.

use std::fmt;

use crate::filter::{EventSort, Filter};
use crate::walk::TERMS;

/// A read path. `as_str` is the informative `plan` of every page: a client must not branch on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// `ids`: `id_index` (8-byte id prefix), then the key of `events`.
    IdIndex,
    /// `coordinates`: the key of `events` with the current-state rules (docs/spec/data.md#current-state).
    Address,
    /// `authors` + `kinds`: the key of `events`.
    EventsKey,
    /// `authors`: `by_author`, then the key of `events`.
    ByAuthor,
    /// A single-letter tag: `tags`, then the key of `events`.
    Tags,
    /// `kinds`, or only `since` / `until`, or no field: `by_time`, then the key of `events`.
    ByTime,
    /// `sort = arrived_ms`: the walk of `by_arrival` (docs/spec/api.md#arrival).
    Arrival,
    /// `relay`: `sightings` by `created_at`, then `by_time` and the key of `events`.
    RelaySightings,
    /// `search`: the text index, with the other fields of the key of `events` beside it, then the key of `events`.
    Search,
    /// A count of whole days of kinds: `kind_day` (docs/spec/api.md#counts).
    KindDay,
    /// A count with no condition: what the writers have counted (docs/spec/api.md#counts).
    Stored,
}

impl Plan {
    pub fn as_str(self) -> &'static str {
        match self {
            Plan::IdIndex => "id_index",
            Plan::Address => "address",
            Plan::EventsKey => "events_key",
            Plan::ByAuthor => "by_author",
            Plan::Tags => "tags",
            Plan::ByTime => "by_time",
            Plan::Arrival => "arrival",
            Plan::RelaySightings => "relay_sightings",
            Plan::Search => "search",
            Plan::KindDay => "kind_day",
            Plan::Stored => "stored",
        }
    }

    /// What its read is of, for the sentence of a refusal: the name of a plan is a word for programs.
    pub(crate) fn reads(self) -> &'static str {
        match self {
            Plan::IdIndex => "the events with these ids",
            Plan::Address => "the events at these addresses",
            Plan::EventsKey => "the events of these authors and kinds",
            Plan::ByAuthor => "the events of these authors",
            Plan::Tags => "the events with these tags",
            // for the kinds of the filter alone, where it has some
            Plan::ByTime => "the events in the order of their date",
            Plan::Arrival => "the events in the order of their arrival",
            Plan::RelaySightings => "what this relay gave",
            Plan::Search => "the events with these words",
            Plan::KindDay => "the counts of each day",
            Plan::Stored => "the number of all events",
        }
    }
}

/// A table whose key leads to events by a field of the filter. Each holds more fields than the one of its key: `events`
/// the authors, the kinds and the tags, `by_author` the kinds, `tags` the kinds and the authors, `by_time` the authors,
/// `sightings` the kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Table {
    Events,
    ByAuthor,
    /// The rows of the values of this letter.
    Tags(char),
    ByTime,
    Sightings,
    /// The rows of `events` that hold the words of the search, by the text index.
    Text,
}

impl Table {
    /// The plan of a path whose main table this is.
    pub fn plan(self) -> Plan {
        match self {
            Table::Events => Plan::EventsKey,
            Table::ByAuthor => Plan::ByAuthor,
            Table::Tags(_) => Plan::Tags,
            Table::ByTime => Plan::ByTime,
            Table::Sightings => Plan::RelaySightings,
            Table::Text => Plan::Search,
        }
    }
}

/// One way to the events of a filter: the rows of `main`, newest first, that are also in each of `sets`, then what is
/// `open`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Path {
    pub main: Table,
    /// Read whole for each statement, and held in memory: the positions of another condition.
    pub sets: Vec<Table>,
    /// Tags of the filter that only the body of each row shows.
    pub has_open_tags: bool,
    /// The relay of the filter is looked up in `sightings` for each row.
    pub has_open_relay: bool,
}

/// The rows of one granule of `events`: what one body costs in each part of its month.
pub(crate) const BODY: u64 = 256;
/// The rows of one granule of `sightings`: what the relay of one event costs in each part of its month.
pub(crate) const SEEN: u64 = 2_048;
/// The rows of one granule of `deletion`: what one target of an event costs in each part.
pub(crate) const REQUEST: u64 = 1_024;
/// The rows of one granule of `current`: what the coordinate of an event costs in each part.
pub(crate) const WINNER: u64 = 8_192;
/// How much more a row of a set costs than one that is only read: the engine hashes it (measured: 3 M rows in a set
/// take 2.5 s and 805 MB, 0.2 s as the main table).
const HASHED: u64 = 2;

impl Path {
    pub(crate) fn new(main: Table, f: &Filter) -> Path {
        let has_open_tags = match main {
            Table::Events | Table::Text => false,
            Table::Tags(_) => f.tags.len() > 1,
            _ => !f.tags.is_empty(),
        };
        Path {
            main,
            sets: Vec::new(),
            has_open_tags,
            has_open_relay: f.relay.is_some() && main != Table::Sightings,
        }
    }

    /// The path with the tags of `f`, but its own, as sets.
    fn joined(mut self, f: &Filter) -> Path {
        let letters = f.tags.keys().map(|letter| Table::Tags(*letter));
        self.sets.extend(letters.filter(|t| *t != self.main));
        self.has_open_tags = false;
        self
    }

    /// The path of a count: no body decides, so `by_author` does where the tables hold 4 bytes of an author. As many
    /// authors share those (docs/spec/data.md#locators), 8 are taken for a whole key, as the statistics do.
    pub(crate) fn of_count(mut self, f: &Filter) -> Path {
        let is_long = matches!(self.main, Table::Events | Table::ByAuthor | Table::Text);
        if !f.authors.is_empty() && !is_long && !self.sets.contains(&Table::ByAuthor) {
            self.sets.push(Table::ByAuthor);
        }
        self
    }

    /// Whether each row of the tables is an event of the filter, but for what a prefix hides.
    pub(crate) fn holds_all(&self) -> bool {
        !self.has_open_tags && !self.has_open_relay
    }

    /// Whether its cost hangs on the rows of the kinds (`follow`): beside the sightings of its events their bodies are few.
    pub(crate) fn needs_kin(&self) -> bool {
        self.has_open_tags && !self.has_open_relay
    }

    pub(crate) fn tables(&self) -> impl Iterator<Item = Table> {
        std::iter::once(self.main).chain(self.sets.iter().copied())
    }

    /// What the tables of a path cost in a range of `created_at`, from their rows there, the main one first.
    pub(crate) fn read(rows: &[u64]) -> u64 {
        let sets = rows.iter().skip(1);
        let sets = sets.fold(0, |sum: u64, rows| sum.saturating_add(*rows));
        let main = rows.first().copied().unwrap_or(0);
        main.saturating_add(sets.saturating_mul(HASHED))
    }

    /// What the open conditions of `events` events cost. The bodies of the events of the filter are the same on each
    /// path, so they are none of it. `kin`: the rows of `events` of the kinds of the filter. The bodies of a rare kind
    /// are neighbours there, so a statement of them reads no more than all of it.
    pub(crate) fn follow(&self, events: u64, kin: u64) -> u64 {
        if self.holds_all() {
            return 0;
        }
        let statements = events.div_ceil(u64::from(TERMS));
        let bodies = events.saturating_mul(BODY);
        let bodies = bodies.min(statements.saturating_mul(kin));
        let seen = if self.has_open_relay { SEEN } else { 0 };
        bodies.saturating_add(events.saturating_mul(seen))
    }
}

/// The rows that the bodies of `events` events cost a walk.
pub(crate) fn bodies(events: u64) -> u64 {
    events.saturating_mul(BODY)
}

/// `Events`, `Tags('t') with Tags('p')`: for a test.
impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.main)?;
        for set in &self.sets {
            write!(f, " with {set:?}")?;
        }
        Ok(())
    }
}

/// The one plan of a filter that names its events, or its order; `None` for a filter that a walk by `created_at`
/// answers by one of `paths`.
pub fn fixed(f: &Filter) -> Option<Plan> {
    if f.sort == EventSort::ArrivedMs {
        Some(Plan::Arrival)
    } else if !f.ids.is_empty() {
        Some(Plan::IdIndex)
    } else {
        (!f.coordinates.is_empty()).then_some(Plan::Address)
    }
}

/// Every path to the events of `f` newest first, none twice, at least one. Each gives the same events in the same order.
/// A search has one, whatever else the filter has.
pub fn paths(f: &Filter) -> Vec<Path> {
    match f.search {
        Some(_) => vec![Path::new(Table::Text, f)],
        None => paths_of_fields(f),
    }
}

/// The paths of the fields of `f` but `search`, whose words the body of each event then shows.
pub(crate) fn paths_of_fields(f: &Filter) -> Vec<Path> {
    let path = |main| Path::new(main, f);
    let mut paths = Vec::new();
    if !f.authors.is_empty() && !f.kinds.is_empty() {
        paths.push(path(Table::Events));
    }
    if !f.authors.is_empty() {
        paths.push(path(Table::ByAuthor));
    }
    for letter in f.tags.keys() {
        let tags = path(Table::Tags(*letter));
        if tags.has_open_tags {
            paths.push(tags.clone().joined(f));
        }
        paths.push(tags);
    }
    if !f.kinds.is_empty() {
        paths.push(path(Table::ByTime));
    }
    if f.relay.is_some() {
        let mut seen = path(Table::Sightings).joined(f);
        // `tags` holds the authors too
        if seen.sets.is_empty() && !f.authors.is_empty() {
            seen.sets.push(Table::ByAuthor);
        }
        paths.push(seen);
    }
    if paths.is_empty() {
        paths.push(path(Table::ByTime));
    }
    paths
}

/// The path of `paths` that costs the least, from the rows of each table; the first of equal ones.
pub(crate) fn cheapest(paths: Vec<Path>, rows: impl Fn(Table) -> u64) -> Option<Path> {
    let cost = |p: &Path| {
        let rows: Vec<u64> = p.tables().map(&rows).collect();
        let events = rows.iter().copied().min().unwrap_or(0);
        Path::read(&rows).saturating_add(p.follow(events, u64::MAX))
    };
    paths.into_iter().min_by_key(cost)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{Plan, Table, cheapest, fixed, paths};
    use crate::filter::Filter;

    fn filter(json: &str) -> Filter {
        Filter::parse(json.as_bytes(), 0).unwrap()
    }

    const A: &str =
        r#""authors": ["1111111111111111111111111111111111111111111111111111111111111111"]"#;
    const RELAY: &str = r#""relay": "wss://relay.example.com""#;

    // Property: a filter that names its events or its order has one plan, whatever else it holds: arrival, then ids, then
    // coordinates; any other filter has none. Source of truth: the first rows of the table of
    // docs/spec/api.md#read-paths, read by hand.
    #[test]
    fn plans_that_are_fixed() {
        let id = r#""ids": ["0101010101010101010101010101010101010101010101010101010101010101"]"#;
        let address = r#""coordinates": ["30023:1111111111111111111111111111111111111111111111111111111111111111:a"]"#;
        for (fields, plan) in [
            (vec![id], Some(Plan::IdIndex)),
            (vec![address], Some(Plan::Address)),
            (vec![id, address, A], Some(Plan::IdIndex)),
            (vec![address, r##""#t": ["x"]"##], Some(Plan::Address)),
            (vec![r#""search": "x""#, id], Some(Plan::IdIndex)),
            (vec![r#""search": "x""#, RELAY], None),
            (vec![id, r#""sort": "arrived_ms""#], Some(Plan::Arrival)),
            (vec![A, r#""kinds": [1]"#, RELAY], None),
            (vec![], None),
        ] {
            let json = format!("{{{}}}", fields.join(", "));
            assert_eq!(fixed(&filter(&json)), plan, "{json}");
        }
    }

    // Property: the words of a refusal are true of every filter that takes the path: `by_time` is read for the kinds of the
    // filter alone where it has some, so its words never say all events; the key of `events` is read for the authors too.
    // Source of truth: the first two rows of the feeds in the table of docs/spec/api.md#read-paths, read by hand.
    #[test]
    fn words_of_what_is_read() {
        let of = |fields: &[&str]| {
            paths(&filter(&format!("{{{}}}", fields.join(", "))))[0]
                .main
                .plan()
                .reads()
        };
        let kinds = r#""kinds": [1]"#;
        for fields in [&[kinds][..], &[]] {
            assert_eq!(
                of(fields),
                "the events in the order of their date",
                "{fields:?}"
            );
        }
        assert_eq!(of(&[A, kinds]), "the events of these authors and kinds");
        assert_eq!(of(&[A]), "the events of these authors");
    }

    // Property: each filter has the paths of its fields, the conditions that a path leaves open included. Source of
    // truth: the table of docs/spec/api.md#read-paths, read by hand.
    #[test]
    fn paths_of_each_filter() {
        let two = r#""authors": ["1111111111111111111111111111111111111111111111111111111111111111", "22222222222222222222222222222222222222222222222222222222222222ff"]"#;
        let of = |fields: &[&str]| -> Vec<String> {
            let paths = paths(&filter(&format!("{{{}}}", fields.join(", "))));
            let open = |tags: bool, relay: bool| match (tags, relay) {
                (true, true) => ", then tags, relay",
                (true, false) => ", then tags",
                (false, true) => ", then relay",
                (false, false) => "",
            };
            let text = |p: &super::Path| format!("{p}{}", open(p.has_open_tags, p.has_open_relay));
            paths.iter().map(text).collect()
        };
        let (kinds, t, p) = (r#""kinds": [1]"#, r##""#t": ["x"]"##, r##""#p": ["y"]"##);
        for (fields, expected) in [
            (&[][..], &["ByTime"][..]),
            (&[r#""since": 1"#], &["ByTime"]),
            (&[kinds], &["ByTime"]),
            (&[A], &["ByAuthor"]),
            (&[A, kinds], &["Events", "ByAuthor", "ByTime"]),
            (&[two, kinds], &["Events", "ByAuthor", "ByTime"]),
            (&[t], &["Tags('t')"]),
            (&[t, kinds], &["Tags('t')", "ByTime, then tags"]),
            (
                &[t, p],
                &[
                    "Tags('p') with Tags('t')",
                    "Tags('p'), then tags",
                    "Tags('t') with Tags('p')",
                    "Tags('t'), then tags",
                ],
            ),
            (
                &[A, kinds, t],
                &[
                    "Events",
                    "ByAuthor, then tags",
                    "Tags('t')",
                    "ByTime, then tags",
                ],
            ),
            (&[RELAY], &["Sightings"]),
            (&[RELAY, kinds], &["ByTime, then relay", "Sightings"]),
            (
                &[RELAY, A],
                &["ByAuthor, then relay", "Sightings with ByAuthor"],
            ),
            (
                &[RELAY, A, t],
                &[
                    "ByAuthor, then tags, relay",
                    "Tags('t'), then relay",
                    "Sightings with Tags('t')",
                ],
            ),
            (&[r#""search": "x""#, A, kinds, t], &["Text"]),
            (&[r#""search": "x""#, RELAY], &["Text, then relay"]),
        ] {
            assert_eq!(of(fields), expected, "{fields:?}");
        }
    }

    // Property: the path with the fewest rows is taken: the rare field leads whatever its place in the filter; two
    // popular tags are intersected in the locators and not in the bodies; a rare tag looks its few events up on the
    // relay; of equal ones the first. Source of truth: the rows of each path, by hand.
    #[test]
    fn cheapest_of_the_estimates() {
        let of = |json: &str, rows: &[(Table, u64)]| {
            let rows: HashMap<Table, u64> = rows.iter().copied().collect();
            let path = cheapest(paths(&filter(json)), |table| rows[&table]);
            path.unwrap().to_string()
        };
        let (t, p) = (Table::Tags('t'), Table::Tags('p'));
        let tags = r##"{"#t": ["x"], "#p": ["y"]}"##;
        let popular = 3_000_000;
        assert_eq!(
            of(tags, &[(t, popular), (p, popular)]),
            "Tags('p') with Tags('t')"
        );
        // 16,384 bodies cost 4.2 M rows, more than the 3 M of the popular tag; 8,192 cost 2.1 M
        assert_eq!(
            of(tags, &[(t, 16_384), (p, popular)]),
            "Tags('p') with Tags('t')"
        );
        assert_eq!(
            of(tags, &[(t, popular), (p, 16_384)]),
            "Tags('t') with Tags('p')"
        );
        assert_eq!(of(tags, &[(t, 8_192), (p, popular)]), "Tags('t')");
        assert_eq!(of(tags, &[(t, 8_192), (p, 200_000_000)]), "Tags('t')");
        let kinds = r##"{"kinds": [1], "#t": ["x"]}"##;
        assert_eq!(
            of(kinds, &[(Table::ByTime, popular), (t, 8_192)]),
            "Tags('t')"
        );
        let relay = format!(r##"{{"#t": ["x"], {RELAY}}}"##);
        let seen = (Table::Sightings, 1_000_000_000);
        assert_eq!(of(&relay, &[(t, 8_192), seen]), "Tags('t')");
        let seen = (Table::Sightings, 8_192);
        assert_eq!(
            of(&relay, &[(t, popular), seen]),
            "Sightings with Tags('t')"
        );
        // an estimate that the engine refused is the largest, and no sum of two passes it
        let refused = (t, u64::MAX);
        assert_eq!(of(kinds, &[(Table::ByTime, 1), refused]), "ByTime");
    }
}
