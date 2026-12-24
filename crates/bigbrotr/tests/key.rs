//! The key commands through the binary (docs/spec/cli.md#key) on key files written here: the key file format and the
//! file rules of docs/spec/security.md#secrets, the old file that `key new identity` keeps, and the document of
//! `key show`, which holds no byte of a secret.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use bigbrotr_core::nip19::{Input, decode};
use serde_json::Value;

/// The NIP-19 test vector of a secret key, in its two forms (NIP-19, "Examples").
const NSEC: &str = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
const NSEC_HEX: &str = "67dea2ed018072d675f5415ecfaed7d2597555e202d85b3d65ea4e58d2d92ffa";
/// BIP-340 test vector 0: the secret key 3 and its x-only public key.
const THREE: &str = "0000000000000000000000000000000000000000000000000000000000000003";
const THREE_PUB: &str = "f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9";

/// A new install folder of this test with an empty `secrets/`.
fn install(name: &str) -> PathBuf {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "key-{name}-{}-{}",
        std::process::id(),
        now.as_nanos()
    ));
    std::fs::create_dir_all(dir.join("secrets")).unwrap();
    dir
}

/// `text` as the file `name` of `dir` with `mode`.
fn write(dir: &Path, name: &str, text: &str, mode: u32) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    path
}

/// `bigbrotr <args>` in the install folder `dir`, as the `cli` service runs it: `BIGBROTR_SECRETS_DIR` is its
/// `secrets/`; standard input is no terminal.
fn bigbrotr(dir: &Path, args: &[&str]) -> Output {
    with_input(dir, args, Stdio::null())
}

fn with_input(dir: &Path, args: &[&str], input: Stdio) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(args)
        .current_dir(dir)
        .env("BIGBROTR_SECRETS_DIR", "secrets")
        .env_remove("BIGBROTR_CONFIG")
        .stdin(input)
        .output()
        .unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The public key, in hex, of the npub of `key show --json` in `dir`.
