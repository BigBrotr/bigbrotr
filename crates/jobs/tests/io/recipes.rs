//! The SQL recipes of v0.4 and the reference analyses (docs/spec/api.md#sql-recipes), run from the pages of the guide,
//! docs/guide/sql-recipes.md and docs/guide/reference-analyses.md, as the user `reader` over a record that the jobs have
//! filled, and in DuckDB over the export of the same record. Each expected answer comes from the events
//! written here or from a query over the raw tables, never from a view.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use bigbrotr_store::coverage;

use crate::fixture::{Dir, command, duckdb, export_at, has_duckdb, sorted};
use crate::rig::{A, B, D, DAY, Ev, Rig, T, hex32};
use crate::views::{
    AS_OF, DEC, LAST, NEXT, NOV, author, direct, events, id, marked, read_in_order, record_of,
};

/// The first second after `LAST`, the end of the cut of an export on the day after it.
const CUT_END: u64 = NEXT + DAY;

fn text(page: &str) -> String {
    let guide = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/guide");
    std::fs::read_to_string(guide.join(page)).unwrap()
}

/// The fenced `sql` blocks of a page of the guide, by the name in their first line, `-- NAME. ` or `-- NAME: `.
pub(crate) fn page(name: &str) -> BTreeMap<String, String> {
    let text = text(name);
    let mut out = BTreeMap::new();
    for block in text.split("```sql\n").skip(1) {
        let (sql, _) = block.split_once("```").unwrap();
        let title = sql.strip_prefix("-- ").unwrap();
        let (name, _) = title.split_once(['.', ':']).unwrap();
        assert!(out.insert(name.to_owned(), sql.to_owned()).is_none());
    }
    out
}

// Property: a recipe is found by the number that a page and a command name it by: its heading has the number, and is the
// place that the links of the pages lead to. Source of truth: the first line of the query, which the tests here read by.
#[test]
fn each_recipe_is_found_by_its_number() {
    let page = text("sql-recipes.md");
    let mut found = 0;
    for part in page.split("\n### ").skip(1) {
        let number = part.split("```sql\n-- ").nth(1).unwrap();
        let (number, _) = number.split_once(". ").unwrap();
        let heading = part.lines().next().unwrap();
        assert!(heading.starts_with(&format!("{number}. ")), "{heading}");
        assert!(heading.ends_with(&format!(" {{ #{number} }}")), "{heading}");
        found += 1;
    }
    assert_eq!(found, page.matches("```sql\n").count());
}

/// The query of a block with the values of the fixture in place of the examples, and with no `;`.
fn query(text: &str, values: &[(&str, &str)]) -> String {
    let mut sql = text.to_owned();
    for (example, value) in values {
        assert!(sql.contains(example), "{example}: {text}");
        sql = sql.replace(example, value);
    }
    sql.trim_end().trim_end_matches(';').to_owned()
}

