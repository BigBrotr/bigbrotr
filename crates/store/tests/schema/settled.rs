//! The DDL in code (docs/spec/data.md#fold, docs/spec/code.md#migrations): the migrated tables equal the DDL of
//! docs/spec/data.md, and two rules of the model hold on real rows (`src` in the key of `sightings`, the relay map at
//! read time).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use bigbrotr_replay::cases::Cases;
use bigbrotr_store::migrations::{Target, statements};
use bigbrotr_store::testkit::TempDb;

use crate::statistics::{BESIDE_QUESTIONS, QUESTIONS, REACH, STATISTICS, V08, V010, WORKING};

/// One table as `system.tables`, `system.columns` and `system.data_skipping_indices` give it.
struct Table {
    /// The engine with its arguments: `ReplacingMergeTree(ver)`.
    engine: String,
    sorting_key: String,
    primary_key: String,
    partition_key: String,
    /// The `SETTINGS` of the table, name to value: index granularity, fsync, storage policy, merges.
    settings: BTreeMap<String, String>,
    /// Data skipping index name to `type expression granularity`.
    indexes: BTreeMap<String, String>,
    columns: BTreeMap<String, Column>,
}

struct Column {
    /// The type with the enum values.
    ty: String,
    /// The default kind and expression; for `ver` of `events` the version rule.
    kind: String,
    expression: String,
    /// `CODEC(...)`, or empty for the default.
    codec: String,
}

/// Every table of `database`, read from the engine. A dictionary is no table, nor is a view that writes one:
/// [`wholes`] reads them. Another view holds no row: its contract is data.md#views, which the view tests check.
async fn tables(ch: &clickhouse::Client, database: &str) -> BTreeMap<String, Table> {
    let rows: Vec<(String, String, String, String, String, String)> = ch
        .query(
            "SELECT name, engine, engine_full, sorting_key, primary_key, partition_key FROM system.tables \
             WHERE database = ? AND engine NOT IN ('Dictionary', 'View', 'MaterializedView')",
        )
        .bind(database)
        .fetch_all()
        .await
        .unwrap();
    let mut out: BTreeMap<String, Table> = rows
        .into_iter()
        .map(
            |(name, engine, full, sorting_key, primary_key, partition_key)| {
                let settings = full
                    .rsplit_once(" SETTINGS ")
                    .map(|(_, s)| {
                        s.split(", ")
                            .filter_map(|kv| kv.split_once(" = "))
                            .map(|(k, v)| (k.to_owned(), v.to_owned()))
                            .collect()
                    })
                    .unwrap_or_default();
                let table = Table {
                    engine: engine_with_arguments(&engine, &full),
                    sorting_key,
                    primary_key,
                    partition_key,
                    settings,
                    indexes: BTreeMap::new(),
                    columns: BTreeMap::new(),
                };
                (name, table)
            },
        )
        .collect();
    let columns: Vec<(String, String, String, String, String, String)> = ch
        .query(
            "SELECT table, name, type, default_kind, default_expression, compression_codec \
             FROM system.columns WHERE database = ?",
        )
        .bind(database)
        .fetch_all()
        .await
        .unwrap();
    for (table, name, ty, kind, expression, codec) in columns {
        if let Some(t) = out.get_mut(&table) {
            let column = Column {
                ty,
                kind,
                expression,
                codec,
            };
            t.columns.insert(name, column);
        }
    }
    let indexes: Vec<(String, String, String)> = ch
        .query(
            "SELECT table, name, concat(type_full, ' ', expr, ' ', toString(granularity)) \
             FROM system.data_skipping_indices WHERE database = ?",
        )
        .bind(database)
        .fetch_all()
        .await
        .unwrap();
    for (table, name, index) in indexes {
        if let Some(t) = out.get_mut(&table) {
            t.indexes.insert(name, index);
        }
    }
    out
}

/// Every dictionary and every view that writes a table of `database`: name to its `CREATE` as the engine writes it, with
/// the database name taken out, so two databases compare.
async fn wholes(ch: &clickhouse::Client, database: &str) -> BTreeMap<String, String> {
    let rows: Vec<(String, String)> = ch
        .query(
            "SELECT name, create_table_query FROM system.tables WHERE database = ? \
             AND engine IN ('Dictionary', 'MaterializedView')",
        )
        .bind(database)
        .fetch_all()
        .await
        .unwrap();
    rows.into_iter()
        .map(|(name, sql)| (name, sql.replace(&format!("{database}."), "")))
        .collect()
}

/// `ReplacingMergeTree(ver)` from `engine` and `engine_full`, which goes on with the keys and the settings.
fn engine_with_arguments(engine: &str, full: &str) -> String {
    let rest = full.strip_prefix(engine).unwrap_or("");
    if !rest.starts_with('(') {
        return engine.to_owned();
    }
    let mut depth = 0;
    for (i, c) in rest.char_indices() {
        depth += match c {
            '(' => 1,
            ')' => -1,
            _ => 0,
        };
        if depth == 0 {
            return format!("{engine}{}", &rest[..=i]);
        }
    }
    full.to_owned()
}

