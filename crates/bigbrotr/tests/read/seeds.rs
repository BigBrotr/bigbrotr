//! What the seed list tool reads of an installation, and what it gives it, through the commands of the binary
//! (docs/spec/census.md#seeds-first): `gates/seeds/src/installation.rs` on a program that runs this build.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use bigbrotr_replay::{Config, Rate, Server};
use bigbrotr_store::testkit::TempDb;

use super::common::role::{RELAYS_AT, hosts, urls};
use super::pages::{self, Env};
use super::record::{self, Ev};

#[path = "../../../../gates/seeds/src/installation.rs"]
#[allow(unreachable_pub, reason = "a module of another crate")]
mod installation;

use installation::{Added, Installation, Meta, Monitored};

/// A folder with the program `bigbrotr`, which runs this build with `env` and with `file` as its configuration: what
/// `./bigbrotr` of an installation is to a person.
fn installed(db: &TempDb, env: &Env, name: &str, file: &str) -> Installation {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("read")
        .join(format!("{}-{name}", db.name()));
    fs::create_dir_all(&dir).unwrap();
    let config = dir.join("bigbrotr.toml");
    fs::write(&config, file).unwrap();
    let set: String = env
        .iter()
        .filter(|(key, _)| *key != "BIGBROTR_CONFIG")
        .map(|(key, value)| format!("{key}='{value}' \\\n"))
        .collect();
    let program = dir.join("bigbrotr");
    let text = format!(
        "#!/bin/sh\n{set}BIGBROTR_CONFIG='{}' \\\nexec '{}' \"$@\"\n",
        config.display(),
        env!("CARGO_BIN_EXE_bigbrotr")
    );
    fs::write(&program, text).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    Installation::at(&dir).unwrap()
}

fn event(n: u64, kind: u16, created_at: u64, tags: &[[&str; 2]]) -> Ev {
    Ev {
        id: record::hex_of(1, n),
        pubkey: record::hex_of(2, n),
        kind,
        created_at,
        tags: tags.iter().map(|t| t.map(str::to_owned).to_vec()).collect(),
        content: String::new(),
    }
}

// Property: the candidates of a seed list are the `d` tags of the kind 30166 events that the record holds from a time on,
// as their authors wrote them, and the relays of the registry that are asked, so neither a blocked one nor an alias; a
// record with no such event says so, and names the level that keeps none. No read asks a relay. `relay add` of the same
// URLs makes each one that answers a relay, once, and the others wait; a URL that the rules refuse is no error of the
// command. `meta` names the version of the build, and whether the relays that are added are collected and measured.
// Source of truth: the rows that this test writes, the upgrades that its relay counts, and docs/spec/cli.md#relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seed_tool_reads_an_installation() {
    let now = record::now_ms();
    let db = record::database().await;
    let mut env = super::env(&db, Path::new("")).await;
    let config = Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    };
    let net = Server::spawn_on(RELAYS_AT, config).await.unwrap();
    let answers = urls(&net).remove(0);
    env.push(("BB_TEST_HOSTS", hosts(std::slice::from_ref(&answers))));
    let mut relays = pages::relays(4);
    for (relay, state) in relays.iter_mut().zip(["active", "dormant", "excluded"]) {
        relay.state = state;
    }
    let alias = relays.pop().unwrap();
    record::registry(&db, &relays, now).await;
    record::pg(
        &db,
        &format!(
            "INSERT INTO relay_url (id, url, norm_version, host, network, state, state_at, discovered_at, discovered_source, \
               alias_of) OVERRIDING SYSTEM VALUE \
             VALUES ({}, '{}/inbox', 1, 1, 'clearnet', 'alias', now(), now(), 'seed', 1); \
             INSERT INTO role_status VALUES ('census', now(), 'running', now(), '{{}}'); \
             ALTER TABLE host ALTER COLUMN id RESTART WITH 100; ALTER TABLE relay_url ALTER COLUMN id RESTART WITH 100",
            alias.id, relays[0].url
        ),
    )
    .await;

    let since = u64::try_from(now / 1000).unwrap() - 86_400;
    let all = "[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"32GB\"\n";
    let here = installed(&db, &env, "all", all);
    let says = |got: Result<Monitored, String>, want: &str| match got {
        Ok(Monitored::None(why)) => assert!(why.contains(want), "{why}"),
        got => panic!("{got:?}"),
    };
    says(here.monitored(since), "holds no event of kind 30166");
    let events = [
        event(
            1,
            30166,
            since,
            &[["d", "WSS://One.example/"], ["n", "clearnet"]],
        ),
        event(2, 30166, since + 60, &[["d", &answers]]),
        event(3, 30166, since - 1, &[["d", "wss://before.example"]]),
        event(4, 30167, since + 60, &[["d", "wss://other.example"]]),
    ];
    for e in &events {
        record::event(&db, e).await;
    }
    let Monitored::Relays(mut named) = here.monitored(since).unwrap() else {
        panic!("the record has two");
    };
    named.sort();
    let mut want = vec!["WSS://One.example/".to_owned(), answers.clone()];
    want.sort();
    assert_eq!(named, want);
    let mut asked = here.relays().unwrap();
    asked.sort();
    assert_eq!(asked, ["wss://r001.example", "wss://r002.example"]);
    let version = env!("CARGO_PKG_VERSION").to_owned();
    let meta = here.meta().unwrap();
    assert_eq!((&meta.version, meta.reads_registry), (&version, true));
    assert_eq!(net.counters(0).upgrades.len(), 0, "a read asked a relay");

    let skip = format!("{all}[collect.kinds]\n30166 = \"skip\"\n");
    says(
        installed(&db, &env, "skip", &skip).monitored(since),
        "at skip",
    );
    let listed = all.replace("\"discovered\"", "[\"wss://r001.example\"]");
    let of_list: Meta = installed(&db, &env, "list", &listed).meta().unwrap();
    assert!(!of_list.reads_registry);

    let silent = "wss://silent.example".to_owned();
    let given = [answers, silent, "https://no.example".to_owned()];
    let added = |added, known| Added {
        added,
        known,
        waiting: 1,
    };
    assert_eq!(here.add(&given), Ok(added(1, 0)));
    assert_eq!(here.add(&given), Ok(added(0, 1)));
    assert_eq!(
        net.counters(0).upgrades.len(),
        1,
        "a known relay is not asked"
    );
}
