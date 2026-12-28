//! Every page and every resource of `/v1` on every shape of an installation (docs/spec/web.md#states).

use serde::Deserialize;
use serde_json::Value;

use super::conformance::{pairs, tick, world};
use super::one_count::words;
use super::record;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn explore() {
    let matrix = include_str!("../../../serve/src/web/shapes.toml");
    let matrix: Matrix = toml::from_str(matrix).unwrap();
    let out = std::path::Path::new("/work/scratch/816/matrix");
    let only = std::env::var("SHAPE").unwrap_or_default();
    for shape in matrix.shape.iter().filter(|s| s.name.contains(&only)) {
        let db = record::database().await;
        let [event, author] = if shape.record {
            world(&db).await
        } else {
            tick(&db).await;
            [record::hex_of(1, 1), record::hex_of(2, 1)]
        };
        for sql in &shape.clickhouse {
            record::ch(&db, sql).await;
        }
        for sql in &shape.postgres {
            record::pg(&db, sql).await;
        }
        let (folder, env) = installed(&db, "").await;
        folder.write(
            "bigbrotr.toml",
            &format!("[collect]\n{}\n[resources]\nmemory = \"11GB\"\n", shape.collect),
        );
        let (_role, addr, _) = serving(&env).await;
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let bearer = format!("Authorization: Bearer {}", ops());
        let dir = out.join(shape.name.replace([' ', ','], "-"));
        std::fs::create_dir_all(&dir).unwrap();
        let mut index = String::new();
        let mut pages: Vec<String> = [
            "/", "/kinds", "/kinds/1", "/kinds/20001", "/relays", "/relays?scope=known", "/relays?view=collection",
            "/relays/wss/relay.example.com", "/relays/wss/relay.example.com?view=checks",
            "/relays/wss/relay.example.com?view=collection", "/relays/wss/relay.example.com?view=sessions",
            "/relays/wss/relay.example.com?view=docs", "/relays/compare", 
            "/relays/compare?r=wss://relay.example.com&r=wss://quiet.example.com", "/map", "/coverage", "/events",
            "/events?kinds=1", "/events?kinds=20001", "/events?search=text", "/about", "/status", "/config", "/stats",
            "/go", "/docs", "/docs/methods", "/docs/problems", "/login", "/robots.txt", "/sitemap.xml",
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
            let (status, _, body) = page(addr, target, &[&bearer]);
            index += &format!("P{n:02} {status} {target}\n");
            std::fs::write(dir.join(format!("P{n:02}.html")), &body).unwrap();
            std::fs::write(dir.join(format!("P{n:02}.txt")), words(&body)).unwrap();
        }
        for (n, pair) in pairs(&event, &author, record::now_ms() / 1000).iter().enumerate() {
            let (status, _, body) = page(addr, &pair.path, &[&bearer]);
            let args: Vec<&str> = pair.args.iter().map(String::as_str).collect();
            let (exit, text, err) = folder.run(&args, &env);
            let missing = serde_json::from_str::<Value>(&body).map(|d| d["missing"].to_string());
            index += &format!("D{n:02} {status} {exit:?} {} {} missing {:?}\n", pair.schema, pair.path, missing);
            std::fs::write(dir.join(format!("D{n:02}.json")), &body).unwrap();
            std::fs::write(dir.join(format!("D{n:02}.txt")), format!("{text}\n---\n{err}")).unwrap();
        }
        std::fs::write(dir.join("INDEX"), index).unwrap();
    }
}
