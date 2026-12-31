//! The names, the types and the NULLs of the views of `bb`, and the list `bb.help` (docs/spec/data.md#views).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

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

/// The type of each column name, by the rule "Names and types" of the section: one name has one type in every view.
const TYPES: &[(&str, &str)] = &[
    ("a_in_b", "Float64"),
    ("absent_as_of", "Nullable(DateTime64(3))"),
    ("access", "String"),
    ("addresses", "UInt32"),
    ("addresses_cdn", "UInt32"),
    ("aged_lists", "UInt32"),
    ("algorithm", "UInt16"),
    ("alias_of", "Nullable(String)"),
    ("announced_not_checkable", "UInt64"),
    ("announced_not_served", "UInt64"),
    ("announced_not_served_share", "Nullable(Float64)"),
    ("announced_served", "UInt64"),
    ("answered", "UInt16"),
    ("answers", "String"),
    ("arrived_first", "UInt64"),
    ("arrived_live", "UInt64"),
    ("as_of", "Nullable(Date)"),
    ("asked", "Enum8"),
    ("asked_at", "DateTime64(3)"),
    ("audited", "UInt64"),
    ("author", "String"),
    ("authors", "UInt64"),
    ("b_in_a", "Float64"),
    ("back", "UInt64"),
    ("canon", "UInt32"),
    ("canon_removed", "Nullable(UInt32)"),
    ("cause", "Nullable(String)"),
    ("caused", "UInt64"),
    ("change", "Enum8"),
    ("checked_at", "DateTime64(3)"),
    ("checks", "UInt64"),
    ("claim", "Enum8"),
    ("claimed_absent_not_checkable", "UInt64"),
    ("claimed_absent_not_served", "UInt64"),
    ("claimed_absent_served", "UInt64"),
    ("claimed_absent_served_share", "Nullable(Float64)"),
    ("class", "Enum8"),
    ("content", "Nullable(String)"),
    ("coordinates", "UInt64"),
    ("ids_not_stored", "UInt64"),
    ("ids_stored", "UInt64"),
    ("marked_by_coordinate", "UInt64"),
    ("marked_by_id", "UInt64"),
    ("marked_by_vanish", "UInt64"),
    ("received_bytes", "UInt32"),
    ("received_bytes_max", "Nullable(UInt64)"),
    ("received_bytes_min", "Nullable(UInt64)"),
    ("converged", "Bool"),
    ("cost", "String"),
    ("count_by", "Enum8"),
    ("counted", "UInt32"),
    ("covered_s", "UInt32"),
    ("covered_share_a", "Nullable(Float64)"),
    ("covered_share_b", "Nullable(Float64)"),
    ("created_at", "UInt64"),
    ("d", "String"),
    ("dangling", "UInt32"),
    ("day", "Date"),
    ("days", "UInt16"),
    ("declarations", "Nullable(UInt64)"),
    ("declared", "Enum8"),
    ("declared_authors", "UInt64"),
    ("declared_events", "UInt64"),
    ("declared_share", "Nullable(Float64)"),
    ("delay_ms", "Nullable(Int64)"),
    ("deleted", "UInt64"),
    ("deletion_requested", "Nullable(Bool)"),
    ("dim", "String"),
    ("discovered_at", "DateTime64(3)"),
    ("discovered_source", "String"),
    ("doc", "Nullable(String)"),
    ("doc_norm", "Nullable(String)"),
    ("edges", "UInt64"),
    ("ended", "DateTime64(3)"),
    ("epoch", "UInt32"),
    ("events", "UInt64"),
    ("events_a", "UInt64"),
    ("events_b", "UInt64"),
    ("events_cum", "UInt64"),
    ("events_live", "UInt64"),
    ("events_max", "Nullable(UInt64)"),
    ("events_min", "Nullable(UInt64)"),
    ("events_on_relays", "UInt64"),
    ("example", "String"),
    ("expected", "UInt64"),
    ("expired", "Bool"),
    ("facet", "String"),
    ("failed", "UInt16"),
    ("family", "Enum8"),
    ("first_created_at", "UInt64"),
    ("first_insert_day", "Date"),
    ("first_seen", "DateTime64(3)"),
    ("floor", "UInt32"),
    ("followed", "String"),
    ("follower", "String"),
    ("followers", "UInt32"),
    ("from_ms", "UInt64"),
    ("from_s", "Nullable(UInt64)"),
    ("gone_events", "UInt64"),
    ("health", "Nullable(Enum8)"),
    ("horizon_s", "Int64"),
    ("id", "String"),
    ("implausible", "UInt64"),
    ("import_id", "Nullable(UInt16)"),
    ("in_no_other", "UInt64"),
    ("insert_day", "Date"),
    ("insert_days", "UInt64"),
    ("insert_month", "Nullable(Date)"),
    ("invalid", "UInt64"),
    ("jaccard", "Float64"),
    ("k_band", "UInt8"),
    ("kept_months", "Array(Date)"),
    ("key", "String"),
    ("keys_max", "Nullable(UInt64)"),
    ("keys_min", "Nullable(UInt64)"),
    ("kind", "UInt16"),
    ("kind_list", "String"),
    ("kinds", "Array(UInt16)"),
    ("kinds_skipped", "Array(Tuple(first UInt16, last UInt16))"),
    ("l1", "Float64"),
    ("last_created_at", "UInt64"),
    ("last_seen", "Nullable(DateTime64(3))"),
    ("late", "Enum8"),
    ("level", "Enum8"),
    ("limited", "UInt16"),
    ("list_id", "String"),
    ("listed", "UInt32"),
    ("low_coverage", "Nullable(Bool)"),
    ("marker", "Nullable(String)"),
    ("max_score", "Float64"),
    ("method", "String"),
    ("metric", "String"),
    ("missing_share", "Nullable(Float64)"),
    ("moved_months", "Array(Date)"),
    ("month", "Date"),
    ("ms", "Nullable(UInt32)"),
    ("msat", "UInt64"),
    ("muted", "String"),
    ("muter", "String"),
    ("name", "Nullable(String)"),
    ("network", "Enum8"),
    ("nip", "Nullable(String)"),
    ("nodes", "UInt32"),
    ("none_left", "UInt64"),
    ("not_audited", "UInt64"),
    ("notes", "UInt64"),
    ("observed_at", "DateTime64(3)"),
    ("on_one_relay", "Nullable(UInt64)"),
    ("one_relay", "UInt64"),
    ("one_relay_share", "Float64"),
    ("open_ok", "UInt16"),
    ("open_p50_ms", "Nullable(UInt32)"),
    ("open_values", "UInt64"),
    ("outcome", "Enum8"),
    ("p50_from_ms", "UInt64"),
    ("p50_from_s", "Nullable(UInt64)"),
    ("p50_msat", "Nullable(UInt64)"),
    ("p50_to_ms", "UInt64"),
    ("p50_to_s", "Nullable(UInt64)"),
    ("p95_from_ms", "UInt64"),
    ("p95_from_s", "Nullable(UInt64)"),
    ("p95_to_ms", "UInt64"),
    ("p95_to_s", "Nullable(UInt64)"),
    ("parameters", "Nullable(String)"),
    ("passes", "UInt16"),
    ("period", "Enum8"),
    ("position", "UInt32"),
    ("presence", "String"),
    ("proof", "String"),
    ("pubkey", "String"),
    ("pubkey_prefix", "String"),
    ("quotes", "UInt64"),
    ("rank", "UInt8"),
    ("rank_run", "Nullable(UInt32)"),
    ("ranked", "Nullable(UInt64)"),
    ("reachable_s", "UInt64"),
    ("reachable_share", "Nullable(Float64)"),
    ("reactions", "UInt64"),
    ("reactions_recd", "UInt64"),
    ("read_authors", "Nullable(UInt64)"),
    ("read_ok", "UInt16"),
    ("read_p50_ms", "Nullable(UInt32)"),
    ("read_values", "UInt64"),
    ("reason", "Nullable(String)"),
    ("receipts", "UInt64"),
    ("receiver_signed_count", "UInt64"),
    ("receiver_signed_msat", "UInt64"),
    ("reference", "Enum8"),
    ("refused", "UInt16"),
    ("refused_or_never", "UInt64"),
    ("refused_s", "UInt64"),
    ("relay", "String"),
    ("relay_a", "String"),
    ("relay_b", "String"),
    ("relay_events", "UInt64"),
    ("relay_id", "UInt32"),
    ("relays", "UInt32"),
    ("relays_collected", "Nullable(UInt64)"),
    ("relays_covered", "Nullable(UInt64)"),
    ("relays_from", "UInt8"),
    ("relays_mean", "Float64"),
    ("relays_p50", "UInt32"),
    ("relays_p90", "UInt32"),
    ("removed", "UInt64"),
    ("repeated", "UInt64"),
    ("replies", "UInt64"),
    ("reports_recd", "UInt64"),
    ("reports_sent", "UInt64"),
    ("reposts", "UInt64"),
    ("retention", "UInt64"),
    ("round_outcome", "Nullable(Enum8)"),
    ("rounds", "UInt16"),
    ("run", "UInt32"),
    ("scope", "Nullable(String)"),
    ("score", "Float64"),
    ("seeds", "Array(String)"),
    ("seeds_hash", "String"),
    ("self_count", "UInt64"),
    ("self_msat", "UInt64"),
    ("service_key", "Nullable(String)"),
    ("session", "UInt64"),
    ("sessions", "UInt64"),
    ("share_cum", "Float64"),
    ("shared", "UInt64"),
    ("sig", "Nullable(String)"),
    ("signer", "String"),
    ("software", "Nullable(String)"),
    ("start", "Date"),
    ("started", "DateTime64(3)"),
    ("state", "Nullable(Enum8)"),
    ("state_reason", "Nullable(String)"),
    ("status", "Enum8"),
    ("statuses", "Map(String, UInt32)"),
    ("still_announced", "UInt64"),
    ("still_served", "UInt64"),
    ("superseded", "UInt64"),
    ("t_from", "UInt64"),
    ("t_min", "UInt64"),
    ("t_to", "UInt64"),
    ("table_name", "String"),
    ("tags", "Array(Array(String))"),
    ("tags_known", "Bool"),
    ("target", "String"),
    ("target_type", "Enum8"),
    ("to_ms", "UInt64"),
    ("to_s", "UInt64"),
    ("told", "UInt64"),
    ("top10", "Nullable(UInt64)"),
    ("top100", "Nullable(UInt64)"),
    ("top1000", "Nullable(UInt64)"),
    ("type", "Enum8"),
    ("under_ms", "UInt32"),
    ("unexplained", "UInt64"),
    ("unexplained_audited", "UInt64"),
    ("unexplained_share", "Nullable(Float64)"),
    ("unknown", "UInt16"),
    ("updated", "DateTime64(3)"),
    ("unknown_s", "UInt64"),
    ("unreachable_s", "UInt64"),
    ("url", "String"),
    ("uses", "UInt64"),
    ("value", "Nullable(String)"),
    ("value_max", "Nullable(UInt64)"),
    ("value_min", "Nullable(UInt64)"),
    ("vanish_requested", "Nullable(Bool)"),
    ("vanish_requests", "UInt64"),
    ("version", "Nullable(String)"),
    ("versions", "UInt64"),
    ("view", "String"),
    ("weighted_share", "Nullable(Float64)"),
    ("window_month", "Date"),
    ("window_s", "UInt32"),
    ("write_authors", "Nullable(UInt64)"),
    ("write_ok", "UInt16"),
    ("written_at", "DateTime64(3)"),
    ("zaps", "UInt64"),
];

