//! A backup while the disk of the ClickHouse data has less room than the largest month (docs/spec/deploy.md#backup, "The
//! rows of a piece"; #backup-verify, step 4), on the release Compose, once for each form of a target. The data of
//! ClickHouse is on a small file system of its own, so what runs here has no more room than that.

use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};

use super::apply::set;
use super::stack::{BUCKET, KEY, Release, text, with_object_store};
use super::{EXEC, until};

/// The file system of the ClickHouse data, and the rows of the month, which takes 145 MB of it.
const DISK: u64 = 256 << 20;
const ROWS: u64 = 4_500_000;

/// 2024-12-01, UTC.
const DEC: u64 = 1_733_011_200;
const MONTH: &str = "202412";

/// Where the backups are: a folder of the host, or the folder `install` of the bucket.
enum Target {
    Folder(PathBuf),
    Bucket,
}

impl Target {
    fn manifest(&self, release: &Release, id: &str) -> Value {
        let path = format!("backups/{id}/BACKUP.json");
        let file = match self {
            Target::Folder(folder) => fs::read_to_string(folder.join(path)).unwrap(),
            Target::Bucket => {
                let (user, secret) = KEY.split_once(' ').unwrap();
                let url = format!("http://s3:18333/{BUCKET}/install/{path}");
                release.admin(&format!(
                    "SELECT * FROM s3('{url}', '{user}', '{secret}', 'RawBLOB') FORMAT RawBLOB"
                ))
            }
        };
        serde_json::from_str(&file).unwrap()
    }

    /// Gives a folder below the target another name.
    fn rename(&self, release: &Release, from: &str, to: &str) {
        match self {
            Target::Folder(folder) => fs::rename(folder.join(from), folder.join(to)).unwrap(),
            Target::Bucket => {
                let top = format!("/buckets/{BUCKET}/install");
                let mv = format!("echo 'fs.mv {top}/{from} {top}/{to}' | weed shell");
                let out = release.compose(&[&EXEC[..], &["s3", "sh", "-c", &mv]].concat());
                text(&out, &mv);
            }
        }
    }
}

/// The entry of the month of `events` in the list `key` of `doc`.
fn month<'a>(doc: &'a Value, key: &str) -> Option<&'a Value> {
    let entries = doc[key].as_array().unwrap();
    entries
        .iter()
        .find(|e| e["table"] == "events" && e["partition"] == MONTH)
}

/// `backup run --json`. The id of a backup is its minute, so a run in the minute of the one before is refused.
fn backup(release: &Release) -> Value {
    let mut doc = Value::Null;
    until("a minute with no backup", || {
        let mut run = release.command("./bigbrotr", &["backup", "run", "--json"]);
        let out = run.output().unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() || error.contains("one backup per minute"),
            "{error}"
        );
        doc = serde_json::from_slice(&out.stdout).unwrap_or_default();
        out.status.success()
    });
    doc
}

/// `backup verify ARGS --json`: its exit code and its document.
fn verify(release: &Release, args: &[&str]) -> (Option<i32>, Value) {
    let args = [&["backup", "verify", "--json"], args].concat();
    let out = release.command("./bigbrotr", &args).output().unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    let doc = serde_json::from_slice(&out.stdout);
    (
        out.status.code(),
        doc.unwrap_or_else(|e| panic!("{e}: {error}")),
    )
}

/// Which partitions of `events` a backup run copied: as a base, and as an increment.
fn copied(run: &Value) -> [&Value; 2] {
    let tables = run["tables"].as_array().unwrap();
    let events = tables.iter().find(|t| t["table"] == "events").unwrap();
    [&events["bases"], &events["increments"]]
}

