//! `bigbrotr config env` on an install folder (docs/spec/deploy.md#compose, #data-folder, docs/spec/cli.md
//! #short-commands): the files that it generates, what it leaves alone, what it refuses, the stale line of
//! `config check`, and what Docker Compose and the engines make of the result. The compose.yaml is the
//! one of the release.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bigbrotr_store::migrations::access::USERS;
use bigbrotr_store::testkit::{TempDb, fresh_name};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::common::closed_port;
use super::common::role::clickhouse_admin_url;
use super::stack::release_compose;
use super::{Removed, read, root, until};

/// The limits of `memory = "11GB"`, as docs/spec/deploy.md#compose writes them: the need of each service, and for
/// ClickHouse and collect 69 and 31% of what the needs leave, each rounded down (docs/spec/config.md#shares).
const LIMITS: &str = "\
BIGBROTR_MEM_CLICKHOUSE=6954299809          # the memory limits in bytes, from memory: bigbrotr config check
BIGBROTR_MEM_POSTGRES=268435456
BIGBROTR_MEM_COLLECT=3307502686
BIGBROTR_MEM_CENSUS=134217728
BIGBROTR_MEM_MAINTAIN=67108864
BIGBROTR_MEM_SERVE=268435456
";

/// The path of each file and folder, with its mode and its bytes.
type Tree = BTreeMap<PathBuf, (u32, Vec<u8>)>;

/// An install folder with the files that `init` leaves: `bigbrotr.toml`, `.env` with the three facts of the machine, and
/// the secret files without a key. It goes with the test.
pub(super) struct Install {
    pub(super) dir: PathBuf,
    _removed: Removed,
}

/// The other secret files that Compose gives to a service.
const OTHERS: [&str; 7] = [
    "ch_collect",
    "ch_census",
    "ch_reader",
    "pg_bigbrotr",
    "ch_reader_public",
    "pg_reader",
    "serve_cookie_key",
];

impl Install {
    pub(super) fn new() -> Install {
        let at = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
        let dir = at.join("install");
        fs::create_dir_all(dir.join("secrets")).unwrap();
        let install = Install {
            dir,
            _removed: Removed(at),
        };
        install.memory("11GB");
        install.set_env("");
        install.secret("ch_admin", "a password of the admin");
        install.secret("serve_tokens", "ops bbt_0b5ec4e7 unlimited ops");
        for (name, digit) in OTHERS.iter().zip(1..) {
            install.secret(name, &digit.to_string().repeat(64));
        }
        install
    }

    /// `bigbrotr.toml` with `memory`, and 2 cores, so that every machine gives the same files.
    pub(super) fn memory(&self, memory: &str) {
        let toml = format!(
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"{memory}\"\ncores = 2\n"
        );
        self.write("bigbrotr.toml", &toml);
    }

    /// `bigbrotr.toml` with `line` in `[census]`.
    pub(super) fn census(&self, line: &str) {
        self.memory("11GB");
        let toml = self.read("bigbrotr.toml");
        self.write("bigbrotr.toml", &format!("{toml}[census]\n{line}\n"));
    }

    /// A publication that the key of `key_file` signs.
    fn publish(&self, key_file: &str) {
        self.census(&format!(
            "[census.publish]\nenabled = true\nrelays = [\"wss://monitor.example.com\"]\nvantage = \"\"\n\
             key_file = \"{key_file}\""
        ));
    }

    fn uid(&self) -> u32 {
        fs::metadata(&self.dir).unwrap().uid()
    }

    fn gid(&self) -> u32 {
        fs::metadata(&self.dir).unwrap().gid()
    }

    /// The three facts of the machine, then `more`.
    pub(super) fn set_env(&self, more: &str) {
        self.write(".env", &self.facts(more));
    }