/// The columns of a view whose type is not the one of `TYPES`: the state of a derived table is never missing, the id of
/// a session is its number, an open session has no end, and `bb.session` keeps the enums of its table; the content of a
/// day is a sum, and so are the unknown targets and the unknown receipts of a month; only imports brought the events of
/// some relays; a key can have reactions and no event; a list itself has a row, and the newest list has no end; the
/// removals of a month are counts, a census counts in one of two scopes, and a declared retention is the text of a
/// document; a value left out of a facet has no number of events; a group of `author_volume_month` has one of its three
/// names; a headline has a name and a number.
const OTHER_TYPES: &[(&str, &str, &str)] = &[
    ("arrival_spread", "events", "Int64"),
    ("author_counts", "first_created_at", "Nullable(UInt64)"),
    ("author_volume_month", "kind", "Nullable(UInt16)"),
    ("author_volume_month", "family", "Nullable(String)"),
    ("author_volume_month", "scope", "Enum8"),
    ("deletion_compliance", "unknown", "UInt64"),
    ("derived_state", "state", "Enum8"),
    ("facet_day", "events", "Nullable(UInt64)"),
    ("facet_month", "events", "Nullable(UInt64)"),
    ("follow_span", "followed", "Nullable(String)"),
    ("follow_span", "t_to", "Nullable(UInt64)"),
    ("gone_month", "expired", "UInt64"),
    ("headline_log", "name", "String"),
    ("headline_log", "start", "Nullable(Date)"),
    ("headline_log", "value", "Float64"),
    ("holder_month", "notes", "Nullable(UInt64)"),
    ("holder_month", "position", "Nullable(UInt32)"),
    ("kind_day", "received_bytes", "UInt64"),
    ("kind_day", "family", "String"),
    ("rank", "first_created_at", "Nullable(UInt64)"),
    ("relay_census_day", "scope", "Enum8"),
    ("relay_removal_month", "expired", "UInt64"),
    ("relay_span", "first_seen", "Nullable(DateTime64(3))"),
    ("retention_horizon", "declared", "Nullable(String)"),
    ("retention", "kind", "Nullable(UInt16)"),
    ("retention_horizon", "kind", "Nullable(UInt16)"),
    ("seen_day", "received_bytes", "UInt64"),
    ("selective_absence", "removed", "Nullable(UInt64)"),
    ("selective_absence_author", "removed", "Nullable(UInt64)"),
    ("session", "id", "UInt64"),
    ("session", "access", "Enum8"),
    ("session", "method", "Enum8"),
    ("session", "ended", "Nullable(DateTime64(3))"),
    ("write_relay_span", "url", "Nullable(String)"),
    ("write_relay_span", "relay", "Nullable(String)"),
    ("write_relay_span", "t_to", "Nullable(UInt64)"),
    ("zap_signer_month", "unknown", "UInt64"),
];

