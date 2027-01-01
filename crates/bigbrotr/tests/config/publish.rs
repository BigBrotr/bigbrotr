//! What `config check` says of the NIP-66 publication (docs/spec/nip66.md#enable): the key, the relays with their
//! limits, the rate, and what the events hold.

use bigbrotr_core::url::canonical;
use bigbrotr_store::testkit::TempDb;

use super::rank::{block, checked, installation};
use super::*;

/// The secret key and the npub of the vectors of NIP-19.
const SECRET: &str = "67dea2ed018072d675f5415ecfaed7d2597555e202d85b3d65ea4e58d2d92ffa";
const NPUB: &str = "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg";
const KEYS: [(&str, &str); 1] = [("identity_key", SECRET)];

/// The relay `url` in the registry, active and `up`, with a stored NIP-11 document whose facts are `facts`.
pub(super) async fn stated(db: &TempDb, url: &str, facts: &str) {
    let url = canonical(url).unwrap();
    let id = db.store().relay_id(&url, "operator").await.unwrap().0;
    let up = "UPDATE relay_url SET health = 'up' WHERE id = $1 RETURNING host";
    let row = db.postgres().query_one(up, &[&id.cast_signed()]).await;
    let host: i32 = row.unwrap().get(0);
    for sql in [
        format!(
            "INSERT INTO docs (sha256, body, first_at, facts) VALUES \
             (toFixedString('doc{id}', 32), '{{}}', now64(3), '{facts}')"
        ),
        format!(
            "INSERT INTO checks (type, host, relay_url_id, at, status, doc, doc_norm) VALUES \
             ('nip11', {host}, {id}, now64(3), 'ok', toFixedString('doc{id}', 32), toFixedString('doc{id}', 32))"
        ),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
}

/// The blocks of docs/spec/nip66.md#enable: the file, then the answer of `config check`.
fn of_spec() -> (String, Vec<String>) {
    let page = spec("nip66.md");
    let section = page.split("<a id=\"enable\"></a>").nth(1).unwrap();
    let mut blocks = section.split("```");
    let file = blocks.nth(1).unwrap().strip_prefix("toml\n").unwrap();
    let answer = blocks.nth(1).unwrap();
    (file.to_owned(), block(answer, "publication"))
}

/// Property: the file of the page, with a `geo_database`, gives the block of the page: 1,800 relays that are `up` give
/// 43,200 events a day, and those that are dormant, `down` or have a secret path give none; the place is the one of the
/// newest round. In a pipe each line names the block. With no engine named the numbers are not known, and with one that
/// does not answer a note says so. The secret key is nowhere. Source of truth: the block of docs/spec/nip66.md#enable,
/// the rows that this test writes and 1,800 × 24 by hand.
#[test]
fn publish_block_golden() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let db = runtime.block_on(async {
        let db = TempDb::new().await;
        stated(
            &db,
            "wss://relay.damus.io",
            r#"{"limitation":{"max_event_tags":2000}}"#,
        )
        .await;
        stated(&db, "wss://nos.lol", "{}").await;
        db.postgres()
            .batch_execute(
                "INSERT INTO host (name, network) SELECT 'r' || n || '.example', 'clearnet' FROM generate_series(1, 1801) n; \
                 INSERT INTO relay_url (url, norm_version, host, network, state, health, state_at, discovered_at, \
                                    discovered_source) \
                   SELECT 'wss://' || name, 1, id, 'clearnet', 'active', 'up', now(), now(), 'seed' \
                   FROM host WHERE name LIKE 'r%.example'; \
                 UPDATE relay_url SET state = 'dormant' WHERE url = 'wss://r1.example'; \
                 UPDATE relay_url SET health = 'down' WHERE url = 'wss://r2.example'; \
                 UPDATE relay_url SET secret_path = true, url = url || '/0123456789abcdef0123456789abcdef' \
                   WHERE url = 'wss://r3.example'",
            )
            .await
            .unwrap();
        let rounds = "INSERT INTO rounds (round, monitor, started, finished, canary, status, subjects, families, vantage) \
            VALUES (1, 1, now64(3), now64(3), 'ok', 'ok', 1, 'v4', 'ab'), \
                   (2, 1, now64(3), now64(3), 'ok', 'ok', 1, 'v4', 'u0')";
        db.clickhouse().query(rounds).execute().await.unwrap();
        db
    });
    let (file, answer) = of_spec();
    let tables = format!("[census]\ngeo_database = \"Country.mmdb\"\n{file}");
    let (path, folder) = installation("publish-page", &tables, &KEYS);
    let (doc, text) = checked(&path, &folder, Some(&db));
    assert_eq!((doc.exit(), doc.warnings.len()), (0, 0), "{text}");
    assert_eq!(block(&text, "publication"), answer);
    let plan = doc.publish.as_ref().unwrap();
    assert_eq!(
        (plan.key.as_str(), plan.reports_per_day, plan.relays_up),
        (NPUB, Some(43_200), Some(1_800))
    );
    let pipe = super::text(&doc, false);
    for line in [
        "publication effect\tcensus publishes NIP-66: yes",
        "publication vantage\tu0 in the 10166 (auto: egress address in geo_database)",
    ] {
        assert!(pipe.lines().any(|l| l == line), "{line}: {pipe}");
    }

    let (none, text) = checked(&path, &folder, None);
    let plan = none.publish.as_ref().unwrap();
    assert_eq!((plan.relays_up, plan.vantage.as_deref()), (None, None));
    for words in [
        "events/day not known",
        "no limit known",
        "not known here (auto",
    ] {
        assert!(text.contains(words), "{words}: {text}");
    }
    for (doc, text) in [(&doc, &pipe), (&none, &text)] {
        let json = serde_json::to_string(doc).unwrap();
        assert!(!text.contains(SECRET) && !json.contains(SECRET), "{text}");
    }
}