    fn facts(&self, more: &str) -> String {
        let (uid, gid) = (self.uid(), self.gid());
        format!("BIGBROTR_DATA=./data\nBIGBROTR_UID={uid}\nBIGBROTR_GID={gid}\n{more}")
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub(super) fn write(&self, name: &str, text: &str) {
        fs::write(self.path(name), text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    pub(super) fn secret(&self, name: &str, text: &str) {
        let name = format!("secrets/{name}");
        self.write(&name, &format!("{text}\n"));
        self.mode(&name, 0o600);
    }

    fn mode(&self, name: &str, mode: u32) {
        fs::set_permissions(self.path(name), Permissions::from_mode(mode)).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
        for (name, _) in std::env::vars().filter(|(name, _)| name.starts_with("BIGBROTR_")) {
            cmd.env_remove(name);
        }
        cmd.args(["-c", "bigbrotr.toml"])
            .args(args)
            .current_dir(&self.dir)
            .env("BIGBROTR_SEEDS", root().join("config/tracer-seeds.txt"))
            .env("BIGBROTR_SECRETS_DIR", "secrets")
            .stdin(Stdio::null());
        cmd
    }

    /// The exit code and the text (stdout, then stderr) of a command in the folder.
    fn run(&self, args: &[&str]) -> (i32, String) {
        ended(&self.command(args).output().unwrap())
    }

    /// `config env`, which has to end well; its document.
    pub(super) fn config_env(&self) -> Value {
        let (code, text) = self.run(&["config", "env", "--json"]);
        assert_eq!(code, 0, "config env: {text}");
        serde_json::from_str(&text).unwrap()
    }

    /// Every file and folder by its path in the folder of the test: the mode, and the bytes of a file or the target of a
    /// link.
    fn tree(&self) -> Tree {
        fn walk(at: &Path, base: &Path, tree: &mut Tree) {
            for entry in fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                let meta = fs::symlink_metadata(&path).unwrap();
                let bytes = if meta.is_dir() {
                    walk(&path, base, tree);
                    Vec::new()
                } else if meta.is_symlink() {
                    let target = fs::read_link(&path).unwrap();
                    target.to_str().unwrap().into()
                } else {
                    fs::read(&path).unwrap()
                };
                let name = path.strip_prefix(base).unwrap().to_owned();
                tree.insert(name, (meta.mode() & 0o7777, bytes));
            }
        }
        let mut tree = Tree::new();
        walk(&self.dir, &self.dir, &mut tree);
        tree
    }

    /// `docker compose config` in the folder, as `docker compose up -d` reads it: the files come from `.env`.
    fn compose(&self) -> Value {
        self.write("compose.yaml", &release_compose());
        let out = Command::new("docker")
            .args(["compose", "--profile", "*", "config", "--format", "json"])
            .current_dir(&self.dir)
            .env_clear()
            .envs(["PATH", "HOME"].map(|name| (name, std::env::var(name).unwrap_or_default())))
            .output()
            .unwrap();
        let (code, text) = ended(&out);
        assert_eq!(code, 0, "docker compose config: {text}");
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

fn ended(out: &Output) -> (i32, String) {
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code().unwrap(), text)
}

/// The SHA-256 of `text` in hex.
fn sha256(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The names of a list of a document.
fn names(doc: &Value, key: &str) -> Vec<String> {
    let list = doc[key]
        .as_array()
        .unwrap_or_else(|| panic!("{key}: {doc}"));
    list.iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

/// The hash of a role: the SHA-256 over the `text` of its file and what else it is given (docs/spec/config.md#reload,
/// "The hash of a role").
fn role_hash(text: &str, given: &[(&str, &str)]) -> String {
    let given = given
        .iter()
        .map(|(name, value)| format!("\0{name}\0{value}"));
    sha256(&(text.to_owned() + &given.collect::<String>()))
}

/// The path of the file of `service` in `deploy/roles/`: the name holds the first 16 hex digits of the hash.
fn role_path(service: &str, text: &str, given: &[(&str, &str)]) -> String {
    format!(
        "deploy/roles/{service}.{}.toml",
        &role_hash(text, given)[..16]
    )
}

// Property: `memory = "11GB"`, a `file://` target and both alert files give these files, with the limits of the shares
// in bytes. Each service has a file of its own with the keys that it reads, which only the owner reads, and the two
// lines of `.env` that a service takes are in `deploy/compose.yaml`. `docker compose config` reads them beside the
// release compose.yaml: each service has its limit and its file, maintain the two alert files with their variables and
// the copies of a backup, and each service that reads or writes a backup the backup folder and the target, migrate too,
// which looks for the backup before an upgrade; collect and census have neither line. The hash of the password is in
// one file, which only its owner reads, and no file or output holds a secret. Sources of truth: the texts here, written
// from docs/spec/deploy.md#compose, #compose-yaml, #sizing and #monitoring, docs/spec/config.md#reload and
// docs/spec/security.md#secrets; the hashes, computed here; Compose's own reading of the folder.
#[test]
fn config_env_golden() {
    let install = Install::new();
    let backups = install.dir.with_file_name("back ups");
    let backups = backups.to_str().unwrap();
    let own = format!("BIGBROTR_INSTANCE=attic\nBIGBROTR_BACKUP_URL=file://{backups}\n");
    install.set_env(&own);
    install.secret("notify_url", "https://chat.example/hook/of-notify");
    install.secret("heartbeat_url", "https://ping.example/of-heartbeat");
    let doc = install.config_env();
    assert_eq!(doc["format"], "bigbrotr.config.env/1");
    assert_eq!(
        names(&doc, "folders"),
        [
            "./data/clickhouse",
            "./data/postgres",
            "./data/disk",
            backups
        ]
    );
    assert_eq!(names(&doc, "then"), ["docker compose up -d"]);
    assert_eq!(doc["project"], "bigbrotr");
    let wrote = names(&doc, "files");
    let last = wrote.iter().rev().take(4).collect::<Vec<_>>();
    assert_eq!(
        last,
        [".env", "bigbrotr", "deploy/made", "deploy/compose.yaml"],
        "the block comes last"
    );

    let version = env!("CARGO_PKG_VERSION");
    let toml = &sha256(&install.read("bigbrotr.toml"))[..8];
    let env = &sha256(&install.facts(&own))[..8];
    let text = install.read(".env");
    let (start, generated) = text.split_once("BIGBROTR_GENERATED=").unwrap();
    assert_eq!(
        start,
        format!(
            "{}# >>> bigbrotr config env · generated · do not edit between these lines\n\
             COMPOSE_FILE=compose.yaml:deploy/compose.yaml\n{LIMITS}",
            install.facts(&own)
        )
    );
    let (inputs, end) = generated.split_once(" secrets:").unwrap();
    assert_eq!(inputs, format!("{version} toml:{toml} env:{env}"));
    assert_eq!(&end[8..], "\n# <<< bigbrotr config env\n");

    let relays = "[collect]\nrelays = [\"wss://relay.example.com\"]\n";
    let machine = "[resources]\nmemory = \"11GB\"\ncores = 2\n";
    let target = ("backup_url", &*format!("file://{backups}"));
    let of_maintain = [
        target,
        ("instance", "attic"),
        ("secret", "notify_url"),
        ("secret", "heartbeat_url"),
    ];
    let roles = [
        ("collect", format!("{relays}{machine}"), &[][..]),
        ("census", relays.to_owned(), &[]),
        ("maintain", format!("{relays}{machine}"), &of_maintain),
        (
            "serve",
            format!("{relays}[resources]\nmemory = \"11GB\"\n"),
            &[],
        ),
    ];
    let hashes = roles.each_ref();
    let hashes =
        hashes.map(|(service, text, given)| format!("{service}:{}", role_hash(text, given)));
    // The rights that ClickHouse starts with, by the file and the hidden kinds of docs/spec/collect.md#restricted.
    let rights = read("migrations/clickhouse/access.sql");
    let rights = sha256(&rights.replace("{restricted_kinds}", "4, 78, 1059, 30078"));
    // What the hash of an engine follows is proved beside its code; here it stands in its two places.
    let compose = install.read("deploy/compose.yaml");
    let of_engine = |mark: &str| {
        let (_, rest) = compose.split_once(mark).unwrap();
        assert!(rest[..16].bytes().all(|b| b.is_ascii_hexdigit()), "{rest}");
        &rest[..16]
    };
    let (of_clickhouse, of_postgres) = (
        of_engine("BIGBROTR_APPLIED: \""),
        of_engine("bigbrotr.applied="),
    );
    let hashes = format!(
        "{} clickhouse:{of_clickhouse} postgres:{of_postgres}",
        hashes.join(" ")
    );
    let [collect, census, maintain, serve] = roles.map(|(service, text, given)| {
        let path = role_path(service, &text, given);
        assert_eq!(install.read(&path), text, "{service}");
        path
    });
    let mut private: Vec<String> = [&collect, &census, &maintain, &serve]
        .map(|path| format!("600 {path}"))
        .to_vec();
    private.sort();
    let roles = install
        .tree()
        .into_iter()
        .filter(|(path, _)| path.starts_with("deploy/roles") && path != Path::new("deploy/roles"));
    let roles = roles.map(|(path, (mode, _))| format!("{mode:o} {}", path.display()));
    assert_eq!(roles.collect::<Vec<_>>(), private);

    assert_eq!(
        compose,
        format!(
            r#"# deploy/compose.yaml · generated by bigbrotr config env {version} · bigbrotr.toml {toml} · .env {env} · do not edit
x-file: &file {{type: bind, target: /etc/bigbrotr/bigbrotr.toml, read_only: true, bind: {{create_host_path: false}}}}
services:
  clickhouse:
    cpus: 1.50
    environment:
      BIGBROTR_ACCESS: "{rights}"
      BIGBROTR_APPLIED: "{of_clickhouse}"
    volumes:
      - {{type: bind, source: "{backups}", target: "/backups", bind: {{create_host_path: true}}}}
  postgres:
    command: [postgres, -c, shared_buffers=32MB, -c, maintenance_work_mem=16384kB, -c, work_mem=1024kB, -c, hash_mem_multiplier=1, -c, max_connections=50, -c, backend_flush_after=256kB, -c, autovacuum_max_workers=2, -c, max_parallel_workers_per_gather=0, -c, jit=off, -c, bigbrotr.applied={of_postgres}]
  migrate:
    environment:
      BIGBROTR_BACKUP_URL: "file://{backups}"
    volumes:
      - {{type: bind, source: "{backups}", target: "/backups", bind: {{create_host_path: true}}}}
  collect:
    cpus: 0.50
    environment:
      BIGBROTR_FILE_OF_ROLE: "collect:/etc/bigbrotr/bigbrotr.toml"
    volumes:
      - {{<<: *file, source: ./{collect}}}
  census:
    environment:
      BIGBROTR_FILE_OF_ROLE: "census:/etc/bigbrotr/bigbrotr.toml"
    volumes:
      - {{<<: *file, source: ./{census}}}
  maintain:
    environment:
      BIGBROTR_BACKUP_URL: "file://{backups}"
      BIGBROTR_INSTANCE: "attic"
      BIGBROTR_NOTIFY_URL_FILE: /run/secrets/notify_url
      BIGBROTR_HEARTBEAT_URL_FILE: /run/secrets/heartbeat_url
      BIGBROTR_FILE_OF_ROLE: "maintain:/etc/bigbrotr/bigbrotr.toml"
    secrets:
      - notify_url
      - heartbeat_url
    volumes:
      - {{<<: *file, source: ./{maintain}}}
      - {{<<: *file, source: ./deploy/config, target: /etc/bigbrotr/install}}
      - {{type: bind, source: "{backups}", target: "/backups", bind: {{create_host_path: true}}}}
  serve:
    environment:
      BIGBROTR_FILE_OF_ROLE: "serve:/etc/bigbrotr/bigbrotr.toml"
    volumes:
      - {{<<: *file, source: ./{serve}}}
  reader:
    environment:
      BIGBROTR_BACKUP_URL: "file://{backups}"
      BIGBROTR_INSTANCE: "attic"
      BIGBROTR_ROLES: "{hashes}"
  cli:
    environment:
      BIGBROTR_BACKUP_URL: "file://{backups}"
      BIGBROTR_INSTANCE: "attic"
    volumes:
      - {{type: bind, source: "{backups}", target: "/backups", bind: {{create_host_path: true}}}}
secrets:
  heartbeat_url: {{file: ./secrets/heartbeat_url}}
  notify_url: {{file: ./secrets/notify_url}}
"#
        )
    );
    assert_eq!(
        install.read("deploy/clickhouse/config.d/storage.xml"),
        "<clickhouse>
  <storage_configuration>
    <disks><backups><type>local</type><path>/backups/</path></backups></disks>
    <policies>
      <record><volumes><main><disk>default</disk></main></volumes></record>
      <derived><volumes><main><disk>default</disk></main></volumes></derived>
    </policies>
  </storage_configuration>
  <backups><allowed_disk>backups</allowed_disk></backups>
</clickhouse>
"
    );
    let rules = install.read("deploy/observe/rules/bigbrotr.yml");
    assert!(rules.contains("- alert: BackupLate"), "{rules}");

    let hash = sha256("a password of the admin");
    let holds = |what: &str| -> Vec<String> {
        let tree = install.tree();
        let of = |bytes: &[u8]| String::from_utf8_lossy(bytes).contains(what);
        let files = tree.iter().filter(|(_, (_, bytes))| of(bytes));
        files
            .map(|(path, (mode, _))| format!("{mode:o} {}", path.display()))
            .collect()
    };
    assert_eq!(holds(&hash), ["600 deploy/clickhouse/users.d/users.xml"]);
    for user in USERS {
        let hash = sha256(install.read(&format!("secrets/ch_{user}")).trim_end());
        let of_its_user = format!("USER {user} IDENTIFIED WITH sha256_hash BY '{hash}'");
        let file = "600 deploy/clickhouse/config.d/access.xml";
        assert_eq!(
            [holds(&hash), holds(&of_its_user)],
            [[file], [file]],
            "{user}"
        );
        assert!(!doc.to_string().contains(&hash));
    }
    let secrets = [
        ("ch_admin", "a password of the admin"),
        ("notify_url", "of-notify"),
        ("heartbeat_url", "of-heartbeat"),
    ];
    for (name, secret) in secrets {
        assert_eq!(holds(secret), [format!("600 secrets/{name}")]);
        assert!(!doc.to_string().contains(secret));
    }
    assert!(!doc.to_string().contains(&hash));

    let stack = install.compose();
    let limits: BTreeMap<String, String> = LIMITS
        .lines()
        .map(|line| line.split(' ').next().unwrap().split_once('=').unwrap())
        .map(|(key, bytes)| (key["BIGBROTR_MEM_".len()..].to_lowercase(), bytes.into()))
        .collect();
    for (service, bytes) in &limits {
        assert_eq!(
            stack["services"][service]["mem_limit"],
            bytes.as_str(),
            "{service}"
        );
    }
    let mounts = |service: &str| -> Vec<(String, String)> {
        let volumes = stack["services"][service]["volumes"].as_array().unwrap();
        let text = |v: &Value| v.as_str().unwrap().to_owned();
        volumes
            .iter()
            .map(|v| (text(&v["source"]), text(&v["target"])))
            .collect()
    };
    for service in ["clickhouse", "migrate", "maintain", "cli"] {
        let mount = (backups.to_owned(), "/backups".to_owned());
        assert!(
            mounts(service).contains(&mount),
            "{service}: {:?}",
            mounts(service)
        );
    }
    let real = fs::canonicalize(&install.dir).unwrap();
    let real = |path: &str| real.join(path).to_str().unwrap().to_owned();
    let of_service = |path: &str| (real(path), "/etc/bigbrotr/bigbrotr.toml".to_owned());
    // A writer syncs the disk of ClickHouse by its empty folder, and serve reads its free space (docs/spec/deploy.md#disk-folder).
    let disk = (real("data/disk"), "/disk".to_owned());
    for (service, path) in [("collect", &collect), ("census", &census)] {
        let given = [disk.clone(), of_service(path)];
        assert_eq!(mounts(service), given, "{service}");
    }
    // serve shows every key, from a folder that holds nothing else.
    let shown = (real("deploy/shown"), "/etc/bigbrotr/shown".to_owned());
    assert_eq!(mounts("serve"), [shown, disk, of_service(&serve)]);
    let shown = install.read("deploy/shown/bigbrotr.toml");
    assert_eq!(shown, format!("{relays}{machine}"));
    let copies = (real("deploy/config"), "/etc/bigbrotr/install".to_owned());
    for (service, given) in [
        ("maintain", of_service(&maintain)),
        ("maintain", copies),
        ("cli", of_service("bigbrotr.toml")),
    ] {
        let mounts = mounts(service);
        assert!(mounts.contains(&given), "{service}: {mounts:?}");
    }
    let url = format!("file://{backups}");
    for (service, target, instance) in [
        ("migrate", Some(&*url), None),
        ("collect", None, None),
        ("census", None, None),
        ("maintain", Some(&*url), Some("attic")),
        ("cli", Some(&*url), Some("attic")),
    ] {
        let env = &stack["services"][service]["environment"];
        assert_eq!(env["BIGBROTR_BACKUP_URL"].as_str(), target, "{service}");
        assert_eq!(env["BIGBROTR_INSTANCE"].as_str(), instance, "{service}");
    }
    let maintain = &stack["services"]["maintain"];
    for (name, variable) in [
        ("notify_url", "BIGBROTR_NOTIFY_URL_FILE"),
        ("heartbeat_url", "BIGBROTR_HEARTBEAT_URL_FILE"),
    ] {
        assert_eq!(
            maintain["environment"][variable],
            format!("/run/secrets/{name}")
        );
        let given = maintain["secrets"].as_array().unwrap();
        assert!(
            given.iter().any(|s| s["source"] == name),
            "{name}: {given:?}"
        );
        assert!(stack["services"]["collect"]["environment"][variable].is_null());
    }
}

// scale_lines, and the key files of each role. Property: collect has the scale 0 only in a file that stores no event,
// tor the scale 1 only with "tor" in `networks`, and each edit is stale until `config env` has run; a value that needs
// a key file gives it to its role alone, `key_file` in place of the identity key; what the default file adds is the
// same without them. With seeds of a ranking the limits of maintain and serve hold its bound. Sources of truth:
// docs/spec/deploy.md#services, docs/spec/security.md#secrets, docs/spec/config.md#shares, written here, and
// Compose's own reading of the folder.
#[test]
fn scale_and_keys_of_each_service() {
    const COLLECT: &str = "[collect]\nrelays = [\"wss://relay.example.com\"]\n";
    const MEMORY: &str = "[resources]\nmemory = \"11GB\"\ncores = 2\n";
    const PUBLISH: &str = "[census.publish]\nenabled = true\nrelays = [\"wss://monitor.example.com\"]\nvantage = \"\"\n";
    let install = Install::new();
    for (name, digit) in [
        ("identity_key", "5"),
        ("probe_key", "6"),
        ("nip66_key", "7"),
        ("nip85_key", "8"),
    ] {
        install.secret(name, &digit.repeat(64));
    }
    install.config_env();
    let identity = ("identity_key", "BIGBROTR_IDENTITY_KEY_FILE");
    let probe = ("probe_key", "BIGBROTR_PROBE_KEY_FILE");
    let key_file = format!("{PUBLISH}key_file = \"/run/secrets/nip66_key\"\n");
    let off = key_file.replace("true", "false");
    let ranks =
        "[rank]\nseeds = [\"3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d\"]\n";
    let signs =
        format!("{ranks}[rank.publish]\nenabled = true\nrelays = [\"wss://own.example.com\"]\n");
    let served = format!("{ranks}[rank.publish]\nenabled = true\n");
    let unsigned = signs.replace("true", "false");
    let nip85 = [("nip85_key", "BIGBROTR_NIP85_KEY_FILE")];
    type Keys<'a> = &'a [(&'a str, &'a str)];
    let none: Keys = &[];
    for (case, collect, census, scales, of_collect, of_census) in [
        ("the default", "", "", [1, 0], none, none),
        (
            "no event",
            "default = \"skip\"\n[collect.kinds]\nencrypted = \"skip\"\n",
            "",
            [0, 0],
            none,
            none,
        ),
        (
            "tor",
            "networks = [\"clearnet\", \"tor\"]\n",
            "",
            [1, 1],
            none,
            none,
        ),
        (
            "no tor",
            "networks = [\"clearnet\"]\n",
            "",
            [1, 0],
            none,
            none,
        ),
        ("auth", "auth = \"on\"\n", "", [1, 0], &[identity], none),
        ("a publication", "", PUBLISH, [1, 0], none, &[identity]),
        (
            "the probe",
            "",
            "[census]\nwrite_probe = true\n",
            [1, 0],
            none,
            &[probe],
        ),
        (
            "a key of its own",
            "auth = \"on\"\n",
            &key_file,
            [1, 0],
            &[identity],
            &[("nip66_key", "")],
        ),
        ("a publication that is off", "", &off, [1, 0], none, none),
        ("a ranking", "", ranks, [1, 0], none, none),
        ("a ranking that is signed", "", &signs, [1, 0], none, none),
        ("a ranking served only", "", &served, [1, 0], none, none),
        (
            "a ranking signed no more",
            "",
            &unsigned,
            [1, 0],
            none,
            none,
        ),
    ] {
        let before = install.read("bigbrotr.toml");
        let text = format!("{COLLECT}{collect}{MEMORY}{census}");
        install.write("bigbrotr.toml", &text);
        let (code, check) = install.run(&["config", "check"]);
        assert_eq!(code, 0, "{case}: {check}");
        assert_eq!(
            check.contains("generated files stale"),
            text != before,
            "{case}: {check}"
        );
        install.config_env();
        let (_, check) = install.run(&["config", "check"]);
        assert!(!check.contains("generated files stale"), "{case}: {check}");

        let written = install.read("deploy/compose.yaml");
        assert_eq!(
            written.contains("  collect:\n    cpus: 0.50\n    scale: 0\n"),
            scales[0] == 0,
            "{written}"
        );
        assert_eq!(
            written.contains("  tor:\n    scale: 1\n"),
            scales[1] == 1,
            "{written}"
        );
        assert_eq!(
            written.matches("scale: ").count(),
            usize::from(scales != [1, 0]),
            "{written}"
        );
        // of no other service, serve included (`deploy::nip85_secret_only_when_enabled`)
        let is_signed = census == signs || census == served;
        assert_eq!(
            written.contains("nip85_key"),
            is_signed,
            "{case}: {written}"
        );
        let services = &install.compose()["services"];
        let scale = |service: &str| services[service]["scale"].as_u64().unwrap_or(1);
        assert_eq!([scale("collect"), scale("tor")], scales, "{case}");
        // The ranking that maintain signs names the installation by its identity key, as the answers of serve do.
        let npub = |service: &str| &services[service]["environment"]["BIGBROTR_IDENTITY_NPUB"];
        let of_maintain = npub("maintain").as_str().unwrap();
        assert!(of_maintain.starts_with("npub1"), "{case}: {of_maintain}");
        assert_eq!(npub("maintain"), npub("serve"), "{case}");
        if census.contains("seeds = ") {
            // 64 and 256 MiB, each with the bound of the ranking, 11 GB / 16 = 687,500,000.
            let limit = |service: &str| services[service]["mem_limit"].as_str().unwrap();
            let limits = [limit("maintain"), limit("serve")];
            assert_eq!(limits, ["754608864", "955935456"], "{case}");
        }
        for (service, keys) in [
            ("collect", of_collect),
            ("census", of_census),
            ("maintain", if is_signed { &nip85 } else { none }),
            ("migrate", none),
            ("cli", none),
        ] {
            let of = &services[service];
            let secrets = of["secrets"].as_array().cloned().unwrap_or_default();
            let secrets = secrets.iter().map(|s| s["source"].as_str().unwrap());
            let secrets: Vec<&str> = secrets.filter(|s| s.ends_with("_key")).collect();
            let names: Vec<&str> = keys.iter().map(|(name, _)| *name).collect();
            assert_eq!(secrets, names, "{case}: {service}");
            let env = of["environment"].as_object().unwrap();
            let named = env.iter().filter(|(name, _)| name.ends_with("_KEY_FILE"));
            let named: BTreeMap<&str, &str> =
                named.map(|(k, v)| (&**k, v.as_str().unwrap())).collect();
            let want = keys.iter().filter(|(_, variable)| !variable.is_empty());
            let want: Vec<(&str, String)> = want
                .map(|(n, v)| (*v, format!("/run/secrets/{n}")))
                .collect();
            let want = want.iter().map(|(v, path)| (*v, &**path)).collect();
            assert_eq!(named, want, "{case}: {service}");
        }
    }
}

// Property: with `relays = []` no container of collect is made, and one of the census only where it has the ranking to
// send to a relay: not for a ranking that serve alone gives, and not for the publication of the monitor, which has
// measured nothing. Sources of truth: docs/spec/deploy.md#services, and Compose's own reading of the folder.
#[test]
fn census_only_where_it_has_work() {
    const NONE: &str = "[collect]\nrelays = []\n[resources]\nmemory = \"11GB\"\ncores = 2\n";
    let ranks = "[rank]\nseeds = [\"3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d\"]\n\
                 [rank.publish]\nenabled = true\n";
    let to_a_relay = "relays = [\"wss://own.example.com\"]\n";
    let monitor = format!("[census.publish]\nenabled = true\nvantage = \"\"\n{to_a_relay}");
    let install = Install::new();
    install.secret("identity_key", &"5".repeat(64));
    install.secret("nip85_key", &"8".repeat(64));
    for (case, more, census) in [
        ("imports alone", String::new(), 0),
        ("a ranking served only", ranks.to_owned(), 0),
        ("a ranking to a relay", format!("{ranks}{to_a_relay}"), 1),
        ("a monitor with no relay", monitor, 0),
    ] {
        install.write("bigbrotr.toml", &format!("{NONE}{more}"));
        install.config_env();
        let services = &install.compose()["services"];
        let scale = |service: &str| services[service]["scale"].as_u64().unwrap_or(1);
        assert_eq!([scale("collect"), scale("census")], [0, census], "{case}");
    }
}

// Property: only the block of `.env`, `deploy/` and the folders change. The lines of the operator keep every byte
// (a comment, a value with a space, `$`, `#` and quotes, no line end at the end, the line ends of Windows), and so do
// `compose.override.yaml` and `local/`; the override is in COMPOSE_FILE while it exists. `.env` keeps its mode, and a
// link stays a link. A second run writes no file, and a link that stands at the name of a new file is not followed.
// Source of truth: the bytes, the modes and the inodes before and after.
#[test]
fn config_env_touches_only_its_block() {
    let mark = "# >>> bigbrotr config env";
    for (more, end) in [
        ("", ""),
        ("# mine · é\nMY_KEY='a b $c #d' # \"quoted\"\n\n", ""),
        ("OTHER=\"it's\"", "\n"),
        ("OTHER=1\r\nMY_KEY=a b\r\n", ""),
    ] {
        let install = Install::new();
        let facts = install.facts(more);
        let facts = if more.contains('\r') {
            facts.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            facts
        };
        install.write("env-of-mine", &facts);
        install.mode("env-of-mine", 0o640);
        fs::remove_file(install.path(".env")).unwrap();
        symlink("env-of-mine", install.path(".env")).unwrap();
        install.write("compose.override.yaml", "services: {}  # mine\n");
        fs::create_dir_all(install.path("local/observe/rules")).unwrap();
        install.write("local/observe/rules/mine.yml", "groups: []\n");
        let victim = install.dir.with_file_name("victim");
        fs::write(&victim, "not of config env\n").unwrap();
        fs::create_dir_all(install.path("deploy/clickhouse/users.d")).unwrap();
        let new = install.path("deploy/clickhouse/users.d/.users.xml.new");
        symlink(&victim, &new).unwrap();
        let before = install.tree();

        install.config_env();
        let after = install.tree();
        assert_eq!(fs::read_to_string(&victim).unwrap(), "not of config env\n");
        assert!(!new.exists(), "the name of the new file is free again");
        for (path, was) in &before {
            if path == Path::new("env-of-mine") || path.starts_with("deploy") {
                continue;
            }
            assert_eq!(after.get(path), Some(was), "{}", path.display());
        }
        for path in after.keys().filter(|p| !before.contains_key(*p)) {
            let folder = path.starts_with("deploy") || path.starts_with("data");
            let made = folder || path == Path::new("bigbrotr");
            assert!(made, "{} is new", path.display());
        }
        let (mode, bytes) = &after[Path::new("env-of-mine")];
        assert_eq!(*mode, 0o640);
        let text = String::from_utf8(bytes.clone()).unwrap();
        let (outside, block) = text.split_at(text.find(mark).unwrap());
        assert_eq!(outside, format!("{facts}{end}"));
        let line_end = if more.contains('\r') { "\r\n" } else { "\n" };
        assert!(block.lines().count() == 10 && block.matches(line_end).count() == 10);
        let files = "COMPOSE_FILE=compose.yaml:deploy/compose.yaml:compose.override.yaml";
        assert!(block.lines().any(|l| l == files), "{block}");

        // A line that the operator adds after the block stays after it.
        fs::write(install.path(".env"), format!("{text}AFTER=1{line_end}")).unwrap();
        fs::remove_file(install.path("compose.override.yaml")).unwrap();
        install.config_env();
        let text = install.read(".env");
        assert!(
            text.starts_with(outside) && text.ends_with(&format!("{line_end}AFTER=1{line_end}"))
        );
        assert!(!text.contains("compose.override.yaml"), "{text}");

        let inodes = || -> Vec<_> {
            let tree = install.tree();
            let ino = |p: &PathBuf| fs::symlink_metadata(install.path(p.to_str().unwrap()));
            tree.keys()
                .map(|p| (p.clone(), ino(p).unwrap().ino()))
                .collect()
        };
        let (tree, was) = (install.tree(), inodes());
        let doc = install.config_env();
        assert_eq!(
            (names(&doc, "files").len(), names(&doc, "folders").len()),
            (0, 0)
        );
        assert_eq!((install.tree(), inodes()), (tree, was));
    }
}

// Property: a run that is refused names the reason and the way forward, changes no byte and makes no folder, and prints
// no value that a rule refuses; `config check` exits 2 on the same folder wherever the reason is in the folder. Source
// of truth: docs/spec/cli.md#short-commands (exit 2) and docs/spec/config.md#errors; the tree before and after.
#[test]
fn config_env_refuses_before_it_writes() {
    type Case = (&'static str, fn(&Install), &'static str);
    let cases: &[Case] = &[
        ("an invalid file", |i| i.memory("11 potatoes"), "memory"),
        (
            "a block with no end",
            |i| i.set_env("# >>> bigbrotr config env\nA=1\n"),
            "line 4 begins has no line that ends it",
        ),
        (
            "two blocks",
            |i| {
                let block = "# >>> bigbrotr config env\n# <<< bigbrotr config env\n";
                i.set_env(&block.repeat(2));
            },
            "line 6 begins a second block",
        ),
        (
            "a key of the block outside it",
            |i| i.set_env("COMPOSE_FILE=compose.yaml\n"),
            "line 4 of .env sets COMPOSE_FILE",
        ),
        (
            "a value of the shell",
            |i| i.set_env("BIGBROTR_BACKUP_URL=file://$HOME/backups\n"),
            "line 4 of .env gives BIGBROTR_BACKUP_URL a value that only the shell",
        ),
        (
            "an instance of the shell",
            |i| i.set_env("BIGBROTR_INSTANCE=\"$HOSTNAME\"\n"),
            "line 4 of .env gives BIGBROTR_INSTANCE a value that only the shell",
        ),
        (
            "a database beside the files of the installation",
            |i| i.census("geo_database = \"country.mmdb\""),
            "the census cannot be given the folder of [census] geo_database",
        ),
        (
            "a database in secrets/",
            |i| i.census("asn_database = \"./secrets/asn.mmdb\""),
            "the census cannot be given the folder of [census] asn_database",
        ),
        (
            "a database in the folder of the files of the container",
            |i| i.census("geo_database = \"/etc/country.mmdb\""),
            "the census cannot be given the folder of [census] geo_database",
        ),
        (
            "a database above the install folder",
            |i| i.census("geo_database = \"geo/../../country.mmdb\""),
            "the census cannot be given the folder of [census] geo_database",
        ),
        (
            "a key file of another place",
            |i| {
                i.secret("../nip66_key", &"7".repeat(64));
                i.publish(i.path("nip66_key").to_str().unwrap());
            },
            "nip66_key\" names no key file of its own",
        ),
        (
            "a key file above secrets/",
            |i| {
                i.secret("../nip66_key", &"7".repeat(64));
                i.publish("/run/secrets/../nip66_key");
            },
            "names no key file of its own",
        ),
        (
            "the folder above secrets/ as the key file",
            |i| i.publish("/run/secrets/.."),
            "a folder, not a regular file",
        ),
        (
            "the folder secrets/ as the key file",
            |i| i.publish("/run/secrets/"),
            "a folder, not a regular file",
        ),
        (
            "the file of another secret as the key file",
            |i| {
                i.secret("serve_cookie_key", &"7".repeat(64));
                i.publish("/run/secrets/serve_cookie_key");
            },
            "names no key file of its own",
        ),
        (
            "a key file that is missing",
            |i| i.publish("/run/secrets/nip66_key"),
            "there is no file secrets/nip66_key",
        ),
        (
            "no identity key for a publication",
            |i| {
                i.census(
                    "[census.publish]\nenabled = true\nrelays = [\"wss://monitor.example.com\"]",
                )
            },
            "enabled = true in [census.publish] needs the identity key",
        ),
        (
            "a folder that is a volume",
            |i| i.set_env("BIGBROTR_DATA=data\n"),
            "BIGBROTR_DATA of .env is not a folder",
        ),
        (
            "a folder above",
            |i| i.set_env("BIGBROTR_DATA=./../data\n"),
            "BIGBROTR_DATA of .env is not a folder",
        ),
        (
            "links in a circle",
            |i| {
                symlink("hop", i.path("data")).unwrap();
                symlink("./data/", i.path("hop")).unwrap();
            },
            "cannot follow the links of the folder ./data/clickhouse",
        ),
        (
            "a project that Compose refuses",
            |i| i.set_env("COMPOSE_PROJECT_NAME=My Relays\n"),
            "COMPOSE_PROJECT_NAME of .env is no name of a project",
        ),
        (
            "a uid that is a name",
            |i| i.set_env("BIGBROTR_UID=me\n"),
            "BIGBROTR_UID of .env is not a number",
        ),
        (
            "a missing secret file",
            |i| {
                fs::remove_file(i.path("secrets/ch_census")).unwrap();
                fs::remove_file(i.path("secrets/serve_tokens")).unwrap();
            },
            "missing: secrets/ch_census, secrets/serve_tokens",
        ),
        (
            "no token",
            |i| i.secret("serve_tokens", "# none"),
            "secrets/serve_tokens is missing or empty",
        ),
        (
            "a line that is no token",
            |i| i.secret("serve_tokens", "ops hunter2 unlimited"),
            "line 1",
        ),
        (
            "a public name that is configuration of Caddy",
            |i| {
                i.set_env(
                    "COMPOSE_PROFILES=proxy\nBIGBROTR_DOMAIN='a.example { respond hunter2 }'\n",
                )
            },
            "BIGBROTR_DOMAIN of .env is no host name",
        ),
        (
            "a refused target",
            |i| i.set_env("BIGBROTR_BACKUP_URL=s3://bucket/x?password=hunter2\n"),
            "BIGBROTR_BACKUP_URL",
        ),
        (
            "an s3:// target with no credentials",
            |i| i.set_env("BIGBROTR_BACKUP_URL=s3://bucket/x\n"),
            "secrets/backup_credentials is missing",
        ),
        (
            "no ch_admin",
            |i| fs::remove_file(i.path("secrets/ch_admin")).unwrap(),
            "secrets/ch_admin cannot be used: missing",
        ),
        (
            "a ch_admin that others read",
            |i| i.mode("secrets/ch_admin", 0o644),
            "secrets/ch_admin cannot be used: mode 0644",
        ),
        (
            "no ch_census",
            |i| fs::remove_file(i.path("secrets/ch_census")).unwrap(),
            "missing: secrets/ch_census",
        ),
        (
            "an empty ch_reader",
            |i| i.write("secrets/ch_reader", ""),
            "secrets/ch_reader cannot be used: empty",
        ),
        (
            "a .env that is not text",
            |i| fs::write(i.path(".env"), b"BIGBROTR_DATA=./data\n\xff\n").unwrap(),
            ".env cannot be read",
        ),
    ];
    for (case, prepare, reason) in cases {
        let install = Install::new();
        prepare(&install);
        let before = install.tree();
        for args in [&["config", "env"][..], &["config", "check"]] {
            let (code, text) = install.run(args);
            assert_eq!(code, 2, "{case}: {args:?}: {text}");
            assert!(text.contains(reason), "{case}: {args:?}: {text}");
            assert!(!text.contains("hunter2"), "{case}: {args:?}: {text}");
        }
        assert_eq!(install.tree(), before, "{case}");
    }

    // The cases of config env alone: no install folder yet, another file than the one of the services, another uid.
    let install = Install::new();
    fs::remove_file(install.path(".env")).unwrap();
    let before = install.tree();
    let (code, text) = install.run(&["config", "env"]);
    assert!(
        code == 2 && text.contains(".env sets no BIGBROTR_DATA"),
        "{text}"
    );
    assert_eq!(install.run(&["config", "check"]).0, 0, "no install folder");
    assert_eq!(install.tree(), before);
    symlink("gone", install.path(".env")).unwrap();
    let (code, text) = install.run(&["config", "env"]);
    let link = ".env is a link to a file that is not there";
    assert!(code == 2 && text.contains(link), "{text}");
    assert!(!install.path("gone").exists() && !install.path("deploy").exists());

    let install = Install::new();
    install.write(
        "draft.toml",
        &install.read("bigbrotr.toml").replace("11GB", "12GB"),
    );
    let before = install.tree();
    let (code, text) = install.run(&["-c", "draft.toml", "config", "env"]);
    assert_eq!(code, 2, "{text}");
    let (code, text) = install.run(&["config", "check", "draft.toml"]);
    assert!(
        code == 0 && !text.contains("generated files"),
        "a draft: {text}"
    );
    assert_eq!(install.tree(), before);

    let other = install.uid() + 1;
    install.set_env(&format!("BIGBROTR_UID={other}\n"));
    let before = install.tree();
    let (code, text) = install.run(&["config", "env"]);
    let reason = format!("BIGBROTR_UID of .env is {other}");
    assert!(code == 2 && text.contains(&reason), "{text}");
    assert_eq!(install.tree(), before);
}

// Property: after a run, a target that a rule refuses, whatever it holds in the place of a credential, ends config check
// and config env with exit 2; neither prints a part of the line, and no file changes. Sources of truth: the parts of the
// line; docs/spec/deploy.md#backup (the forms of a target), docs/spec/config.md#reload.
#[test]
fn refused_target_writes_nothing() {
    let install = Install::new();
    install.config_env();
    for (line, parts) in [
        (
            "s3://bucket7/dir7?endpoint=http://user7:hunter2@host7:9000",
            &["bucket7", "dir7", "user7", "hunter2", "host7"][..],
        ),
        (
            "s3://bucket7/dir7?secret7=hunter2",
            &["bucket7", "dir7", "secret7", "hunter2"],
        ),
        (
            "s3://user7:hunter2@bucket7",
            &["user7", "hunter2", "bucket7"],
        ),
        ("ftp7://host7/hunter2", &["ftp7", "host7", "hunter2"]),
    ] {
        install.set_env(&format!("BIGBROTR_BACKUP_URL={line}\n"));
        let before = install.tree();
        for args in [
            &["config", "env"][..],
            &["config", "env", "--json"],
            &["config", "check"],
            &["config", "check", "--json"],
        ] {
            let (code, text) = install.run(args);
            assert_eq!(code, 2, "{line}: {args:?}: {text}");
            assert!(text.contains("BIGBROTR_BACKUP_URL"), "{line}: {text}");
            for part in parts {
                assert!(!text.contains(part), "{line}: {args:?}: {text}");
            }
        }
        assert_eq!(install.tree(), before, "{line}");
    }
}

// Property: the two files that a backup copies are `bigbrotr.toml` byte for byte, its comments too, and the lines of the
// operator without the block of config env, with one line end each, also with a run after the block is there, each with
// mode 0600; a file with only comments added is copied too. Sources of truth: the bytes that the test wrote,
// docs/spec/deploy.md#install-files.
#[test]
fn config_env_writes_the_copy() {
    let install = Install::new();
    let own = install.facts("BIGBROTR_INSTANCE='the attic' # upstairs\r\n# no more");
    install.write(".env", &own);
    let toml = install.read("bigbrotr.toml");
    for text in [toml.clone(), format!("# mine: é\r\n{toml}\n\n# the end")] {
        install.write("bigbrotr.toml", &text);
        install.config_env();
        assert_eq!(install.read("deploy/config/bigbrotr.toml"), text);
        let env = install.read("deploy/config/env");
        assert!(!env.contains("bigbrotr config env"), "{env}");
        assert_eq!(env.trim_end(), own.replace("\r\n", "\n"));
        let tree = install.tree();
        for file in ["deploy/config/bigbrotr.toml", "deploy/config/env"] {
            assert_eq!(tree[Path::new(file)].0, 0o600, "{file}");
        }
    }
    assert!(install.read(".env").contains("# >>> bigbrotr config env"));
}

// Property: the command that a `.env` without one of the three facts of the machine gets adds each fact that is not
// there and no other, on a line of its own also when the last line of the file has no end: the folder of the operator
// stays the data folder, and the next run ends well. Sources of truth: the command, run by a shell, and the bytes of
// `.env` before it.
#[test]
fn a_missing_fact_is_added_alone() {
    let install = Install::new();
    let (uid, gid) = (
        format!("BIGBROTR_UID={}\n", install.uid()),
        format!("BIGBROTR_GID={}\n", install.gid()),
    );
    let mine = "BIGBROTR_DATA=./mine";
    for (own, added, data) in [
        (format!("{mine}\n{gid}"), uid.clone(), "./mine"),
        (
            format!("{mine}\n{}", uid.trim_end()),
            format!("\n{gid}"),
            "./mine",
        ),
        (
            format!("{mine} # my disk"),
            format!("\n{uid}{gid}"),
            "./mine",
        ),
        (
            format!("{uid}{gid}"),
            "BIGBROTR_DATA=./data\n".into(),
            "./data",
        ),
        (
            String::new(),
            format!("BIGBROTR_DATA=./data\n{uid}{gid}"),
            "./data",
        ),
    ] {
        install.write(".env", &own);
        let (code, text) = install.run(&["config", "env", "--json"]);
        assert_eq!(code, 2, "{own:?}: {text}");
        let doc: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        let steps = names(&doc, "fix");
        assert_eq!(steps[1..], ["bigbrotr config env"], "{own:?}");
        let mut shell = Command::new("sh");
        shell.args(["-c", &steps[0]]).current_dir(&install.dir);
        assert!(shell.status().unwrap().success(), "{}", steps[0]);
        assert_eq!(install.read(".env"), format!("{own}{added}"));
        install.config_env();
        assert!(install.path(data).join("clickhouse").is_dir(), "{own:?}");
        if install.path("data").exists() {
            assert_eq!(data, "./data", "{own:?}");
        }
    }
}

// Property: what config env may not write ends the run with exit 1 and names it: a `.env` that its owner made read-only
// stays as it is, with nothing else written; a folder of deploy/ with no right to write, the one of the files of the
// services too, leaves deploy/compose.yaml and `.env` as they were, and config check says stale until a run ends.
// Source of truth: docs/spec/deploy.md#one-run and docs/spec/cli.md#short-commands (exit 1).
#[test]
fn config_env_with_no_right_to_write() {
    let install = Install::new();
    install.mode(".env", 0o444);
    let before = install.tree();
    let (code, text) = install.run(&["config", "env"]);
    assert!(code == 1 && text.contains(".env was not written"), "{text}");
    assert_eq!(install.tree(), before);

    install.mode(".env", 0o600);
    install.config_env();
    install.memory("32GB");
    let applied = |path: &str| path == ".env" || path == "deploy/compose.yaml";
    let applied = || {
        let tree = install.tree().into_iter();
        tree.filter(|(path, _)| applied(path.to_str().unwrap()))
            .collect::<Tree>()
    };
    let before = applied();
    for (folder, file) in [
        ("deploy/roles", "deploy/roles/collect."),
        (
            "deploy/clickhouse/config.d",
            "deploy/clickhouse/config.d/machine.xml",
        ),
    ] {
        install.mode(folder, 0o555);
        let (code, text) = install.run(&["config", "env"]);
        install.mode(folder, 0o755);
        assert_eq!(code, 1, "{folder}: {text}");
        assert!(text.contains("was not written"), "{folder}: {text}");
        assert!(text.contains(file), "{folder}: {text}");
        assert_eq!(applied(), before, "{folder}");
        let (code, text) = install.run(&["config", "check"]);
        assert!(
            code == 0 && text.contains("generated files stale"),
            "{folder}: {text}"
        );
    }
    install.config_env();
    let (_, text) = install.run(&["config", "check", "--strict"]);
    assert!(!text.contains("generated files stale"), "{text}");
}

// Property: the profile that puts Caddy in front of serve needs the name that Caddy asks a certificate for: with none,
// `config check` and `config env` exit 2 with both variables and nothing is written; with one, or with another profile,
// they run. Source of truth: the row of docs/spec/config.md#errors.
#[test]
fn proxy_needs_domain() {
    let install = Install::new();
    for (lines, refused) in [
        ("COMPOSE_PROFILES=proxy\n", true),
        ("COMPOSE_PROFILES=proxy\nBIGBROTR_DOMAIN=\n", true),
        (
            "COMPOSE_PROFILES='observe, proxy'\nBIGBROTR_DOMAIN=' '\n",
            true,
        ),
        ("COMPOSE_PROFILES=*\n", true),
        (
            "COMPOSE_PROFILES=proxy\nBIGBROTR_DOMAIN=nostr.example.org\n",
            false,
        ),
        ("COMPOSE_PROFILES=observe\n", false),
        ("BIGBROTR_DOMAIN=nostr.example.org\n", false),
    ] {
        install.set_env(lines);
        let before = install.tree();
        for args in [&["config", "check"][..], &["config", "env"]] {
            let (code, text) = install.run(args);
            let named = text.contains("COMPOSE_PROFILES") && text.contains("BIGBROTR_DOMAIN=");
            assert_eq!(
                (code == 2, named),
                (refused, refused),
                "{lines}{args:?}: {code} {text}"
            );
        }
        assert_eq!(install.tree() == before, refused, "{lines}");
    }
}

// Property: the site block of Caddy stands in `deploy/caddy/Caddyfile` with the public name while the profile `proxy`
// is on; another name changes it, and with the profile off a run writes none. Your files of `local/caddy/` stay as they
// are. Source of truth: the block of docs/spec/deploy.md#public, read from the spec text.
#[test]
fn proxy_files() {
    let install = Install::new();
    let spec = read("docs/spec/deploy.md");
    let part = spec.split("one site block").nth(1).unwrap();
    let block = part.split("```\n").nth(1).unwrap();
    install.set_env("BIGBROTR_DOMAIN=nostr.example.org\n");
    install.config_env();
    assert!(!install.path("deploy/caddy").exists() && !install.path("local/caddy").exists());

    fs::create_dir_all(install.path("local/caddy")).unwrap();
    install.write("local/caddy/tls.caddy", "tls internal\n");
    for name in ["bigbrotr.example.org", "nostr.example.org"] {
        install.set_env(&format!("COMPOSE_PROFILES=proxy\nBIGBROTR_DOMAIN={name}\n"));
        let wrote = names(&install.config_env(), "files");
        assert!(
            wrote.iter().any(|f| f == "deploy/caddy/Caddyfile"),
            "{wrote:?}"
        );
        let file = install.read("deploy/caddy/Caddyfile");
        let (comment, site) = file.split_once('\n').unwrap();
        assert!(comment.starts_with("# generated by bigbrotr config env"));
        assert_eq!(site, block.replace("bigbrotr.example.org", name));
    }
    assert_eq!(install.read("local/caddy/tls.caddy"), "tls internal\n");
}

// Property: in a folder that has no `ch_reader_public`, `pg_reader` and `serve_cookie_key`, as an upgrade can find it,
// config check says that the generated files are stale and writes nothing; config env writes them, each 64 hex digits of
// its own and mode 0600, makes the folder of Caddy for the operator, and leaves every other secret as it was; a second run
// changes nothing. Source of truth: docs/spec/deploy.md#secrets; the owner and the mode as the kernel gives them.
#[test]
fn upgrade_writes_the_new_secrets() {
    let install = Install::new();
    install.set_env("COMPOSE_PROFILES=proxy\nBIGBROTR_DOMAIN=nostr.example.org\n");
    install.config_env();
    fs::remove_dir(install.path("data/caddy")).unwrap();
    let new = [
        "secrets/ch_reader_public",
        "secrets/pg_reader",
        "secrets/serve_cookie_key",
    ];
    for name in new {
        fs::remove_file(install.path(name)).unwrap();
    }
    let before = install.tree();
    let (code, text) = install.run(&["config", "check"]);
    assert_eq!(code, 0, "{text}");
    for name in new {
        assert!(text.contains(&format!("{name} is missing")), "{text}");
    }
    assert_eq!(install.tree(), before);

    let doc = install.config_env();
    // ClickHouse has the hash of the new password, and what names the bytes of its files follows.
    let of_the_password = [
        "deploy/clickhouse/config.d/access.xml",
        "deploy/compose.yaml",
        "deploy/made",
        ".env",
    ];
    let written: BTreeSet<_> = names(&doc, "files").into_iter().collect();
    let want: BTreeSet<_> = new.iter().chain(&of_the_password).copied().collect();
    assert_eq!(written, want.into_iter().map(Into::into).collect());
    assert_eq!(names(&doc, "folders"), ["./data/caddy"]);
    let mut after = install.tree();
    let lines = new.map(|name| {
        let (mode, bytes) = after.remove(Path::new(name)).unwrap();
        assert_eq!(mode & 0o777, 0o600, "{name}");
        String::from_utf8(bytes).unwrap()
    });
    for line in &lines {
        let hex = line.strip_suffix('\n').unwrap();
        assert!(hex.len() == 64 && hex.bytes().all(|b| b"0123456789abcdef".contains(&b)));
        assert!(!doc.to_string().contains(hex));
    }
    assert_eq!(lines.iter().collect::<BTreeSet<_>>().len(), new.len());
    let caddy = fs::metadata(install.path("data/caddy")).unwrap();
    assert_eq!((caddy.uid(), caddy.mode() & 0o777), (install.uid(), 0o700));
    after.remove(Path::new("data/caddy"));
    let mut before = before;
    for path in of_the_password {
        assert_ne!(
            after.remove(Path::new(path)),
            before.remove(Path::new(path))
        );
    }
    assert_eq!(after, before);
    assert_eq!(names(&install.config_env(), "files"), [""; 0]);
}

// Property: every bind folder that is missing is made with the owner of `.env`, mode 0700: the data folders, that of
// Prometheus and of Caddy with their profiles on, and the folder of a `file://` target; the folders of your own rules
// and directives too, so that Docker does not make them as root. A bind folder of another uid ends config env, config
// check and a doctor whose ClickHouse does not answer with exit 2; each asks first whether the disk of that folder of
// root is mounted, then gives the `chown` command, and nothing is written. Source of truth:
// docs/spec/deploy.md#data-folder; the owner and the mode of each folder as the kernel gives them; /usr, a folder of
// root on every host; a port where nothing listens.
#[test]
fn config_env_bind_folders() {
    let install = Install::new();
    let (uid, gid) = (install.uid(), install.gid());
    assert_ne!(uid, 0, "the case of a user that is not root");
    let backups = install.dir.with_file_name("disk").join("backups");
    install.set_env(&format!(
        "COMPOSE_PROFILES=proxy,observe\nBIGBROTR_DOMAIN=nostr.example.org\nBIGBROTR_BACKUP_URL='file://{}'\n",
        backups.display()
    ));
    let doc = install.config_env();
    assert_eq!(names(&doc, "not_mounted"), [""; 0]);
    for (path, mode) in [
        (install.path("data/clickhouse"), 0o700),
        (install.path("data/postgres"), 0o700),
        (install.path("data/disk"), 0o755),
        (install.path("data/prometheus"), 0o700),
        (backups, 0o700),
        (install.path("data/caddy"), 0o700),
        (install.path("local/observe"), 0o755),
        (install.path("local/caddy"), 0o755),
    ] {
        let meta = fs::metadata(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(meta.is_dir());
        assert_eq!((meta.uid(), meta.gid()), (uid, gid), "{}", path.display());
        let others = meta.mode() & 0o777 & !mode;
        assert_eq!(others, 0, "{}: {:o}", path.display(), meta.mode());
    }
    let (code, text) = install.run(&["config", "check"]);
    let owned = format!("bind sources under ./data owned by uid {uid}");
    assert!(code == 0 && text.contains(&owned), "{text}");

    install.set_env("BIGBROTR_BACKUP_URL=file:///usr\n");
    let before = install.tree();
    let nowhere = format!("127.0.0.1:{}", closed_port());
    for args in [&["config", "env"][..], &["config", "check"], &["doctor"]] {
        let out = install
            .command(args)
            .env("BIGBROTR_CLICKHOUSE_URL", format!("http://{nowhere}/none"))
            .env(
                "BIGBROTR_POSTGRES_URL",
                format!("postgres://{nowhere}/none"),
            )
            .output()
            .unwrap();
        let (code, text) = ended(&out);
        assert_eq!(code, 2, "{args:?}: {text}");
        let owner = format!("the folder /usr is owned by uid 0, not by BIGBROTR_UID {uid}");
        assert!(text.contains(&owner), "{args:?}: {text}");
        let fix = format!("sudo chown -R {uid}:{gid} /usr");
        let (disk, chown) = (text.find("is its disk mounted?"), text.find(&fix));
        assert!(disk.is_some() && disk < chown, "{args:?}: {text}");
    }
    assert_eq!(install.tree(), before);
}

// doctor::one_wrong_folder. Property: with engines that answer, a bind folder of another uid is the first problem of
// doctor beside every other check, not the end of the command: exit 3, the folder in `wrong_folders`, the disk question
// before the `chown`, and the engines, the schema, the invariants and the disk in the same document as without the wrong
// folder. The text has a `✗`-line of it. Source of truth: docs/spec/cli.md#doctor; doctor on the same pair with a folder
// of this user; /usr, a folder of root on every host.
#[tokio::test]
async fn one_wrong_folder() {
    let db = TempDb::new().await;
    let install = Install::new();
    let (uid, gid) = (install.uid(), install.gid());
    let run = |target: &str, args: &[&str]| {
        install.set_env(&format!("BIGBROTR_BACKUP_URL={target}\n"));
        let out = install
            .command(args)
            .env("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(&db))
            .env("BIGBROTR_POSTGRES_URL", db.postgres_url())
            .output()
            .unwrap();
        ended(&out)
    };
    let doctor = |target: &str| -> (i32, Value) {
        let (code, text) = run(target, &["doctor", "--json"]);
        (
            code,
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}")),
        )
    };
    let mine = format!("file://{}", install.dir.with_file_name("backups").display());
    install.set_env(&format!("BIGBROTR_BACKUP_URL={mine}\n"));
    install.config_env();
    let (code, right) = doctor(&mine);
    assert_eq!((code, right.get("wrong_folders")), (0, None), "{right}");

    let (code, wrong) = doctor("file:///usr");
    assert_eq!(code, 3, "{wrong}");
    assert_eq!(wrong["format"], "bigbrotr.doctor/1");
    assert_eq!(wrong["wrong_folders"], serde_json::json!(["/usr"]));
    let first = &wrong["findings"][0];
    assert_eq!(
        (&first["key"], &first["severity"]),
        (&"wrong_folders".into(), &"problem".into())
    );
    let owner = format!("the folder /usr is owned by uid 0, not by BIGBROTR_UID {uid}");
    assert_eq!(first["detail"], owner.as_str());
    let fix = first["fix"].as_array().unwrap();
    assert!(
        fix[0].as_str().unwrap().starts_with("is its disk mounted?"),
        "{first}"
    );
    assert_eq!(fix[1], format!("sudo chown -R {uid}:{gid} /usr"));
    assert_eq!(
        wrong["summary"]["fail"].as_u64(),
        right["summary"]["fail"].as_u64().map(|n| n + 1)
    );
    for key in ["engines", "schema", "invariants"] {
        assert!(!wrong[key].is_null(), "{key}: {wrong}");
        assert_eq!(wrong[key], right[key], "{key}");
    }
    assert!(!wrong["disk"].is_null(), "{wrong}");

    let (code, text) = run("file:///usr", &["doctor"]);
    assert_eq!(code, 3, "{text}");
    assert!(
        text.contains(&owner) && text.contains("invariants"),
        "{text}"
    );
}

// Property: a data folder behind as many links as Linux follows is found, and one link more is refused. Source of truth:
// the kernel, which opens the folder or not.
#[test]
fn config_env_follows_as_many_links_as_linux() {
    let install = Install::new();
    fs::create_dir(install.path("disk")).unwrap();
    symlink("disk", install.path("l1")).unwrap();
    for n in 2..=40 {
        symlink(format!("l{}/", n - 1), install.path(&format!("l{n}"))).unwrap();
    }
    // The build folder can be behind a link of its own, which would count too.
    let real = fs::canonicalize(&install.dir).unwrap();
    for (last, code) in [("l39", 0), ("l40", 2)] {
        symlink(last, install.path("data")).unwrap();
        assert_eq!(fs::read_dir(real.join("data")).is_ok(), code == 0);
        let (ended, text) = install.run(&["config", "env"]);
        assert_eq!(ended, code, "{last}: {text}");
        fs::remove_file(install.path("data")).unwrap();
    }
    assert!(install.path("disk/clickhouse").is_dir());
}

// Property: after a change of each input of config env, and of a generated file, config check prints the stale line with
// what changed, as a warning (exit 3 with --strict, `generated_current` false); after config env it prints that the
// files match. Source of truth: the inputs that docs/spec/deploy.md#compose names, and docs/spec/config.md#errors.
#[test]
fn stale_after_each_input() {
    let install = Install::new();
    let check = |stale: Option<&str>, case: &str| {
        let (code, text) = install.run(&["config", "check", "--strict"]);
        let (_, json) = install.run(&["config", "check", "--json"]);
        let doc: Value = serde_json::from_str(&json).unwrap();
        let warnings = doc["warnings"].as_array().unwrap();
        assert_eq!(
            code,
            if warnings.is_empty() { 0 } else { 3 },
            "{case}: {text}"
        );
        // A host with less RAM than `memory` has one more warning.
        let rules: Vec<&str> = warnings
            .iter()
            .filter_map(|w| w["rule"].as_str())
            .filter(|rule| *rule != "machine-memory")
            .collect();
        let want = stale.map(|_| "generated-files");
        assert_eq!(rules, Vec::from_iter(want), "{case}: {text}");
        assert_eq!(
            text.contains("generated files stale"),
            stale.is_some(),
            "{case}: {text}"
        );
        assert_eq!(
            text.contains(".env generated block matches"),
            stale.is_none(),
            "{case}"
        );
        if let Some(what) = stale {
            let of_files = |l: &&str| l.starts_with("warning:") && l.contains("generated files");
            let warning = text.lines().find(of_files).unwrap();
            assert!(warning.contains(what), "{case}: {warning}");
            assert!(warning.ends_with("bigbrotr config env && docker compose up -d"));
        }
        assert_eq!(doc["files"]["generated_current"], stale.is_none(), "{case}");
        assert!(doc["files"]["free_bytes"].as_u64().unwrap() > 0, "{case}");
    };
    type Case = (&'static str, fn(&Install), &'static str);
    let cases: &[Case] = &[
        ("no run yet", |_| (), "config env has not run"),
        ("memory", |i| i.memory("20GB"), "bigbrotr.toml changed"),
        (
            "BIGBROTR_BACKUP_URL",
            |i| {
                let folder = i.dir.with_file_name("backups");
                i.append_env(&format!(
                    "BIGBROTR_BACKUP_URL=file://{}\n",
                    folder.display()
                ));
            },
            "your lines of .env changed",
        ),
        (
            "BIGBROTR_INSTANCE",
            |i| i.append_env("BIGBROTR_INSTANCE=attic\n"),
            "your lines of .env changed",
        ),
        (
            "COMPOSE_PROFILES",
            |i| i.append_env("COMPOSE_PROFILES=observe\n"),
            "your lines of .env changed",
        ),
        (
            "ch_admin",
            |i| i.secret("ch_admin", "another password"),
            "a password of ClickHouse",
        ),
        (
            "ch_collect",
            |i| i.secret("ch_collect", "another password"),
            "a password of ClickHouse",
        ),
        (
            "an added notify_url",
            |i| i.secret("notify_url", "https://chat.example/hook"),
            "notify_url",
        ),
        (
            "a new identity_key",
            |i| i.secret("identity_key", KEYS[0]),
            "identity_key",
        ),
        (
            "a removed identity_key",
            |i| fs::remove_file(i.path("secrets/identity_key")).unwrap(),
            "identity_key",
        ),
        (
            "a removed notify_url",
            |i| fs::remove_file(i.path("secrets/notify_url")).unwrap(),
            "notify_url",
        ),
        (
            "a new compose.override.yaml",
            |i| i.write("compose.override.yaml", "services: {}\n"),
            "compose.override.yaml is new",
        ),
        (
            "an edited block",
            |i| {
                let text = i
                    .read(".env")
                    .replace("MEM_CENSUS=134217728", "MEM_CENSUS=5");
                i.write(".env", &text);
            },
            "the block of .env was edited",
        ),
        (
            "an edited generated file",
            |i| i.write("deploy/clickhouse/config.d/logs.xml", "<clickhouse/>\n"),
            "deploy/clickhouse/config.d/logs.xml is not the generated file",
        ),
        (
            "an edited file of a service",
            |i| {
                // The folder also holds the files of the earlier runs, which no service has.
                let compose = i.read("deploy/compose.yaml");
                let (_, file) = compose.split_once("source: ./deploy/roles/").unwrap();
                let (file, _) = file.split_once('}').unwrap();
                i.write(&format!("deploy/roles/{file}"), "");
            },
            "deploy/roles/",
        ),
        (
            "an edited copy of a backup",
            |i| i.write("deploy/config/env", ""),
            "deploy/config/env is not the generated file",
        ),
        (
            "a users file that others read",
            |i| i.mode("deploy/clickhouse/users.d/users.xml", 0o644),
            "deploy/clickhouse/users.d/users.xml",
        ),
        (
            "a removed data folder",
            |i| fs::remove_dir(i.path("data/postgres")).unwrap(),
            "the folder ./data/postgres is missing",
        ),
    ];
    for (case, change, what) in cases {
        change(&install);
        check(Some(what), case);
        install.config_env();
        check(None, case);
    }
}

/// Two key files: the secret key of BIP-340 test vector 0 in hex, and the one of the NIP-19 examples.
const KEYS: [&str; 2] = [
    "0000000000000000000000000000000000000000000000000000000000000003",
    "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5",
];

// Property: the one line of `.env` that names the identity key is inside the block and is the npub of the key file: with
// no key file there is none; after `key new identity` and `key import identity`, which run config env, it is that of the
// new key; after a key file that is copied in, config check says that the generated files are stale until config env has
// run. A file that is no key is exit 2 and changes nothing; no line outside the block changes and no output holds the
// secret. After `init`: `init::wrapper_from_any_folder` and `init::golden_files`. Source of truth: the npub that
// `key show` prints for the file, and docs/spec/config.md#identity.
#[test]
fn writes_identity_npub() {
    let install = Install::new();
    install.append_env("# my own line\nBIGBROTR_INSTANCE=attic\n");
    let own = install.read(".env");
    let block = || -> Vec<String> {
        let env = install.read(".env");
        let (before, after) = env.split_once("# >>> bigbrotr config env").unwrap();
        let (block, rest) = after.split_once("# <<< bigbrotr config env").unwrap();
        assert_eq!(before.trim_end(), own.trim_end());
        assert!(
            !before.contains("IDENTITY") && !rest.contains("IDENTITY"),
            "{env}"
        );
        block
            .lines()
            .filter(|l| l.contains("IDENTITY"))
            .map(str::to_owned)
            .collect()
    };
    let named = || {
        let (code, text) = install.run(&["key", "show", "--json"]);
        assert_eq!(code, 0, "{text}");
        let doc: Value = serde_json::from_str(&text).unwrap();
        vec![format!(
            "BIGBROTR_IDENTITY_NPUB={}",
            doc["keys"][0]["npub"].as_str().unwrap()
        )]
    };
    let stale = || {
        let (_, json) = install.run(&["config", "check", "--json"]);
        let doc: Value = serde_json::from_str(&json).unwrap();
        doc["files"]["generated_current"] == false
    };
    install.config_env();
    assert_eq!(block(), Vec::<String>::new());

    let (code, text) = install.run(&["key", "new", "identity", "--confirm", "identity"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(block(), named());
    assert!(!stale());
    let first = block();

    install.secret("../registered", KEYS[1]);
    let (code, text) = install.run(&["key", "import", "identity", "registered", "--json"]);
    assert_eq!(code, 0, "{text}");
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(names(&doc, "generated"), ["deploy/made", ".env"]);
    assert_eq!(block(), named());
    assert_ne!(block(), first);
    assert!(!stale());

    let second = block();
    install.secret("identity_key", KEYS[0]);
    assert!(stale());
    assert_eq!(block(), second);
    install.config_env();
    assert_eq!(block(), named());
    assert_ne!(block(), second);
    assert!(!stale());

    let before = install.tree();
    for (bad, mode) in [("nsec1 no key hunter2", 0o600), (KEYS[0], 0o644)] {
        install.secret("identity_key", bad);
        install.mode("secrets/identity_key", mode);
        let (code, text) = install.run(&["config", "env"]);
        assert_eq!(code, 2, "{text}");
        assert!(
            text.contains("the secret file secrets/identity_key cannot be used"),
            "{text}"
        );
        assert!(
            !text.contains("hunter2") && !text.contains(KEYS[0]),
            "{text}"
        );
        assert_eq!(install.read(".env").as_bytes(), before[Path::new(".env")].1);
    }

    // The key goes in although the rest of the folder stops config env, which is said with a code that is not 0. The old
    // file of today goes first: a day keeps one.
    let old = fs::read_dir(install.path("secrets"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().contains("identity_key.old-"))
        .unwrap();
    fs::remove_file(old).unwrap();
    install.secret("identity_key", KEYS[0]);
    install.mode("secrets/identity_key", 0o600);
    install.write("bigbrotr.toml", "[resources]\nmemory = \"1GB\"\n");
    let (code, text) = install.run(&["key", "new", "identity", "--confirm", "identity"]);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("the new key is written, but .env does not name it"),
        "{text}"
    );
    let new = named()[0].replace("BIGBROTR_IDENTITY_NPUB=", "");
    assert!(
        text.contains(&new) && text.contains("identity_key.old-"),
        "{text}"
    );
}

impl Install {
    /// Adds `lines` before the block.
    fn append_env(&self, lines: &str) {
        self.write(".env", &format!("{lines}{}", self.read(".env")));
    }
}

// Property: a part that is taken away since the last run leaves nothing behind: after a run with every optional part
// and one with none, each file is byte for byte that of a folder that never had one. The memory overlay of ClickHouse
// is there below 16 GB only. Source of truth: the tree of the first run.
#[test]
fn a_removed_part_leaves_nothing() {
    let install = Install::new();
    // `deploy/made` names it, so it is there from the first run on.
    install.write("compose.yaml", &release_compose());
    install.config_env();
    let generated = |tree: Tree| -> Tree {
        // Nothing deletes a file of deploy/roles/ (docs/spec/config.md#reload, "The files stay").
        let stays = |path: &Path| path.starts_with("deploy/roles");
        let ours =
            |path: &Path| path.starts_with("deploy") && !stays(path) || path == Path::new(".env");
        tree.into_iter().filter(|(path, _)| ours(path)).collect()
    };
    let bare = generated(install.tree());
    let files = install.compose();
    assert!(files["secrets"]["notify_url"].is_null());

    let backups = install.dir.with_file_name("backups");
    let own = format!(
        "COMPOSE_PROFILES=observe\nBIGBROTR_BACKUP_URL=file://{}\n",
        backups.display()
    );
    install.set_env(&own);
    install.memory("16GB");
    install.write("compose.override.yaml", "services: {}\n");
    install.secret("notify_url", "https://chat.example/hook");
    install.secret("heartbeat_url", "https://ping.example/x");
    install.config_env();
    let full = generated(install.tree());
    let machine = Path::new("deploy/clickhouse/config.d/machine.xml");
    let small = |tree: &Tree| String::from_utf8_lossy(&tree[machine].1).contains("mark_cache_size");
    assert_eq!((small(&bare), small(&full)), (true, false));
    install.compose();

    install.set_env("BIGBROTR_BACKUP_URL=s3://bucket/prefix?endpoint=https://s3.example\n");
    install.secret("backup_credentials", "id secret");
    install.config_env();
    let stack = install.compose();
    let given = |service: &str| {
        let secrets = stack["services"][service]["secrets"].as_array().unwrap();
        secrets.iter().any(|s| s["source"] == "backup_credentials")
    };
    assert_eq!(
        ["migrate", "maintain", "collect"].map(given),
        [true, true, false]
    );
    assert!(
        !install
            .read("deploy/clickhouse/config.d/storage.xml")
            .contains("backups")
    );

    install.set_env("");
    install.memory("11GB");
    for name in [
        "compose.override.yaml",
        "secrets/notify_url",
        "secrets/heartbeat_url",
    ] {
        fs::remove_file(install.path(name)).unwrap();
    }
    install.config_env();
    assert_eq!(generated(install.tree()), bare);
}

// Property: config env reads a value of `.env` as Docker Compose does, whatever its quotes, its comment and its line
// end, and what it writes into YAML comes back as the same text: maintain has in BIGBROTR_BACKUP_URL what Compose reads
// from the line, the folder that config env mounts for a `file://` target is the one of that text, and the data folder
// that it made is the one that Compose mounts. A blank line gives no variable. Source of truth: `docker compose
// config`, whose reader of `.env` is its own: a file of the operator gives maintain the line as Compose reads it.
#[test]
fn config_env_reads_the_values_of_compose() {
    let install = Install::new();
    install.write(
        "compose.override.yaml",
        "services: {maintain: {environment: {READ_BY_COMPOSE: \"${BIGBROTR_BACKUP_URL:-}\"}}}\n",
    );
    let base = install.dir.with_file_name("b");
    let base = base.to_str().unwrap();
    for (line, folder) in [
        (
            format!("BIGBROTR_BACKUP_URL=file://{base}/a b#c # note"),
            "a b#c",
        ),
        (
            format!("BIGBROTR_BACKUP_URL='file://{base}/a $b #c \"d\"'  # note"),
            "a $b #c \"d\"",
        ),
        (
            format!("BIGBROTR_BACKUP_URL='file://{base}/it\\'s'"),
            "it's",
        ),
        (
            format!("BIGBROTR_BACKUP_URL=\"file://{base}/it's #1\" # note"),
            "it's #1",
        ),
        (
            format!("export BIGBROTR_BACKUP_URL = file://{base}/x\\y  \r"),
            "x\\y",
        ),
        (format!("BIGBROTR_BACKUP_URL: file://{base}/yaml"), "yaml"),
        (
            format!(
                "BIGBROTR_BACKUP_URL=file://{base}/first\nBIGBROTR_BACKUP_URL=file://{base}/é last"
            ),
            "é last",
        ),
        ("BIGBROTR_BACKUP_URL=   ".to_owned(), ""),
    ] {
        install.set_env(&format!("BIGBROTR_DATA='./my data $1'\n{line}\n"));
        let doc = install.config_env();
        let stack = install.compose();
        let env = &stack["services"]["maintain"]["environment"];
        // Compose prints a `$` of a value as `$$`.
        let plain = |v: &Value| v.as_str().unwrap().replace("$$", "$");
        let read = plain(&env["READ_BY_COMPOSE"]);
        let volumes = stack["services"]["clickhouse"]["volumes"]
            .as_array()
            .unwrap();
        let source = |target: &str| {
            let volume = volumes.iter().find(|v| v["target"] == target);
            volume.map(|v| plain(&v["source"]))
        };
        if folder.is_empty() {
            assert_eq!((&*read, source("/backups")), ("", None), "{line}");
            assert!(env["BIGBROTR_BACKUP_URL"].is_null(), "{line}: {env}");
        } else {
            let path = format!("{base}/{folder}");
            assert_eq!(read, format!("file://{path}"), "{line}: the test itself");
            assert_eq!(plain(&env["BIGBROTR_BACKUP_URL"]), read, "{line}");
            assert_eq!(source("/backups"), Some(path.clone()), "{line}");
            assert!(names(&doc, "folders").contains(&path), "{line}: {doc}");
        }
        // Compose names it from the real path of the folder.
        let data = fs::canonicalize(install.path("my data $1/clickhouse")).unwrap();
        assert_eq!(
            source("/var/lib/clickhouse"),
            Some(data.display().to_string())
        );
    }
}

// Property (race): while another process writes `bigbrotr.toml` again and again, by a rename and in place with a pause in
// the middle of a value, a run ends well with the files of one whole version, or refuses with exit 2 and changes no
// file. Sources of truth: the two versions, written here; the files that each version gives alone.
#[test]
fn the_file_changes_during_a_run() {
    let install = Install::new();
    let whole = ["11GB", "12GB"].map(|memory| {
        install.memory(memory);
        install.config_env();
        let copy = install.read("deploy/config/bigbrotr.toml");
        (
            copy,
            install.read("deploy/compose.yaml"),
            block_of(&install),
        )
    });
    let texts = [0, 1].map(|n| whole[n].0.clone());
    let path = install.path("bigbrotr.toml");
    let stop = Arc::new(AtomicBool::new(false));
    let writer = std::thread::spawn({
        let stop = Arc::clone(&stop);
        move || {
            while !stop.load(Ordering::Relaxed) {
                for text in &texts {
                    fs::write(path.with_extension("new"), text).unwrap();
                    fs::rename(path.with_extension("new"), &path).unwrap();
                    let half = text.find("GB\"").unwrap();
                    fs::write(&path, &text[..half]).unwrap();
                    std::thread::yield_now();
                    fs::write(&path, text).unwrap();
                }
            }
        }
    });
    let mut codes = BTreeSet::new();
    let mut now = whole[1].clone();
    // Until both ends were seen, and 40 runs at least.
    let mut runs = 0;
    while runs < 40 || (codes.len() < 2 && runs < 400) {
        let (code, text) = install.run(&["config", "env"]);
        assert!([0, 2].contains(&code), "{code}: {text}");
        codes.insert(code);
        let files = (
            install.read("deploy/config/bigbrotr.toml"),
            install.read("deploy/compose.yaml"),
            block_of(&install),
        );
        if code == 0 {
            assert!(whole.contains(&files), "{files:?}");
            now = files;
        } else {
            assert_eq!(files, now, "{text}");
        }
        runs += 1;
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
    assert!(codes.contains(&0), "no run ended well");
}

/// The lines of the block of `.env` that hold the memory limits.
fn block_of(install: &Install) -> Vec<String> {
    let env = install.read(".env");
    let limits = env.lines().filter(|l| l.starts_with("BIGBROTR_MEM_"));
    limits.map(str::to_owned).collect()
}

// Property: two runs take turns, and the second reads its inputs after the first has ended: while the lock on deploy/ is
// held, a run waits, and an edit made meanwhile is in what it then writes. Eight runs at once on one folder all end well
// and leave the files of one run, with no new file left over. Sources of truth: /proc/locks, where the kernel lists the
// run as a waiter, and the tree after one run alone.
#[test]
fn two_runs_take_turns() {
    let install = Install::new();
    install.config_env();
    let held = File::open(install.path("deploy")).unwrap();
    held.lock().unwrap();
    let mut waiter = install
        .command(&["config", "env"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let pid = waiter.id().to_string();
    until("the second run waits for the lock", || {
        let locks = fs::read_to_string("/proc/locks").unwrap();
        locks
            .lines()
            .any(|l| l.contains("-> FLOCK") && l.split_whitespace().any(|word| word == pid))
    });
    install.memory("20GB");
    drop(held);
    assert!(waiter.wait().unwrap().success());
    let limit = "BIGBROTR_MEM_CLICKHOUSE=13648421632 ";
    assert!(
        install.read(".env").contains(limit),
        "{}",
        install.read(".env")
    );

    // Not the tree of the runs above, which has the files of the services of two values of `memory`.
    fs::remove_dir_all(install.path("deploy")).unwrap();
    install.set_env("");
    install.config_env();
    let alone = install.tree();
    fs::remove_dir_all(install.path("deploy")).unwrap();
    install.set_env("");
    let runs: Vec<_> = (0..8)
        .map(|_| {
            let mut cmd = install.command(&["config", "env"]);
            cmd.stdout(Stdio::null()).spawn().unwrap()
        })
        .collect();
    for mut run in runs {
        assert!(run.wait().unwrap().success());
    }
    assert_eq!(install.tree(), alone);
}

// Property: with `[search] enabled = false` the profile of `admin` leaves the text index out of its inserts, and with
// the key on or absent it does not; the file of the profile is stale until the next run. Source of truth:
// docs/spec/config.md#search, the name of the setting in ClickHouse.
#[test]
fn search_off_reaches_the_admin_profile() {
    const USERS: &str = "deploy/clickhouse/users.d/users.xml";
    const ON: &str = "<admin></admin>";
    const OFF: &str = "<admin><exclude_materialize_skip_indexes_on_insert>search_text\
                       </exclude_materialize_skip_indexes_on_insert></admin>";
    let install = Install::new();
    install.config_env();
    let on = install.read(USERS);
    assert!(on.contains(ON), "{on}");
    assert!(on.contains("<profile>admin</profile>"), "{on}");

    let toml = install.read("bigbrotr.toml");
    for (value, profile) in [("false", OFF), ("true", ON)] {
        install.write(
            "bigbrotr.toml",
            &format!("{toml}\n[search]\nenabled = {value}\n"),
        );
        let doc = install.config_env();
        assert!(names(&doc, "files").iter().any(|f| f == USERS), "{doc}");
        assert!(install.read(USERS).contains(profile), "{value}");
    }
}
