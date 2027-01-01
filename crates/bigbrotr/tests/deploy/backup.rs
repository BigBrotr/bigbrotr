//! Backups on the release Compose. While the disk of the ClickHouse data has less room than the largest month
//! (docs/spec/deploy.md#backup, "The rows of a piece"; #backup-verify, step 4), once for each form of a target: the data
//! of ClickHouse is on a small file system of its own, so what runs there has no more room than that. And with a damaged
//! file of each kind at the target, on a server of the test's own, since such a file can end it.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};

use super::EXEC;
use super::apply::set;
use super::stack::{BUCKET, KEY, Release, beside_object_store, make_bucket, text};

/// The file system of the ClickHouse data, and the rows of the month, which takes 64 MB of it.
const DISK: u64 = 112 << 20;
const ROWS: u64 = 2_000_000;

/// 2024-12-01, UTC.
const DEC: u64 = 1_733_011_200;
const MONTH: &str = "202412";
/// The month after it, which is small.
const JAN: u64 = DEC + 31 * 86_400;
const NEXT: &str = "202501";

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

/// The entry of `month` of `events` in the list `key` of `doc`.
fn entry<'a>(doc: &'a Value, key: &str, month: &str) -> Option<&'a Value> {
    let entries = doc[key].as_array().unwrap();
    entries
        .iter()
        .find(|e| e["table"] == "events" && e["partition"] == month)
}