// The property of this file. With less free room than the month, a run ends with a manifest whose `rows` leave out the
// rows that a lightweight `DELETE` hid, and the verify names that month and its size, and proves the others. The daily
// run after it copies the new part alone and ends well also while the data of the base is away: nobody reads it. With the
// month gone from the disk, its restore gives the rows of the manifest. A verify with the data of the base away fails for
// that month alone, and the next run copies it as a base. Sources of truth: the free space and the bytes of the month as
// ClickHouse gives them, `count()` of the table while nothing writes, and the restore of the verify.
fn on_a_full_disk(release: &Release, target: &Target) {
    set(release, "memory", "\"7GB\"\ndisk_free_min = \"1MB\"");
    release.bigbrotr(&["config", "env"]);
    release.wait_for(&["clickhouse", "postgres"]);
    release.bigbrotr(&["migrate"]);
    // The parts stay apart by this setting, which holds no `DELETE` back.
    let events = |sql: &str| release.admin(&sql.replace("events", "bigbrotr.events"));
    events("ALTER TABLE events MODIFY SETTING max_bytes_to_merge_at_max_space_in_pool = 1");
    // ClickHouse reserves for each part the bytes that its rows have in memory, so a part is small.
    let insert = |from: u64, rows: u64| {
        let id = "toFixedString(concat(sipHash128(number), sipHash128(number, 1)), 32)";
        events(&format!(
            "INSERT INTO events (id, created_at) SELECT {id}, {DEC} + intDiv(number, 10) FROM numbers({from}, {rows}) \
             SETTINGS max_block_size = 250000, min_insert_block_size_rows = 250000"
        ));
    };
    insert(0, ROWS);
    insert(ROWS, 1_000);
    // Ten seconds of the first part, and every row of the last one.
    let last = DEC + ROWS / 10;
    events(&format!(
        "DELETE FROM events WHERE created_at < {DEC} + 10 OR created_at >= {last}"
    ));
    let count = || {
        let count = events(&format!(
            "SELECT count() FROM events WHERE _partition_id = '{MONTH}'"
        ));
        count.trim().parse::<u64>().unwrap()
    };
    assert_eq!(count(), ROWS - 100);
    let room = || {
        let read = release.admin(&format!(
            "SELECT (SELECT free_space FROM system.disks WHERE name = 'default'), sum(bytes_on_disk) FROM system.parts \
             WHERE database = 'bigbrotr' AND table = 'events' AND partition_id = '{MONTH}' AND active"
        ));
        let read: Vec<u64> = read
            .split_whitespace()
            .map(|n| n.parse().unwrap())
            .collect();
        (read[0], read[1])
    };
    let (free, bytes) = room();
    assert!(free < bytes, "{free} bytes are free, the month has {bytes}");

    let first = backup(release);
    let id = first["id"].as_str().unwrap();
    let manifest = target.manifest(release, id);
    assert_eq!(month(&manifest, "tables").unwrap()["rows"], ROWS - 100);
    let (code, proof) = verify(release, &[]);
    assert_eq!(code, Some(0), "{proof}");
    assert_eq!(proof["no_room"].as_array().unwrap().len(), 1, "{proof}");
    assert_eq!(
        month(&proof, "no_room").unwrap()["bytes"],
        month(&manifest, "tables").unwrap()["bytes"]
    );
    let others = manifest["tables"].as_array().unwrap().len() - 1;
    assert_eq!(
        proof["partitions"].as_array().unwrap().len(),
        others,
        "{proof}"
    );

    insert(ROWS - 1_000_000, 500);
    let base = format!("pieces/events/{MONTH}/{id}");
    let (data, away) = (format!("{base}/data"), format!("{base}/away"));
    target.rename(release, &data, &away);
    let second = backup(release);
    target.rename(release, &away, &data);
    assert_eq!(copied(&second), [&json!([]), &json!([MONTH])]);
    let id = second["id"].as_str().unwrap();
    let rows = count();
    assert_eq!(rows, ROWS + 400);
    let manifest = target.manifest(release, id);
    assert_eq!(month(&manifest, "tables").unwrap()["rows"], rows);

    // Without the setting the files of a dropped part stay for 8 minutes.
    events("ALTER TABLE events MODIFY SETTING old_parts_lifetime = 0");
    events(&format!("ALTER TABLE events DROP PARTITION ID '{MONTH}'"));
    assert!(room().0 > bytes, "{:?}", room());
    let (code, proof) = verify(release, &[id, "--all"]);
    assert_eq!(code, Some(0), "{proof}");
    let restored = month(&proof, "partitions").unwrap();
    assert_eq!(
        (&restored["restored"], &restored["chain"]),
        (&json!(rows), &json!(1))
    );

    target.rename(release, &data, &away);
    let (code, proof) = verify(release, &[id, "--all"]);
    assert_eq!(code, Some(3), "{proof}");
    let bad: Vec<&Value> = proof["partitions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["ok"] == false)
        .collect();
    assert_eq!(bad, [month(&proof, "partitions").unwrap()]);
    assert!(
        bad[0]["detail"].as_str().unwrap().starts_with("restore: "),
        "{proof}"
    );
    insert(0, 1_000);
    let third = backup(release);
    assert_eq!(copied(&third), [&json!([MONTH]), &json!([])]);
}

/// The data folder of ClickHouse as a file system of `DISK` bytes.
fn small_disk() -> Value {
    let disk = json!({"type": "tmpfs", "target": "/var/lib/clickhouse", "tmpfs": {"size": DISK}});
    json!({"services": {"clickhouse": {"volumes": [disk]}}})
}

#[test]
fn on_a_full_disk_to_a_folder() {
    let relay = ["--relay", "wss://relay.example.com"];
    let release = Release::beside_services(&relay, &[], &small_disk());
    let folder = release.dir.with_file_name("backups");
    fs::create_dir(&folder).unwrap();
    let url = format!("BIGBROTR_BACKUP_URL=file://{}\n", folder.display());
    release.write_env(&["BIGBROTR_BACKUP_URL"], &url);
    on_a_full_disk(&release, &Target::Folder(folder));
}

#[test]
fn on_a_full_disk_to_an_object_store() {
    let relay = ["--relay", "wss://relay.example.com"];
    let release = with_object_store(&relay, &[], &small_disk());
    on_a_full_disk(&release, &Target::Bucket);
}
