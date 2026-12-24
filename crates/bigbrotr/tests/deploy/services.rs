//! The services that follow `bigbrotr.toml` (docs/spec/deploy.md#services): collect, the Tor proxy, and the key files of
//! each role, on one stack of the release Compose whose network has no way out of the host.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use bigbrotr_replay::cases::Cases;
use serde_json::{Value, json};

use super::stack::{Release, docker, text};
use super::until;

/// Edits of the file of `init --store nothing`: every value that needs a key file or the proxy. The table of a key that
/// stands in two tables is with it.
const KEYS_AND_TOR: [(&str, &str); 5] = [
    (
        "# networks = [\"clearnet\"]",
        "networks = [\"clearnet\", \"tor\"]",
    ),
    ("# auth = \"off\"", "auth = \"on\""),
    ("# write_probe = false", "write_probe = true"),
    (
        "[census.publish]\n# enabled = false",
        "[census.publish]\nrelays = [\"wss://monitor.example.com\"]\nenabled = true",
    ),
    ("# vantage = \"auto\"", "vantage = \"\""),
];

/// Writes `bigbrotr.toml` again with each of `edits`, and runs `config env`.
fn edit(release: &Release, edits: &[(&str, &str)]) {
    let path = release.dir.join("bigbrotr.toml");
    let mut toml = fs::read_to_string(&path).unwrap();
    for (from, to) in edits {
        assert_eq!(toml.matches(from).count(), 1, "{from}:\n{toml}");
        toml = toml.replace(from, to);
    }
    fs::write(&path, toml).unwrap();
    release.bigbrotr(&["config", "env"]);
}

fn running(release: &Release) -> BTreeSet<String> {
    let out = text(&release.compose(&["ps", "--services"]), "ps");
    out.lines().map(str::to_owned).collect()
}

/// Property: with the file of `init --yes --store nothing` `docker compose up -d` of an operator that is not root starts
/// census, maintain and serve and no collect; the roles run their files, `config check` and `doctor` find no error, and
/// `status` compares no collect. The first round takes up to 6 minutes by the clock of the host, over the limit of one
/// test: `census::tests::first_round_of_an_installation_that_stores_nothing` proves it on a clock of its own. Source of
/// truth: docs/spec/deploy.md#services, docs/spec/census.md#scope.
fn monitor_only_stack(release: &Release) {
    let running = running(release);
    for role in ["census", "maintain", "serve"] {
        assert!(running.contains(role), "{role}: {running:?}");
    }
    assert!(!running.contains("collect"), "{running:?}");
    let all = text(&release.compose(&["ps", "--all", "--services"]), "ps");
    assert!(!all.lines().any(|s| s == "collect"), "{all}");
    let mut status = Value::Null;
    until("the census writes its status row", || {
        status = serde_json::from_str(&release.bigbrotr(&["status", "--json"])).unwrap();
        status["roles"]["census"]["state"] == "running"
    });
    for role in ["census", "maintain"] {
        assert_eq!(status["roles"][role]["config_applied"], true, "{status}");
    }
    assert_eq!(status["config_applied"], true, "{status}");
    release.bigbrotr(&["config", "check"]);
    release.bigbrotr(&["doctor"]);
}

/// Property: the proxy is healthy (`up --wait` ended) and runs as the operator in the container settings of
/// docs/spec/deploy.md#hardening, with no file of the installation, and answers a SOCKS5 greeting (RFC 1928: version 5,
/// no method asked but "no authentication") from the network of the census.
fn tor_container(release: &Release) {
    let of = release.inspect("tor");
    let own = fs::metadata(&release.dir).unwrap();
    let host = &of["HostConfig"];
    assert_eq!(
        of["Config"]["User"],
        json!(format!("{}:{}", own.uid(), own.gid()))
    );
    assert_eq!(host["ReadonlyRootfs"], true);
    assert_eq!(host["CapDrop"], json!(["ALL"]));
    assert_eq!(host["SecurityOpt"], json!(["no-new-privileges:true"]));
    let tmpfs = host["Tmpfs"].as_object().unwrap();
    assert_eq!(tmpfs.keys().collect::<Vec<_>>(), ["/var/lib/tor"]);
    assert_eq!(of["Mounts"], json!([]));
    let greeting =
        "exec 3<>/dev/tcp/tor/9050 && printf '\\005\\001\\000' >&3 && head -c 2 <&3 | od -An -tx1";
    until("Tor answers a greeting", || {
        let net = format!("container:{}", release.container("census"));
        let out = std::process::Command::new("docker")
            .args(["run", "--rm", "--network", &net, super::generated::BASE])
            .args(["bash", "-c", greeting])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim() == "05 00"
    });
}

/// The key files that the container of `service` has, each as the file of the host that it is, and the variables that
/// name them.
fn keys(release: &Release, service: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let of = release.inspect(service);
    let mounts = of["Mounts"].as_array().unwrap().iter().filter_map(|m| {
        let name = m["Destination"].as_str()?.strip_prefix("/run/secrets/")?;
        let source = Path::new(m["Source"].as_str()?);
        assert!(source.ends_with(format!("secrets/{name}")), "{m}");
        let file = fs::metadata(source).unwrap();
        let own = fs::metadata(&release.dir).unwrap();
        assert_eq!((file.mode() & 0o777, file.uid()), (0o600, own.uid()));
        name.ends_with("_key").then(|| name.to_owned())
    });
    let env = of["Config"]["Env"].as_array().unwrap().iter();
    let env = env.filter_map(|line| line.as_str().filter(|l| l.contains("_KEY_FILE=")));
    (mounts.collect(), env.map(str::to_owned).collect())
}

