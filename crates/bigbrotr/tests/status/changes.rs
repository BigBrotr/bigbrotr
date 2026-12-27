//! What `config check` says that a changed file does, in an install folder with real engines
//! (docs/spec/config.md#config-check).

use super::applied::{Folder, TOML};
use super::*;

/// The changes and the notes of `config check`, which exits 0.
fn check(run: &mut Command) -> (Vec<Value>, String) {
    let out = run.args(["config", "check", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let changes = doc["changes"].as_array().unwrap().clone();
    (changes, doc["notes"].to_string())
}

/// Property: each key that changes against the file of the last `config env` is one change with both values and the
/// roles that read it, before and after the edit is applied to nothing; a comment and the order of the keys are none,
/// and after `config env` there is none left. Sources of truth: the files written here, the table of
/// docs/spec/config.md#reload.
#[tokio::test]
async fn changes_per_role() {
    let f = Folder::new(TempDb::postgres_only().await).await;
    let changes = |toml: &str| {
        f.write("bigbrotr.toml", toml);
        let (changes, _) = check(&mut f.command(&[]));
        let row = |c: &Value| json!([c["key"], c["old"], c["new"], c["roles"], c["origin"]]);
        changes.iter().map(row).collect::<Vec<_>>()
    };
    assert_eq!(changes(TOML), Vec::<Value>::new());
    let order = "# mine\n[resources]\nmemory = \"11GB\"\n[collect]\nrelays = [\"wss://relay.example.com\"]\n";
    assert_eq!(changes(order), Vec::<Value>::new());

    let toml = format!(
        "{TOML}new_connections_per_second = 7\n[census]\ncanary = [\"wss://c.example.com\"]\n"
    );
    let both = json!([
        [
            "resources.new_connections_per_second",
            20,
            7,
            ["collect", "census"],
            "bigbrotr.toml:6"
        ],
        [
            "census.canary",
            [],
            ["wss://c.example.com"],
            ["census"],
            "bigbrotr.toml:8"
        ],
    ]);
    assert_eq!(json!(changes(&toml)), both);
    let text = stdout(&f.command(&["config", "check"]).output().unwrap());
    let line = "change\tresources.new_connections_per_second\t20 → 7\tbigbrotr.toml:6\t\n";
    assert!(text.contains(line), "{text}");
    f.config_env();
    assert_eq!(changes(&toml), Vec::<Value>::new());
    let back = json!(changes(TOML));
    assert_eq!(
        back[0].as_array().unwrap()[1..3],
        [json!(7), json!(20)],
        "{back}"
    );
}

/// Property: with stored events of a kind that the file now skips, and of one that it now lowers, the change has the
/// count of them, each id once, and the `prune` that it names runs as printed with `--dry-run` and counts the same; a
/// kind of the rule with no stored event is not in the command. Source of truth: the rows that this test writes.
#[tokio::test]
async fn no_longer_collected() {
    let f = Folder::new(TempDb::new().await).await;
    // Kinds 7, 7, 7 and 1, 1; the first event has two rows.
    for (id, kind) in [(1, 7), (1, 7), (2, 7), (3, 7), (4, 1), (5, 1)] {
        f.db.clickhouse()
            .query("INSERT INTO events (created_at, id, kind, level) SELECT ?, unhex(?), ?, 'full'")
            .bind(1_770_000_000_u32)
            .bind(format!("{id:064x}"))
            .bind(kind)
            .execute()
            .await
            .unwrap();
    }
    let command = |args: &[&str]| {
        let mut run = f.command(args);
        run.env(
            "BIGBROTR_CLICKHOUSE_URL",
            common::role::clickhouse_admin_url(&f.db),
        );
        run
    };
    let toml = TOML.replace(
        "[resources]",
        "[collect.kinds]\n\"1-3\" = \"lean\"\n\"7\" = \"skip\"\n\"8\" = \"skip\"\n\n[resources]",
    );
    f.write("bigbrotr.toml", &toml);
    let (changes, _) = check(&mut command(&[]));
    // A count that the check no longer waits for ends in ClickHouse too: each of its reads has the setting for that.
    f.db.clickhouse()
        .query("SYSTEM FLUSH LOGS query_log")
        .execute()
        .await
        .unwrap();
    let ends_with_its_client: Vec<String> =
        f.db.clickhouse()
            .query(
                "SELECT DISTINCT Settings['cancel_http_readonly_queries_on_client_close'] FROM system.query_log \
                 WHERE current_database = currentDatabase() AND type = 'QueryFinish' AND query_kind = 'Select' \
                 AND has(tables, concat(currentDatabase(), '.events'))",
            )
            .fetch_all()
            .await
            .unwrap();
    assert_eq!(ends_with_its_client, ["1"]);
    let told: Vec<Value> = changes
        .iter()
        .map(|c| json!([c["kinds"], c["stored"]["kinds"], c["stored"]["events"]]))
        .collect();
    assert_eq!(
        json!(told),
        json!([["1-3", "1", 2], ["7", "7", 3], ["8", "", 0]])
    );
    let runs: Vec<&str> = changes
        .iter()
        .flat_map(|c| c["effects"].as_array().unwrap())
        .filter_map(|e| e["run"].as_str())
        .collect();
    assert_eq!(
        runs,
        [
            "bigbrotr prune --kinds 1 --to lean",
            "bigbrotr prune --kinds 7"
        ]
    );
    for (run, events) in runs.iter().zip([2, 3]) {
        let args: Vec<&str> = run.split(' ').skip(1).collect();
        let plan = command(&[&args[..], &["--dry-run", "--json"]].concat()).output();
        let plan: Value = serde_json::from_str(&stdout(&plan.unwrap())).unwrap();
        assert_eq!(plan["events"], events, "{run}: {plan}");
    }
    let text = stdout(&command(&["config", "check"]).output().unwrap());
    assert!(
        text.contains("3 events of it are stored and stay"),
        "{text}"
    );
    assert!(text.contains("no event of it is stored"), "{text}");

    // The index of other kinds is built again; two of the six rows are of one event, and a merge makes them one.
    f.write(
        "bigbrotr.toml",
        &format!("{TOML}\n[search]\nkinds = \"all\"\n"),
    );
    let (changes, _) = check(&mut command(&[]));
    let told: Vec<(&Value, &Value)> = changes.iter().map(|c| (&c["key"], &c["effects"])).collect();
    let [(key, effects)] = told[..] else {
        panic!("{told:?}");
    };
    assert_eq!(*key, "search.kinds");
    let text = effects[0]["text"].as_str().unwrap();
    assert!(text.contains("about 1 min for "), "{text}");
}

/// Property: with PostgreSQL stopped the changes are named all the same, the check says that no role is compared, and
/// exits 0; with the file of the last `config env` gone, or with an error, it says that the changes are not named, and
/// exits 0. Source of truth: docs/spec/config.md#config-check.
#[tokio::test]
async fn role_file_missing() {
    let f = Folder::new(TempDb::postgres_only().await).await;
    f.write("bigbrotr.toml", &TOML.replace("11GB", "12GB"));
    let stopped = format!("postgres://bb@127.0.0.1:{}/bigbrotr", closed_port());
    let (changes, notes) = check(f.command(&[]).env("BIGBROTR_POSTGRES_URL", stopped));
    assert_eq!((&changes[0]["old"], changes.len()), (&json!("11GB"), 1));
    assert!(notes.contains("so no role is compared"), "{notes}");

    let last = "deploy/config/bigbrotr.toml";
    f.write(last, "[collect]\nrelays = 7\n");
    let (changes, notes) = check(&mut f.command(&[]));
    assert!(changes.is_empty());
    assert!(notes.contains(&format!("{last} has an error; ")), "{notes}");
    std::fs::remove_file(f.dir.join(last)).unwrap();
    let (changes, notes) = check(&mut f.command(&[]));
    assert!(changes.is_empty());
    assert!(notes.contains(&format!("{last} is missing; ")), "{notes}");
}
