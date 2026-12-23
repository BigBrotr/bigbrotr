//! What an operator meets of serve (docs/spec/config.md#serve): the login link of `bigbrotr open`, and the warning of
//! `doctor`, through the binary.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

mod common;

/// A folder of its own under the target folder, removed at the end of the test.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("serve_{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("secrets")).unwrap();
        Folder(dir)
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.0.join(name), text).unwrap();
        fs::set_permissions(self.0.join(name), Permissions::from_mode(0o600)).unwrap();
    }

    /// The binary with `args` in the folder, with the variables `env` only of those that it reads.
    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
        for (name, _) in std::env::vars() {
            if name.starts_with("BIGBROTR_") || name.starts_with("COMPOSE_") {
                cmd.env_remove(name);
            }
        }
        cmd.args(args)
            .current_dir(&self.0)
            .env("BIGBROTR_SEEDS", common::seeds(3_000_000))
            .env("BIGBROTR_SECRETS_DIR", self.0.join("secrets"))
            .envs(env.iter().copied())
            .stdin(Stdio::null());
        cmd
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String, String) {
        let Output {
            status,
            stdout,
            stderr,
        } = self.command(args, env).output().unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (status.code(), text(stdout), text(stderr))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Property: `open` prints the login link of the token `ops`, or of the named one, and the command for another machine;
/// with the profile `proxy` on, from `.env` of the install folder or from the environment, also the link on the public
/// name. An unknown name exits 4 and prints no secret; a missing or empty file, one that others can read and one with a
/// bad line exit 2 and print no secret either. No log line holds the secret, also with the most detail. Source of truth:
/// the row of `open` in docs/spec/cli.md#short-commands, written out here, and the session of docs/spec/api.md#access.
#[test]
fn open_prints_login() {
    let folder = Folder::new("open");
    let (ops, read) = ("a1".repeat(24), "b2".repeat(24));
    let no_secret = |text: &str| {
        for secret in [&ops[..8], &read[..8]] {
            assert!(!text.contains(secret), "{text}");
        }
    };
    let missing = folder.run(&["open"], &[]);
    folder.write("secrets/serve_tokens", "# no token yet\n");
    let empty = folder.run(&["open"], &[]);
    for (code, stdout, stderr) in [missing, empty] {
        assert_eq!((code, stdout.as_str()), (Some(2), ""), "{stderr}");
        let first = "error: serve needs a tokens file with at least one token: secrets/serve_tokens is missing or empty\n";
        assert!(stderr.starts_with(first), "{stderr}");
    }

    let tokens = format!("ops bbt_{ops} unlimited ops\nlab bbt_{read} 200M read\n");
    folder.write("secrets/serve_tokens", &tokens);
    let two = |secret: &str| {
        format!(
            "on this machine:  http://127.0.0.1:7070/login?token=bbt_{secret}\n\
             from another machine, first:  ssh -L 7070:127.0.0.1:7070 <this host>\n"
        )
    };
    let public = |secret: &str| {
        let link = format!("https://nostr.example.org/login?token=bbt_{secret}");
        format!("{}on its public name:  {link}\n", two(secret))
    };
    let (code, stdout, stderr) = folder.run(&["open", "-vvv"], &[]);
    assert_eq!((code, stdout), (Some(0), two(&ops)), "{stderr}");
    no_secret(&stderr);
    assert_eq!(folder.run(&["open", "--token", "lab"], &[]).1, two(&read));

    let proxy = [
        ("COMPOSE_PROFILES", "proxy"),
        ("BIGBROTR_DOMAIN", "nostr.example.org"),
    ];
    assert_eq!(folder.run(&["open"], &proxy).1, public(&ops));
    assert_eq!(
        folder.run(&["open"], &proxy[..1]).1,
        two(&ops),
        "no name yet"
    );
    assert_eq!(folder.run(&["open"], &proxy[1..]).1, two(&ops), "no proxy");
    folder.write(
        ".env",
        "BIGBROTR_DATA=./data\nCOMPOSE_PROFILES=observe,proxy\nBIGBROTR_DOMAIN=nostr.example.org\n",
    );
    assert_eq!(folder.run(&["open"], &[]).1, public(&ops));
    let doc: Value = serde_json::from_str(&folder.run(&["open", "--json"], &[]).1).unwrap();
    assert_eq!(
        (&doc["format"], &doc["token"]),
        (&"bigbrotr.open/1".into(), &"ops".into())
    );
    assert_eq!(
        doc["public_link"],
        format!("https://nostr.example.org/login?token=bbt_{ops}")
    );

    let (code, stdout, stderr) = folder.run(&["open", "--token", "nope", "--json"], &[]);
    let problem: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        (code, &problem["what"]),
        (Some(4), &"token".into()),
        "{stdout}"
    );
    assert!(stderr.contains("its names: ops, lab"), "{stderr}");
    no_secret(&format!("{stdout}{stderr}"));

    folder.write(
        "secrets/serve_tokens",
        &format!("{tokens}phone bbt_{ops} 5 ops\n"),
    );
    let (code, stdout, stderr) = folder.run(&["open"], &[]);
    assert_eq!((code, stdout.as_str()), (Some(2), ""));
    assert!(stderr.contains("line 3: rows per minute"), "{stderr}");
    no_secret(&stderr);
    folder.write("secrets/serve_tokens", &tokens);
    let file = folder.0.join("secrets/serve_tokens");
    fs::set_permissions(&file, Permissions::from_mode(0o640)).unwrap();
    let (code, stdout, stderr) = folder.run(&["open"], &[]);
    assert_eq!((code, stdout.as_str()), (Some(2), ""));
    assert!(
        stderr.contains("chmod 600 secrets/serve_tokens"),
        "{stderr}"
    );
    no_secret(&stderr);
}