/// Object name to its `CREATE TABLE bigbrotr.<name>`, or that of a dictionary or a materialized view, in the `sql`
/// blocks of `md`, with `bigbrotr.` left for [`Target::statement`] to replace, as `migrate` does.
fn data_md_objects(md: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for block in md.split("```sql").skip(1) {
        let block = block.split("```").next().unwrap_or("");
        for statement in statements(block) {
            for head in [
                "CREATE TABLE bigbrotr.",
                "CREATE DICTIONARY bigbrotr.",
                "CREATE MATERIALIZED VIEW bigbrotr.",
            ] {
                let Some(at) = statement.find(head) else {
                    continue;
                };
                let ddl = &statement[at..];
                let name: String = ddl[head.len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                out.insert(name, ddl.to_owned());
            }
        }
    }
    out
}

/// Each key whose value differs between `migrated` and `spec`, as `<name>: <what> <a> in the migrated table, <b> in data.md`;
/// a value on one side only is shown as `none`.
fn compare_maps(
    out: &mut Vec<String>,
    name: &str,
    what: &str,
    migrated: &BTreeMap<String, String>,
    spec: &BTreeMap<String, String>,
) {
    for key in migrated.keys().chain(spec.keys()).collect::<BTreeSet<_>>() {
        let (m, s) = (migrated.get(key), spec.get(key));
        if m != s {
            let (m, s) = (
                m.map_or("none", String::as_str),
                s.map_or("none", String::as_str),
            );
            out.push(format!(
                "{name}: {what} {key}: {m} in the migrated table, {s} in data.md"
            ));
        }
    }
}

/// Every difference between the tables, dictionaries and kept views of the migrated `db` and their DDL in `md`, one line each,
/// naming the table and the column. The DDL of `md` is built in the empty pair `spec_db`, so the engine reads both
/// texts the same way. Compared: the engine with its arguments, the sorting key, the primary key, the partition
/// expression, the settings (index granularity, fsync, storage policy, merges), the data skipping indexes, and per
/// column the type (with the enum values), the default and the codec; a dictionary and a view by the whole definition. A column of
/// `md` with a `DEFAULT` that the migrated table lacks is an additive column of a later stage, not built yet. With
/// `changed_from`, only the objects whose text differs between it and `md` are built and compared.
async fn differences(
    db: &TempDb,
    spec_db: &TempDb,
    md: &str,
    changed_from: Option<&str>,
) -> Vec<String> {
    let mut migrated = tables(db.clickhouse(), db.name()).await;
    let mut migrated_wholes = wholes(db.clickhouse(), db.name()).await;
    let ddl = data_md_objects(md);
    if let Some(from) = changed_from.map(data_md_objects) {
        migrated.retain(|name, _| ddl.get(name) != from.get(name));
        migrated_wholes.retain(|name, _| ddl.get(name) != from.get(name));
    }
    let mut out = Vec::new();
    for name in migrated.keys().chain(migrated_wholes.keys()) {
        match ddl.get(name) {
            None => out.push(format!("{name}: no CREATE bigbrotr.{name} in data.md")),
            Some(sql) => {
                let sql = Target::of(spec_db.store().clickhouse())
                    .await
                    .unwrap()
                    .statement(sql);
                if let Err(e) = spec_db.clickhouse().query_raw(&sql).execute().await {
                    out.push(format!("{name}: the DDL of data.md does not run: {e}"));
                }
            }
        }
    }
    let spec = tables(spec_db.clickhouse(), spec_db.name()).await;
    let spec_wholes = wholes(spec_db.clickhouse(), spec_db.name()).await;
    for (name, m) in &migrated_wholes {
        if let Some(s) = spec_wholes.get(name).filter(|s| *s != m) {
            out.push(format!(
                "{name}: {m} in the migrated engine, {s} in data.md"
            ));
        }
    }
    for (name, m) in &migrated {
        let Some(s) = spec.get(name) else {
            continue;
        };
        for (what, mv, sv) in [
            ("engine", &m.engine, &s.engine),
            ("sorting key", &m.sorting_key, &s.sorting_key),
            ("primary key", &m.primary_key, &s.primary_key),
            ("partition expression", &m.partition_key, &s.partition_key),
        ] {
            if mv != sv {
                out.push(format!(
                    "{name}: {what} {mv} in the migrated table, {sv} in data.md"
                ));
            }
        }
        compare_maps(&mut out, name, "setting", &m.settings, &s.settings);
        compare_maps(&mut out, name, "index", &m.indexes, &s.indexes);
        for (column, mc) in &m.columns {
            match s.columns.get(column) {
                None => out.push(format!("{name}.{column}: a column that data.md lacks")),
                Some(sc) => {
                    if mc.ty != sc.ty {
                        out.push(format!(
                            "{name}.{column}: type {} in the migrated table, {} in data.md",
                            mc.ty, sc.ty
                        ));
                    }
                    if (&mc.kind, &mc.expression) != (&sc.kind, &sc.expression) {
                        out.push(format!(
                            "{name}.{column}: default '{} {}' in the migrated table, '{} {}' in data.md",
                            mc.kind, mc.expression, sc.kind, sc.expression
                        ));
                    }
                    if mc.codec != sc.codec {
                        out.push(format!(
                            "{name}.{column}: codec '{}' in the migrated table, '{}' in data.md",
                            mc.codec, sc.codec
                        ));
                    }
                }
            }
        }
        for (column, sc) in &s.columns {
            if !m.columns.contains_key(column) && sc.kind != "DEFAULT" {
                out.push(format!(
                    "{name}.{column}: a column of data.md that the migrated table lacks"
                ));
            }
        }
    }
    out
}

/// The DDL of the spec: docs/spec/data.md, then docs/spec/statistics.md, which holds `derived_state`
/// (statistics.md#checkpoint).
fn spec_md() -> String {
    ["data.md", "statistics.md"]
        .map(|f| {
            std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../docs/spec")
                    .join(f),
            )
            .unwrap()
        })
        .concat()
}

