//! The names, the types and the NULLs of the views of `bb`, and the list `bb.help` (docs/spec/data.md#views).

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_store::testkit::TempDb;

use crate::fixture;

/// The words that DuckDB 2.0.1 refuses as a column name with no quotes: its `duckdb_keywords()` of the categories
/// `reserved` and `type_function`.
const DUCKDB_WORDS: &str = "all analyse analyze and any array as asc asymmetric both case cast check collate column \
    constraint create default deferrable desc describe distinct do else end except false fetch for foreign from group \
    having in initially intersect into lambda lateral leading limit not null offset on only or order pivot \
    pivot_longer pivot_wider placing primary qualify references returning select show some summarize symmetric table \
    then to trailing true union unique unpivot using variadic when where window with \
    anti asof at authorization binary by collation columns concurrently cross freeze full generated glob ilike inner \
    is isnull join left like map natural notnull outer overlaps positional right semi similar struct tablesample \
    try_cast tuple unpack verbose";

/// The columns of a view whose type is not the one that their name has in the other views: the state of a derived table is
/// never missing; the content of a day is a sum, and so are the unknown targets and the unknown receipts of a month; a key
/// can have reactions and no event; a list itself has a row, and the newest list has no end; the removals of a month are
/// counts, and a census counts in one of two scopes; a value left out of a facet has no number of events; a group of
/// `author_volume_month` has one of its three names; a headline has a name and a number; a live reading asks no time, and a
/// list names each of its kinds.
const OTHER_TYPES: &[(&str, &str)] = &[
    ("author_counts", "first_created_at"),
    ("author_volume_month", "kind"),
    ("author_volume_month", "family"),
    ("author_volume_month", "scope"),
    ("deletion_compliance", "unknown"),
    ("derived_state", "state"),
    ("facet_day", "events"),
    ("facet_month", "events"),
    ("follow_span", "followed"),
    ("follow_span", "t_to"),
    ("gone_month", "expired"),
    ("headline_log", "name"),
    ("headline_log", "start"),
    ("headline_log", "value"),
    ("holder_month", "notes"),
    ("holder_month", "position"),
    ("kind_list", "kinds"),
    ("kind_day", "received_bytes"),
    ("kind_day", "family"),
    ("rank", "first_created_at"),
    ("reading", "t_from"),
    ("reading", "t_to"),
    ("relay_census_day", "scope"),
    ("relay_removal_month", "expired"),
    ("seen_day", "received_bytes"),
    ("selective_absence", "removed"),
    ("selective_absence_author", "removed"),
    ("write_relay_span", "url"),
    ("write_relay_span", "relay"),
    ("write_relay_span", "t_to"),
    ("zap_signer_month", "unknown"),
];

/// `ty` with the values of an enum left out: `Nullable(Enum8('a' = 1))` is `Nullable(Enum8)`.
fn without_values(ty: &str) -> String {
    match ty.split_once("Enum8(") {
        Some(("", _)) => "Enum8".to_owned(),
        Some((before, _)) => format!("{before}Enum8)"),
        None => ty.to_owned(),
    }
}

/// The columns of each view of `bb`, name and type: from `system.columns` for a view that takes no parameters, by
/// `DESCRIBE` as the user `reader` for a lookup view.
async fn migrated(db: &TempDb) -> BTreeMap<String, Vec<(String, String)>> {
    crate::canon_loader(db).await;
    let views: Vec<(String, bool)> = db
        .clickhouse()
        .query(
            "SELECT substring(name, 4), notEmpty(parameterized_view_parameters) FROM system.tables \
             WHERE database = currentDatabase() AND engine = 'View' AND startsWith(name, 'bb_')",
        )
        .fetch_all()
        .await
        .unwrap();
    let mut out = BTreeMap::new();
    for (view, lookup) in views {
        let columns: Vec<(String, String)> = if lookup {
            let args = crate::views::ARGS
                .iter()
                .find(|(v, _)| *v == view)
                .unwrap()
                .1;
            type Describe = (String, String, String, String, String, String, String);
            let rows: Vec<Describe> = db
                .clickhouse_as(&db.reader().await)
                .query(&fixture::views(
                    db,
                    &format!("DESCRIBE (SELECT * FROM bb.{view}{args}) SETTINGS print_pretty_type_names = 0"),
                ))
                .fetch_all()
                .await
                .unwrap();
            rows.into_iter().map(|r| (r.0, r.1)).collect()
        } else {
            db.clickhouse()
                .query(
                    "SELECT name, type FROM system.columns WHERE database = currentDatabase() \
                     AND table = concat('bb_', ?) ORDER BY position",
                )
                .bind(&view)
                .fetch_all()
                .await
                .unwrap()
        };
        out.insert(view, columns);
    }
    out
}

