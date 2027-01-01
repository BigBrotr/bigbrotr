//! `bigbrotr token` (docs/spec/cli.md#short-commands) through the binary, on the tokens file of an installation, and
//! with a serve that has the file as the release Compose gives it.

use std::fs;
use std::os::unix::fs::MetadataExt as _;

use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::common::role::wait_until;
use super::{Folder, installed, ops, page, serving, status_of};

const FILE: &str = "secrets/serve_tokens";
const KNOWN: &str = "serve knows it within 10 s\n";

fn text(folder: &Folder) -> String {
    fs::read_to_string(folder.0.join(FILE)).unwrap()
}

/// Property: `new` adds one line with the scope `read` and the quota given, and prints its secret with the login link,
/// the header and the time in which serve knows it; `token` alone shows each token with its quota and scope and no
/// secret; `remove` with the name as its confirmation deletes the line alone. Comments, the lines of a person and a
/// last line with no end stay as they are, and the file keeps its inode and mode 0600. Source of truth: the row of
/// `token` in docs/spec/cli.md#short-commands, and the file written here.
#[test]
fn new_list_remove() {
    let folder = Folder::new("token");
    let mine = format!("# made by hand\n\nops   {}  unlimited ops", ops());
    folder.write(FILE, &mine);
    let inode = || fs::metadata(folder.0.join(FILE)).map(|m| (m.ino(), m.mode() & 0o7777));
    let before = inode().unwrap();

    let args = ["token", "new", "reader", "--rows-per-minute", "200M"];
    let (code, stdout, stderr) = folder.run(&args, &[]);
    assert_eq!(code, Some(0), "{stderr}");
    let line = text(&folder)
        .strip_prefix(&format!("{mine}\n"))
        .unwrap()
        .to_owned();
    let fields: Vec<&str> = line.split(' ').collect();
    let [name, secret, quota, scope] = fields.as_slice() else {
        panic!("{line}");
    };
    assert_eq!([*name, *quota, *scope], ["reader", "200M", "read\n"]);
    let hex = secret.strip_prefix("bbt_").unwrap();
    assert!(hex.len() == 48 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
    for part in [
        format!("secret  {secret}\n"),
        format!("Authorization: Bearer {secret}\n"),
        format!("http://127.0.0.1:7070/login?token={secret}\n"),
    ] {
        assert!(stdout.contains(&part), "{part}: {stdout}");
    }
    assert!(stdout.ends_with(KNOWN), "{stdout}");
    assert_eq!(stderr, "");

    let json = |args: &[&str]| -> Value {
        let (code, stdout, stderr) = folder.run(args, &[]);
        assert_eq!(code, Some(0), "{stderr}");
        serde_json::from_str(&stdout).unwrap()
    };
    let made = json(&["token", "new", "phone_2", "--ops", "--json"]);
    assert_eq!(made["format"], "bigbrotr.token.new/1");
    assert_eq!(
        [&made["scope"], &made["rows_per_minute"]],
        [&json!("ops"), &Value::Null]
    );
    let phone = format!(
        "phone_2 {} unlimited ops\n",
        made["secret"].as_str().unwrap()
    );
    assert_eq!(text(&folder), format!("{mine}\n{line}{phone}"));

    let item = |name: &str, rows: Value, scope: &str| json!({"name": name, "rows_per_minute": rows, "scope": scope});
    let (ops, reader) = (
        item("ops", Value::Null, "ops"),
        item("reader", json!(200_000_000), "read"),
    );
    let list = json(&["token", "--json"]);
    let phone_item = item("phone_2", Value::Null, "ops");
    assert_eq!(
        list,
        json!({"format": "bigbrotr.tokens/1", "ok": true, "items": [ops, reader, phone_item], "next": null})
    );
    let pipe = "ops\tunlimited\tops\nreader\t200M\tread\nphone_2\tunlimited\tops\n";
    assert_eq!(folder.run(&["token"], &[]).1, pipe);

    let removed = folder.run(&["token", "remove", "reader", "--confirm=reader"], &[]);
    assert_eq!(removed.0, Some(0), "{}", removed.2);
    assert!(removed.1.ends_with(KNOWN), "{}", removed.1);
    assert_eq!(text(&folder), format!("{mine}\n{phone}"));
    let left = json(&["token", "remove", "phone_2", "--confirm=phone_2", "--json"]);
    assert_eq!(left["items"], json!([ops]));
    assert_eq!(text(&folder), format!("{mine}\n"));
    assert_eq!(inode().unwrap(), before);
}

/// Property: with `-q` a script takes the new secret as it is: stdout has the secret of the file and one line end, stderr
/// nothing. Source of truth: `-q` in docs/spec/cli.md#output, and the line of the file.
#[test]
fn quiet_new_prints_the_secret_alone() {
    let folder = Folder::new("token_quiet");
    folder.write(FILE, &format!("ops {} unlimited ops\n", ops()));
    let (code, stdout, stderr) = folder.run(&["token", "new", "script", "-q"], &[]);
    assert_eq!((code, stderr.as_str()), (Some(0), ""));
    let file = text(&folder);
    let line = file.lines().last().unwrap();
    let secret = line.strip_prefix("script ").unwrap();
    let secret = secret.strip_suffix(" unlimited read").unwrap();
    assert!(secret.starts_with("bbt_") && secret.len() == 52);
    assert_eq!(stdout, format!("{secret}\n"));
}

/// Property: what cannot be done changes no byte of the file and says why: a name that exists or is not 1 to 32
/// characters of the set, a quota of another form, the last `ops` token, the last of all, a removal without its name, a
/// line that does not parse, a file that would be over the size of a secret file exit 2, and a name that is not there
/// exits 4. Source of truth: the row of `token` in docs/spec/cli.md#short-commands, and docs/spec/security.md#secrets
/// (4 KiB).
#[test]
fn refusals() {
    let folder = Folder::new("token_refused");
    let good = format!("ops {} unlimited ops\nlab bbt_1ab5ec4e7 1M read\n", ops());
    folder.write(FILE, &good);
    let long = "n".repeat(33);
    let refused = |args: &[&str], code: i32, says: &str| {
        let before = text(&folder);
        let (exit, stdout, stderr) = folder.run(args, &[]);
        assert_eq!(
            (exit, stdout.as_str()),
            (Some(code), ""),
            "{args:?}: {stderr}"
        );
        assert!(stderr.contains(says), "{args:?}: {stderr}");
        assert!(!stderr.contains("5ec4e7"), "{args:?}: {stderr}");
        assert_eq!(text(&folder), before, "{args:?}");
    };
    refused(&["token", "new", "lab"], 2, "a token lab exists");
    for name in [
        "",
        "a b",
        "a\nb",
        "a\n",
        "#a",
        "a#",
        "Lab",
        "é",
        "a.b",
        long.as_str(),
    ] {
        refused(&["token", "new", name], 2, "1 to 32 characters");
    }
    for quota in [
        "200",
        "0M",
        "-1M",
        "1M ops\nx",
        "1M read\nmore bbt_1 1M",
        "1M read\n#",
        "1M read",
        "unlimited ops",
        "",
    ] {
        let quota = format!("--rows-per-minute={quota}");
        refused(&["token", "new", "x", &quota], 2, "rows per minute");
    }
    refused(
        &["token", "remove", "ops", "--confirm=ops"],
        2,
        "the last token",
    );
    refused(&["token", "remove", "lab"], 2, "--confirm=lab");
    refused(
        &["token", "remove", "lab", "--confirm=ops"],
        2,
        "--confirm=lab",
    );
    refused(
        &["token", "remove", "none", "--confirm=none"],
        4,
        "no token of that name",
    );

    folder.write(FILE, "lab bbt_1ab5ec4e7 1M read\n");
    let args = ["token", "remove", "lab", "--confirm=lab"];
    refused(&args, 2, "lab is the last token");

    folder.write(FILE, &format!("{good}bad bbt_5ec4e7 read\n"));
    for args in [
        &["token", "new", "x"][..],
        &["token"],
        &["token", "remove", "lab", "--confirm=lab"],
    ] {
        refused(args, 2, "line 3");
    }
    // 4,096 bytes is the largest file that serve reads: the longest name fits up to it and no further.
    let new = format!("{} bbt_{} unlimited read\n", &long[..32], "0".repeat(48)).len();
    folder.write(
        FILE,
        &format!("{good}#{}\n", "x".repeat(4096 - good.len() - 2 - new)),
    );
    let (code, _, stderr) = folder.run(&["token", "new", &long[..32]], &[]);
    assert_eq!((code, text(&folder).len()), (Some(0), 4096), "{stderr}");
    refused(&["token", "new", "x"], 2, "4096 bytes");
}

/// Property: serve knows a change that `token` made by itself, also through a mount of the one file: a new
/// token opens, a removed one and its session do not, and the session stays closed when the name comes back with another
/// secret. Compose mounts the inode and not the name, and so does the hard link here: a rename over the file would leave
/// serve with the old one. Source of truth: docs/spec/api.md#access (the MAC covers the secret; serve looks at the file).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn works_with_no_other_command() {
    let db = TempDb::new().await;
    let (folder, mut env) = installed(&db, "").await;
    let mounted = folder.0.join("mounted_tokens");
    fs::hard_link(folder.0.join(FILE), &mounted).unwrap();
    let mount = mounted.display().to_string();
    env.retain(|(name, _)| *name != "BIGBROTR_TOKENS_FILE");
    env.push(("BIGBROTR_TOKENS_FILE", mount));
    let (role, addr, _) = serving(&env).await;
    let target = "/openapi.json";
    let mut read = 0;
    let mut known = async || {
        read += 1;
        let says = "the tokens file is read again";
        wait_until(says, &role, || async { role.count(says) == read }).await;
    };
    let new = || -> String {
        let (code, stdout, stderr) = folder.run(&["token", "new", "reader", "--json"], &[]);
        assert_eq!(code, Some(0), "{stderr}");
        let doc: Value = serde_json::from_str(&stdout).unwrap();
        doc["secret"].as_str().unwrap().to_owned()
    };

    let first = new();
    known().await;
    assert_eq!(status_of(addr, target, &first), 200);
    let (_, head, _) = page(addr, &format!("/login?token={first}"), &[]);
    let set = head
        .lines()
        .find_map(|l| l.strip_prefix("set-cookie: "))
        .unwrap();
    let cookie = format!("Cookie: {}", set.split(';').next().unwrap());
    let session = || page(addr, target, &[&cookie]).0;
    assert_eq!(session(), 200);

    let removed = folder.run(&["token", "remove", "reader", "--confirm=reader"], &[]);
    assert_eq!(removed.0, Some(0), "{}", removed.2);
    known().await;
    assert_eq!((status_of(addr, target, &first), session()), (401, 401));

    let second = new();
    known().await;
    assert_eq!((status_of(addr, target, &second), session()), (200, 401));
    assert_eq!(status_of(addr, target, &ops()), 200);
    let (status, log) = role.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
    assert!(!log.contains(&first) && !log.contains(&second), "{log}");
}

/// Property: no log line, at the most detail, and no form of `token` and `token remove` holds a secret; `token new` prints its own on
/// stdout alone. Source of truth: docs/spec/security.md#secrets, and the marker written here as the secret.
#[test]
fn secret_never_logged() {
    let folder = Folder::new("token_logged");
    let marker = "5ec4e7".repeat(8);
    folder.write(
        FILE,
        &format!("ops bbt_{marker} unlimited ops\nlab bbt_{marker}0 1M read\n"),
    );
    for args in [
        &["token", "--json", "-vvv"][..],
        &["token", "-vvv"],
        &["token", "remove", "none", "--confirm=none", "-vvv"],
        &["token", "remove", "ops", "-vvv"],
        &["token", "remove", "lab", "--confirm=lab", "--json", "-vvv"],
        &["token", "new", "reader", "-vvv"],
    ] {
        let (_, stdout, stderr) = folder.run(args, &[]);
        assert!(!stderr.contains("unrecognized"), "{args:?}: {stderr}");
        assert!(!stdout.contains("5ec4e7"), "{args:?}: {stdout}");
        assert!(!stderr.contains("5ec4e7"), "{args:?}: {stderr}");
        assert!(!stderr.contains("bbt_"), "{args:?}: {stderr}");
    }
}