/// Values for the parameters of each lookup view.
const ARGS: &[(&str, &str)] = &[
    ("event_by_id", "(id = '00')"),
    ("sightings_of", "(id = '00')"),
    ("events_of", "(author = '00', kinds = [])"),
    ("feed", "(kind = 1)"),
    ("tagged", "(name = 't', value = 'x')"),
    ("coverage", "(relay = 'x', method = 'req', access = 'anon')"),
    (
        "presence",
        "(relay = 'x', id = '00', at = '2026-12-01 00:00:00.000')",
    ),
    ("presence_of", "(id = '00', at = '2026-12-01 00:00:00.000')"),
    ("relay_reach", "(days = 30)"),
    ("relay_day", "(relay = 'x')"),
    ("relay_kind_month", "(relay = 'x')"),
    ("relay_health_day", "(relay = 'x')"),
];

/// `ty` with the values of an enum left out: `Nullable(Enum8('a' = 1))` is `Nullable(Enum8)`.
fn without_values(ty: &str) -> String {
    match ty.split_once("Enum8(") {
        Some(("", _)) => "Enum8".to_owned(),
        Some((before, _)) => format!("{before}Enum8)"),
        None => ty.to_owned(),
    }
}

fn section_of_views() -> String {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/data.md");
    let data = std::fs::read_to_string(data).unwrap();
    let section = data.split("<a id=\"views\"></a>").nth(1).unwrap();
    section.split("<a id=").next().unwrap().to_owned()
}

