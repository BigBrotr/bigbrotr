//! Every page and every resource of `/v1` on every shape of an installation (docs/spec/web.md#states).

use std::time::{Duration, SystemTime};

use bigbrotr_jobs::stats::run::{Job, Session};
use bigbrotr_jobs::stats::{day, monthly};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::testkit::TempDb;
use serde::Deserialize;
use serde_json::Value;

use super::conformance::{pairs, recorded, tick};
use super::one_count::words;
use super::record::{self, DAY};
use super::{installed, ops, page, serving};

#[derive(Deserialize)]
struct Matrix {
    shape: Vec<Shape>,
}

#[derive(Deserialize)]
struct Shape {
    name: String,
    #[serde(default)]
    collect: String,
    #[serde(default)]
    clickhouse: Vec<String>,
    #[serde(default)]
    postgres: Vec<String>,
    #[serde(default = "yes")]
    record: bool,
}

fn yes() -> bool {
    true
}

/// The record of `shape`, counted by the jobs of the installation; the id of its newest note, and the key of its author.
async fn built(shape: &Shape) -> (TempDb, [String; 2]) {
    let db = record::database().await;
    let names = if shape.record {
        recorded(&db).await
    } else {
        tick(&db).await;
        [record::hex_of(1, 1), record::hex_of(2, 1)]
    };
    // four notes of two keys in the month before, so that a whole month has numbers
    for n in (11..15).filter(|_| shape.record) {
        let at = record::now_ms() - (31 + i64::try_from(n).unwrap() - 11) * DAY;
        let e = record::Ev {
            id: record::hex_of(1, n),
            pubkey: record::hex_of(2, n % 2 + 1),
            kind: 1,
            created_at: u64::try_from(at / 1000).unwrap(),
            tags: Vec::new(),
            content: format!("note {n}"),
        };
        record::event(&db, &e).await;
        for relay in [1, 3] {
            record::sighting(&db, &e, relay, at + 400).await;
        }
    }
    for sql in &shape.clickhouse {
        record::ch(&db, sql).await;
    }
    if shape.record {
        count(&db).await;
    }
    for sql in &shape.postgres {
        record::pg(&db, sql).await;
    }
    (db, names)
}

/// The passes of maintain over the days that ended and over their months. The test stands for collect, which holds its
/// lock and says at each tick that the work of a job may start; no assertion reads a clock.
async fn count(db: &TempDb) {
    record::pg(db, "UPDATE collect_stop SET clean = true").await;
    let _collect = db.store().collect_lock().await.unwrap();
    tick(db).await;
    let mut passes = Box::pin(passes(db));
    loop {
        tokio::select! {
            () = &mut passes => return,
            () = tokio::time::sleep(Duration::from_secs(1)) => tick(db).await,
        }
    }
}

async fn passes(db: &TempDb) {
    const ROWS: u64 = 1_000_000;
    let url = db.postgres_url();
    let job = Job {
        store: db.store(),
        postgres_url: &url,
        disk_free_min: DiskFreeMin::Bytes(1),
        turns: None,
    };
    loop {
        let report = day::run(job, SystemTime::now(), ROWS).await.unwrap();
        let report = report.expect("no other run holds the working tables");
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        if !report.waits {
            break;
        }
    }
    let session = Session::open(job).await.unwrap();
    for (month, tables) in monthly::waiting(job, &session).await.unwrap() {
        let ran = monthly::run(job, &session, &tables, month, ROWS).await;
        let failed = ran.unwrap().failed;
        assert!(failed.is_empty(), "{failed:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn explore() {
    let matrix = include_str!("../../../serve/src/web/shapes.toml");
    let matrix: Matrix = toml::from_str(matrix).unwrap();
    let out = std::path::Path::new("/work/scratch/816/matrix");
    for shape in &matrix.shape {
        let started = std::time::Instant::now();
        let (db, [event, author]) = built(shape).await;
        let counted = started.elapsed().as_secs();
        let (folder, env) = installed(&db, "").await;
        folder.write(
            "bigbrotr.toml",
            &format!(
                "[collect]\n{}\n[resources]\nmemory = \"11GB\"\n",
                shape.collect
            ),
        );
        let (_role, addr, _) = serving(&env).await;
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let bearer = format!("Authorization: Bearer {}", ops());
        let dir = out.join(shape.name.replace(", ", "-").replace(' ', "-"));
        std::fs::create_dir_all(&dir).unwrap();
        let mut index = format!("# built in {counted} s\n");
        let mut pages: Vec<String> = [
            "/",
            "/kinds",
            "/kinds/1",
            "/kinds/7",
            "/relays",
            "/relays?scope=known",
            "/relays?view=collection",
            "/relays/wss/relay.example.com",
            "/relays/wss/relay.example.com?view=checks",
            "/relays/wss/relay.example.com?view=collection",
            "/relays/wss/relay.example.com?view=sessions",
            "/relays/wss/relay.example.com?view=docs",
            "/relays/compare",
            "/relays/compare?r=wss://relay.example.com&r=wss://quiet.example.com",
            "/map",
            "/coverage",
            "/events",
            "/events?kinds=1",
            "/events?kinds=7",
            "/events?search=text",
            "/about",
            "/status",
            "/config",
            "/stats",
            "/go",
            "/docs",
            "/docs/methods",
            "/docs/problems",
            "/login",
            "/robots.txt",
            "/sitemap.xml",
        ]
        .map(str::to_owned)
        .to_vec();
        pages.push(format!("/events/{event}"));
        pages.push(format!("/authors/{author}"));
        for (route, _) in bigbrotr_serve::web::pages().marks() {
            if route.starts_with("/stats/") {
                pages.push(route.clone());
            }
        }
        for (n, target) in pages.iter().enumerate() {
            let (mut status, head, mut body) = page(addr, target, &[&bearer]);
            if let Some(to) = head.lines().find_map(|l| l.strip_prefix("location: "))
                && (300..400).contains(&status)
            {
                (status, _, body) = page(addr, to, &[&bearer]);
            }
            index += &format!("P{n:02} {status} {target}\n");
            std::fs::write(dir.join(format!("P{n:02}.html")), &body).unwrap();
            std::fs::write(dir.join(format!("P{n:02}.txt")), words(&body)).unwrap();
        }
        for (n, pair) in pairs(&event, &author, record::now_ms() / 1000)
            .iter()
            .enumerate()
        {
            let (status, _, body) = page(addr, &pair.path, &[&bearer]);
            let args: Vec<&str> = pair.args.iter().map(String::as_str).collect();
            let (exit, text, err) = folder.run(&args, &env);
            let missing = serde_json::from_str::<Value>(&body).map(|d| d["missing"].to_string());
            index += &format!(
                "D{n:02} {status} {exit:?} {} {} missing {:?}\n",
                pair.schema, pair.path, missing
            );
            std::fs::write(dir.join(format!("D{n:02}.json")), &body).unwrap();
            std::fs::write(
                dir.join(format!("D{n:02}.txt")),
                format!("{text}\n---\n{err}"),
            )
            .unwrap();
        }
        std::fs::write(dir.join("INDEX"), index).unwrap();
    }
}
