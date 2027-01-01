//! `bigbrotr remove` and `removed` as a person types them, beside a collect and a maintain that run: what they name leaves
//! the record and stays away, and nothing of anybody else goes.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::path::PathBuf;
use std::process::{Command, Stdio};

use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::{Event, Kind};
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_replay::{Handle, Rate};
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use common::role::{
    Collect, clickhouse_admin_url, count, env, live_open, replay, urls, wait_until,
};

/// An installation with two relays.
struct Here {
    db: TempDb,
    net: Handle,
}

impl Here {
    async fn new() -> Here {
        Here {
            db: TempDb::new().await,
            net: replay(2, Vec::new(), Rate::off()).await,
        }
    }

    /// The environment of the operator, and of maintain.
    fn admin(&self) -> Vec<(&'static str, String)> {
        let mut env = env(&self.db, &urls(&self.net));
        env.retain(|(key, _)| *key != "BIGBROTR_CLICKHOUSE_URL");
        env.push(("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(&self.db)));
        env
    }

    fn maintain(&self) -> Collect {
        Collect::role("maintain", &self.admin(), &[], Stdio::null())
    }

    async fn collect(&self) -> Collect {
        let collect = Collect::start(&self.db, &urls(&self.net));
        live_open(&self.db, &collect, 2).await;
        collect
    }

    /// The document that `bigbrotr --json <args>` prints.
    fn says(&self, args: &[&str]) -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
            .arg("--json")
            .args(args)
            .envs(self.admin())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{args:?}: {e}: {said}"))
    }

    /// Waits until the one removal is `state`.
    async fn until(&self, state: &str, runs: &Collect) {
        let is = || async { self.says(&["removed"])["items"][0]["state"] == state };
        wait_until(state, runs, is).await;
    }

    /// Both relays get `events`, and collect stores them.
    async fn publish(&self, events: &[Event], collect: &Collect) {
        for e in events {
            for relay in 0..2 {
                self.net.publish(relay, e.clone());
            }
        }
        let ids: Vec<String> = events.iter().map(|e| quoted(&e.id.0)).collect();
        let sql = format!(
            "SELECT uniqExact(id, relay_url_id) FROM copy_changes WHERE id IN ({})",
            ids.join(", ")
        );
        let all = u64::try_from(events.len() * 2).unwrap();
        wait_until("the events are stored", collect, || async {
            count(&self.db, &sql).await == all
        })
        .await;
    }

    /// The rows of each table of the record that name one of `events`.
    async fn rows_of(&self, events: &[Event]) -> Vec<(&'static str, u64)> {
        let list = |bytes: fn(&Event) -> &[u8]| -> String {
            let all: Vec<String> = events.iter().map(|e| quoted(bytes(e))).collect();
            all.join(", ")
        };
        let (ids, pubkeys) = (list(|e| &e.id.0), list(|e| &e.pubkey.0));
        let (id, id8) = (
            format!("id IN ({ids})"),
            format!("id8 IN ({})", list(|e| &e.id.0[..8])),
        );
        let mut found = Vec::new();
        for (table, of) in [
            ("events", &id),
            ("copy_changes", &id),
            ("tray_events", &id),
            ("tray_copy_changes", &id),
            ("ids", &id8),
            ("by_arrival", &id8),
            ("author_counts", &format!("pubkey IN ({pubkeys})")),
        ] {
            let rows = count(&self.db, &format!("SELECT count() FROM {table} WHERE {of}")).await;
            if rows > 0 {
                found.push((table, rows));
            }
        }
        found
    }
}

fn quoted(bytes: &[u8]) -> String {
    format!("unhex('{}')", hex::encode(bytes))
}

/// `n` notes of the author `key`, in the seconds before now.
fn notes(key: usize, n: u64, text: &str) -> Vec<Event> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let now = now.unwrap().as_secs();
    let note = |i| {
        signed(
            &keys()[key],
            now - i,
            Kind(1),
            Vec::new(),
            format!("{text} {i}"),
        )
    };
    (0..n).map(note).collect()
}

const NOTHING: [(&str, u64); 0] = [];