/// Property: with `auth = "on"`, a publication and the write probe on, collect and census have the identity key and
/// census alone the probe key, each named by its variable; maintain and migrate have no key. The user of the role reads
/// the file, and no other container has it. Source of truth: docs/spec/security.md#secrets, `docker inspect`.
fn key_secrets_by_role(release: &Release) {
    // Events are stored again, so collect runs.
    let stored = [
        ("\ndefault = \"skip\"", "\ndefault = \"full\""),
        ("\nencrypted = \"skip\"", "\nencrypted = \"lean\""),
    ];
    edit(release, &stored);
    text(&release.compose(&["up", "-d"]), "up");
    assert!(running(release).contains("collect"));
    let set = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect();
    let identity = "BIGBROTR_IDENTITY_KEY_FILE=/run/secrets/identity_key";
    let probe = "BIGBROTR_PROBE_KEY_FILE=/run/secrets/probe_key";
    for (service, files, names) in [
        ("collect", &["identity_key"][..], &[identity][..]),
        ("census", &["identity_key", "probe_key"], &[identity, probe]),
        ("maintain", &[], &[]),
        // The MAC key of its cookies, at the path that is the default.
        ("serve", &["serve_cookie_key"], &[]),
        ("migrate", &[], &[]),
        ("tor", &[], &[]),
    ] {
        assert_eq!(
            keys(release, service),
            (set(files), set(names)),
            "{service}"
        );
    }
    let mut read = vec!["run", "--rm", "--network", "none", "--volumes-from"];
    let own = fs::metadata(&release.dir).unwrap();
    let user = format!("{}:{}", own.uid(), own.gid());
    let census = release.container("census");
    read.extend([&*census, "--user", &user, super::generated::BASE]);
    read.extend(["cat", "/run/secrets/probe_key"]);
    let host = fs::read_to_string(release.dir.join("secrets/probe_key")).unwrap();
    assert_eq!(docker(&read), host);
}

#[test]
fn services_follow_the_configuration() {
    let release = Release::beside_services(
        &["--relay", "wss://relay.example.com", "--store", "nothing"],
        &[],
        &json!({"networks": {"default": {"internal": true}}}),
    );
    release.secret("probe_key", &"7".repeat(64));
    edit(&release, &KEYS_AND_TOR);
    release.wait_for(&["maintain", "tor"]);
    text(&release.compose(&["up", "-d"]), "up");
    let mut cases = Cases::default();
    cases.run("tor_container", || tor_container(&release));
    cases.run("monitor_only_stack", || monitor_only_stack(&release));
    cases.run("key_secrets_by_role", || key_secrets_by_role(&release));
}

/// Property: with `cores = 2` ClickHouse and collect have limits of 1.5 and 0.5 cores and no other service has one, so
/// the two together never use more than 2; ClickHouse counts two cores, runs two merge threads, and gives reads one CPU
/// slot; collect is healthy and `config check` finds the files current. Sources of truth: `docker inspect`, the settings
/// that the server says it has, docs/spec/config.md#cores.
fn cores(release: &Release) {
    edit(release, &[("# cores = \"auto\"", "cores = 2")]);
    release.up();
    for (service, nanos) in [
        ("clickhouse", 1_500_000_000_u64),
        ("collect", 500_000_000),
        ("postgres", 0),
        ("census", 0),
        ("maintain", 0),
        ("serve", 0),
    ] {
        assert_eq!(
            release.inspect(service)["HostConfig"]["NanoCpus"],
            json!(nanos),
            "{service}"
        );
    }
    let settings = "SELECT getSetting('max_threads'), (SELECT value FROM system.server_settings WHERE name = \
                    'background_pool_size'), (SELECT create_query LIKE '%max_concurrent_threads = 1' OR create_query \
                    LIKE '%max_concurrent_threads = 1,%' FROM system.workloads WHERE name = 'reads')";
    assert_eq!(release.admin(settings), "2\t2\t1\n");
    let check = release.bigbrotr(&["config", "check", "--json"]);
    let check: Value = serde_json::from_str(&check).unwrap();
    assert_eq!(check["apply"], json!([]), "{check}");
}

/// Property: a second installation of the same host starts beside the first with the names that `init` gave each, and
/// its `down` touches nothing of the first, which answers as before. Source of truth: the ids and the states of
/// `docker inspect`, docs/spec/deploy.md#two-installations.
fn two_beside(first: &Release) {
    let services = [
        "clickhouse",
        "postgres",
        "collect",
        "census",
        "maintain",
        "serve",
    ];
    let of = |release: &Release| services.map(|s| release.container(s));
    let before = of(first);
    let second = Release::new(&["--relay", "wss://relay.example.com"], &[]);
    second.up();
    let other = of(&second);
    assert!(other.iter().all(|id| !before.contains(id)));
    assert_eq!(
        of(first),
        before,
        "the start of the second made none of the first again"
    );
    text(&second.compose(&["down"]), "down");
    assert_eq!(of(first), before);
    for service in services {
        assert_eq!(
            first.inspect(service)["State"]["Running"],
            true,
            "{service}"
        );
    }
    let doc = first.bigbrotr(&["status", "--json"]);
    let doc: Value = serde_json::from_str(&doc).unwrap();
    assert_eq!(doc["roles"]["collect"]["state"], "running", "{doc}");
}

#[test]
fn an_installation_beside_others() {
    let release = Release::new(&["--relay", "wss://relay.example.com"], &[]);
    let mut cases = Cases::default();
    cases.run("cores", || cores(&release));
    cases.run("two_beside", || two_beside(&release));
}