fn shown_key(dir: &Path) -> String {
    let out = bigbrotr(dir, &["key", "show", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let npub = doc["keys"][0]["npub"].as_str().unwrap();
    match decode(npub) {
        Ok(Input::Author(pk)) => hex::encode(pk.0),
        other => panic!("{npub}: {other:?}"),
    }
}

/// The UTC day of now, from `date -u`.
fn today() -> String {
    let out = Command::new("date").args(["-u", "+%F"]).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

// Property: `key import identity` takes a file of `nsec1…` and of 64 hex characters in lower or upper case, each
// with or without one final newline, and both forms of one key give one npub; it refuses an npub, 63 hex characters,
// a space inside the line and two lines with exit 2, and the key file stays as it was. Source of truth:
// docs/spec/security.md#secrets ("Key file format"), the NIP-19 test vector of a secret key in both forms, BIP-340
// test vector 0 (the key 3 and its public key).
#[test]
fn key_file_format() {
    let dir = install("format");
    let nsec_key = {
        write(
            &dir,
            "secrets/identity_key",
            &format!("{NSEC_HEX}\n"),
            0o600,
        );
        shown_key(&dir)
    };
    for (name, file, want) in [
        ("nsec", format!("{NSEC}\n"), nsec_key.as_str()),
        ("nsec-bare", NSEC.to_owned(), nsec_key.as_str()),
        ("hex", format!("{THREE}\n"), THREE_PUB),
        ("hex-upper", THREE.to_uppercase(), THREE_PUB),
    ] {
        std::fs::remove_dir_all(dir.join("secrets")).unwrap();
        std::fs::create_dir(dir.join("secrets")).unwrap();
        let from = write(&dir, name, &file, 0o600);
        let out = bigbrotr(&dir, &["key", "import", "identity", from.to_str().unwrap()]);
        assert_eq!(out.status.code(), Some(0), "{name}: {}", text(&out));
        assert_eq!(shown_key(&dir), want, "{name}");
        assert_eq!(
            std::fs::read_to_string(dir.join("secrets/identity_key")).unwrap(),
            file,
            "{name}: the import copies the file"
        );
    }
    let held = std::fs::read(dir.join("secrets/identity_key")).unwrap();
    let npub = bigbrotr_core::nip19::encode(&Input::Author(bigbrotr_core::PubKey(
        hex::decode(THREE_PUB).unwrap().try_into().unwrap(),
    )));
    for (name, file) in [
        ("npub", format!("{npub}\n")),
        ("hex63", format!("{}\n", &THREE[..63])),
        ("space", format!("{} {}\n", &THREE[..32], &THREE[32..])),
        ("lines", format!("{NSEC}\n{THREE}\n")),
    ] {
        let from = write(&dir, name, &file, 0o600);
        let out = bigbrotr(&dir, &["key", "import", "identity", from.to_str().unwrap()]);
        assert_eq!(out.status.code(), Some(2), "{name}: {}", text(&out));
        assert!(
            text(&out).contains("is not a key file"),
            "{name}: {}",
            text(&out)
        );
        assert_eq!(
            std::fs::read(dir.join("secrets/identity_key")).unwrap(),
            held,
            "{name}"
        );
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

// Property: `key import identity -` reads the key from standard input under the rules of a key file: it is written with
// mode 0600 and the old file stays; a text of no key, one over 4 KiB and an empty input exit 2, name standard input and
// change nothing. Source of truth: docs/spec/cli.md#rules (`-` is standard input), docs/spec/security.md#secrets, BIP-340
// test vector 0.
#[test]
fn import_from_stdin() {
    let dir = install("stdin");
    let key = write(&dir, "secrets/identity_key", NSEC, 0o600);
    let import = |text: &str| {
        let from = write(&dir, "typed", text, 0o644);
        let input = std::fs::File::open(from).unwrap();
        with_input(
            &dir,
            &["key", "import", "identity", "-", "--json"],
            input.into(),
        )
    };
    for bad in ["", "npub1\n", &"0".repeat(5000)] {
        let out = import(bad);
        assert_eq!(out.status.code(), Some(2), "{}", text(&out));
        assert!(text(&out).contains("standard input"), "{}", text(&out));
        assert_eq!(std::fs::read_to_string(&key).unwrap(), NSEC);
    }
    let out = import(&format!("{THREE}\n"));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["source_mode"], Value::Null);
    assert!(doc["old_file"].is_string(), "{doc}");
    assert_eq!(shown_key(&dir), THREE_PUB);
    assert_eq!(std::fs::metadata(&key).unwrap().mode() & 0o777, 0o600);
    std::fs::remove_dir_all(&dir).unwrap();
}

// Property (`key_file_rules` for the identity_key): `key show` with a group-readable, FIFO, oversized or missing
// `identity_key`, and `key import identity` of such a file, exit 2 with the reason and the path, print no byte of the
// file, and leave the key file as it was. Source of truth: docs/spec/security.md#secrets ("File rules ... Anything
// else stops the role with exit 2 and the reason"), the files written here.
#[test]
fn key_file_rules() {
    let dir = install("rules");
    let fifo = dir.join("fifo");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    std::fs::set_permissions(&fifo, std::fs::Permissions::from_mode(0o600)).unwrap();
    let marker = "0000000000000000000000000000000000000000000000000000000000000007";
    let cases = [
        (write(&dir, "group", marker, 0o640), "mode 0640"),
        (fifo, "a FIFO, not a regular file"),
        (
            write(&dir, "large", &"0".repeat(5000), 0o600),
            "more than 4096 bytes",
        ),
        (dir.join("missing"), "missing"),
    ];
    let key = dir.join("secrets/identity_key");
    for (bad, why) in &cases {
        // key show reads the key file of secrets/.
        let _ = std::fs::remove_file(&key);
        if bad.exists() {
            std::fs::rename(bad, &key).unwrap();
        }
        let out = bigbrotr(&dir, &["key", "show"]);
        assert_eq!(out.status.code(), Some(2), "{why}: {}", text(&out));
        assert!(text(&out).contains(why), "{why}: {}", text(&out));
        assert!(
            text(&out).contains("secrets/identity_key"),
            "{}",
            text(&out)
        );
        assert!(!text(&out).contains(marker), "{}", text(&out));
        if key.exists() {
            std::fs::rename(&key, bad).unwrap();
        }
    }
    let held = write(&dir, "secrets/identity_key", &format!("{THREE}\n"), 0o600);
    for (bad, why) in &cases {
        let out = bigbrotr(&dir, &["key", "import", "identity", bad.to_str().unwrap()]);
        assert_eq!(out.status.code(), Some(2), "{why}: {}", text(&out));
        assert!(text(&out).contains(why), "{why}: {}", text(&out));
        assert!(!text(&out).contains(marker), "{}", text(&out));
        assert_eq!(
            std::fs::read_to_string(&held).unwrap(),
            format!("{THREE}\n")
        );
    }
    let names: Vec<String> = std::fs::read_dir(dir.join("secrets"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, ["identity_key"], "no old file, no new file");
    std::fs::remove_dir_all(&dir).unwrap();
}

// Property (`key::new_keeps_old`): `key new identity --confirm=identity` writes a new key with mode 0600 and keeps the
// old file, its bytes and mode 0600, as `identity_key.old-<UTC date>`, and warns that relays which allow-listed the
// old key must be told, since no question did; with no key file it writes one and has nothing to warn of; outside a
// terminal without the confirmation, or with another name, it exits 2 and changes nothing; a second run on the same
// day exits 2 and changes nothing, so no old key is ever overwritten. Source of truth: docs/spec/cli.md#key,
// docs/spec/security.md#secrets ("keeps the old file as <name>.old-<UTC date> (mode 0600), warns that relays which
// allow-listed the old key must be told", "--confirm=<name> in a script"), `date -u` before and after the run.
#[test]
fn new_keeps_old() {
    let dir = install("new");
    let key = write(&dir, "secrets/identity_key", &format!("{THREE}\n"), 0o600);
    let names = || {
        let mut n: Vec<String> = std::fs::read_dir(dir.join("secrets"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        n.sort();
        n
    };
    for args in [
        &["key", "new", "identity"][..],
        &["key", "new", "identity", "--confirm=probe"],
    ] {
        let out = bigbrotr(&dir, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", text(&out));
        assert!(text(&out).contains("--confirm=identity"), "{}", text(&out));
        assert_eq!(std::fs::read_to_string(&key).unwrap(), format!("{THREE}\n"));
        assert_eq!(names(), ["identity_key"]);
    }
    let before = today();
    let out = bigbrotr(
        &dir,
        &["key", "new", "identity", "--confirm=identity", "--json"],
    );
    let after = today();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["format"], "bigbrotr.key.new/1");
    // The run may cross 00:00 UTC: the day is the one before it or the one after it.
    let old = doc["old_file"]
        .as_str()
        .and_then(|f| f.strip_prefix("secrets/"))
        .unwrap()
        .to_owned();
    assert!(
        [&before, &after]
            .iter()
            .any(|day| old == format!("identity_key.old-{day}")),
        "{old}: {before} or {after}"
    );
    assert!(
        doc["notes"][0]
            .as_str()
            .unwrap()
            .contains("allow-listed the old key"),
        "the warning that no question gave: {doc}"
    );
    assert_eq!(names(), ["identity_key".to_owned(), old.clone()]);
    let new = std::fs::read_to_string(&key).unwrap();
    assert!(
        new.starts_with("nsec1") && new.ends_with('\n'),
        "the nsec form"
    );
    assert!(
        !text(&out).contains(new.trim()),
        "the new secret is printed"
    );
    assert_ne!(shown_key(&dir), THREE_PUB);
    assert_eq!(
        std::fs::read_to_string(dir.join("secrets").join(&old)).unwrap(),
        format!("{THREE}\n")
    );
    for file in ["identity_key".to_owned(), old.clone()] {
        let meta = std::fs::metadata(dir.join("secrets").join(&file)).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o600, "{file}");
    }

    let again = bigbrotr(&dir, &["key", "new", "identity", "--confirm=identity"]);
    assert_eq!(again.status.code(), Some(2), "{}", text(&again));
    assert!(text(&again).contains(&old), "{}", text(&again));
    assert_eq!(std::fs::read_to_string(&key).unwrap(), new);
    assert_eq!(names(), ["identity_key".to_owned(), old]);
    std::fs::remove_dir_all(&dir).unwrap();

    let first = install("new-first");
    let out = bigbrotr(
        &first,
        &["key", "new", "identity", "--confirm=identity", "--json"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["old_file"], Value::Null);
    assert!(!doc["notes"].to_string().contains("allow-listed"), "{doc}");
    let meta = std::fs::metadata(first.join("secrets/identity_key")).unwrap();
    assert_eq!(meta.mode() & 0o777, 0o600);
    std::fs::remove_dir_all(&first).unwrap();
}

// Property: `key show --json` prints one line `bigbrotr.keys/1`, `"format"` then `"ok"`, with the npub of the key
// of the file, its path and mode, and `used_by` `["export"]`; `schema json` knows the three key documents; neither it nor the
// text, with every log level on, holds the key in hex (either case) or in its nsec form. Source of truth:
// docs/spec/cli.md#key ("npubs and uses only, never a secret"; `export` signs with the identity key),
// docs/spec/cli.md#json-contract, BIP-340 test vector 0, the NIP-19 test vector.
#[test]
fn show_holds_no_secret() {
    let dir = install("show");
    write(&dir, "secrets/identity_key", &format!("{THREE}\n"), 0o600);
    let out = bigbrotr(&dir, &["key", "show", "--json", "-vv"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let raw = String::from_utf8(out.stdout.clone()).unwrap();
    assert!(
        raw.starts_with("{\"format\":\"bigbrotr.keys/1\",\"ok\":true,"),
        "{raw}"
    );
    assert_eq!(raw.lines().count(), 1);
    for name in ["keys", "key.new", "key.import"] {
        let schema = bigbrotr(&dir, &["schema", "json", name]);
        assert_eq!(schema.status.code(), Some(0), "schema json {name}");
    }
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["format"], "bigbrotr.keys/1");
    assert_eq!(doc["ok"], true);
    let key = &doc["keys"][0];
    assert_eq!(key["name"], "identity");
    assert_eq!(key["file"], "secrets/identity_key");
    assert_eq!(key["mode"], "0600");
    assert_eq!(key["used_by"], serde_json::json!(["export"]));
    assert_eq!(shown_key(&dir), THREE_PUB);
    assert_eq!(doc["keys"][1]["name"], "probe");
    assert_eq!(doc["keys"][1]["npub"], Value::Null);
    let shown = bigbrotr(&dir, &["key", "show", "-vv"]);
    assert_eq!(shown.status.code(), Some(0));
    let npub = key["npub"].as_str().unwrap();
    assert!(text(&shown).contains(npub), "{}", text(&shown));
    assert!(text(&shown).contains("used by no role"), "{}", text(&shown));
    for out in [&out, &shown] {
        let all = text(out);
        for secret in [THREE, &THREE.to_uppercase(), &THREE[40..]] {
            assert!(!all.contains(secret), "{all}");
        }
        assert!(!all.contains("nsec1"), "{all}");
    }

    // The same for a key in the nsec form.
    write(&dir, "secrets/identity_key", NSEC, 0o400);
    for args in [
        &["key", "show", "--json", "-vv"][..],
        &["key", "show", "-vv"],
    ] {
        let all = text(&bigbrotr(&dir, args));
        assert!(
            !all.contains(&NSEC[5..]) && !all.contains(NSEC_HEX),
            "{all}"
        );
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

// Property: a write that the disk refuses leaves no secret file of `init --secrets` behind and no byte of another
// changes, so the next run writes each one whole: no empty password and no half key. Source of truth: the sentence that
// the command prints, and docs/spec/security.md#secrets ("Key file format"). A file size limit of 0 makes a write fail
// after the file is made, as a full disk does.
#[test]
fn full_disk_leaves_no_half_secret() {
    let dir = install("full");
    write(&dir, "bigbrotr.toml", "", 0o644);
    write(&dir, "secrets/ch_admin", "mine\n", 0o600);
    let files = || -> Vec<(String, u64)> {
        let mut files: Vec<_> = std::fs::read_dir(dir.join("secrets"))
            .unwrap()
            .map(|entry| entry.unwrap())
            .map(|e| {
                (
                    e.file_name().into_string().unwrap(),
                    e.metadata().unwrap().len(),
                )
            })
            .collect();
        files.sort();
        files
    };
    let before = files();
    let out = Command::new("sh")
        .args([
            "-c",
            "trap '' XFSZ; ulimit -f 0; exec \"$0\" init --secrets",
        ])
        .arg(env!("CARGO_BIN_EXE_bigbrotr"))
        .current_dir(&dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        text(&out).contains("what this run made is taken away again"),
        "{}",
        text(&out)
    );
    assert_eq!(files(), before);

    let out = bigbrotr(&dir, &["init", "--secrets"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let after = files();
    assert_eq!(after.len(), 10, "{after:?}");
    for (name, bytes) in after {
        // 64 hex digits or `nsec1` and 58 characters, then one newline; the file that was there is as it was.
        let whole = match name.as_str() {
            "ch_admin" => 5,
            "identity_key" => 64,
            "serve_tokens" => 71,
            _ => 65,
        };
        assert_eq!(bytes, whole, "{name}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A `bigbrotr.toml` in `dir` with a list of one relay, `auth` in `[collect]` and `tables` after it.
fn config(dir: &Path, auth: &str, tables: &str) {
    let text = format!(
        "[collect]\nrelays = [\"wss://relay.example.com\"]\nauth = \"{auth}\"\n[resources]\nmemory = \"8GB\"\n{tables}"
    );
    write(dir, "bigbrotr.toml", &text, 0o644);
}

// Property: `key new probe` writes a new key with mode 0600 and asks nothing for the first one; `key show` gives it the
// role that uses it with the values of the file, `["census"]` with `write_probe = true` and none without; a second
// `key new probe` changes nothing without its confirmation, and with it keeps the old file as
// `probe_key.old-<UTC date>`. The identity key stays as it is. Source of truth: docs/spec/cli.md#key,
// docs/spec/census.md#keys, `date -u` before and after the run.
#[test]
fn probe_key_made_shown_replaced() {
    let dir = install("probe");
    write(&dir, "secrets/identity_key", &format!("{THREE}\n"), 0o600);
    config(&dir, "on", "[census]\nwrite_probe = true\n");
    let shown = || {
        let out = bigbrotr(&dir, &["key", "show", "--json", "-c", "bigbrotr.toml"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let probe = dir.join("secrets/probe_key");

    let out = bigbrotr(
        &dir,
        &["key", "new", "probe", "--json", "-c", "bigbrotr.toml"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["name"], "probe");
    assert_eq!(doc["old_file"], Value::Null);
    assert!(
        doc["notes"].to_string().contains("--force-recreate census"),
        "{doc}"
    );
    let meta = std::fs::metadata(&probe).unwrap();
    assert_eq!(meta.mode() & 0o777, 0o600);
    let first = std::fs::read_to_string(&probe).unwrap();
    assert!(first.starts_with("nsec1") && first.ends_with('\n'));
    assert!(!text(&out).contains(first.trim()));
    let keys = shown();
    assert_eq!(keys["keys"][1]["npub"], doc["npub"]);
    assert_eq!(keys["keys"][1]["used_by"], serde_json::json!(["census"]));
    assert_eq!(
        keys["keys"][0]["used_by"],
        serde_json::json!(["export", "collect"])
    );

    for confirm in [None, Some("--confirm=identity")] {
        let args: Vec<&str> = ["key", "new", "probe"].into_iter().chain(confirm).collect();
        let out = bigbrotr(&dir, &args);
        assert_eq!(out.status.code(), Some(2), "{}", text(&out));
        assert!(text(&out).contains("--confirm=probe"), "{}", text(&out));
        assert_eq!(std::fs::read_to_string(&probe).unwrap(), first);
    }
    let days = [today(), {
        let out = bigbrotr(&dir, &["key", "new", "probe", "--confirm=probe"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        today()
    }];
    let kept = days.iter().find_map(|day| {
        std::fs::read_to_string(dir.join(format!("secrets/probe_key.old-{day}"))).ok()
    });
    assert_eq!(kept.as_deref(), Some(first.as_str()));
    assert_ne!(std::fs::read_to_string(&probe).unwrap(), first);

    config(&dir, "off", "");
    let keys = shown();
    assert_eq!(keys["keys"][1]["used_by"], serde_json::json!([]));
    assert_eq!(shown_key(&dir), THREE_PUB);
    // A file with an error still shows the keys, for the copy off this host.
    write(&dir, "bigbrotr.toml", "[collect]\nauth = 1\n", 0o644);
    let keys = shown();
    assert_eq!(keys["keys"].as_array().unwrap().len(), 3);
    assert!(keys["notes"].to_string().contains("not known"), "{keys}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `bigbrotr <role>` on the file of `dir`, whose keys are in its `secrets/`; no engine is set, so a role that starts
/// ends for that.
fn role(dir: &Path, role: &str) -> Output {
    let seeds = write(
        dir,
        "seeds.txt",
        "# date: 2027-01-20\n# network_rate: 100000\n# relays_per_event: 2\nwss://seed.example.net  # 1.000 1\n",
        0o644,
    );
    Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .arg(role)
        .current_dir(dir)
        .env_remove("BIGBROTR_CLICKHOUSE_URL")
        .env_remove("BIGBROTR_POSTGRES_URL")
        .env("BIGBROTR_SECRETS_DIR", "secrets")
        .env("BIGBROTR_CONFIG", "bigbrotr.toml")
        .env("BIGBROTR_SEEDS", seeds)
        .env("BIGBROTR_METRICS_LISTEN", "127.0.0.1:0")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

// Property (`key_file_rules` for the `probe_key`): with `write_probe = true` a group-readable file, a FIFO, a file of
// 5 KiB and a missing file each stop the census with exit 2 and the reason, before it reads an engine URL; a missing one
// names the command that makes it. With a good key the census logs its npub, and collect, which does not sign with it,
// reads none. Source of truth: docs/spec/security.md#secrets ("File rules"), docs/spec/census.md#write-probe.
#[test]
fn probe_key_stops_the_census() {
    let dir = install("probe-rules");
    config(&dir, "off", "[census]\nwrite_probe = true\n");
    let probe = dir.join("secrets/probe_key");
    let out = role(&dir, "census");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("bigbrotr key new probe"),
        "{}",
        text(&out)
    );
    let fifo = Command::new("mkfifo")
        .args(["-m", "600"])
        .arg(&probe)
        .status();
    assert!(fifo.unwrap().success());
    let out = role(&dir, "census");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(text(&out).contains("a FIFO"), "{}", text(&out));
    std::fs::remove_file(&probe).unwrap();
    for (key, mode, why) in [
        (NSEC_HEX.to_owned(), 0o640, "mode 0640"),
        ("0".repeat(5120), 0o600, "more than 4096 bytes"),
    ] {
        write(&dir, "secrets/probe_key", &key, mode);
        let out = role(&dir, "census");
        assert_eq!(out.status.code(), Some(2), "{why}: {}", text(&out));
        assert!(text(&out).contains(why), "{why}: {}", text(&out));
        assert!(!text(&out).contains(&NSEC_HEX[8..]), "{}", text(&out));
    }
    write(&dir, "secrets/probe_key", NSEC, 0o600);
    let started = "key loaded";
    let out = role(&dir, "census");
    assert!(text(&out).contains(started), "{}", text(&out));
    assert!(!text(&out).contains("secret file"), "{}", text(&out));
    assert!(!text(&role(&dir, "collect")).contains(started));

    // The identity key as the probe key: the census reads the other file only to compare.
    write(
        &dir,
        "secrets/identity_key",
        &NSEC_HEX.to_uppercase(),
        0o600,
    );
    let out = role(&dir, "census");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(text(&out).contains("are one key"), "{}", text(&out));
    assert!(!text(&out).contains(started), "{}", text(&out));
    std::fs::remove_dir_all(&dir).unwrap();
}

// Property (`own_events::enable_rule`): with `[census.publish] enabled = true` a missing key file stops the census with
// exit 2, the `identity_key` with the command that makes it and the one of `key_file` with its path; with the
// publication off the census asks for neither. Source of truth: docs/spec/nip66.md#enable, docs/spec/security.md#secrets ("File rules").
#[test]
fn publish_key_stops_the_census() {
    let dir = install("publish-rules");
    let relays = "relays = [\"wss://out.example.com\"]\n";
    let own = dir.join("secrets/monitor_key");
    let key_file = format!("key_file = {:?}\n", own.to_str().unwrap());
    for (line, names) in [
        ("", "bigbrotr key new identity"),
        (key_file.as_str(), "monitor_key"),
    ] {
        for enabled in [true, false] {
            let table = format!("[census.publish]\nenabled = {enabled}\n{relays}{line}");
            config(&dir, "off", &table);
            let out = role(&dir, "census");
            let refused = text(&out).contains("configuration invalid");
            assert_eq!(refused, enabled, "{names}: {}", text(&out));
            if enabled {
                assert_eq!(out.status.code(), Some(2), "{names}: {}", text(&out));
                assert!(text(&out).contains(names), "{names}: {}", text(&out));
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The seed of the first vector of docs/spec/nip85.md#service-key.
const SEED: &str = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";

/// The service key of the secret in the file at `path` for the view of `SEED`, by the core function that the vectors of
/// docs/spec/nip85.md#service-key hold.
fn service_of(path: &Path) -> String {
    use bigbrotr_core::sign::{Nip85Secret, derive_service_key, seeds_hash};
    let held = std::fs::read_to_string(path).unwrap();
    let Ok(secret) = bigbrotr_core::nip19::nsec::decode(held.trim()) else {
        panic!("the file holds no nsec");
    };
    let secret = Nip85Secret::from(&secret);
    let seed = bigbrotr_core::PubKey(hex::decode(SEED).unwrap().try_into().unwrap());
    let key = derive_service_key(&secret, 1, &seeds_hash(&[seed])).unwrap();
    bigbrotr_core::nip19::encode(&Input::Author(key.public_key()))
}

// Property (`key::new_nip85`, `key::replace_nip85`): the first `key new nip85` asks nothing and writes a file with mode
// 0600 of the running user; it, `key show` and their documents print the service key of the view of `[rank] seeds`, and
// no byte of the secret; with no seeds, and with a file that has an error, they say why there is no key. With a file in
// place any other confirmation changes nothing, and "nip85" keeps the old file as `nip85_key.old-<UTC date>` and warns
// that every service key is new. `init --secrets` makes none. Source of truth: `derive_service_key` over the bytes of the
// file, docs/spec/cli.md#key, the schema of `bigbrotr schema json keys`, `date -u` around the run.
#[test]
fn nip85_made_shown_replaced() {
    let dir = install("nip85");
    config(&dir, "off", "");
    let out = bigbrotr(&dir, &["init", "--secrets"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let nip85 = dir.join("secrets/nip85_key");
    assert!(dir.join("secrets/identity_key").exists() && !nip85.exists());
    let seeds = format!("[rank]\nseeds = [\"{SEED}\"]\n");
    config(&dir, "off", &seeds);
    let line = || {
        let out = bigbrotr(&dir, &["key", "show", "--json", "-c", "bigbrotr.toml"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        let line = doc["keys"]
            .as_array()
            .unwrap()
            .iter()
            .find(|k| k["name"] == "nip85");
        (line.unwrap().clone(), text(&out))
    };
    let (none, _) = line();
    assert_eq!((&none["file"], &none["npub"]), (&Value::Null, &Value::Null));

    let args = ["key", "new", "nip85", "--json", "-c", "bigbrotr.toml"];
    let out = bigbrotr(&dir, &args);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let meta = std::fs::metadata(&nip85).unwrap();
    let me = std::fs::metadata(&dir).unwrap().uid();
    assert_eq!((meta.mode() & 0o777, meta.uid()), (0o600, me));
    let first = std::fs::read_to_string(&nip85).unwrap();
    assert!(first.starts_with("nsec1") && first.ends_with('\n'));
    let service = service_of(&nip85);
    assert_eq!(doc["npub"], service.as_str());
    assert_eq!(
        doc["view"],
        "service key of the current view (algorithm 1, seeds 1093…6d96)"
    );
    assert!(
        doc["notes"]
            .to_string()
            .contains("[rank.publish] enabled = true"),
        "{doc}"
    );
    let (shown, all) = line();
    assert_eq!(
        (&shown["npub"], &shown["mode"]),
        (&doc["npub"], &Value::from("0600"))
    );
    assert_eq!(shown["used_by"], serde_json::json!([]));
    let on_screen = text(&bigbrotr(
        &dir,
        &["key", "show", "-vv", "-c", "bigbrotr.toml"],
    ));
    assert!(on_screen.contains(&service), "{on_screen}");
    for all in [text(&out), all, on_screen] {
        assert!(
            !all.contains("nsec1") && !all.contains(first[5..].trim()),
            "{all}"
        );
    }
    // The same key as hex characters, whose bytes a search can find.
    write(&dir, "secrets/nip85_key", NSEC_HEX, 0o600);
    for args in [
        &["key", "show", "-vv"][..],
        &["key", "show", "--json", "-vv"],
    ] {
        let all = text(&bigbrotr(&dir, &[args, &["-c", "bigbrotr.toml"]].concat()));
        assert!(all.contains("algorithm 1, seeds 1093…6d96"), "{all}");
        assert!(
            !all.contains(&NSEC_HEX[8..40]) && !all.contains("nsec1"),
            "{all}"
        );
    }
    write(&dir, "secrets/nip85_key", &first, 0o600);
    let schema = bigbrotr(&dir, &["schema", "json", "keys"]);
    let schema: Value = serde_json::from_slice(&schema.stdout).unwrap();
    let known = schema["$defs"]["KeyLine"]["properties"]
        .as_object()
        .unwrap();
    for name in shown.as_object().unwrap().keys() {
        assert!(known.contains_key(name), "{name}: {schema}");
    }

    for confirm in [None, Some("--confirm=identity"), Some("--confirm=NIP85")] {
        let args: Vec<&str> = ["key", "new", "nip85"].into_iter().chain(confirm).collect();
        let out = bigbrotr(&dir, &args);
        assert_eq!(out.status.code(), Some(2), "{}", text(&out));
        assert!(text(&out).contains("--confirm=nip85"), "{}", text(&out));
        assert_eq!(std::fs::read_to_string(&nip85).unwrap(), first);
    }
    let days = [today(), {
        let out = bigbrotr(&dir, &["key", "new", "nip85", "--confirm=nip85", "--json"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        assert!(
            text(&out).contains("must change their kind 10040"),
            "{}",
            text(&out)
        );
        today()
    }];
    let kept = days.iter().find_map(|day| {
        std::fs::read_to_string(dir.join(format!("secrets/nip85_key.old-{day}"))).ok()
    });
    assert_eq!(kept.as_deref(), Some(first.as_str()));
    assert_ne!(service_of(&nip85), service);

    config(&dir, "off", "");
    let (shown, _) = line();
    assert_eq!(shown["npub"], Value::Null);
    assert_eq!(shown["view"], "no service key: [rank] seeds is empty");
    write(&dir, "bigbrotr.toml", "[rank]\nseeds = 1\n", 0o644);
    let (shown, _) = line();
    assert_eq!(shown["npub"], Value::Null);
    assert!(
        shown["view"].as_str().unwrap().contains("has an error"),
        "{shown}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

// Property (`key_file_rules` and `key_file_format` for the `nip85_key`): with `[rank.publish] enabled = true` a
// group-readable file, a FIFO, a file of 5 KiB, a link to nothing, a missing file, an npub, 63 hex characters and two
// lines each stop maintain with exit 2 and the reason, before it reads an engine URL, and so does `config check`; no
// message holds the content. With a good file maintain logs the npub of the service key, and collect and the census, which
// do not sign with it, ask for no key. Source of truth: docs/spec/security.md#secrets ("File rules", "Key file format").
#[test]
fn nip85_key_stops_maintain() {
    let dir = install("nip85-rules");
    let tables = format!(
        "[rank]\nseeds = [\"{SEED}\"]\n[rank.publish]\nenabled = true\nrelays = [\"wss://out.example.com\"]\n"
    );
    config(&dir, "off", &tables);
    let nip85 = dir.join("secrets/nip85_key");
    let refused = |why: &str| {
        let out = role(&dir, "maintain");
        assert_eq!(out.status.code(), Some(2), "{why}: {}", text(&out));
        assert!(text(&out).contains(why), "{why}: {}", text(&out));
        assert!(!text(&out).contains(&NSEC_HEX[8..40]), "{}", text(&out));
        let out = bigbrotr(&dir, &["config", "check", "bigbrotr.toml", "--json"]);
        assert_eq!(out.status.code(), Some(2), "{why}: {}", text(&out));
        assert!(text(&out).contains(why), "{why}: {}", text(&out));
    };
    refused("bigbrotr key new nip85");
    std::os::unix::fs::symlink("nothing", &nip85).unwrap();
    refused("bigbrotr key new nip85");
    std::fs::remove_file(&nip85).unwrap();
    let fifo = Command::new("mkfifo")
        .args(["-m", "600"])
        .arg(&nip85)
        .status();
    assert!(fifo.unwrap().success());
    refused("a FIFO");
    std::fs::remove_file(&nip85).unwrap();
    let npub = bigbrotr_core::nip19::encode(&Input::Author(bigbrotr_core::PubKey(
        hex::decode(THREE_PUB).unwrap().try_into().unwrap(),
    )));
    for (key, mode, why) in [
        (NSEC_HEX.to_owned(), 0o640, "mode 0640"),
        ("0".repeat(5120), 0o600, "more than 4096 bytes"),
        (
            npub,
            0o600,
            "a key file holds one line, nsec1… or 64 hex characters",
        ),
        (
            NSEC_HEX[..63].to_owned(),
            0o600,
            "a key file holds one line",
        ),
        (
            format!("{NSEC_HEX}\n{THREE}\n"),
            0o600,
            "a key file holds one line",
        ),
    ] {
        write(&dir, "secrets/nip85_key", &key, mode);
        refused(why);
    }

    write(&dir, "secrets/nip85_key", &format!("{NSEC}\n"), 0o600);
    let out = role(&dir, "maintain");
    assert_ne!(out.status.code(), Some(0));
    let all = text(&out);
    assert!(all.contains(&service_of(&nip85)), "{all}");
    assert!(!all.contains("nsec1") && !all.contains(NSEC_HEX), "{all}");
    std::fs::remove_file(&nip85).unwrap();
    for other in ["collect", "census"] {
        let all = text(&role(&dir, other));
        assert!(
            !all.contains("nip85_key") && !all.contains("key loaded"),
            "{other}: {all}"
        );
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
