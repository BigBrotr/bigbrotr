//! serve in the release Compose (docs/spec/deploy.md#compose-yaml, #public): its address on the host, its own file, and
//! Caddy in front of it with HTTPS, on one stack that an operator turns from private to public.

use std::fs;
use std::process::Command;

use bigbrotr_replay::cases::Cases;
use serde_json::{Value, json};

use super::stack::{Release, text};

const NAME: &str = "bigbrotr.example.org";

/// The status and the body of the answer to `curl ARGS`, which has to reach a server.
pub(super) fn curl(args: &[&str]) -> (String, String) {
    let out = Command::new("curl")
        .args(["-s", "--max-time", "20", "-w", "\n%{http_code}"])
        .args(args)
        .output()
        .unwrap();
    let answer = text(&out, &format!("curl {args:?}"));
    let (body, status) = answer.rsplit_once('\n').unwrap();
    (status.to_owned(), body.to_owned())
}

/// The address on the host at which `port` of `service` is published.
pub(super) fn published(release: &Release, service: &str, port: &str) -> String {
    let out = release.compose(&["--profile", "*", "port", service, port]);
    text(&out, "port").trim().to_owned()
}

/// `/v1/config` as serve answers it to the token of `init`.
pub(super) fn shown(release: &Release) -> Value {
    let tokens = fs::read_to_string(release.dir.join("secrets/serve_tokens")).unwrap();
    let secret = tokens.split(' ').nth(1).unwrap();
    let bearer = format!("authorization: Bearer {secret}");
    let url = format!("http://{}/v1/config", published(release, "serve", "7070"));
    let (status, body) = curl(&["-H", &bearer, &url]);
    assert_eq!(status, "200", "{body}");
    serde_json::from_str(&body).unwrap()
}

/// Property: serve is healthy after `docker compose up -d --wait` of a new installation; 7070 is its one published port,
/// on 127.0.0.1 alone; there the login page answers, every other request needs a token, and the link of
/// `bigbrotr open` is taken; `/metrics` answers on 9466 of the internal network and is no route of 7070, also with the
/// operator token. Sources of truth: `docker inspect`, docs/spec/deploy.md#services, docs/spec/security.md#public-mode.
fn serve_starts(release: &Release) {
    let of = release.inspect("serve");
    assert_eq!(of["State"]["Health"]["Status"], "healthy");
    let ports = of["NetworkSettings"]["Ports"].as_object().unwrap().iter();
    let open: Vec<(&str, usize)> = ports
        .filter_map(|(port, on)| Some((port.as_str(), on.as_array()?.len())))
        .collect();
    assert_eq!(open, [("7070/tcp", 1)]);
    let address = published(release, "serve", "7070");
    assert!(address.starts_with("127.0.0.1:"), "{address}");

    let at = |path: &str| format!("http://{address}{path}");
    assert_eq!(curl(&[&at("/login")]).0, "200");
    for path in ["/", "/metrics", "/v1/status", "/none"] {
        assert_eq!(curl(&[&at(path)]).0, "401", "{path}");
    }
    let tokens = fs::read_to_string(release.dir.join("secrets/serve_tokens")).unwrap();
    let secret = tokens.split(' ').nth(1).unwrap();
    let link = release.bigbrotr(&["open", "--json"]);
    let link: Value = serde_json::from_str(&link).unwrap();
    // `.env` has the port that `init` wrote; the stack of a test has another one.
    assert_eq!(
        link["link"],
        format!("http://127.0.0.1:7070/login?token={secret}")
    );
    let bearer = format!("authorization: Bearer {secret}");
    assert_eq!(curl(&["-H", &bearer, &at("/v1/status")]).0, "200");
    assert_eq!(curl(&["-H", &bearer, &at("/metrics")]).0, "404");
    let metrics = "exec 3<>/dev/tcp/127.0.0.1/9466 && printf 'GET /metrics HTTP/1.0\\r\\n\\r\\n' >&3 && cat <&3";
    let metrics = release.beside("serve", metrics);
    assert!(
        metrics.contains(" 200 OK") && metrics.contains("\nbb_"),
        "{metrics}"
    );
}