/// The tables, the dictionary and the column that the v0.3 migrations add. Source of truth: the release lines of
/// docs/spec/data.md (#locators, #canonical, #samples, #small-record, #sessions, #relays, #census-tables,
/// #census-derived) and of docs/spec/statistics.md#checkpoint.
const V03: [&str; 15] = [
    "by_author",
    "by_time",
    "canon",
    "checks",
    "derived_state",
    "hosts",
    "kind_lists",
    "prune_keys",
    "prune_log",
    "relay_canon",
    "relay_latest",
    "relay_state_log",
    "rounds",
    "samples",
    "sessions.missing_known",
];

/// The tables of v0.4 beside the statistics and working tables. Source of truth: the release lines of
/// docs/spec/data.md (#transitions, #small-record, #locators).
const V04: [&str; 5] = [
    "by_arrival",
    "imports",
    "prune_kept",
    "prune_stats",
    "retention",
];

/// The tables and the column of v0.5 beside the statistics tables. Source of truth: the release lines of
/// docs/spec/data.md (#sessions, #transitions, #census-tables, #census-derived).
const V05: [&str; 7] = [
    "alias_tests",
    "certs",
    "docs",
    "ip_info",
    "relay_health_day",
    "sessions.compared",
    "transitions",
];

// Property: the tables and dictionaries that the migrations build equal their DDL in the spec: engine, keys, partition
// expression, settings, skipping indexes, every column with its type, enum values, default and codec, and the
// dictionary whole; and every object of v0.3, v0.4 and v0.5 and every statistics table of v0.8 and v0.10 is there. The PostgreSQL tables and sequences equal the
// PostgreSQL block of docs/spec/data.md#postgresql: every column with its type, default, null rule and identity, their
// order, every check, key, foreign key and index, every sequence; and every v0.3 table, the two relay_status columns,
// the samples columns of epoch_journal, the sequence import_id and the table open_epoch of v0.4, the two tables of
// own events of v0.5 and the sequence rank_run of v0.10 are there. Source of truth: the `CREATE TABLE bigbrotr.*` and `CREATE DICTIONARY bigbrotr.*`
// blocks of docs/spec/data.md and statistics.md, and the PostgreSQL block, built by their engines in a pair of their
// own and read from the catalog. A copy of the spec with a type, codec, partition, setting, key, check, default, null
// rule, column order, sequence and dictionary source changed gives exactly the lines of those items: a case is one
// change, all of them in the one copy.
#[tokio::test]
async fn tables_match_data_md() {
    let db = TempDb::new().await;
    let md = spec_md();
    let same = TempDb::unmigrated().await;
    let mut t = Cases::default();
    t.case("ClickHouse, the spec as it is");
    let none = Vec::<String>::new();
    t.eq(differences(&db, &same, &md, None).await, none.clone());

    let objects: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT name FROM system.tables WHERE database = currentDatabase() \
             UNION ALL SELECT concat(table, '.', name) FROM system.columns WHERE database = currentDatabase()",
        )
        .fetch_all()
        .await
        .unwrap();
    let built = [
        &V03[..],
        &V04,
        &V05,
        &STATISTICS,
        &WORKING,
        &QUESTIONS,
        &BESIDE_QUESTIONS,
        &V08,
        &V010,
        &[REACH],
    ]
    .concat();
    for name in built {
        t.ok(
            objects.iter().any(|o| o == name),
            format!("{name} is not migrated"),
        );
    }

    let planted = [
        (
            "  src        UInt16          CODEC(ZSTD(1)),",
            "  src        UInt32          CODEC(ZSTD(1)),",
            &["sightings.src: type UInt16 in the migrated table, UInt32 in data.md"][..],
        ),
        (
            "  session    UInt64          CODEC(ZSTD(3)),",
            "  session    UInt64          CODEC(ZSTD(1)),",
            &[
                "samples.session: codec 'CODEC(ZSTD(3))' in the migrated table, 'CODEC(ZSTD(1))' in data.md",
            ],
        ),
        (
            "PARTITION BY toYYYYMM(asked_at)",
            "PARTITION BY toYYYYMMDD(asked_at)",
            &[
                "samples: partition expression toYYYYMM(asked_at) in the migrated table, toYYYYMMDD(asked_at) in \
                 data.md",
            ],
        ),
        (
            "ORDER BY (kind, created_at, id8, pk4)\nSETTINGS index_granularity = 1024",
            "ORDER BY (kind, created_at, id8, pk4)\nSETTINGS index_granularity = 2048",
            &["by_time: setting index_granularity: 1024 in the migrated table, 2048 in data.md"],
        ),
        (
            "ORDER BY (relay, version)   -- every version stays",
            "ORDER BY relay   -- every version stays",
            &[
                "relay_canon: sorting key relay, version in the migrated table, relay in data.md",
                "relay_canon: primary key relay, version in the migrated table, relay in data.md",
            ],
        ),
        (
            "  missing_known UInt64 DEFAULT 0 CODEC(LZ4)",
            "  missing_known UInt64 DEFAULT 0 CODEC(ZSTD(1))",
            &[
                "sessions.missing_known: codec 'CODEC(LZ4)' in the migrated table, 'CODEC(ZSTD(1))' in data.md",
            ],
        ),
        (
            "               'unsupported' = 27, 'no-name' = 28) CODEC(LZ4),",
            "               'unsupported' = 27, 'no-name' = 29) CODEC(LZ4),",
            &[
                "checks.reason: type Enum8('' = 0, 'timeout' = 1, 'dns' = 2, 'port-closed' = 3, 'unreachable' = 4, \
                 'tls' = 5, 'http' = 6, 'protocol' = 7, 'auth-required' = 8, 'payment-required' = 9, 'pow' = 10, \
                 'restricted' = 11, 'blocked' = 12, 'rate-limited' = 13, 'invalid' = 14, 'duplicate' = 15, \
                 'error' = 16, 'disabled' = 17, 'not-applicable' = 18, 'no-database' = 19, 'dependency' = 20, \
                 'monitor' = 21, 'missing' = 22, 'replaced' = 23, 'after-auth' = 24, 'blocked-address' = 25, \
                 'mute' = 26, 'unsupported' = 27, 'no-name' = 28) in the migrated table, Enum8('' = 0, 'timeout' = 1, 'dns' = 2, \
                 'port-closed' = 3, 'unreachable' = 4, 'tls' = 5, 'http' = 6, 'protocol' = 7, 'auth-required' = 8, \
                 'payment-required' = 9, 'pow' = 10, 'restricted' = 11, 'blocked' = 12, 'rate-limited' = 13, \
                 'invalid' = 14, 'duplicate' = 15, 'error' = 16, 'disabled' = 17, 'not-applicable' = 18, \
                 'no-database' = 19, 'dependency' = 20, 'monitor' = 21, 'missing' = 22, 'replaced' = 23, \
                 'after-auth' = 24, 'blocked-address' = 25, 'mute' = 26, 'unsupported' = 27, 'no-name' = 29) in data.md",
            ],
        ),
        (
            "PARTITION BY toYYYYMM(at)",
            "PARTITION BY toYYYYMMDD(at)",
            &[
                "checks: partition expression toYYYYMM(at) in the migrated table, toYYYYMMDD(at) in data.md",
            ],
        ),
        (
            "  vantage_asn Nullable(UInt32) CODEC(LZ4), ",
            "  vantage_asn Nullable(UInt32) CODEC(ZSTD(1)), ",
            &[
                "rounds.vantage_asn: codec 'CODEC(LZ4)' in the migrated table, 'CODEC(ZSTD(1))' in data.md",
            ],
        ),
        (
            "-- 0 when not from a census round\n) ENGINE = MergeTree ORDER BY (relay, at)",
            "-- 0 when not from a census round\n) ENGINE = MergeTree ORDER BY (relay, round)",
            &[
                "relay_state_log: sorting key relay, at in the migrated table, relay, round in data.md",
                "relay_state_log: primary key relay, at in the migrated table, relay, round in data.md",
            ],
        ),
        (
            "ORDER BY (relay, host, type, port)\nSETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived'",
            "ORDER BY (relay, host, type, port)\nSETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'record'",
            &[
                "relay_latest: setting storage_policy: 'derived' in the migrated table, 'record' in data.md",
            ],
        ),
        (
            "  bytes UInt64,           -- sum of content_len",
            "  bytes UInt32,           -- sum of content_len",
            &["kind_day.bytes: type UInt64 in the migrated table, UInt32 in data.md"],
        ),
        (
            "ENGINE = MergeTree PARTITION BY month ORDER BY (r1, month, r2)",
            "ENGINE = MergeTree ORDER BY (r1, month, r2)",
            &["overlap: partition expression month in the migrated table,  in data.md"],
        ),
        (
            "  kb    UInt8,            -- band of k",
            "  kb    UInt16,            -- band of k",
            &["arrival_spread.kb: type UInt8 in the migrated table, UInt16 in data.md"],
        ),
        (
            ") ENGINE = MergeTree PARTITION BY month ORDER BY (month, relay, author, kind)",
            ") ENGINE = MergeTree PARTITION BY month ORDER BY (month, relay, kind, author)",
            &[
                "selective_absence_author: sorting key month, relay, author, kind in the migrated table, month, relay, \
                 kind, author in data.md",
                "selective_absence_author: primary key month, relay, author, kind in the migrated table, month, relay, \
                 kind, author in data.md",
            ],
        ),
        (
            "ENGINE = ReplacingMergeTree(ended) ORDER BY run",
            "ENGINE = ReplacingMergeTree(started) ORDER BY run",
            &[
                "rank_runs: engine ReplacingMergeTree(ended) in the migrated table, ReplacingMergeTree(started) in \
                 data.md",
            ],
        ),
        (
            "ENGINE = MergeTree PARTITION BY run ORDER BY (below, pubkey)",
            "ENGINE = MergeTree ORDER BY (below, pubkey)",
            &["rank: partition expression run in the migrated table,  in data.md"],
        ),
        (
            "  first   SimpleAggregateFunction(min, Tuple(",
            "  first   SimpleAggregateFunction(max, Tuple(",
            &[
                "zap_invoice.first: type SimpleAggregateFunction(min, Tuple(UInt16, UInt64, FixedString(8))) in the \
                 migrated table, SimpleAggregateFunction(max, Tuple(UInt16, UInt64, FixedString(8))) in data.md",
            ],
        ),
        (
            "ORDER BY (created_at, id, x) SETTINGS",
            "ORDER BY (created_at, id) SETTINGS",
            &[
                "day_events: sorting key created_at, id, x in the migrated table, created_at, id in data.md",
                "day_events: primary key created_at, id, x in the migrated table, created_at, id in data.md",
            ],
        ),
        (
            "SETTINGS non_replicated_deduplication_window = 10000,",
            "SETTINGS non_replicated_deduplication_window = 100,",
            &[
                "retention: setting non_replicated_deduplication_window: 10000 in the migrated table, 100 in data.md",
            ],
        ),
        (
            "SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, \
             min_rows_to_fsync_after_merge = 1,\n         storage_policy = 'derived'",
            "SETTINGS index_granularity = 1024, fsync_after_insert = 1, min_rows_to_fsync_after_merge = 1,\n         \
             storage_policy = 'derived'",
            &["by_arrival: setting fsync_part_directory: 1 in the migrated table, none in data.md"],
        ),
        (
            "SOURCE(CLICKHOUSE(USER 'canon_loader'",
            "SOURCE(CLICKHOUSE(USER 'reader'",
            &[
                "canon: CREATE DICTIONARY canon (`relay` UInt64, `canonical` UInt32, `version` UInt32) PRIMARY KEY \
                 relay SOURCE(CLICKHOUSE(USER 'canon_loader' QUERY 'SELECT toUInt64(relay), argMax(canonical, \
                 version), (SELECT max(version) FROM relay_canon)\\n                         FROM relay_canon GROUP \
                 BY relay')) LIFETIME(MIN 0 MAX 0) LAYOUT(HASHED()) in the migrated engine, CREATE DICTIONARY canon \
                 (`relay` UInt64, `canonical` UInt32, `version` UInt32) PRIMARY KEY relay SOURCE(CLICKHOUSE(USER \
                 'reader' QUERY 'SELECT toUInt64(relay), argMax(canonical, version), (SELECT max(version) FROM \
                 relay_canon)\\n                         FROM relay_canon GROUP BY relay')) LIFETIME(MIN 0 MAX 0) \
                 LAYOUT(HASHED()) in data.md",
            ],
        ),
    ];
    let changed = TempDb::unmigrated().await;
    let copy = plant(&md, &planted);
    let found = differences(&db, &changed, &copy, Some(&md)).await;
    judge(&mut t, &planted, found);

    // PostgreSQL: the same, from the catalog of both databases.
    t.case("PostgreSQL, the spec as it is");
    t.eq(pg_differences(&db, &same, &md).await, none);
    let migrated = pg_tables(db.postgres()).await;
    for name in V03_PG.into_iter().chain([
        "import_id",
        "open_epoch",
        "own_event_send",
        "own_events",
        "rank_run",
    ]) {
        let found = match name.split_once('.') {
            Some((table, column)) => migrated
                .get(table)
                .is_some_and(|t| t.columns.contains_key(column)),
            None => migrated.contains_key(name),
        };
        t.ok(found, format!("{name} is not migrated in PostgreSQL"));
    }
    let planted = [
        (
            "  rows  bigint NOT NULL DEFAULT 0,       -- rows known",
            "  rows  integer NOT NULL DEFAULT 0,       -- rows known",
            &[
                "repeats.rows: bigint NOT NULL DEFAULT 0 in the migrated table, integer NOT NULL DEFAULT 0 in data.md",
            ][..],
        ),
        (
            "'failed', 'refused', 'unknown')),  -- NULL when no round",
            "'failed', 'refused')),  -- NULL when no round",
            &[
                "relay_state_log: constraint CHECK ((round_outcome = ANY (ARRAY['answered'::text, 'limited'::text, \
                 'failed'::text, 'refused'::text, 'unknown'::text]))) in the migrated table only",
                "relay_state_log: constraint CHECK ((round_outcome = ANY (ARRAY['answered'::text, 'limited'::text, \
                 'failed'::text, 'refused'::text]))) in data.md only",
            ],
        ),
        (
            "  parent       text NOT NULL DEFAULT '', -- the parent",
            "  parent       text NOT NULL DEFAULT '/', -- the parent",
            &[
                "endpoint.parent: text NOT NULL DEFAULT ''::text in the migrated table, text NOT NULL DEFAULT \
                 '/'::text in data.md",
            ],
        ),
        (
            "  host         integer REFERENCES host(id),\n  scheme",
            "  host         integer,\n  scheme",
            &[
                "endpoint: constraint FOREIGN KEY (host) REFERENCES host(id) in the migrated table only",
            ],
        ),
        (
            "  PRIMARY KEY (tbl, partition, min_block)",
            "  PRIMARY KEY (tbl, partition)",
            &[
                "part_snapshot.min_block: bigint NOT NULL in the migrated table, bigint in data.md",
                "part_snapshot: constraint NOT NULL min_block in the migrated table only",
                "part_snapshot: constraint PRIMARY KEY (tbl, partition, min_block) in the migrated table only",
                "part_snapshot: index CREATE UNIQUE INDEX part_snapshot_pkey ON public.part_snapshot USING btree \
                 (tbl, partition, min_block) in the migrated table only",
                "part_snapshot: constraint PRIMARY KEY (tbl, partition) in data.md only",
                "part_snapshot: index CREATE UNIQUE INDEX part_snapshot_pkey ON public.part_snapshot USING btree \
                 (tbl, partition) in data.md only",
            ],
        ),
        (
            "  version text NOT NULL,                 -- the name of the last",
            "  version text,                 -- the name of the last",
            &[
                "migration_announce.version: text NOT NULL in the migrated table, text in data.md",
                "migration_announce: constraint NOT NULL version in the migrated table only",
            ],
        ),
        (
            "CREATE SEQUENCE session_id;",
            "CREATE SEQUENCE session_id MAXVALUE 65535;",
            &[
                "session_id: sequence bigint start 1 min 1 max 9223372036854775807 increment 1 cycle f cache 1 \
                 in the migrated table only",
                "session_id: sequence bigint start 1 min 1 max 65535 increment 1 cycle f cache 1 in data.md only",
            ],
        ),
        (
            "CREATE SEQUENCE import_id MAXVALUE 65535;",
            "CREATE SEQUENCE import_id;",
            &[
                "import_id: sequence bigint start 1 min 1 max 65535 increment 1 cycle f cache 1 in the migrated \
                 table only",
                "import_id: sequence bigint start 1 min 1 max 9223372036854775807 increment 1 cycle f cache 1 \
                 in data.md only",
            ],
        ),
        (
            "CREATE SEQUENCE rank_run; ",
            "CREATE SEQUENCE rank_run CYCLE; ",
            &[
                "rank_run: sequence bigint start 1 min 1 max 9223372036854775807 increment 1 cycle f cache 1 \
                 in the migrated table only",
                "rank_run: sequence bigint start 1 min 1 max 9223372036854775807 increment 1 cycle t cache 1 \
                 in data.md only",
            ],
        ),
        (
            "CREATE TABLE level_raise (",
            "CREATE TABLE level_raised (",
            &["level_raise: no CREATE of level_raise in data.md"],
        ),
        (
            "  fields jsonb NOT NULL CHECK (jsonb_typeof(fields) = 'object')  -- the fields",
            "  fields jsonb NOT NULL  -- the fields",
            &[
                "role_status: constraint CHECK ((jsonb_typeof(fields) = 'object'::text)) in the migrated table only",
            ],
        ),
        (
            "  ins      integer NOT NULL,             -- insert day of the epoch's sightings and samples\n  \
             n        integer NOT NULL,             -- entries in rows",
            "  n        integer NOT NULL,\n  ins      integer NOT NULL,",
            &[
                "epoch_journal: columns epoch, part, parts, ins, n, rows, m, samples in the migrated table only",
                "epoch_journal: columns epoch, part, parts, n, ins, rows, m, samples in data.md only",
            ],
        ),
    ];
    let copy = plant(&md, &planted);
    let found = pg_differences(&db, &changed, &copy).await;
    judge(&mut t, &planted, found);
}