/// The events of the record: those of the views, three versions of a profile, keys with the string `nsec1`, one more
/// follow list, and events that tell the insert day and the relay of a cut.
fn all_events() -> Vec<Ev> {
    let [a, b, v, w] = [1, 2, 3, 4].map(author);
    let ev = |kind: u16, author: &str, at: u64, n: u64| Ev::new(kind, author, at, &id(n), D);
    let mut all = events();
    all.extend([
        // two versions of one second: the smaller id wins
        ev(0, &a, DEC + 400, 60).text(r#"{"name":"Ann","nip05":"ann@a.example"}"#),
        ev(0, &a, DEC + 400, 61).text(r#"{"name":"Other","nip05":"other@a.example"}"#),
        // the string in any case, in a content and in a tag, on several relays and on none; a key is no such string
        ev(1, &a, NOV + 80, 62)
            .text("my key: nsec1qqqq")
            .seen(3, "req", T, D)
            .seen(2, "req", T, D),
        ev(30_023, &w, NOV + 81, 63)
            .text("NSEC1QQQQ")
            .tag(&["d", "key"]),
        ev(1, &w, 1_500_000_001, 64).text("Nsec1 again").unseen(),
        ev(1, &b, NOV + 82, 65)
            .tag(&["x", "of-NSEC1abc"])
            .seen(2, "req", T, D),
        ev(1, &v, NOV + 83, 66).text("npub1 is no private key, nsec 1 neither"),
        ev(3, &v, NOV + 84, 67).tag(&["p", &b]).tag(&["p", &a]),
        // what an earlier cut leaves out: an author of the next day, a copy of the next day, a copy of an import
        Ev::new(1, &author(6), NOV + 90, &id(68), LAST).seen(2, "req", NEXT, LAST),
        ev(1, &a, NOV + 91, 69).seen(2, "req", NEXT, LAST),
        ev(1, &a, NOV + 92, 70).seen(2, "import", T, D),
    ]);
    all
}

// Property: each recipe of v0.4 runs as `reader` from the page of the guide and gives the rows of its question: the
// newest profile that is not dated over a day ahead of now, the smaller id of two in one second; the events of a month
// by the relays that had them, with the relays that covered it, from `bb.replication`; the covered share of a month, by
// method, with the refused sync that covered nothing; the events that a request marks; the authors, and the events of
// two relays, as they were at the end of an earlier insert day, with no one-time key and no copy of an import. Source of
// truth: the events and sessions of the fixture, and queries over the raw tables.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v04_run() {
    let rig = record_of(&all_events()).await;
    let page = page("sql-recipes.md");
    let nov = NOV.to_string();
    let dec = DEC.to_string();
    let month = [("1793491200", &*nov), ("1796083200", &*dec)];
    let of_the_day = [month[0], month[1], ("'2026-12-01'", "'2026-12-09'")];
    let run = async |n: &str, values: &[(&str, &str)]| {
        let got = read_in_order(&rig, &query(&page[n], values)).await;
        assert!(!got.is_empty(), "recipe {n}");
        got
    };

    let key = "74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742";
    assert_eq!(
        run(
            "3",
            &[
                (key, &author(1)),
                ("toUnixTimestamp(now())", &T.to_string())
            ]
        )
        .await,
        [format!("{} Ann ann@a.example", DEC + 400)]
    );

    assert!(page["7"].contains("\nFROM bb.replication\n"));
    let holders = "SELECT kind, holders, count() FROM (
                     SELECT created_at, id, any(kind) AS kind, uniqExact(r) AS holders FROM {pairs}
                     WHERE created_at >= 1793491200 AND created_at < 1796083200 GROUP BY created_at, id)
                   WHERE kind IN (0, 1, 3, 7, 10002) GROUP BY kind, holders ORDER BY kind, holders";
    let reader = rig.db.store_as(&rig.db.reader().await).await;
    let mut want = Vec::new();
    for row in rig.read(&direct(holders)).await {
        let kind = row.split(' ').next().unwrap().parse().unwrap();
        let cut = u16::try_from(LAST).unwrap();
        let count = (202_611, Some(kind));
        let of = coverage::denominators(&reader, &[count], cut).await;
        let of = &of.unwrap()[&count];
        want.push(format!(
            "{row} {} {}",
            of.relays_covered, of.relays_collected
        ));
    }
    assert!(want.len() > 3, "{want:?}");
    assert_eq!(run("7", &[]).await, want);

    // B: half of November by `REQ` and a sync that it refused, and all of October
    assert_eq!(
        run("9", &[("wss://relay.primal.net", B)]).await,
        [
            "2026-11-01 neg 0 {'refused_age':1}",
            "2026-11-01 req 0.5 {'ok':1}",
            "2026-10-01 req 1 {'ok':1}",
        ]
    );

    let marks = marked();
    let of = |mark: &str| {
        let (_, ids) = marks.iter().find(|(name, _)| *name == mark).unwrap();
        format!("['{}']", ids.join("', '"))
    };
    let requests = format!(
        "SELECT kind, countIf(has({}, lower(hex(id)))), countIf(has({}, lower(hex(id)))), count() AS n FROM {{events}}
         WHERE created_at >= 1793491200 AND created_at < 1796083200 GROUP BY kind",
        of("deletion_requested"),
        of("vanish_requested")
    );
    let got = run("11", &month).await;
    let sizes: Vec<u64> = got
        .iter()
        .map(|row| row.rsplit(' ').next().unwrap().parse().unwrap())
        .collect();
    assert!(sizes.is_sorted_by(|a, b| a >= b), "{got:?}");
    assert_eq!(sorted(got), sorted(rig.read(&direct(&requests)).await));
    // before the first day whose requests are read, a mark is not known, and no 0
    let new = Rig::new().await;
    new.write(&all_events()).await;
    let first_day = read_in_order(&new, &query(&page["11"], &month)).await;
    assert!(!first_day.is_empty());
    for row in &first_day {
        assert_eq!(
            row.split(' ').skip(1).take(2).collect::<Vec<_>>(),
            [r"\N"; 2]
        );
    }

    let authors = |cut: i32| {
        format!(
            "SELECT uniqExact(pubkey) FROM events FINAL WHERE kind NOT IN (445, 1059) AND created_at >= 1793491200 \
             AND created_at < 1796083200 AND ins <= {cut}"
        )
    };
    let want = rig.read(&authors(D)).await;
    assert_ne!(want, rig.read(&authors(LAST)).await);
    assert_eq!(run("12", &of_the_day).await, want);

    let shared = |cut: i32| {
        format!(
            "SELECT count() FROM (SELECT id FROM sightings WHERE src = 0 AND created_at >= 1793491200 \
             AND created_at < 1796083200 AND ins <= {cut} GROUP BY id \
             HAVING countIf(relay IN (1, 3)) > 0 AND countIf(relay = 2) > 0)"
        )
    };
    let want = rig.read(&shared(D)).await;
    assert_ne!(want, rig.read(&shared(LAST)).await);
    let relays = [("wss://relay.damus.io", A), ("wss://nos.lol", B)];
    let values = [&of_the_day[..], &relays].concat();
    assert_eq!(run("13", &values).await, want);
}

