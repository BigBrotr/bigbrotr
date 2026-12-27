//! `backup list` of the binary on the test S3 server (docs/spec/cli.md#backup, docs/spec/deploy.md#test-s3).

use std::os::unix::fs::PermissionsExt;

use bigbrotr_store::ops::backup::target::Target;
use serde_json::{Value, json};

use super::common::s3::{self, CREDENTIALS, target};
use super::common::terminal;
use super::{bigbrotr, pages, problem, record, text};

/// A complete backup with no table: `BACKUP.json` alone.
async fn backup(target: &Target, (number, id): (usize, &str)) {
    let manifest = json!({
        "format": "bigbrotr.backup/1", "id": id, "number": number, "tag": null, "bigbrotr": "0.3.0", "database": "bigbrotr",
        "installation": "5e4fb6bc-0b2f-4f0e-a8b9-3c0f4f0f9a11", "files": {},
        "bytes_written": 612_004_118, "rebuilt_bytes": 0, "schema": {"clickhouse": 1, "postgres": 1},
        "epoch": {"last_acked": 1, "insert_day": "2026-12-09"}, "tables": [], "postgres": [], "config": []
    });
    let bytes = serde_json::to_vec(&manifest).unwrap();
    let path = format!("backups/{id}/BACKUP.json");
    target.put(&path, bytes).await.unwrap();
}

// Property: `backup list --all` prints each of the 120 complete backups of a target once, the latest first, and a folder
// with no manifest never: as ids with `-q`, as 2 page documents with `--json`, as rows in a pipe, and on a terminal as
// one table under one line of the target. A cursor of another list exits 2. A backup whose manifest does not read is on
// its page with the word `unreadable`, `-q` leaves it out, and the walk goes on to its end. Source of truth:
// docs/spec/cli.md#backup and #output, and the manifests written here.
#[tokio::test]
async fn list_all_pages() {
    let (db, mut env) = pages::installed(1, record::now_ms()).await;
    let url = s3::url(&format!("list-{}", db.name()));
    let target = target(&url).await;
    let mut ids = Vec::new();
    for day in 1..=5 {
        for hour in 0..24 {
            ids.push(format!("2026-01-{day:02}T{hour:02}00Z"));
        }
    }
    for (number, id) in ids.iter().enumerate() {
        backup(&target, (number, id)).await;
    }
    target
        .put("backups/2026-01-03T0930Z/postgres/relay", b"x".to_vec())
        .await
        .unwrap();
    ids.reverse();

    let key = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{}-backup_credentials", db.name()));
    std::fs::write(&key, CREDENTIALS).unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    env.push(("BIGBROTR_BACKUP_URL", url));
    env.push((
        "BIGBROTR_BACKUP_CREDENTIALS_FILE",
        key.display().to_string(),
    ));

    let shown = pages::printed(&["backup", "list", "--all", "-q"], &env);
    assert_eq!(shown.lines().collect::<Vec<_>>(), ids);
    let walk = pages::pages(&["backup", "list"], &env, "bigbrotr.backups/1");
    assert_eq!(pages::sizes(&walk), [100, 20]);
    let listed: Vec<Value> = pages::items(&walk)
        .iter()
        .map(|i| i["id"].clone())
        .collect();
    assert_eq!(listed, ids);
    let sixty = ["backup", "list", "--limit", "60"];
    let halves = pages::pages(&sixty, &env, "bigbrotr.backups/1");
    assert_eq!(pages::sizes(&halves), [60, 60]);
    assert_eq!(pages::items(&halves), pages::by_hand(&sixty, &env));
    let rows = pages::printed(&["backup", "list", "--all"], &env);
    assert_eq!(rows.lines().count(), 120);
    assert!(
        rows.starts_with("2026-01-05T2300Z\t—\t612004118\t0\t0\tnot_proven\t0\t0\ttake\t—\n"),
        "{rows}"
    );
    let (code, shown) = terminal::run(&["backup", "list", "--all"], "", |c| {
        c.envs(env.iter().map(|(k, v)| (*k, v)));
    });
    assert_eq!(code, Some(0), "{shown}");
    let lines: Vec<&str> = shown.lines().collect();
    assert_eq!(lines.len(), 123, "{shown}");
    assert!(lines[0].starts_with("backups at s3://"), "{shown}");
    assert!(lines[3].contains("take this one"), "{shown}");
    assert!(lines[1].starts_with("BACKUP ") && lines[122].starts_with("2026-01-01T0000Z "));

    let out = bigbrotr(&["backup", "list", "--json", "--cursor", "e30"], &env, "");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert_eq!(problem(&out), "/docs/problems#cursor-filter-mismatch");
    let damaged = "2026-01-01T0500Z";
    let path = format!("backups/{damaged}/BACKUP.json");
    target.put(&path, b"{\"format\":".to_vec()).await.unwrap();
    let shown = pages::printed(&["backup", "list", "--all", "-q"], &env);
    let others: Vec<&String> = ids.iter().filter(|id| *id != damaged).collect();
    assert_eq!(shown.lines().collect::<Vec<_>>(), others);
    let rows = pages::printed(&["backup", "list", "--all"], &env);
    assert_eq!(rows.lines().count(), 120);
    let row = rows.lines().find(|row| row.starts_with(damaged)).unwrap();
    assert!(row.contains("\tunreadable\t"), "{row}");
    target.remove("backups").await.unwrap();
    target.delete("ready").await.unwrap();
    std::fs::remove_file(&key).unwrap();
}

// Property: with no backup target, `BIGBROTR_BACKUP_URL` unset or empty, `backup list` and `restore <id>` exit 2 with
// the problem `no-backup-target`, the text of the specification and the two steps that set a target. Source of truth:
// docs/spec/cli.md#backup, docs/spec/api.md#errors.
#[tokio::test]
async fn list_without_target() {
    let (_db, mut env) = pages::installed(1, record::now_ms()).await;
    for empty in [false, true] {
        if empty {
            env.push(("BIGBROTR_BACKUP_URL", String::new()));
        }
        for args in [
            &["backup", "list", "--json"][..],
            &["restore", "2027-01-01T0000Z", "--json"],
        ] {
            let out = bigbrotr(args, &env, "");
            assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
            assert_eq!(problem(&out), "/docs/problems#no-backup-target");
            let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(
                doc["detail"],
                "no backup target is set: BIGBROTR_BACKUP_URL in .env is empty"
            );
            let fix = doc["fix"].as_array().unwrap();
            assert_eq!(fix.len(), 2, "{doc}");
            assert!(
                fix[0]
                    .as_str()
                    .unwrap()
                    .contains("BIGBROTR_BACKUP_URL in .env")
            );
            assert_eq!(fix[1], "bigbrotr config env && docker compose up -d");
        }
    }
}
