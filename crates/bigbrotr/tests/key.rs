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
// of the file, its path and mode, and `used_by` `[]`; `schema json` knows the three key documents; neither it nor the
// text, with every log level on, holds the key in hex (either case) or in its nsec form. Source of truth:
// docs/spec/cli.md#key ("npubs and users only, never a secret; `used_by` is `[]` before v0.5"),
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
    assert_eq!(key["used_by"], serde_json::json!([]));
    assert_eq!(shown_key(&dir), THREE_PUB);
    let shown = bigbrotr(&dir, &["key", "show", "-vv"]);
    assert_eq!(shown.status.code(), Some(0));
    let npub = key["npub"].as_str().unwrap();
    assert!(text(&shown).contains(npub), "{}", text(&shown));
    assert!(text(&shown).contains("used from v0.5"), "{}", text(&shown));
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
    assert_eq!(after.len(), 7, "{after:?}");
    for (name, bytes) in after {
        // 64 hex digits or `nsec1` and 58 characters, then one newline; the file that was there is as it was.
        let whole = match name.as_str() {
            "ch_admin" => 5,
            "identity_key" => 64,
            _ => 65,
        };
        assert_eq!(bytes, whole, "{name}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