// Property: recipe 15 gives each kind that fresh keys sign, a kind that no registry marks too, and no other: not one whose
// keys sign again, nor one with too few keys. Source of truth: the keys written here, 40 of each kind and one of kind 8.
#[tokio::test]
async fn one_time_kinds_are_seen() {
    let rig = Rig::new().await;
    let mut events = Vec::new();
    let mut n = 0;
    let mut add = |kind: u16, key: u64| {
        n += 1;
        events.push(Ev::new(kind, &hex32(1, key), T + n, &hex32(2, n), D));
    };
    for key in 0..40 {
        add(445, 1_000 + key);
        add(1059, 2_000 + key);
        add(40_404, 3_000 + key);
        add(1, 4_000 + key);
        add(7, 4_000 + key);
    }
    add(8, 5_000);
    rig.write(&events).await;
    rig.run(D).await;
    let page = page("sql-recipes.md");
    let got = read_in_order(&rig, &query(&page["15"], &[])).await;
    // 161 keys
    let row = |kind: u16| format!("{kind} 40 1 0.2484");
    assert_eq!(got, [row(445), row(1059), row(40_404)]);
}

/// The cells of a row in the one form of both engines: a time with no zone and no zero at its end, a whole number of a
/// `Float64` with no `.0`, `NULL`.
fn cells(row: &str) -> String {
    let cell = |cell: &str| {
        let cell = cell.trim_end_matches("+00");
        let is_time = cell.contains(':') && cell.contains('.');
        let cell = if is_time {
            cell.trim_end_matches('0').trim_end_matches('.')
        } else if cell.parse::<f64>().is_ok() {
            cell.trim_end_matches(".0")
        } else {
            cell
        };
        cell.replace("\\N", "NULL")
    };
    row.split([' ', ','])
        .map(cell)
        .collect::<Vec<_>>()
        .join(" ")
}

