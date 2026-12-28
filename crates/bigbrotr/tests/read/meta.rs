//! `meta` (docs/spec/cli.md#short-commands, docs/spec/api.md#res-meta).

use serde_json::{Value, json};

use super::pages::{installed, printed};
use super::record;

const NPUB: &str = "npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj";

// Property: `meta --json` is `bigbrotr.meta/1` of the file and of the line that `config env` writes, with the limits of
// a request with a token; a line that is no public key names nobody. The text says who, what runs and the periods of the
// configuration; neither has a relay of the list. Source of truth: the file and the rows written here, and
// docs/spec/api.md#res-meta.
#[tokio::test]
async fn meta_says_what_it_is() {
    let (db, mut env) = installed(3, record::now_ms()).await;
    let file = &env.iter().find(|(key, _)| *key == "BIGBROTR_CONFIG");
    let file = file.unwrap().1.clone();
    let text = std::fs::read_to_string(&file).unwrap();
    let more = "[identity]\nname = \"Example Observatory\"\ncontact = \"mailto:ops@example.org\"\n[serve]\n\
                surfaces = [\"api\"]\n";
    std::fs::write(&file, text + more).unwrap();
    record::ch(
        &db,
        "INSERT INTO config_log (at, config_hash, provenance, levels, since, networks) VALUES \
         ('2026-12-01 00:00:00', unhex(repeat('e6', 32)), 'all', '{\"default\":\"full\",\"encrypted\":\"lean\"}', 0, \
          ['clearnet'])",
    )
    .await;
    let census = "INSERT INTO role_status VALUES ('census', now(), 'running', now(), '{}')";
    record::pg(&db, census).await;
    record::ch(
        &db,
        "INSERT INTO rounds (round, monitor, started, finished, canary, status, families, vantage, vantage_asn) \
         VALUES (1, 1, now64(3) - 600, now64(3) - 300, 'ok', 'ok', 'v4v6', 'u0', 24940)",
    )
    .await;
    env.push(("BIGBROTR_IDENTITY_NPUB", NPUB.to_owned()));

    let shown = printed(&["meta", "--json"], &env);
    let doc: Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(doc["format"], "bigbrotr.meta/1");
    assert_eq!(
        doc["source"],
        json!({"name": "Example Observatory", "npub": NPUB})
    );
    assert_eq!(
        doc["identity"],
        json!({"name": "Example Observatory", "contact": "mailto:ops@example.org"})
    );
    assert_eq!(doc["access_mode"], "private");
    assert_eq!(
        (&doc["surfaces"]["api"], &doc["surfaces"]["web"]),
        (&json!(true), &json!(false))
    );
    assert_eq!(
        doc["collection"],
        json!({"roles": ["collect", "census"], "scope": "list", "relays": 3})
    );
    assert_eq!(
        doc["limits"]["budget"],
        json!({"max_rows_to_read": 200_000_000, "max_time_ms": 10_000})
    );
    assert_eq!(doc["limits"]["quota"]["per_minute"], Value::Null);
    assert!(!shown.contains("r001.example"), "{shown}");

    let text = printed(&["meta"], &env);
    for line in [
        format!("Example Observatory ({NPUB})"),
        "measures from AS 24940 · area u0 · IPv4 and IPv6".to_owned(),
        "runs          collect, census · 3 listed relays".to_owned(),
        "surfaces      api on · web off · census full · geo off · NIP-66 off".to_owned(),
        "configured    2026-12-01 to now  e6e6e6e6e6e6  provenance all  since all  clearnet  default full, \
         encrypted lean"
            .to_owned(),
    ] {
        assert!(text.lines().any(|l| l == line), "{line}: {text}");
    }

    env.last_mut().unwrap().1 = "nsec1notapublickey".to_owned();
    let shown = printed(&["meta", "--json"], &env);
    assert!(!shown.contains("nsec1"), "{shown}");
    let doc: Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(doc["source"]["npub"], Value::Null);
}