// Property: a column name has one type in every view, but for `OTHER_TYPES`, where each entry is still needed; and no column has
// a name that DuckDB, the engine of the same views over an export, refuses without quotes. Source of truth: the views, held
// against each other, and the keyword list of DuckDB 2.0.1.
#[tokio::test]
async fn views_have_vocabulary_names() {
    let db = TempDb::new().await;
    let refused: BTreeSet<&str> = DUCKDB_WORDS.split_whitespace().collect();
    let mut types: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let mut others = Vec::new();
    for (view, columns) in migrated(&db).await {
        for (column, ty) in columns {
            assert!(!refused.contains(column.as_str()), "bb.{view}.{column}");
            let ty = without_values(&ty);
            if OTHER_TYPES.contains(&(view.as_str(), column.as_str())) {
                others.push((view.clone(), column, ty));
            } else {
                let of_name = types.entry(column).or_default();
                of_name.entry(ty).or_default().push(view.clone());
            }
        }
    }
    let two: Vec<_> = types.iter().filter(|(_, of)| of.len() > 1).collect();
    assert!(two.is_empty(), "names with two types: {two:?}");
    assert_eq!(others.len(), OTHER_TYPES.len(), "of {others:?}");
    for (view, column, ty) in others {
        let same = types
            .get(&column)
            .is_none_or(|of_name| of_name.contains_key(&ty));
        assert!(!same, "bb.{view}.{column} is as in the other views: {ty}");
    }
}

// Property: a view gives NULL where a value is missing, never 0, '' or the year 1970: the times that a live reading did not
// ask, the reason of one that is complete, `state`, `health`, `state_reason` and `alias_of` of a URL with no log row,
// `import_id` of a change that this installation noticed, `reason` of a check that is ok, `canon_removed` with no removed month
// and `as_of` of a table with no day; the value stands where there is one. `insert_day <= '2026-12-01'` selects by date with
// no cast, on both sides of the day. Source of truth: the made record.
#[tokio::test]
async fn no_sentinel() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    db.clickhouse()
        .query(
            "INSERT INTO derived_state (tbl, done_ins, epoch, canon, canon_removed, kept_months, moved_months, \
               state, updated) \
             VALUES ('kind_day', 0, 1, 1, NULL, [0, 1, 202610], [202609], 'rebuilding', now64(3)), \
                    ('relay_day', 20788, 2, 1, 0, [], [], 'ok', now64(3))",
        )
        .execute()
        .await
        .unwrap();
    let null = |sql: &'static str| {
        let db = &db;
        async move { fixture::rows(db, sql).await }
    };
    let text = |rows: &[&str]| rows.iter().map(|r| (*r).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        null("SELECT concat(toString(method), ' ', toString(count())) FROM bb.reading WHERE t_from IS NULL AND t_to IS NULL AND reached IS NULL GROUP BY method").await,
        text(&["live 2"]),
        "the live readings"
    );
    assert_eq!(
        null("SELECT DISTINCT toString(outcome) FROM bb.reading WHERE reason IS NULL").await,
        text(&["complete"])
    );
    assert_eq!(
        null(
            "SELECT toString(relay_id) FROM bb.relay WHERE state IS NULL AND health IS NULL \
             AND state_reason IS NULL AND round_outcome IS NULL AND alias_of IS NULL AND relay_id = 2"
        )
        .await,
        text(&["2"]),
        "the URL with no log row"
    );
    assert_eq!(
        null("SELECT DISTINCT concat(method, ' ', toString(assumeNotNull(import_id))) FROM bb.presence_change WHERE import_id IS NOT NULL")
            .await,
        text(&["import 1"])
    );
    assert_eq!(
        null("SELECT toString(count()) FROM bb.presence_change WHERE import_id IS NULL").await,
        text(&["36"]),
        "what this installation noticed"
    );
    assert_eq!(
        null("SELECT DISTINCT toString(status) FROM bb.relay_check_latest WHERE reason IS NULL")
            .await,
        text(&["ok"])
    );
    assert_eq!(
        null(
            "SELECT concat(table_name, ' ', toString(kept_months), ' ', toString(moved_months)) FROM bb.derived_state \
             WHERE as_of IS NULL AND canon_removed IS NULL"
        )
        .await,
        text(&["kind_day ['1970-01-01','2040-01-01','2026-10-01'] ['2026-09-01']"])
    );
    assert_eq!(
        null("SELECT table_name FROM bb.derived_state WHERE canon_removed = 0").await,
        text(&["relay_day"]),
        "0 is the relay map before the first alias decision"
    );

    // 2026-12-01 is day 20,788: what vanished then is of that day, and one copy of E5 came on the 3rd
    assert_eq!(
        null("SELECT concat(relay, ' ', toString(seq), ' ', toString(insert_day)) FROM bb.presence_change \
              WHERE id LIKE 'e5%' AND insert_day <= '2026-12-01'").await,
        text(&["wss://live.example 0 2026-10-03"])
    );
    assert_eq!(
        null("SELECT concat(relay, ' ', toString(seq), ' ', toString(insert_day)) FROM bb.presence_change WHERE insert_day > '2026-12-01'")
            .await,
        text(&["wss://twin.example 0 2026-12-03"])
    );
    assert_eq!(
        null("SELECT concat(toString(countIf(insert_day <= '2026-10-31')), ' ', toString(countIf(insert_day > '2026-10-31'))) FROM bb.event")
            .await,
        text(&["1 18"])
    );
}