/// Property: `doctor` warns `public mode without a proxy` for `access = "public"` with neither the profile `proxy` nor
/// a trusted proxy, exit 0 and 3 with `--strict`; one of the two, or `private`, gives no warning. Source of truth:
/// docs/spec/cli.md#doctor.
#[tokio::test]
async fn public_without_proxy() {
    let db = TempDb::new().await;
    let folder = Folder::new(db.name());
    let base = |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.into());
    let ch = base(
        "BB_TEST_CLICKHOUSE",
        "http://bigbrotr:bigbrotr@127.0.0.1:18123",
    );
    let pg = base(
        "BB_TEST_POSTGRES",
        "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres",
    );
    let ch = format!("{}/{}", ch.trim_end_matches('/'), db.name());
    let pg = format!("{}/{}", pg.rsplit_once('/').unwrap().0, db.name());
    let doctor = |serve: &str, args: &[&str], more: &[(&str, &str)]| {
        folder.write(
            "bigbrotr.toml",
            &format!(
                "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"11GB\"\n[serve]\n{serve}\n"
            ),
        );
        let env = [
            ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
            ("BIGBROTR_POSTGRES_URL", pg.as_str()),
            ("BIGBROTR_CONFIG", "bigbrotr.toml"),
        ];
        let args = [&["doctor", "--json"], args].concat();
        let (code, stdout, stderr) = folder.run(&args, &[&env, more].concat());
        let doc: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stderr}"));
        let warns = doc["findings"].as_array().unwrap().iter().filter(|f| {
            f["key"] == "serve.access"
                && f["severity"] == "warning"
                && f["detail"]
                    .as_str()
                    .unwrap()
                    .starts_with("public mode without a proxy")
        });
        (code, warns.count(), doc["summary"]["warn"].clone())
    };
    let public = "access = \"public\"";
    assert_eq!(doctor(public, &[], &[]), (Some(0), 1, 1.into()));
    assert_eq!(doctor(public, &["--strict"], &[]), (Some(3), 1, 1.into()));
    let none = (Some(0), 0, Value::from(0));
    assert_eq!(
        doctor(
            public,
            &["--strict"],
            &[("COMPOSE_PROFILES", "observe,proxy")]
        ),
        none
    );
    let trusted = format!("{public}\ntrusted_proxies = [\"10.0.0.5\"]");
    assert_eq!(doctor(&trusted, &["--strict"], &[]), none);
    assert_eq!(doctor("access = \"private\"", &["--strict"], &[]), none);
    folder.write(
        ".env",
        "BIGBROTR_DATA=./data\nCOMPOSE_PROFILES=proxy\nBIGBROTR_DOMAIN=nostr.example.org\n",
    );
    assert_eq!(
        doctor(public, &["--strict"], &[]),
        none,
        "the profile of .env"
    );
}