/// `backup run --json`: its document, which is all that stdout holds, also of a run that waits for the next minute.
fn backup(release: &Release) -> Value {
    let mut run = release.command("./bigbrotr", &["backup", "run", "--json"]);
    let out = run.output().unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{error}");
    serde_json::from_slice(&out.stdout).unwrap()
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

// With less free room than the month, a run ends with a manifest whose `rows` leave out the rows that a lightweight
// `DELETE` hid, and the verify names that month and its size, and proves the others. The run after it copies the new part
// of the month alone, and as a base the next month, which has no new row but lost the data of its base. With the month
// gone from the disk, its restore gives the rows of the manifest. A verify with the data of its base away fails for that
// month alone. Two runs and not three: the id of a backup is its minute, and a second run in one minute waits for the
// next. Sources of truth: the free space and the bytes of the month as ClickHouse gives them, `count()` of the table
// while nothing writes, and the restore of the verify.
fn on_a_full_disk(release: &Release, target: &Target) {
    // The parts stay apart by this setting, which holds no `DELETE` back.
    let events = |sql: &str| release.admin(&sql.replace("events", "bigbrotr.events"));
    events("ALTER TABLE events MODIFY SETTING max_bytes_to_merge_at_max_space_in_pool = 1");
    // ClickHouse reserves for each part the bytes that its rows have in memory, so a part is small.
    let insert = |month: u64, from: u64, rows: u64| {
        let id = "toFixedString(concat(sipHash128(number), sipHash128(number, 1)), 32)";
        events(&format!(
            "INSERT INTO events (kind, id, created_at) SELECT 1, {id}, {month} + intDiv(number, 10) FROM numbers({from}, {rows}) \
             SETTINGS max_block_size = 250000, min_insert_block_size_rows = 250000"
        ));
    };
    insert(DEC, 0, ROWS);
    insert(DEC, ROWS, 1_000);
    insert(JAN, 0, 1_000);
    // Ten seconds of the first part, and every row of the last one.
    let last = DEC + ROWS / 10;
    events(&format!(
        "DELETE FROM events WHERE created_at < {DEC} + 10 OR created_at >= {last} AND created_at < {JAN}"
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
    assert_eq!(
        entry(&manifest, "tables", MONTH).unwrap()["rows"],
        ROWS - 100
    );
    let (code, proof) = verify(release, &[]);
    assert_eq!(code, Some(0), "{proof}");
    assert_eq!(proof["no_room"].as_array().unwrap().len(), 1, "{proof}");
    assert_eq!(
        entry(&proof, "no_room", MONTH).unwrap()["bytes"],
        entry(&manifest, "tables", MONTH).unwrap()["bytes"]
    );
    let others = manifest["tables"].as_array().unwrap().len() - 1;
    assert_eq!(
        proof["partitions"].as_array().unwrap().len(),
        others,
        "{proof}"
    );

    let lose = |month: &str| {
        let base = format!("pieces/events/{month}/{id}");
        target.rename(release, &format!("{base}/data"), &format!("{base}/away"));
    };
    lose(NEXT);
    insert(DEC, ROWS - 1_000_000, 500);
    let second = backup(release);
    assert_eq!(copied(&second), [&json!([NEXT]), &json!([MONTH])]);
    let newest = second["id"].as_str().unwrap();
    let rows = count();
    assert_eq!(rows, ROWS + 400);
    let manifest = target.manifest(release, newest);
    assert_eq!(entry(&manifest, "tables", MONTH).unwrap()["rows"], rows);

    // Without the setting the files of a dropped part stay for 8 minutes.
    events("ALTER TABLE events MODIFY SETTING old_parts_lifetime = 0");
    events(&format!("ALTER TABLE events DROP PARTITION ID '{MONTH}'"));
    assert!(room().0 > bytes, "{:?}", room());
    let (code, proof) = verify(release, &[newest, "--all"]);
    assert_eq!(code, Some(0), "{proof}");
    let restored = entry(&proof, "partitions", MONTH).unwrap();
    assert_eq!(
        (&restored["restored"], &restored["chain"]),
        (&json!(rows), &json!(1))
    );

    lose(MONTH);
    let (code, proof) = verify(release, &[newest, "--all"]);
    assert_eq!(code, Some(3), "{proof}");
    let bad: Vec<&Value> = proof["partitions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["ok"] == false)
        .collect();
    assert_eq!(bad, [entry(&proof, "partitions", MONTH).unwrap()]);
    assert!(
        bad[0]["detail"].as_str().unwrap().starts_with("file: "),
        "{proof}"
    );
}

/// The data folder of ClickHouse as a file system of `DISK` bytes.
fn small_disk() -> Value {
    let disk = json!({"type": "tmpfs", "target": "/var/lib/clickhouse", "tmpfs": {"size": DISK}});
    json!({"services": {"clickhouse": {"volumes": [disk]}}})
}

/// Starts `services` at one time, with a `disk_free_min` that leaves room on the small disk, and makes the tables.
fn started(release: &Release, services: &[&str]) {
    set(release, "memory", "\"7GB\"\ndisk_free_min = \"1MB\"");
    release.bigbrotr(&["config", "env"]);
    release.wait_for(services);
    release.bigbrotr(&["migrate"]);
}

#[test]
fn on_a_full_disk_to_a_folder() {
    let (release, folder) = to_a_folder();
    on_a_full_disk(&release, &Target::Folder(folder));
}

#[test]
fn on_a_full_disk_to_an_object_store() {
    let relay = ["--relay", "wss://relay.example.com"];
    let release = beside_object_store(&relay, &[], &small_disk());
    started(&release, &["s3", "clickhouse", "postgres"]);
    make_bucket(&release);
    on_a_full_disk(&release, &Target::Bucket);
}

/// The two engines with an empty record, and the folder of its backups. A backup on the file system of the data is
/// refused, so the data is on one of its own.
fn to_a_folder() -> (Release, PathBuf) {
    let relay = ["--relay", "wss://relay.example.com"];
    let release = Release::beside_services(&relay, &[], &small_disk());
    let folder = release.dir.with_file_name("backups");
    fs::create_dir(&folder).unwrap();
    let url = format!("BIGBROTR_BACKUP_URL=file://{}\n", folder.display());
    release.write_env(&["BIGBROTR_BACKUP_URL"], &url);
    started(&release, &["clickhouse", "postgres"]);
    (release, folder)
}

// Property (docs/spec/deploy.md#backup-verify, "The files first"): no damaged file at the target ends a ClickHouse server
// that runs. Each month of `events` has one damaged file: a changed byte in one kind of file of a part after the other,
// a changed byte in the list `.backup`, a file that is cut, a file that is gone; the first month is whole. `backup verify`
// fails the proof of each and names its file; `restore` into new engines brings back the whole month and leaves the
// others empty, exit 3, with the same names. The server of each command is the one of its start. Source of truth: the
// files that ClickHouse wrote and the bytes changed here, the start and the restarts of the container as Docker gives
// them. Red: without `files::damage` the restore reads the changed byte of `skp_idx.packed` after it counted a month, and
// ClickHouse 26.8.73.10 ends with signal 6 (`MergeTreeData::Transaction::commit`).
#[test]
fn a_damaged_file_ends_no_server() {
    let (release, folder) = to_a_folder();
    // 40 months from 2021-01 on, 20 rows in each, in parts as an installation with search off has them: with the index
    // `search_text` in a part, its load reads `skp_idx.packed` first, at a place that catches the error.
    release.admin(
        "INSERT INTO bigbrotr.events (kind, id, created_at) \
         SELECT 1, toFixedString(concat(sipHash128(number), sipHash128(number, 1)), 32), \
                toUnixTimestamp(addMonths(toDateTime('2021-01-01 00:00:00', 'UTC'), number % 40)) + number \
         FROM numbers(800) SETTINGS exclude_materialize_skip_indexes_on_insert = 'search_text'",
    );
    let doc = backup(&release);
    let id = doc["id"].as_str().unwrap();
    let months = |at: usize| format!("{}{:02}", 2021 + at / 12, at % 12 + 1);
    // Each file of the one part of a month, by its path from the target.
    let files = |month: &str| -> Vec<String> {
        let parts = format!("pieces/events/{month}/{id}/data/bigbrotr/events");
        let part = fs::read_dir(folder.join(&parts)).unwrap().next().unwrap();
        let part = part.unwrap().file_name().into_string().unwrap();
        let names = fs::read_dir(folder.join(&parts).join(&part)).unwrap();
        let names = names.map(|n| n.unwrap().file_name().into_string().unwrap());
        let mut files: Vec<String> = names.map(|n| format!("{parts}/{part}/{n}")).collect();
        files.sort();
        files
    };
    let kinds = files(&months(0)).len();
    assert!(kinds >= 12, "{:?}", files(&months(0)));
    let mut expected = BTreeMap::new();
    for at in 1..kinds + 4 {
        let month = months(at);
        let of = files(&month);
        let data = of.iter().find(|f| f.ends_with("/data.bin")).unwrap();
        let (file, bytes) = match at.checked_sub(kinds + 1) {
            None => (of[at - 1].clone(), None),
            Some(0) => (format!("pieces/events/{month}/{id}/.backup"), None),
            Some(way) => (data.clone(), Some(way)),
        };
        let path = folder.join(&file);
        let mut content = fs::read(&path).unwrap();
        let len = content.len();
        let what = match bytes {
            None => {
                // Of `skp_idx.packed` the length of the name of its first file, which ends the server.
                let byte = if file.ends_with("/skp_idx.packed") {
                    1
                } else {
                    len / 2
                };
                content[byte] ^= 1;
                fs::write(&path, content).unwrap();
                "has other bytes than ClickHouse wrote".to_owned()
            }
            Some(1) => {
                fs::write(&path, &content[..len / 2]).unwrap();
                format!("has {} bytes, and ClickHouse wrote {len}", len / 2)
            }
            _ => {
                fs::remove_file(&path).unwrap();
                "is not at the target".to_owned()
            }
        };
        expected.insert(month, format!("file: {file} {what}").replace(',', ""));
    }
    assert!(expected.values().any(|e| e.contains("/skp_idx.packed ")));
    // The months of `events` of the list `key` of `doc` with what is wrong with each.
    let damaged = |doc: &Value, key: &str| -> BTreeMap<String, String> {
        let entries = doc[key].as_array().unwrap().iter();
        let bad = entries.filter(|e| e["ok"] != true).map(|e| {
            assert_eq!(e["table"], "events", "{e}");
            let text = |key: &str| e[key].as_str().unwrap().replace(',', "");
            (text("partition"), text("detail"))
        });
        bad.collect()
    };
    let server = || {
        let of = release.inspect("clickhouse");
        (of["State"]["StartedAt"].clone(), of["RestartCount"].clone())
    };

    let old = server();
    let (code, proof) = verify(&release, &[id, "--all"]);
    assert_eq!(server(), old, "the server ended: {proof}");

    let gone = ["rm", "--stop", "--force", "clickhouse", "postgres"];
    text(&release.compose(&gone), "the old engines");
    let data = "BIGBROTR_DATA=./data-restored\n";
    release.write_env(&["BIGBROTR_DATA"], data);
    release.bigbrotr(&["config", "env"]);
    release.wait_for(&["clickhouse", "postgres"]);
    let new = server();
    let confirm = format!("--confirm={id}");
    let mut restore = release.command("./bigbrotr", &["restore", id, &confirm, "--json"]);
    let out = restore.output().unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert_eq!(server(), new, "the server ended: {error}");
    assert_eq!(code, Some(3), "{proof}");
    assert_eq!(out.status.code(), Some(3), "{error}");
    let restored: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(damaged(&proof, "partitions"), expected);
    assert_eq!(damaged(&restored, "damaged"), expected);
    let rows = release.admin(
        "SELECT _partition_id, count() FROM bigbrotr.events GROUP BY ALL ORDER BY ALL FORMAT TSV",
    );
    let whole = (0..40).map(&months).filter(|m| !expected.contains_key(m));
    let whole: String = whole.map(|m| format!("{m}\t20\n")).collect();
    assert_eq!(rows, whole);
}

// Property (docs/spec/deploy.md#record-bad): a proof that fails says where the damage is. Of three months one has a changed
// byte in the part on the data disk, before its first backup, and one in its piece at the target. The proof of the first
// names the data disk and the part of the record, and the next backup copies nothing of that month; the proof of the
// second says nothing of the record, and the next backup copies that month whole; the third passes. `doctor` tells the
// person to delete nothing. The check of the record ends no server. Source of truth: the bytes changed here, and the
// name of the part as ClickHouse gives it.
#[test]
fn a_damaged_record_is_named() {
    let (release, folder) = to_a_folder();
    release.admin(
        "INSERT INTO bigbrotr.events (kind, id, created_at) \
         SELECT 1, toFixedString(concat(sipHash128(number), sipHash128(number, 1)), 32), \
                toUnixTimestamp(addMonths(toDateTime('2021-01-01 00:00:00', 'UTC'), number % 3)) + number \
         FROM numbers(3000)",
    );
    let part = |column: &str| {
        let read = release.admin(&format!(
            "SELECT {column} FROM system.parts WHERE table = 'events' AND partition_id = '202101' AND active"
        ));
        read.trim().to_owned()
    };
    let (name, path) = (part("name"), part("path"));
    let flip = format!(
        "cd {path} && at=$(($(stat -c %s data.bin) / 2)) \
         && byte=$(od -An -tu1 -j $at -N1 data.bin) \
         && printf \"\\\\$(printf %03o $((byte ^ 1)))\" | dd of=data.bin bs=1 seek=$at conv=notrunc"
    );
    let out = release.compose(&[&EXEC[..], &["clickhouse", "bash", "-c", &flip]].concat());
    text(&out, "change a byte of the record");
    let server = || release.inspect("clickhouse")["State"]["StartedAt"].clone();
    let started = server();

    let first = backup(&release);
    let id = first["id"].as_str().unwrap();
    let parts = folder.join(format!("pieces/events/202102/{id}/data/bigbrotr/events"));
    let file = fs::read_dir(&parts).unwrap().next().unwrap().unwrap();
    let file = file.path().join("data.bin");
    let mut bytes = fs::read(&file).unwrap();
    let at = bytes.len() / 2;
    bytes[at] ^= 1;
    fs::write(&file, bytes).unwrap();

    let (code, proof) = verify(&release, &[id, "--all"]);
    assert_eq!(code, Some(3), "{proof}");
    let detail = |month: &str| {
        let all = proof["partitions"].as_array().unwrap();
        let of = |p: &&Value| p["table"] == "events" && p["partition"] == month;
        all.iter().find(of).unwrap()["detail"].clone()
    };
    let bad = detail("202101");
    let bad = bad.as_str().unwrap();
    let on_disk = format!("this partition of the record is bad too: part {name}");
    assert!(bad.starts_with("file: ") && bad.contains(&on_disk), "{bad}");
    let at_target = detail("202102");
    let at_target = at_target.as_str().unwrap();
    assert!(
        at_target.starts_with("file: ") && !at_target.contains("record"),
        "{at_target}"
    );
    assert_eq!(detail("202103"), Value::Null);

    let mut doctor = release.command("./bigbrotr", &["doctor", "--json"]);
    let doctor: Value = serde_json::from_slice(&doctor.output().unwrap().stdout).unwrap();
    let findings = doctor["findings"].as_array().unwrap();
    let of = findings.iter().find(|f| f["key"] == "backup.verify");
    let fix = &of.unwrap()["fix"];
    assert!(
        fix[0].as_str().unwrap().starts_with("delete nothing"),
        "{fix}"
    );

    let second = backup(&release);
    assert_eq!(copied(&second), [&json!(["202102"]), &json!([])]);
    assert_eq!(server(), started);
}