// Property: `bb.help` has one row for each view of `bb`, itself too, and no other (a view of the database `bigbrotr`
// that views of `bb` share is no view of `bb`); the family is `lookup` exactly for a view that takes parameters, and
// the row names those parameters with their types; the example of each row reads its view and runs as the user
// `reader`, on an empty record and on the fixture. Source of truth: `system.tables` of the engine (the views and their
// parameters).
#[tokio::test]
async fn help_lists_every_view() {
    let db = TempDb::new().await;
    crate::canon_loader(&db).await;
    let views: Vec<(String, String)> = db
        .clickhouse()
        .query(
            "SELECT name, arrayStringConcat(arraySort(arrayMap(p -> concat(p.1, ' ', p.2), \
             CAST(parameterized_view_parameters, 'Array(Tuple(String, String))'))), ', ') FROM system.tables \
             WHERE database = currentDatabase() AND engine = 'View' AND startsWith(name, 'bb_') ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap();
    type Row = (String, String, Option<String>, String, String, String);
    let help: Vec<Row> = db
        .clickhouse_as(&db.reader().await)
        .query(&fixture::views(
            &db,
            "SELECT view, toString(family), parameters, answers, cost, example FROM bb.help ORDER BY view",
        ))
        .fetch_all()
        .await
        .unwrap();
    let listed: Vec<(String, String)> = help
        .iter()
        .map(|(view, _, parameters, ..)| {
            let mut parameters: Vec<&str> = parameters.iter().flat_map(|p| p.split(", ")).collect();
            parameters.sort();
            let name = view.strip_prefix(&format!("{}.", db.name())).unwrap();
            (name.to_owned(), parameters.join(", "))
        })
        .collect();
    assert_eq!(listed, views);
    for filled in [false, true] {
        if filled {
            fixture::write(&db).await;
        }
        for (view, family, parameters, answers, cost, example) in &help {
            assert_eq!(family == "lookup", parameters.is_some(), "{view}");
            assert!(!answers.is_empty() && !cost.is_empty(), "{view}");
            assert!(example.contains(&format!(" FROM {view}")), "{example}");
            db.clickhouse_as(&db.reader().await)
                .query_raw(&format!("SELECT count() FROM ({example})"))
                .fetch_one::<u64>()
                .await
                .unwrap_or_else(|e| panic!("{example}: {e}"));
        }
    }
}
