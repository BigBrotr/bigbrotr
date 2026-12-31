//! The NIP-85 events of an installation on both of their ways (docs/spec/nip85.md#serve): the census pushes them, and
//! serve gives them to a client.

use std::fs;
use std::process::Stdio;

use bigbrotr_core::sign::{Nip85Secret, Template, derive_service_key, seeds_hash};
use bigbrotr_core::{Event, Kind, PubKey};
use bigbrotr_replay::Rate;
use bigbrotr_store::pg::rows::own_events::{self, OwnEvent, Publication};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::common::role::{Collect as Role, env, replay, urls, wait_until};
use super::relay::{Ws, now_s};
use super::{installed, serving};

const SEED: [u8; 32] = [0x3b; 32];

// Property (`nip85::served_equals_pushed`): the events of the service key that a listed relay got from the census are the
// ones that serve gives, byte for byte: the assertions by their subjects, and all of the key by its author, the same in a
// second `REQ`. Source of truth: the events that the replay relay received, and those signed here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn served_equals_pushed() {
    let db = TempDb::with_views().await;
    let secret = Nip85Secret::from_bytes([9; 32]);
    let service = derive_service_key(&secret, 1, &seeds_hash(&[PubKey(SEED)])).unwrap();
    let key = hex::encode(service.public_key().0);
    let subject = |n: u8| hex::encode([n; 32]);
    let at = now_s() - 86_400;
    let mut events: Vec<(String, Event)> = Vec::new();
    let mut sign = |addr: String, kind: u16, tags: Vec<[String; 2]>| {
        let template = Template {
            created_at: at,
            kind: Kind(kind),
            tags: tags.into_iter().map(Vec::from).collect(),
            content: String::new(),
        };
        events.push((addr, service.sign(template, [0; 32])));
    };
    for n in 1..=20 {
        let tags = [
            ["d".to_owned(), subject(n)],
            ["rank".to_owned(), n.to_string()],
        ];
        sign(format!("30382:{}", subject(n)), 30_382, tags.into());
    }
    let gone = format!("30382:{key}:{}", subject(30));
    let tags = [["a".to_owned(), gone], ["k".to_owned(), "30382".to_owned()]];
    sign(format!("30382:{}", subject(30)), 5, tags.into());
    sign("0:".to_owned(), 0, Vec::new());

    let net = replay(2, Vec::new(), Rate::off()).await;
    let urls = urls(&net);
    let to = [bigbrotr_core::url::canonical(&urls[0])
        .unwrap()
        .as_str()
        .to_owned()];
    let rows = events
        .iter()
        .map(|(addr, event)| OwnEvent::of(Publication::Nip85, event, addr.clone(), None));
    let rows: Vec<OwnEvent> = rows.collect();
    own_events::put_all(db.postgres(), &rows, &to)
        .await
        .unwrap();

    let publishes = |relays: &str| {
        let seed = hex::encode(SEED);
        format!(
            "[rank]\nseeds = [\"{seed}\"]\n[rank.publish]\nenabled = true\nrelays = [{relays}]\n"
        )
    };
    let of_census = env(&db, &urls);
    let (_, file) = of_census
        .iter()
        .find(|(name, _)| *name == "BIGBROTR_CONFIG")
        .unwrap();
    let text = fs::read_to_string(file).unwrap();
    let canary = format!("[census]\ncanary = [{:?}]\n", urls[1]);
    fs::write(file, text + &canary + &publishes(&format!("{:?}", urls[0]))).unwrap();
    let census = Role::role("census", &of_census, &[], Stdio::null());
    wait_until("the census pushes every event", &census, || async {
        net.counters(0).events.len() == events.len()
    })
    .await;
    assert_eq!(census.term().await.0.code(), Some(0));
    let text = |event: &Event| String::from_utf8(event.to_json()).unwrap();
    let mut pushed: Vec<String> = net.counters(0).events.iter().map(text).collect();
    pushed.sort_unstable();

    let (folder, env) = installed(&db, "access = \"public\"").await;
    let toml = fs::read_to_string(folder.0.join("bigbrotr.toml")).unwrap();
    folder.write("bigbrotr.toml", &(toml + &publishes("")));
    let (serve, addr, _) = serving(&env).await;
    let mut client = Ws::open(addr).await;
    let subjects: Vec<String> = (1..=31).map(subject).collect();
    let by_subject = json!({ "kinds": [30382], "authors": [key], "#d": subjects });
    let by_author = json!({ "authors": [key] });
    for _ in 0..2 {
        for (filter, n) in [(&by_subject, 20), (&by_author, 22)] {
            let (mut got, end) = client.req(filter).await;
            got.sort_unstable();
            let is_asked = |event: &&String| {
                let event: Value = serde_json::from_str(event).unwrap();
                n == 22 || event["kind"] == 30382
            };
            let want: Vec<&String> = pushed.iter().filter(is_asked).collect();
            assert_eq!((want.len(), &end[0]), (n, &json!("EOSE")), "{end}");
            assert_eq!(got.iter().collect::<Vec<_>>(), want, "{filter}");
        }
    }
    let (status, log) = serve.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
}