/// Property: without `enabled = true` the block is the one line that says no, also with a key in place, with relays and a
/// name, and for the file that `restore` writes, which has no error. Source of truth: docs/spec/nip66.md#enable ("The
/// setting"), and the comment line of docs/spec/deploy.md#restore, whose exact text the tests of `restore` have too.
#[test]
fn publish_off_says_no() {
    let relays = "[census.publish]\nrelays = [\"wss://out.example.com\"]\nextended = true\n";
    for (case, tables) in [
        ("publish-default", String::new()),
        ("publish-relays", relays.to_owned()),
        (
            "publish-no",
            format!("[identity]\nname = \"A monitor\"\n{relays}enabled = false\n"),
        ),
        (
            "publish-restored",
            format!(
                "{relays}# turned off by restore 20270516T091101Z: set to true to publish again\nenabled = false\n"
            ),
        ),
    ] {
        let (path, folder) = installation(case, &tables, &KEYS);
        let (doc, text) = checked(&path, &folder, None);
        assert!(doc.errors.is_empty() && doc.publish.is_none(), "{case}");
        let said = block(&text, "publication");
        assert_eq!(said, ["  effect    census publishes NIP-66: no"], "{case}");
        let pipe = super::text(&doc, false);
        let lines = pipe.lines().filter(|l| l.starts_with("publication "));
        assert_eq!(lines.count(), 1, "{case}: {pipe}");
    }
}