// Property: every recipe whose first line does not say "ClickHouse only" gives the same rows in the same order as `reader`
// and in DuckDB over the export of the same record, with `:=` for the `=` of a view there; the others name what a folder
// lacks. The three that no other test runs give the rows of their question: an article with each relay that had it, once
// for two addresses of one relay and for two ways in which it gave the copy; what entered after an insert day and no row
// of that day; one note in 16 by its id. Source of truth: the events written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_on_both_engines() {
    let a = author(1);
    let ev = |kind: u16, author: &str, at: u64, id: String| Ev::new(kind, author, at, &id, D);
    let mut events = all_events();
    events.extend([
        ev(1, &a, DEC + 60, id(80)).tag(&["t", "bitcoin"]),
        ev(1, &a, DEC + DAY + 60, id(81)).tag(&["t", "bitcoin"]),
        ev(1, &a, DEC + DAY + 61, id(82)).text("about NEGENTROPY"),
        ev(4, &a, NOV + 95, id(83)).seen(2, "req", T, D),
        ev(30_023, &a, NOV + 96, id(84))
            .unseen()
            .seen(2, "req", T + 2, D)
            .seen(2, "live", T + 3, D)
            .seen(1, "req", T + 1, D)
            .seen(3, "req", T, D),
        // the ids of the sample, one of them stored without its tags, and one that is just outside of it
        ev(1, &a, NOV + 97, hex32(0x0f, 85)).tag(&["t", "nostr"]),
        ev(1, &a, NOV + 98, hex32(0x01, 86)),
        ev(1, &a, NOV + 99, hex32(0x02, 87)),
        ev(1, &a, NOV + 100, hex32(0x04, 89)).level("meta"),
        ev(7, &a, NOV + 99, hex32(0x03, 88)),
    ]);
    // the keys of recipe 15, one in 16 of all: each signed one group message, and one of them a note too
    events.extend((0..30).map(|n| ev(445, &hex32(0x05, n), NOV + n, id(100 + n))));
    events.push(ev(1, &hex32(0x05, 0), NOV + 40, id(140)));
    let rig = record_of(&events).await;
    let dir = Dir::new(&rig.db);
    let folder = dir.join("whole");
    let noon = (i64::from(LAST) + 1) * 86_400_000 + 43_200_000;
    let done = export_at(&rig.db, command(&folder), noon).await.unwrap();
    assert_eq!(done.0.unwrap().cut.as_of.to_string(), AS_OF);

    let first = id(1);
    let event = "9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b";
    let key = "74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742";
    let day = ("'2026-12-01'", "'2026-12-09'");
    let relays = [("wss://relay.damus.io", A), ("wss://nos.lol", B)];
    let of_two = [&[day][..], &relays].concat();
    let values = |n: &str| match n {
        "1" | "2" => vec![(event, &*first)],
        "4" | "5" => vec![(key, &*a)],
        "12" | "17" => vec![day],
        "13" => of_two.clone(),
        _ => Vec::new(),
    };
    // the ranges of the page are those of the fixture
    assert_eq!([NOV, DEC], [1_793_491_200, 1_796_083_200]);
    let month = "created_at >= 1793491200 AND created_at < 1796083200";
    let articles = format!(
        "SELECT e.created_at, lower(hex(e.id)) AS i, lower(hex(e.pubkey)), {{url}} AS u, p.fs FROM {{pairs}} AS p \
         JOIN {{events}} AS e ON e.created_at = p.created_at AND e.id = p.id WHERE e.kind = 30023 AND e.{} \
         ORDER BY e.created_at, i, u",
        month.replace("AND ", "AND e.")
    );
    let entered = format!(
        "SELECT toDate(ins), kind, count() FROM {{events}} WHERE {month} AND ins > {D} GROUP BY ins, kind ORDER BY ins, kind"
    );
    let want = BTreeMap::from([
        ("16", rig.read(&direct(&articles)).await),
        ("17", rig.read(&direct(&entered)).await),
        ("18", vec!["4 0.3333".to_owned()]),
    ]);
    let twice = want["16"].iter().filter(|row| row.contains(&id(84)));
    assert_eq!(twice.count(), 2, "{want:?}");
    assert!(want["17"].len() > 1, "{want:?}");

    let page = page("sql-recipes.md");
    let duck = has_duckdb();
    let mut only_here = Vec::new();
    for (n, text) in &page {
        if text.lines().next().unwrap().ends_with("ClickHouse only") {
            only_here.push(&**n);
            continue;
        }
        let sql = query(text, &values(n));
        let here = read_in_order(&rig, &sql).await;
        let here: Vec<String> = here.iter().map(|row| cells(row)).collect();
        assert!(!here.is_empty(), "recipe {n}");
        if let Some(want) = want.get(&**n) {
            let want: Vec<String> = want.iter().map(|row| cells(row)).collect();
            assert_eq!(here, want, "recipe {n}");
        }
        if duck {
            // the brackets of a view alone hold a `name = '`
            let macros = ["id", "author", "name", "value", "kinds"];
            let there = sql.lines().map(|line| {
                let is_view = line.starts_with("FROM bb.") && line.contains('(');
                let names = macros.iter().filter(|_| is_view);
                names.fold(line.to_owned(), |line, name| {
                    line.replace(&format!("{name} = "), &format!("{name} := "))
                })
            });
            let there: Vec<String> = there.collect();
            let got = duckdb(&folder, &there.join("\n"));
            let got: Vec<String> = got.iter().map(|row| cells(row)).collect();
            assert_eq!(got, here, "recipe {n} in DuckDB");
        }
    }
    assert_eq!(only_here, ["3", "8", "9"]);
}