// Property: a pubkey that a person removes leaves the record while collect and maintain run, and stays away when a relay
// gives a new event of it; the events of the others stay, each with its copies. A maintain that is killed goes on. Asked
// again, it is the same removal. Taken back, the pubkey can come in again after the next start of collect. Source of
// truth: the events that the test gives to the relays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_pubkey_goes_and_stays_away() {
    let here = Here::new().await;
    let (gone, stays) = (notes(0, 300, "gone"), notes(1, 300, "stays"));
    let collect = here.collect().await;
    here.publish(&gone, &collect).await;
    here.publish(&stays, &collect).await;

    let npub = nip19::encode(&Input::Author(gone[0].pubkey));
    let confirm = format!("--confirm={npub}");
    let doc = here.says(&["remove", &npub, &confirm]);
    assert_eq!(
        (&doc["events"], &doc["copies"]),
        (&300.into(), &600.into()),
        "{doc}"
    );
    assert_eq!(
        here.says(&["remove", &npub])["removal"]["id"],
        doc["removal"]["id"]
    );
    let maintain = here.maintain();
    wait_until("the removal began", &maintain, || async {
        count(&here.db, "SELECT count() FROM removed_copies").await > 0
    })
    .await;
    maintain.kill();
    let maintain = here.maintain();
    here.until("gone", &maintain).await;
    assert_eq!(here.rows_of(&gone).await, NOTHING);

    let (again, others) = (notes(0, 3, "again"), notes(1, 3, "others"));
    for e in &again {
        here.net.publish(0, e.clone());
    }
    here.publish(&others, &collect).await;
    assert_eq!(here.rows_of(&again).await, NOTHING);
    let events = "SELECT count() FROM events FINAL";
    assert_eq!(count(&here.db, events).await, 303);
    let copies = "SELECT count() FROM copy_changes FINAL";
    assert_eq!(count(&here.db, copies).await, 606);

    let id = doc["removal"]["id"].to_string();
    let doc = here.says(&["removed", "--allow", &id]);
    assert_eq!(doc["items"][0]["state"], "allowed", "{doc}");
    collect.term().await;
    let collect = here.collect().await;
    here.publish(&notes(0, 3, "allowed"), &collect).await;
    for role in [maintain, collect] {
        let (status, log) = role.term().await;
        assert!(status.success(), "{status}; log:\n{log}");
    }
}

// Property: an import that a person removes takes out the events that it alone brought; one that collect has too stays, with
// the copies of collect alone. Its events go after the next start of collect, as the command says. Source of truth: the
// events of the file and those of the relays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_import_takes_what_it_alone_brought() {
    let here = Here::new().await;
    let (both, alone) = (notes(0, 100, "both"), notes(1, 200, "alone"));
    let collect = here.collect().await;
    here.publish(&both, &collect).await;
    let file = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{}.jsonl", here.db.name()));
    let lines: Vec<Vec<u8>> = [&both[..], &alone[..]]
        .concat()
        .iter()
        .map(Event::to_json)
        .collect();
    std::fs::write(&file, lines.join(&b'\n')).unwrap();
    let doc = here.says(&["import", file.to_str().unwrap(), "--name", "old"]);
    assert_eq!(
        (&doc["new"], &doc["known"]),
        (&200.into(), &100.into()),
        "{doc}"
    );

    let run = doc["import_id"].to_string();
    let doc = here.says(&["remove", "import", &run, &format!("--confirm={run}")]);
    assert_eq!(
        (&doc["events"], &doc["copies"]),
        (&200.into(), &300.into()),
        "{doc}"
    );
    let maintain = here.maintain();
    here.until("waits_for_collect", &maintain).await;
    let copies = "SELECT count() FROM copy_changes WHERE import_id != 0";
    assert_eq!(count(&here.db, copies).await, 0);
    collect.term().await;
    let collect = here.collect().await;
    here.until("gone", &maintain).await;
    assert_eq!(here.rows_of(&alone).await, NOTHING);
    assert_eq!(
        count(&here.db, "SELECT count() FROM events FINAL").await,
        100
    );
    assert_eq!(
        count(&here.db, "SELECT count() FROM copy_changes FINAL").await,
        200
    );
    for role in [maintain, collect] {
        let (status, log) = role.term().await;
        assert!(status.success(), "{status}; log:\n{log}");
    }
}