/// A change planted in the spec: its text, the text in its place, and the lines of the differences that it makes.
type Planted<'a> = (&'a str, &'a str, &'a [&'a str]);

/// `md` with every change of `planted`.
fn plant(md: &str, planted: &[Planted]) -> String {
    planted.iter().fold(md.to_owned(), |md, (from, to, _)| {
        assert_eq!(md.matches(from).count(), 1, "{from}");
        md.replacen(from, to, 1)
    })
}

/// Judges each change of `planted` by its lines in `found`, the differences of the copy with all of them; a line that
/// no change makes is wrong too.
fn judge(t: &mut Cases, planted: &[Planted], mut found: Vec<String>) {
    for (_, to, lines) in planted {
        t.case(to);
        for line in *lines {
            let at = found.iter().position(|f| f == line);
            t.ok(at.is_some(), format!("not found: {line}"));
            at.map(|at| found.remove(at));
        }
    }
    t.case("no other line");
    t.eq(found, Vec::<String>::new());
}

/// The PostgreSQL tables of v0.3, the two `relay_status` columns that v0.3 reads and the samples columns of
/// `epoch_journal`. Source of truth: the release line of docs/spec/data.md#postgresql.
const V03_PG: [&str; 21] = [
    "alert_state",
    "backup_proof",
    "candidate",
    "collect_fence",
    "collect_stop",
    "derived",
    "endpoint",
    "epoch_journal.m",
    "epoch_journal.samples",
    "invariant_day",
    "level_raise",
    "migration_announce",
    "part_snapshot",
    "relay_state_log",
    "relay_state_log.copied",
    "relay_status.live_event_at",
    "relay_status.refused_since",
    "repeats",
    "role_status",
    "seen",
    "status_hour",
];

/// One table of the schema `public` as the PostgreSQL catalog gives it.
#[derive(Default)]
struct PgTable {
    /// Column name to `<type>[ NOT NULL][ DEFAULT <expression>][ IDENTITY <kind>]`.
    columns: BTreeMap<String, String>,
    /// The order of the columns, and every constraint (check, not null, key, foreign key) and every index by its
    /// definition.
    rules: BTreeSet<String>,
}

/// The tables of the PostgreSQL database of `pg`, the migration ledger left out: it is no migration
/// (docs/spec/data.md#migrations). A sequence is a table here too, with its parameters as its one rule.
async fn pg_tables(pg: &tokio_postgres::Client) -> BTreeMap<String, PgTable> {
    let mut out: BTreeMap<String, PgTable> = BTreeMap::new();
    let columns = "SELECT c.relname::text, a.attname::text, concat(format_type(a.atttypid, a.atttypmod), \
                     CASE WHEN a.attnotnull THEN ' NOT NULL' END, ' DEFAULT ' || pg_get_expr(d.adbin, d.adrelid), \
                     CASE WHEN a.attidentity <> '' THEN ' IDENTITY ' || a.attidentity::text END) \
                   FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                   JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
                   LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                   WHERE n.nspname = 'public' AND c.relname <> 'schema_migrations' AND c.relkind = 'r'";
    for r in pg.query(columns, &[]).await.unwrap() {
        out.entry(r.get(0))
            .or_default()
            .columns
            .insert(r.get(1), r.get(2));
    }
    let rules = [
        "SELECT c.relname::text, 'columns ' || string_agg(a.attname, ', ' ORDER BY a.attnum) \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
         WHERE n.nspname = 'public' AND c.relname <> 'schema_migrations' AND c.relkind = 'r' GROUP BY c.relname",
        "SELECT c.relname::text, 'constraint ' || pg_get_constraintdef(k.oid) \
         FROM pg_constraint k JOIN pg_class c ON c.oid = k.conrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND c.relname <> 'schema_migrations'",
        "SELECT c.relname::text, 'index ' || pg_get_indexdef(i.indexrelid) \
         FROM pg_index i JOIN pg_class c ON c.oid = i.indrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND c.relname <> 'schema_migrations'",
        "SELECT sequencename::text, format('sequence %s start %s min %s max %s increment %s cycle %s cache %s', \
           data_type, start_value, min_value, max_value, increment_by, cycle, cache_size) \
         FROM pg_sequences WHERE schemaname = 'public'",
    ];
    for sql in rules {
        for r in pg.query(sql, &[]).await.unwrap() {
            out.entry(r.get(0)).or_default().rules.insert(r.get(1));
        }
    }
    out
}

/// The PostgreSQL block of `md`: the `sql` block that creates `relay_status`.
fn pg_block(md: &str) -> &str {
    md.split("```sql")
        .skip(1)
        .map(|b| b.split("```").next().unwrap_or(""))
        .find(|b| b.contains("CREATE TABLE relay_status ("))
        .unwrap()
}

/// Every difference between the PostgreSQL tables and sequences of the migrated `db` and their DDL in `md`, one line
/// each, naming the table and the column or rule. The PostgreSQL block of `md` is built in the empty pair `spec_db`, so
/// the catalog reads both the same way: per column its type, default, null rule and identity kind; per table the order
/// of its columns and every constraint and index by its definition; per sequence its parameters. A table or sequence of
/// `md` that is not migrated is one of a later stage.
async fn pg_differences(db: &TempDb, spec_db: &TempDb, md: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Err(e) = spec_db.postgres().batch_execute(pg_block(md)).await {
        out.push(format!("the PostgreSQL DDL of data.md does not run: {e}"));
    }
    let spec = pg_tables(spec_db.postgres()).await;
    for (name, m) in &pg_tables(db.postgres()).await {
        let Some(s) = spec.get(name) else {
            out.push(format!("{name}: no CREATE of {name} in data.md"));
            continue;
        };
        for column in m
            .columns
            .keys()
            .chain(s.columns.keys())
            .collect::<BTreeSet<_>>()
        {
            let (mc, sc) = (m.columns.get(column), s.columns.get(column));
            if mc != sc {
                out.push(format!(
                    "{name}.{column}: {} in the migrated table, {} in data.md",
                    mc.map_or("none", String::as_str),
                    sc.map_or("none", String::as_str)
                ));
            }
        }
        for rule in m.rules.difference(&s.rules) {
            out.push(format!("{name}: {rule} in the migrated table only"));
        }
        for rule in s.rules.difference(&m.rules) {
            out.push(format!("{name}: {rule} in data.md only"));
        }
    }
    out
}

// Property: `src` is in the key of `sightings`: rows of src 0 and src 7 on one key stay two rows after OPTIMIZE FINAL,
// each with the minimum first_seen of its own src, and one DELETE WHERE src = 7 removes only the rows of 7.
// Source of truth: the four rows written here, and the rule of docs/spec/data.md#sightings.
#[tokio::test]
async fn src_rows_stay_apart() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    const AT: i64 = 1_796_774_400_000;
    // Each insert is a part of its own; the earliest time of src 0 comes second, the one of src 7 first.
    for (src, ms) in [(0, 5_000), (7, 3_000), (0, 4_000), (7, 6_000)] {
        ch.query_raw(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
             (1796774400, unhex(repeat('ab', 32)), 42, 'req', {src}, fromUnixTimestamp64Milli(toInt64({}), 'UTC'), \
              20796, 1)",
            AT + ms
        ))
        .execute()
        .await
        .unwrap();
    }
    ch.query_raw("OPTIMIZE TABLE sightings FINAL")
        .execute()
        .await
        .unwrap();
    let rows = || async {
        ch.query("SELECT src, toUnixTimestamp64Milli(first_seen) FROM sightings ORDER BY src")
            .fetch_all::<(u16, i64)>()
            .await
            .unwrap()
    };
    assert_eq!(rows().await, [(0, AT + 4_000), (7, AT + 3_000)]);

    ch.query_raw("DELETE FROM sightings WHERE src = 7")
        .execute()
        .await
        .unwrap();
    assert_eq!(rows().await, [(0, AT + 4_000)]);
}

