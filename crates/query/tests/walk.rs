//! The walk of the event list on the engines of compose.yaml (docs/spec/api.md#read-paths, #budget, #pagination): each
//! path to the events of one filter, and the pages of a rare match. Every expected answer is a direct query over
//! `events`, never a read of the core.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_query::{Filter, Path, Query, plan};
use common::fixture::{A2, A3, A4, fixture};
use common::{
    A1, ALL, ANSWER, Reads, T0, bodies, budget, by, counted, database, direct, filter, ids_of,
    next_of, query, rebuild, rows,
};

/// A row of numbers that looks random and is the same at each run (the multiplier of L'Ecuyer, 1999).
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(1_181_783_497_276_652_981)
            .wrapping_add(1);
        usize::try_from(self.0 >> 33).unwrap() % n
    }

    /// A few of `all`, each at most once, at least one.
    fn some<'a>(&mut self, all: &[&'a str]) -> Vec<&'a str> {
        let start = self.below(all.len());
        let n = 1 + self.below(all.len());
        (0..n).map(|i| all[(start + i) % all.len()]).collect()
    }
}

/// A filter of 1 to 5 fields over the values of the fixture, and the same filter as a condition of SQL, written from
/// NIP-01, with the addresses of its relay.
fn any_filter(numbers: &mut Numbers) -> (String, String, Option<&'static str>) {
    let (mut json, mut sql) = (Vec::new(), vec!["1".to_owned()]);
    let quoted = |values: &[&str], quote: &str| {
        let of = values.iter().map(|v| format!("{quote}{v}{quote}"));
        of.collect::<Vec<_>>().join(", ")
    };
    if numbers.below(2) == 0 {
        let authors = numbers.some(&[A1, A2, A3, A4]);
        json.push(format!(r#""authors": [{}]"#, quoted(&authors, "\"")));
        let any: Vec<String> = authors.iter().map(|a| by(a)).collect();
        sql.push(format!("({})", any.join(" OR ")));
    }
    if numbers.below(2) == 0 {
        let kinds = numbers.some(&["1", "7", "0", "30023", "9999"]);
        json.push(format!(r#""kinds": [{}]"#, quoted(&kinds, "")));
        sql.push(format!("kind IN ({})", quoted(&kinds, "")));
    }
    for (letter, values) in [
        ("t", &["nostr", "bitcoin", "none", ""][..]),
        ("T", &["Up", "nostr"]),
        ("d", &["d0", "d1"]),
    ] {
        if numbers.below(3) == 0 {
            let values = numbers.some(values);
            json.push(format!(r##""#{letter}": [{}]"##, quoted(&values, "\"")));
            sql.push(format!(
                "arrayExists(t -> length(t) >= 2 AND t[1] = '{letter}' AND t[2] IN ({}), tags)",
                quoted(&values, "'")
            ));
        }
    }
    let mut relay = None;
    if numbers.below(3) == 0 {
        let (url, ids) = [
            ("wss://r1.example.com", "1, 3"),
            ("wss://r2.example.com", "2"),
        ][numbers.below(2)];
        json.push(format!(r#""relay": "{url}""#));
        relay = Some(ids);
    }
    if numbers.below(3) == 0 {
        let since = T0 + u64::try_from(numbers.below(12)).unwrap();
        json.push(format!(r#""since": {since}"#));
        sql.push(format!("created_at >= {since}"));
    }
    if numbers.below(3) == 0 {
        let until = T0 + u64::try_from(numbers.below(25)).unwrap();
        json.push(format!(r#""until": {until}"#));
        sql.push(format!("created_at <= {until}"));
    }
    (json.join(", "), sql.join(" AND "), relay)
}

/// The ids of every page of `f` by `path`.
async fn walked(q: &Query, f: &Filter, path: &Path) -> Vec<String> {
    let mut ids = Vec::new();
    let mut after = None;
    loop {
        let page = q
            .events_by(f, after.as_ref(), Some(path.clone()), ANSWER)
            .await
            .unwrap_or_else(|e| panic!("{path}, {}: {e:?}", f.canonical()));
        ids.extend(ids_of(&page));
        after = next_of(&page);
        if after.is_none() {
            return ids;
        }
        assert!(ids.len() < 1_000, "{path}: no end");
    }
}

// Property: each path that a filter allows gives the same events in the same order, page by page, and the same count:
// those of the direct query. The filters have 1 to 5 random fields over a record with every form of a row: two authors
// and two ids with one prefix, a body stored twice, one raised from `lean`, one at `meta`, tags with no value and with a
// longer name, an alias of a relay, `created_at` at both ends of the partitions. Source of truth: a direct query over
// `events FINAL` for each filter, written from NIP-01.
#[tokio::test]
async fn same_events_by_every_path() {
    let db = fixture().await;
    let q = query(&db).await;
    let mut numbers = Numbers(20_785);
    let mut found = 0;
    let mut several = 0;
    for _ in 0..60 {
        let (json, sql, relay) = any_filter(&mut numbers);
        let seen =
            relay.map(|r| format!(" AND id IN (SELECT id FROM sightings WHERE relay IN ({r}))"));
        let expected = direct(&db, &format!("{sql}{}", seen.unwrap_or_default())).await;
        let limit = [3, 500][numbers.below(2)];
        let comma = if json.is_empty() { "" } else { ", " };
        let f = filter(&format!(r#"{{{json}{comma}"limit": {limit}}}"#));
        let paths = plan::paths(&f);
        several += usize::from(paths.len() > 1 && !expected.is_empty());
        found += usize::from(!expected.is_empty());
        for path in paths {
            let ids = walked(&q, &f, &path).await;
            assert_eq!(ids, expected, "{path}, {json}");
            let count = q.count_by(&f, None, Some(path.clone()), ANSWER).await;
            let count = count.unwrap();
            assert_eq!(
                count.count,
                counted(&db, &sql, relay, count.basis).await,
                "{path}, {json}"
            );
        }
    }
    assert!(
        found >= 30 && several >= 15,
        "{found} filters found events, {several} on more paths"
    );
}

// Property: a filter that meets a match only among its oldest events reaches it through pages that each stay inside the
// budget: a page whose budget ends has a `next` and `read_to`, also with no item; the pages together have each event
// once, in order, and none is lost; `next` is null on the last page alone, and `read_to` with it. The same for a full
// page, where `read_to` is the time of its last item. The count is refused with the `since` that fits. Source of truth:
// a direct query over `events`, and `system.query_log` of the engine for the rows of each page.
#[tokio::test]
async fn short_page_goes_on() {
    let db = database().await;
    // 40,000 events, one a second: `t` on each even one, `p` on each odd one, and both on 7 of the 100 oldest
    let tags = "if(number < 100 AND number % 16 = 3, [['t', 'x'], ['p', 'y']], \
                if(number % 2 = 0, [['t', 'x']], [['p', 'y']]))";
    let row = [
        "1",
        "SHA256(toString(number % 50))",
        "1796000000 + number",
        tags,
    ];
    bodies(&db, "a", 40_000, row).await;
    rebuild(&db, &ALL).await;
    let q = query(&db).await;
    let both = "arrayExists(t -> t[1] = 't', tags) AND arrayExists(t -> t[1] = 'p', tags)";
    let expected = direct(&db, both).await;
    assert_eq!(expected.len(), 7);

    let f = filter(r##"{"#t": ["x"], "#p": ["y"], "limit": 5}"##);
    let small = budget(40_000);
    let mut starts = Vec::new();
    let (mut ids, mut after, mut empty) = (Vec::new(), None, 0);
    let mut read_to = u64::MAX;
    loop {
        starts.push(Reads::from_now(&db).await);
        let page = q.events(&f, after.as_ref(), small).await.unwrap();
        let of_page = ids_of(&page);
        after = next_of(&page);
        empty += usize::from(of_page.is_empty());
        let is_short = of_page.len() < 5;
        ids.extend(of_page);
        assert_eq!(page.read_to.is_none(), after.is_none());
        let Some(at) = page.read_to else { break };
        assert!(at <= read_to, "{at} after {read_to}");
        read_to = at;
        // every event above it is on a page so far
        let above = direct(&db, &format!("{both} AND created_at > {at}")).await;
        assert!(ids.starts_with(&above), "above {at}: {above:?}, {ids:?}");
        if !is_short {
            let last = page.items.unwrap().pop().unwrap();
            assert_eq!(at, last.event.created_at);
        }
        assert!(ids.len() <= expected.len());
    }
    for reads in starts[0].of_each(&db, &starts).await {
        let read = rows(&reads);
        assert!(
            read <= small.max_rows_to_read,
            "a page read {read} rows: {reads:?}"
        );
    }
    assert_eq!(ids, expected);
    assert!(empty >= 1, "no page ended early");

    let refused = q.count(&f, None, small).await.unwrap_err().problem();
    let fits = refused.fits.unwrap().unwrap();
    assert!(fits.estimate);
    let since = filter(&format!(
        r##"{{"#t": ["x"], "#p": ["y"], "since": {}}}"##,
        fits.since
    ));
    let count = q.count(&since, None, small).await.unwrap().count;
    let above = direct(&db, &format!("{both} AND created_at >= {}", fits.since)).await;
    assert_eq!(count, Some(u64::try_from(above.len()).unwrap()));
}