/// Property: the four steps of docs/spec/deploy.md#public, with the internal CA of Caddy in place of a public
/// certificate, give an anonymous client that trusts that CA the pages, the API and the WebSocket of the relay on the
/// public name, `401` on the operator view, and no `/metrics`; Caddy runs as the operator with the one capability that its binary needs, and
/// serve does not warn of a missing proxy. With the profile on and no `config env` after it Caddy does not start, and
/// Docker makes no folder of root in its place. Sources of truth: `docker inspect`, the answers over HTTPS.
fn public_behind_proxy(release: &Release) {
    let lines = format!("COMPOSE_PROFILES=proxy\nBIGBROTR_DOMAIN={NAME}\n");
    release.write_env(&["COMPOSE_PROFILES", "BIGBROTR_DOMAIN"], &lines);
    set_access(release, "public");
    let early = release.compose(&["up", "-d", "proxy"]);
    let why = String::from_utf8_lossy(&early.stderr);
    assert!(
        !early.status.success() && why.contains("bind source path does not exist"),
        "{why}"
    );
    for folder in ["deploy/caddy", "local/caddy", "data/caddy"] {
        assert!(!release.dir.join(folder).exists(), "{folder}");
    }
    release.bigbrotr(&["config", "env"]);
    fs::write(release.dir.join("local/caddy/tls.caddy"), "tls internal\n").unwrap();
    release.up();
    release.wait_for(&["proxy"]);

    let address = published(release, "proxy", "443");
    let (host, port) = address.rsplit_once(':').unwrap();
    let to = format!("{NAME}:{port}:{host}");
    let root = "data/caddy/caddy/pki/authorities/local/root.crt";
    let root = release.dir.join(root);
    super::until("Caddy has its CA", || root.exists());
    let at = |path: &str| {
        let url = format!("https://{NAME}:{port}{path}");
        let trust = ["--cacert", root.to_str().unwrap(), "--resolve", &to];
        curl(&[&trust[..], &[&url]].concat())
    };
    super::until("Caddy has its certificate", || {
        let url = format!("https://{NAME}:{port}/v1");
        let mut ask = Command::new("curl");
        ask.args(["-s", "-o", "/dev/null", "--resolve", &to, "--cacert"]);
        ask.arg(&root).arg(url).status().unwrap().success()
    });
    for (path, status) in [
        ("/", "200"),
        ("/v1", "200"),
        ("/v1/status", "401"),
        ("/metrics", "404"),
    ] {
        // a problem names itself and its request in the page
        let (got, body) = at(path);
        assert_eq!(got, status, "{path}: {body}");
    }
    // the upgrade of the relay passes, and its first message comes back; curl ends at its own limit
    let mut upgrade = Command::new("curl");
    upgrade.args(["-s", "-i", "--http1.1", "--max-time", "5", "--resolve", &to]);
    upgrade.arg("--cacert").arg(&root);
    for header in [
        "connection: Upgrade",
        "upgrade: websocket",
        "sec-websocket-version: 13",
        "sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==",
    ] {
        upgrade.args(["-H", header]);
    }
    let answer = upgrade.arg(format!("https://{NAME}:{port}/relay")).output();
    let answer = String::from_utf8_lossy(&answer.unwrap().stdout).into_owned();
    assert!(
        answer.starts_with("HTTP/1.1 101 ") && answer.contains("[\"AUTH\",\""),
        "{answer}"
    );

    let of = release.inspect("proxy");
    let user = release.inspect("serve")["Config"]["User"].clone();
    assert_eq!(of["Config"]["User"], user);
    let host = &of["HostConfig"];
    assert_eq!(host["ReadonlyRootfs"], true);
    assert_eq!(host["CapDrop"], json!(["ALL"]));
    assert_eq!(host["CapAdd"], json!(["CAP_NET_BIND_SERVICE"]));
    assert_eq!(host["SecurityOpt"], json!(["no-new-privileges:true"]));
    let logs = release.compose(&["logs", "--no-color", "serve"]);
    let logs = text(&logs, "logs");
    let last = logs.rsplit("listening").next().unwrap();
    assert!(!last.contains("without a proxy"), "{last}");
}