/// The relay map of the fixture: (address, canonical relay, map version). Address 13 changed its canonical relay at
/// version 2, so the map is the row of the highest version.
const MAP: [(u32, u32, u32); 4] = [(11, 1, 1), (12, 2, 1), (13, 3, 1), (13, 1, 2)];

// Property: the pair count from the address rows through dictGetOrDefault over the relay map equals the count from
// the merged rows, one row per canonical relay (docs/spec/data.md#canonical, the store-level gate of v0.2).
// Source of truth: the merged pairs computed here from the fixture and the map. The map table and the dictionary are
// the migrated ones.
#[tokio::test]
async fn canon_map_equals_merged() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    let canonical = |relay: u32| {
        MAP.iter()
            .filter(|(a, _, _)| *a == relay)
            .max_by_key(|(_, _, v)| *v)
            .map_or(relay, |(_, c, _)| *c)
    };
    // 20 ids on 3 relays and 3 aliased addresses: an alias often has an id of its canonical relay, sometimes one
    // that the canonical relay lacks.
    let addresses: BTreeSet<(u32, u32)> = (0..20u32)
        .flat_map(|id| {
            [1, 2, 3, 11, 12, 13]
                .into_iter()
                .filter(move |r| (id + r) % 3 != 0)
                .map(move |r| (id, r))
        })
        .collect();
    let merged: BTreeSet<(u32, u32)> = addresses
        .iter()
        .map(|&(id, r)| (id, canonical(r)))
        .collect();
    let own: BTreeSet<&(u32, u32)> = addresses.iter().filter(|(_, r)| *r < 10).collect();
    assert!(addresses.len() > merged.len() && merged.len() > own.len());

    let row = |(id, relay): &(u32, u32)| {
        format!(
            "(1796774400, unhex('{id:064x}'), {relay}, 'req', 0, '2026-12-09 00:00:00', 20796, 1)"
        )
    };
    let values = |set: &BTreeSet<(u32, u32)>| set.iter().map(row).collect::<Vec<_>>().join(", ");
    ch.query_raw("CREATE TABLE merged AS sightings")
        .execute()
        .await
        .unwrap();
    for (table, set) in [("sightings", &addresses), ("merged", &merged)] {
        ch.query_raw(&format!(
            "INSERT INTO {table} (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
            values(set)
        ))
        .execute()
        .await
        .unwrap();
    }

    // The migrated map table and dictionary, loaded as canon_loader.
    crate::canon_loader(&db).await;
    let map: Vec<String> = MAP
        .iter()
        .map(|(a, c, v)| format!("({a}, {c}, {v}, now64(3), 'alias-test')"))
        .collect();
    ch.query_raw(&format!(
        "INSERT INTO relay_canon VALUES {}",
        map.join(", ")
    ))
    .execute()
    .await
    .unwrap();
    let name = db.name();
    ch.query_raw(&format!("SYSTEM RELOAD DICTIONARY {name}.canon"))
        .execute()
        .await
        .unwrap();

    let through_map: u64 = ch
        .query(&format!(
            "SELECT count() FROM (SELECT DISTINCT id, \
               dictGetOrDefault('{name}.canon', 'canonical', toUInt64(relay), relay) FROM sightings)"
        ))
        .fetch_one()
        .await
        .unwrap();
    let from_merged: u64 = ch
        .query("SELECT count() FROM (SELECT DISTINCT id, relay FROM merged)")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(from_merged, u64::try_from(merged.len()).unwrap());
    assert_eq!(through_map, from_merged);
}