/// The answers of A01 to A08, computed from the events: each row as its cells joined by a space.
fn answers(events: &[Ev]) -> BTreeMap<&'static str, Vec<String>> {
    // relay 3 is an address of relay 1
    let relays = |e: &Ev| -> BTreeSet<u32> {
        let seen = e.seen.iter();
        seen.map(|s| if s.relay == 3 { 1 } else { s.relay })
            .collect()
    };
    let holds = |text: &str| text.to_lowercase().contains("nsec1");
    let in_content = |e: &&Ev| holds(&e.text);
    let in_tags = |e: &&Ev| e.tags.iter().flatten().any(|v| holds(v));
    let hit = |e: &&Ev| in_content(e) || in_tags(e);
    let s: BTreeSet<&str> = events.iter().filter(hit).map(|e| &*e.author).collect();
    assert_eq!(
        s,
        BTreeSet::from([1, 2, 4].map(author).each_ref().map(|k| &**k))
    );

    let by_kind = |hit: &dyn Fn(&&Ev) -> bool| {
        let mut kinds: BTreeMap<u16, (u32, BTreeSet<&str>)> = BTreeMap::new();
        for e in events.iter().filter(|e| hit(e)) {
            let (n, authors) = kinds.entry(e.kind).or_default();
            *n += 1;
            authors.insert(&e.author);
        }
        let rows = kinds.iter();
        rows.map(|(kind, (n, authors))| format!("{kind} {n} {}", authors.len()))
            .collect::<Vec<_>>()
    };
    let mut on: BTreeMap<usize, u32> = BTreeMap::new();
    for e in events.iter().filter(hit).filter(|e| !e.seen.is_empty()) {
        *on.entry(relays(e).len()).or_default() += 1;
    }
    let per_key = |row: &dyn Fn(&str, Vec<u64>) -> Option<String>| {
        let of = |key: &str| -> Vec<u64> {
            let own = events.iter().filter(|e| e.author == key);
            own.map(|e| e.at).collect()
        };
        s.iter()
            .filter_map(|key| row(key, of(key)))
            .collect::<Vec<_>>()
    };
    let every: BTreeSet<u32> = events.iter().flat_map(relays).collect();
    let pairs: usize = events.iter().map(|e| relays(e).len()).sum();
    let [a, b] = [1, 2].map(author);
    BTreeMap::from([
        (
            "A01",
            vec![format!("{} {} {pairs}", events.len(), every.len())],
        ),
        ("A02", by_kind(&in_content)),
        ("A03", by_kind(&in_tags)),
        (
            "A04",
            on.iter()
                .map(|(relays, n)| format!("{relays} {n}"))
                .collect(),
        ),
        (
            "A05",
            per_key(&|key, at| {
                let [first, last] = [at.iter().min()?, at.iter().max()?];
                Some(format!("{key} {} {first} {last}", at.len()))
            }),
        ),
        // the lists of a, which names itself, and of v; no list names w
        ("A06", vec![format!("{a} 2"), format!("{b} 2")]),
        // the author of the second one asked to delete it; w has none
        (
            "A07",
            vec![
                format!("{a} {} {} 0", DEC + 400, id(60)),
                format!("{b} {} {} 1", NOV + 2, id(23)),
            ],
        ),
        (
            "A08",
            per_key(&|key, at| {
                let days = CUT_END - 90 * DAY..CUT_END;
                let n = at.iter().filter(|at| days.contains(at)).count();
                (n > 0).then(|| format!("{key} {n}"))
            }),
        ),
    ])
}

// Property: each reference analysis runs from the page of the guide as `reader`, and in DuckDB over the export of the same
// record, and both give the same rows in the same order: an event with no sighting, one with a time before 1970-02 or at
// the largest number, two addresses of one relay, a string in any case in a content or in a tag, a list that names its
// author. A06 has a form for each engine. Source of truth: the events written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reference_analyses_run() {
    let events = all_events();
    let rig = record_of(&events).await;
    let dir = Dir::new(&rig.db);
    let folder = dir.join("whole");
    let noon = (i64::from(LAST) + 1) * 86_400_000 + 43_200_000;
    let done = export_at(&rig.db, command(&folder), noon).await.unwrap();
    assert_eq!(done.0.unwrap().cut.as_of.to_string(), AS_OF);

    let page = page("reference-analyses.md");
    let want = answers(&events);
    let mut names: Vec<&str> = want.keys().copied().collect();
    names.insert(6, "A06, DuckDB form");
    assert_eq!(page.keys().collect::<Vec<_>>(), names);
    let duck = has_duckdb();
    for (name, rows_of) in &want {
        assert!(!rows_of.is_empty(), "{name}");
        let values = [("1796813892", &*CUT_END.to_string())];
        let values = if *name == "A08" { &values[..] } else { &[] };
        let sql = query(&page[*name], values);
        assert_eq!(read_in_order(&rig, &sql).await, *rows_of, "{name}");
        if !duck {
            continue;
        }
        let form = format!("{name}, DuckDB form");
        let sql = page.get(&form).map_or(sql, |text| query(text, &[]));
        let got = duckdb(&folder, &sql);
        let got: Vec<String> = got.iter().map(|row| row.replace(',', " ")).collect();
        assert_eq!(got, *rows_of, "{name} in DuckDB");
    }
}