/// The columns that the table of docs/spec/data.md#views gives each view of `built`. A row of another view, and a
/// row that adds the columns of a later release (`gains`), are left out. `bb.session` has the columns of the table
/// `sessions` that are not computed from another one, with `url` and `relay_id` for `relay`.
fn specified(
    section: &str,
    built: &BTreeSet<String>,
    sessions: &[String],
) -> BTreeMap<String, Vec<String>> {
    let quoted = |cell: &str| -> Vec<String> {
        cell.split('`')
            .skip(1)
            .step_by(2)
            .flat_map(|list| list.split(", "))
            .map(str::to_owned)
            .collect()
    };
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in section.lines().filter(|l| l.starts_with("| `bb.")) {
        let cells: Vec<&str> = line.trim_matches('|').split(" | ").map(str::trim).collect();
        let views = quoted(cells[0]);
        let name = |v: &str| v["bb.".len()..].split('(').next().unwrap().to_owned();
        if cells[2].starts_with("gains") {
            continue;
        }
        // the first list of the cell: what follows in brackets explains a column
        let columns = match cells[2] {
            "as `bb.event`" => out["event"].clone(),
            cell if cell.starts_with("the columns of `sessions`") => {
                let mut columns = sessions.to_vec();
                columns.retain(|c| c != "ins");
                let at = columns.iter().position(|c| c == "relay").unwrap();
                columns.splice(at..=at, ["url".to_owned(), "relay_id".to_owned()]);
                columns
            }
            cell => quoted(cell.split(" (").next().unwrap()),
        };
        for view in views.iter().filter(|v| v.starts_with("bb.")) {
            if built.contains(&name(view)) {
                out.insert(name(view), columns.clone());
            }
        }
    }
    out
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
            let args = ARGS.iter().find(|(v, _)| *v == view).unwrap().1;
            type Describe = (String, String, String, String, String, String, String);
            let rows: Vec<Describe> = db
                .clickhouse_as(&db.reader().await)
                .query(&fixture::views(
                    db,
                    &format!("DESCRIBE (SELECT * FROM bb.{view}{args})"),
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

// Property: each view has the columns that the table of the specification lists, in that order, each with the type
// that its name has in every view, and no column has a name that DuckDB, the engine of the same views over an export,
// refuses without quotes. Source of truth: the table of docs/spec/data.md#views, the types above, written from the
// rules under it, and the keyword list of DuckDB 2.0.1.
#[tokio::test]
async fn views_have_vocabulary_names() {
    let db = TempDb::new().await;
    let migrated = migrated(&db).await;
    let built: BTreeSet<String> = migrated.keys().cloned().collect();
    let names: BTreeMap<String, Vec<String>> = migrated
        .iter()
        .map(|(view, columns)| (view.clone(), columns.iter().map(|c| c.0.clone()).collect()))
        .collect();
    let sessions: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT name FROM system.columns WHERE database = currentDatabase() AND table = 'sessions' \
               AND default_kind != 'MATERIALIZED' ORDER BY position",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(names, specified(&section_of_views(), &built, &sessions));

    let refused: BTreeSet<&str> = DUCKDB_WORDS.split_whitespace().collect();
    for (view, columns) in &migrated {
        for (column, ty) in columns {
            assert!(!refused.contains(column.as_str()), "bb.{view}.{column}");
            let other = OTHER_TYPES
                .iter()
                .find(|(v, c, _)| v == view && c == column);
            let of_name = TYPES.iter().find(|(c, _)| c == column).map(|t| t.1);
            match other.map(|t| t.2).or(of_name) {
                Some(want) => assert_eq!(without_values(ty), want, "bb.{view}.{column}"),
                // the counts of a session, which no other view has
                None => assert_eq!(view, "session", "bb.{view}.{column} has no type here"),
            }
        }
    }
}

// Property: a view gives NULL where a value is missing, never 0, '' or the year 1970: `ended` and `remote_ids` of an
// open `req` session, `compared` of a session that is no audit, `state`, `health`, `state_reason` and `alias_of` of a
// URL with no log row, `import_id` of a sighting of this installation, `reason` of a check that is ok, `canon_removed`
// with no removed month and `as_of` of a table with no day; the value stands where there is one. `insert_day <=
// '2026-12-01'` selects by date with no cast, on both sides of the day. Source of truth: the fixture (sessions 25 and
// 71 are open, relay 2 has no log row, one import sighting; 20,788 is 2026-12-01) and the rule "No sentinel" of
// docs/spec/data.md#views.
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
        null("SELECT toString(id) FROM bb.session WHERE ended IS NULL ORDER BY id").await,
        text(&["25", "71"]),
        "the open sessions"
    );
    assert_eq!(
        null("SELECT DISTINCT toString(method) FROM bb.session WHERE remote_ids IS NOT NULL").await,
        text(&["neg"])
    );
    db.clickhouse()
        .query("INSERT INTO sessions (id, relay, method, status, compared) VALUES (900, 1, 'neg', 'ok', 5)")
        .execute()
        .await
        .unwrap();
    assert_eq!(
        null("SELECT concat(toString(id), ' ', toString(assumeNotNull(compared))) FROM bb.session WHERE compared IS NOT NULL").await,
        text(&["900 5"]),
        "the audits"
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
        null("SELECT DISTINCT concat(method, ' ', toString(assumeNotNull(import_id))) FROM bb.sighting WHERE import_id IS NOT NULL")
            .await,
        text(&["import 1"])
    );
    assert_eq!(
        null("SELECT toString(count()) FROM bb.sighting WHERE import_id IS NULL").await,
        text(&["9"]),
        "the sightings of this installation"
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

    // 2026-12-01 is day 20,788: INS_OLD, the day of the old sighting of E5, is before it; INS and INS_NEW are after it
    assert_eq!(
        null("SELECT concat(relay, ' ', toString(insert_day)) FROM bb.sighting WHERE insert_day <= '2026-12-01'").await,
        text(&["wss://a.example 2026-09-04"])
    );
    assert_eq!(
        null("SELECT toString(count()) FROM bb.event WHERE insert_day > '2026-12-01'").await,
        text(&["7"])
    );
    assert_eq!(
        null("SELECT toString(count()) FROM bb.event WHERE insert_day <= '2026-12-01'").await,
        text(&["1"])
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