/// Writes `[serve] access`, whose line `init` leaves out.
fn set_access(release: &Release, access: &str) {
    let path = release.dir.join("bigbrotr.toml");
    let toml = fs::read_to_string(&path).unwrap();
    let kept: Vec<&str> = toml
        .lines()
        .filter(|l| !l.trim_start_matches("# ").starts_with("access = "))
        .collect();
    let toml = kept.join("\n") + "\n";
    let line = format!("[serve]\naccess = \"{access}\"\n");
    let toml = if toml.contains("\n[serve]\n") {
        toml.replace("[serve]\n", &line)
    } else {
        toml + &line
    };
    fs::write(path, toml).unwrap();
}

/// Property: serve runs its own file, which holds the keys that it reads and no other; after an edit of a key of `[serve]`
/// `status` names serve alone, after one of the canary the census too, and after the one way
/// (docs/spec/config.md#reload) nobody; `/v1/config` gives for each role that runs the hash of its row. Sources of truth:
/// the mount of `docker inspect`, the bytes of the file, the rows of PostgreSQL.
fn serve_runs_its_own_file(release: &Release) {
    let roles = || -> Value {
        let doc = release.bigbrotr(&["status", "--json"]);
        let doc: Value = serde_json::from_str(&doc).unwrap();
        doc["roles"].clone()
    };
    // `null` until the first tick of a role: its row has no hash of this run yet.
    let each_runs_its_file = || {
        let roles = roles();
        ["collect", "census", "serve", "maintain"]
            .iter()
            .all(|role| roles[role]["config_applied"] == true)
    };
    let said = || -> Vec<String> {
        let roles = roles();
        let roles = roles.as_object().unwrap().iter();
        let not = roles.filter(|(_, role)| role["config_applied"] == false);
        not.map(|(name, _)| name.clone()).collect()
    };
    super::until("each role runs its file", each_runs_its_file);
    set_access(release, "private");
    assert_eq!(said(), ["serve"]);
    let path = release.dir.join("bigbrotr.toml");
    let toml = fs::read_to_string(&path).unwrap();
    let canary = "canary = [\"wss://canary.example.com\"]\n";
    let toml = toml.replacen("[census]\n", &format!("[census]\n{canary}"), 1);
    assert!(toml.contains(canary), "{toml}");
    fs::write(&path, toml).unwrap();
    assert_eq!(said(), ["census", "serve"]);

    release.bigbrotr(&["config", "env"]);
    release.up();
    super::until("each role runs its file", each_runs_its_file);
    let mounts = release.inspect("serve")["Mounts"].clone();
    let file = mounts.as_array().unwrap().iter();
    let mut file = file.filter(|m| m["Destination"] == "/etc/bigbrotr/bigbrotr.toml");
    let file = file.next().unwrap()["Source"].as_str().unwrap();
    assert!(file.contains("/deploy/roles/serve."), "{file}");
    let keys = |text: &str| -> toml::Table { text.parse().unwrap() };
    let whole = keys(&fs::read_to_string(&path).unwrap());
    // `private` is the default, and a file of a role holds no key at its default.
    let own = keys(&fs::read_to_string(file).unwrap());
    assert!(whole["census"].get("canary").is_some(), "{whole}");
    assert!(!own.contains_key("census"), "{own}");
    assert_eq!(own["collect"]["relays"], whole["collect"]["relays"]);
    assert_eq!(own["resources"]["memory"], whole["resources"]["memory"]);
    assert!(!own.contains_key("serve"), "{own}");

    let sql = "SELECT role || ' ' || (fields->>'config_loaded') FROM role_status UNION ALL \
               SELECT 'collect ' || (stages->'collect'->>'config_loaded') FROM governor ORDER BY 1";
    let psql = ["postgres", "psql", "-U", "bigbrotr", "-Atc", sql];
    let rows = text(&release.compose(&[&super::EXEC[..], &psql].concat()), sql);
    let rows = rows.lines().map(|l| l.split_once(' ').unwrap());
    let rows: serde_json::Map<String, Value> = rows.map(|(r, h)| (r.into(), h.into())).collect();
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert_eq!(shown(release)["config_loaded"], Value::Object(rows));
}

#[test]
fn serve_in_the_release() {
    let release = Release::new(&["--relay", "wss://relay.example.com"], &[]);
    release.up();
    let mut cases = Cases::default();
    cases.run("serve_starts", || serve_starts(&release));
    cases.run("public_behind_proxy", || public_behind_proxy(&release));
    cases.run("serve_runs_its_own_file", || {
        serve_runs_its_own_file(&release)
    });
}
