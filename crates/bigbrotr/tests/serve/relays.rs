//! One count of the relays by their word on every surface (docs/spec/census.md#health-word).

use serde_json::Value;

use super::common::role::wait_until;
use super::record::{self, DAY, HOUR, R};
use super::{installed, ops, page, serving};

const RELAYS: [(&str, &str); 7] = [
    ("wss://up.example.com", "up"),
    ("wss://also.example.com", "up"),
    ("wss://old.example.com", "up"),
    ("wss://down.example.com", "down"),
    ("wss://refuses.example.com", "up"),
    ("wss://new.example.com", "unknown"),
    ("wss://asleep.example.com", "down"),
];

/// Property (#2735, row 13): `status`, `/v1/status`, `status census`, `relay list --count-by health`,
/// `/v1/relays/counts` and the home give the same number of relays up, down and unknown, and the three add up to the
/// active relays that the census measures. Hostile: a relay that refuses since 8 days and one whose evidence is too old
/// are `unknown` everywhere, whatever word their row holds. Race: with the heartbeat of the census too old every relay
/// is `unknown`, on all of them at once. Restricted: with the census stopped none of them gives a number, and a relay
/// of no list and one that is `dormant` are in no part. Source of truth: the words that this test gives to the relays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_count_everywhere() {
    let db = record::database().await;
    let now = record::now_ms();
    let mut relays: Vec<R> = (1..)
        .zip(RELAYS)
        .map(|(id, (url, word))| R::active(id, url, id, word))
        .collect();
    relays[6].state = "dormant";
    relays.push(R::active(8, "wss://unlisted.example.com", 8, "up"));
    record::registry(&db, &relays, now).await;
    super::conformance::tick(&db).await;
    let sql = "UPDATE relay SET health_until = now() - interval '1 hour' WHERE id = 3; \
               UPDATE relay SET health_until = NULL WHERE id = 6; \
               INSERT INTO relay_status (relay, at, socket, attempts, refused_since) \
                 VALUES (5, now(), 'backoff', 1, now() - interval '8 days'); \
               INSERT INTO role_status VALUES ('census', now(), 'running', now(), '{}')";
    record::pg(&db, sql).await;
    record::rounds(&db, now - DAY, now - HOUR).await;

    let (folder, env) = installed(&db, "").await;
    let urls: Vec<String> = RELAYS.iter().map(|(url, _)| format!("{url:?}")).collect();
    let toml = std::fs::read_to_string(folder.0.join("bigbrotr.toml")).unwrap();
    let listed = toml.replace("\"wss://relay.example.com\"", &urls.join(", "));
    assert_ne!(listed, toml);
    folder.write("bigbrotr.toml", &listed);
    let (role, addr, _) = serving(&env).await;
    wait_until("serve has its row", &role, || async {
        super::status_row(&db).await.is_some()
    })
    .await;
    let bearer = format!("Authorization: Bearer {}", ops());
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let document = |args: &[&str]| -> Value {
        let (exit, out, err) = folder.run(&[args, &["--json"]].concat(), &env);
        assert_eq!(exit, Some(0), "{args:?}: {out}{err}");
        serde_json::from_str(&out).unwrap()
    };
    let served = |path: &str| -> Value {
        let (status, _, body) = page(addr, path, &[&bearer]);
        assert_eq!(status, 200, "{path}: {body}");
        serde_json::from_str(&body).unwrap()
    };
    let of_status = |doc: &Value| {
        let relays = &doc["roles"]["census"]["relays"];
        ["up", "down", "unknown"].map(|word| relays[word].as_u64())
    };
    let of_counts = |doc: &Value| {
        let items = doc["items"].as_array().unwrap();
        // Relays with no word are of no census.
        let words: Vec<&Value> = items.iter().filter(|i| i["value"].is_string()).collect();
        ["up", "down", "unknown"].map(|word| {
            let item = words.iter().find(|i| i["value"] == word);
            let relays = item.map(|i| i["relays"].as_u64().unwrap());
            relays.or((!words.is_empty()).then_some(0))
        })
    };
    let of_networks = |doc: &Value| {
        let networks = doc["networks"].as_array().unwrap();
        ["up", "down", "unknown"].map(|word| {
            let parts = networks.iter().map(|n| n[word].as_u64());
            parts.sum::<Option<u64>>().filter(|_| !networks.is_empty())
        })
    };
    let everywhere = || {
        [
            ("status", of_status(&document(&["status"]))),
            ("/v1/status", of_status(&served("/v1/status"))),
            (
                "status census",
                of_networks(&document(&["status", "census"])),
            ),
            (
                "relay list --count-by health",
                of_counts(&document(&[
                    "relay",
                    "list",
                    "--count-by",
                    "health",
                    "--state",
                    "active",
                ])),
            ),
            (
                "/v1/relays/counts",
                of_counts(&served("/v1/relays/counts?by=health&state=active")),
            ),
        ]
    };
    let home = || page(addr, "/", &[&bearer]).2;

    let beat = "UPDATE role_status SET at = now() WHERE role = 'census'";
    record::pg(&db, beat).await;
    let want = [Some(2), Some(1), Some(3)];
    for (surface, found) in everywhere() {
        assert_eq!(found, want, "{surface}");
    }
    record::pg(&db, beat).await;
    let text = home();
    let others = "not checked yet, or not sure: <span class=\"d\">3</span>";
    assert!(text.contains(others), "{text}");

    record::pg(
        &db,
        "UPDATE role_status SET at = now() - interval '2 minutes' WHERE role = 'census'",
    )
    .await;
    for (surface, found) in everywhere() {
        assert_eq!(found, [Some(0), Some(0), Some(6)], "{surface}, census late");
    }

    record::pg(
        &db,
        "UPDATE role_status SET state = 'stopped' WHERE role = 'census'",
    )
    .await;
    for (surface, found) in everywhere() {
        assert_eq!(found, [None; 3], "{surface}, census stopped");
    }
    assert!(!home().contains("Relays up, now"));
}
