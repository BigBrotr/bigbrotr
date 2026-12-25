//! The status between the start of collect and its first row (docs/spec/flow.md#who-watches).

use bigbrotr_store::migrations::SchemaLock;
use serde_json::{Value, json};

use super::one_count::{Surfaces, words};
use super::{ops, page, record};

/// Property: while collect lives and has written no row, the command, `/v1/status` and the page say `starting` in the
/// same words at once, with exit 0 and `200`, and that the disk is not known yet; what a script asks, `health`, is not
/// ready, and `doctor` does not say that nothing is to do. A part that draws the row alone, and all of them once collect
/// is gone, answer `no-status`; but on tables that are new collect has no session yet, and it is `starting` too. Source
/// of truth: docs/spec/cli.md#status and docs/spec/api.md#problems; the session of collect, which this test holds in its
/// place, and the time in the ledger.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starting_on_every_surface() {
    let db = record::database().await;
    let made = async |ago: &str| {
        let sql = format!("UPDATE schema_migrations SET applied = now() - interval '{ago}'");
        db.postgres().batch_execute(&sql).await.unwrap();
    };
    made("1 day").await;
    let surfaces = Surfaces::new(&db).await;
    let bearer = format!("Authorization: Bearer {}", ops());
    let served = |path: &str| page(surfaces.addr, path, &[&bearer]);
    let json = |text: &str| -> Value { serde_json::from_str(text).unwrap() };
    let no_status = |args: &[&str]| {
        let (exit, out, _) = surfaces.run(&[args, &["--json"]].concat());
        let doc = json(&out);
        assert_eq!((exit, &doc["status"]), (Some(1), &json!(503)), "{doc}");
        assert_eq!(doc["type"], "/docs/problems#no-status", "{doc}");
        let title = "collect has written no status row yet";
        assert_eq!(doc["title"], title, "{doc}");
        let detail = "collect writes the first one up to 2 min after its start";
        assert_eq!(doc["detail"], detail, "{doc}");
    };

    let collect = SchemaLock::shared(db.store(), "collect").await.unwrap();
    let says = "the first numbers of collect come in the first 2 min";
    let verdict = json!({ "state": "starting", "reason": null, "value": says, "fix": [] });
    let (exit, out, _) = surfaces.run(&["status", "--json"]);
    assert_eq!(exit, Some(0), "{out}");
    let (code, _, api) = served("/v1/status");
    assert_eq!(code, 200, "{api}");
    for doc in [json(&out), json(&api)] {
        assert_eq!(doc["verdict"], verdict, "{doc}");
        assert_eq!(doc.get("disk"), Some(&Value::Null), "{doc}");
    }
    let (_, text, _) = surfaces.run(&["status"]);
    assert!(
        text.starts_with(&format!("verdict\tstarting\t{says}\n")),
        "{text}"
    );
    let (code, _, html) = served("/status");
    let shown = words(&html);
    assert!(code == 200 && shown.contains(says), "{code}: {shown}");
    for text in [&text, &shown] {
        assert!(text.contains("not known yet"), "{text}");
    }
    let (exit, _, why) = surfaces.run(&["health"]);
    let not_ready = format!("the installation is not ready: {says}\n");
    assert_eq!((exit, why), (Some(1), not_ready));
    let (_, text, _) = surfaces.run(&["doctor"]);
    assert!(
        text.starts_with(&format!("verdict\tstarting\t{says}\n")),
        "{text}"
    );
    assert!(!text.contains("Nothing to do."), "{text}");
    for part in ["collect", "history", "disk"] {
        no_status(&["status", part]);
    }

    collect.unwrap().release().await.unwrap();
    let gone = served("/v1/status");
    assert_eq!(gone.0, 503, "{}", gone.2);
    assert_eq!(json(&gone.2)["type"], "/docs/problems#no-status");
    no_status(&["status"]);

    made("5 seconds").await;
    let (exit, out, _) = surfaces.run(&["status", "--json"]);
    assert_eq!((exit, &json(&out)["verdict"]), (Some(0), &verdict), "{out}");
    let (code, _, api) = served("/v1/status");
    assert_eq!((code, &json(&api)["verdict"]), (200, &verdict), "{api}");
}