/// Property: the strictest limit is that of the relays that get the 30166; a relay with no stored NIP-11, or one that
/// states no limit, counts as having none; one whose limits are below the smallest event is named with the limit and the
/// size, and its own limits bind nobody. The key of `key_file` and its npub stand in the place of the identity key, and a
/// name and a vantage that the file writes are said. Source of truth: docs/spec/nip66.md#size; the smallest event of a
/// census with no address database and no probe by hand: `d`, `n`, 2 `rtt`, 4 `R`, 6 `c` = 14 tags.
#[test]
fn publish_strictest_limit() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let db = runtime.block_on(async {
        let db = TempDb::new().await;
        for (host, limitation) in [
            (
                "wide",
                r#"{"max_event_tags":2000,"max_message_length":70000}"#,
            ),
            ("close", r#"{"max_event_tags":30}"#),
            ("least", r#"{"max_event_tags":14}"#),
            ("tags", r#"{"max_event_tags":13}"#),
            ("bytes", r#"{"max_message_length":300}"#),
        ] {
            let facts = format!("{{\"limitation\":{limitation}}}");
            stated(&db, &format!("wss://{host}.example"), &facts).await;
        }
        db
    });
    let monitor = KEYS[0].1;
    let of = |case: &str, hosts: &[&str]| {
        let relays: Vec<String> = hosts
            .iter()
            .map(|h| format!("\"wss://{h}.example\""))
            .collect();
        let tables = format!(
            "[identity]\nname = \"A \\u202emonitor\"\n[census.publish]\nenabled = true\nrelays = [{}]\n\
             key_file = \"/run/secrets/nip66_key\"\nvantage = \"u0\"\nextended = true\n",
            relays.join(", ")
        );
        let keys = [("nip66_key", monitor)];
        let (path, folder) = installation(&format!("publish-{case}"), &tables, &keys);
        let (doc, text) = checked(&path, &folder, Some(&db));
        assert_eq!(doc.exit(), 0, "{text}");
        (doc, block(&text, "publication"))
    };
    let (_, said) = of("two", &["wide", "close", "unread"]);
    assert_eq!(
        &said[1..8],
        [
            "  key       /run/secrets/nip66_key ([census.publish] key_file) · mode 0600",
            &format!("            {NPUB}"),
            "  served    the relay interface answers REQ by the signing key (access private:",
            "            a token, or NIP-42 with a key of the tokens file and [serve] url)",
            "  relays    3 relays: wss://wide.example, wss://close.example,",
            "            wss://unread.example",
            "            strictest max_event_tags 30 · max_message_length 70000",
        ]
    );
    for line in [
        "  extended  on (TLS, DNS, network, HTTP and write facts in the format",
        "  g tag     none: there is no [census] geo_database",
        "  vantage   u0 in the 10166",
    ] {
        assert!(said.iter().any(|l| l == line), "{line}: {said:?}");
    }
    let name = said.iter().find(|l| l.starts_with("  kind 0")).unwrap();
    assert!(
        name.contains("name \"A ") && !name.contains('\u{202e}'),
        "{name}"
    );

    let (doc, said) = of("small", &["least", "tags", "bytes"]);
    let plan = doc.publish.unwrap();
    let gets: Vec<bool> = plan.relays.iter().map(|r| r.gets_30166).collect();
    assert_eq!((plan.smallest_tags, gets), (14, vec![true, false, false]));
    let said = said.join("\n");
    let said: Vec<&str> = said.split_whitespace().collect();
    let said = said.join(" ");
    for words in [
        "strictest max_event_tags 14 left out",
        "left out of the 30166 delivery: wss://tags.example (max_event_tags 13, the smallest event has 14 tags)",
        &format!(
            "left out of the 30166 delivery: wss://bytes.example (max_message_length 300, the smallest event has {} bytes)",
            plan.smallest_bytes
        ),
    ] {
        assert!(said.contains(words), "{words}: {said}");
    }
}

/// Property (`config::publish_served_only`): with the relay interface alone, the block says who reads the events there and
/// that nothing is pushed; without the relay interface too, the error names each way out. Source of truth:
/// docs/spec/nip66.md#enable (`served`, `relays`).
#[test]
fn publish_served_alone() {
    let tables = "[census.publish]\nenabled = true\n[serve]\naccess = \"public\"\n";
    let (path, folder) = installation("publish-served", tables, &KEYS);
    let (doc, text) = checked(&path, &folder, None);
    let said = block(&text, "publication");
    for line in [
        "  served    the relay interface answers REQ by the signing key (access public)",
        "  relays    none ([census.publish] relays is empty)",
    ] {
        assert!(said.iter().any(|l| l == line), "{line}: {said:?}");
    }
    assert_eq!(doc.publish.unwrap().served.as_deref(), Some("public"));

    let tables = "[census.publish]\nenabled = true\n[serve]\nsurfaces = [\"web\", \"api\"]\n";
    let (path, folder) = installation("publish-nowhere", tables, &KEYS);
    let (doc, _) = checked(&path, &folder, None);
    assert_eq!(doc.errors.len(), 1);
    let said = &doc.errors[0].message;
    assert!(
        said.contains("write relays = [") && said.contains("add \"relay\" to surfaces"),
        "{said}"
    );
}
