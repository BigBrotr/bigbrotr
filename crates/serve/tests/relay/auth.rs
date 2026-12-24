//! Who reads the relay of a `private` installation: a token at the upgrade, or a key proven by NIP-42.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::sign::{Signer, Template};
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Event, Kind};
use bigbrotr_net::auth;
use bigbrotr_serve::access::Access;
use bigbrotr_serve::http::App;
use bigbrotr_serve::relay::{Limits, Settings};
use bigbrotr_serve::tokens;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::{Client, common, start};

pub(crate) const URL: &str = "wss://observatory.example.org/relay";

pub(crate) fn signer(secret: u8) -> Signer {
    Signer::from_secret([secret; 32]).unwrap()
}

/// The file of a token `alice` with the key of `signer(1)`, and of `bob` with none.
fn file() -> String {
    let npub = nip19::encode(&Input::Author(signer(1).public_key()));
    format!("alice bbt_a11ce unlimited read {npub}\nbob bbt_b0b 5M read\n")
}

pub(crate) async fn private(db: &TempDb, url: Option<&str>) -> Arc<App> {
    let operator = common::query(db, &db.reader().await).await;
    let installation = Box::pin(common::installation(&db.postgres_url())).await;
    let access = Access::new(tokens::parse(&file()).unwrap(), common::COOKIE_KEY);
    let app = App::private(access, operator, installation).limited(common::HOUR);
    let url = url.map(|url| canonical(url).unwrap());
    Arc::new(app.relaying(Settings { url }, Limits::START))
}

pub(crate) fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap().as_secs()
}

pub(crate) fn answer(challenge: &str, url: &str, signer: &Signer, at: u64) -> Event {
    auth::event(challenge, &canonical(url).unwrap(), signer, at, [0; 32])
}

pub(crate) async fn prove(client: &mut Client, event: &Event) -> (bool, String) {
    let event: Value = serde_json::from_slice(&event.to_json()).unwrap();
    client.send(&json!(["AUTH", event])).await;
    let ok = client.next().await;
    assert_eq!((&ok[0], &ok[1]), (&json!("OK"), &event["id"]));
    (ok[2].as_bool().unwrap(), ok[3].as_str().unwrap().to_owned())
}

// Property: a connection with no token gets a challenge and reads nothing until it has proven a key that a line of the
// tokens file names; the answer is for this connection, this relay and this moment, and the signature of its key. A
// relay URL that differs in the case of its host or in a slash at its end is the same. From then on it reads, and once
// its line is gone it reads no more. Source of truth: NIP-42 and docs/spec/api.md#archive-relay ("What a wrong request
// gets").
#[tokio::test(flavor = "multi_thread")]
async fn auth_nip42() {
    let db = crate::record::fixture::fixture().await;
    let app = private(&db, Some(URL)).await;
    let addr = start(Arc::clone(&app)).await;
    let mut client = Client::open(addr).await;
    let challenge = client.challenge.clone();
    assert_eq!(challenge.len(), 32);
    let other_challenge = Client::open(addr).await.challenge;
    assert_ne!(challenge, other_challenge);

    let one = json!({ "kinds": [1], "limit": 1 });
    for verb in ["REQ", "COUNT"] {
        client.ask(verb, std::slice::from_ref(&one)).await;
        let refused = client.next().await;
        assert_eq!(refused[0], "CLOSED");
        assert!(
            refused[2].as_str().unwrap().starts_with("auth-required: "),
            "{refused}"
        );
    }
    client
        .send(&json!(["NEG-OPEN", "n", {}, "6100000200"]))
        .await;
    let refused = client.next().await;
    assert_eq!(refused[0], "NEG-ERR");
    assert!(
        refused[2].as_str().unwrap().starts_with("auth-required: "),
        "{refused}"
    );

    let alice = signer(1);
    let right = answer(&challenge, URL, &alice, now());
    let forged = Event {
        sig: answer(&other_challenge, URL, &alice, now()).sig,
        ..right.clone()
    };
    let of_kind_1 = alice.sign(
        Template {
            created_at: now(),
            kind: Kind(1),
            tags: right.tags.clone(),
            content: String::new(),
        },
        [0; 32],
    );
    for (event, why) in [
        (answer(&other_challenge, URL, &alice, now()), "invalid: "),
        (
            answer(&challenge, "wss://other.example.org/relay", &alice, now()),
            "invalid: ",
        ),
        (answer(&challenge, URL, &alice, now() - 700), "invalid: "),
        (answer(&challenge, URL, &alice, now() + 700), "invalid: "),
        (forged, "invalid: "),
        (of_kind_1, "invalid: "),
        (answer(&challenge, URL, &signer(2), now()), "restricted: "),
    ] {
        let (is_taken, text) = prove(&mut client, &event).await;
        assert!(!is_taken && text.starts_with(why), "{text}");
    }
    assert_eq!(client.req(std::slice::from_ref(&one)).await.1[0], "CLOSED");

    let written = alice.sign(
        Template {
            created_at: now(),
            kind: auth::KIND,
            tags: vec![
                vec![
                    "relay".to_owned(),
                    "wss://Observatory.Example.org/relay/".to_owned(),
                ],
                vec!["challenge".to_owned(), challenge],
            ],
            content: String::new(),
        },
        [0; 32],
    );
    assert_eq!(prove(&mut client, &written).await, (true, String::new()));
    assert_eq!(client.req(std::slice::from_ref(&one)).await.0.len(), 1);

    app.access
        .replace(tokens::parse("alice bbt_a11ce unlimited read\n").unwrap());
    let (_, gone) = client.req(&[one]).await;
    assert!(
        gone[2].as_str().unwrap().starts_with("auth-required: "),
        "{gone}"
    );
}

// Property: a token in the header of the upgrade reads with no answer to the challenge, under its own quota; a wrong one opens no
// connection; with no `url` a proven key is refused, and a token still reads; the cookie of a browser is no token here.
// Source of truth: docs/spec/api.md#archive-relay (the row `AUTH`) and docs/spec/config.md#serve (`url`).
#[tokio::test(flavor = "multi_thread")]
async fn a_token_at_the_upgrade() {
    let db = crate::record::fixture::fixture().await;
    let addr = start(private(&db, None).await).await;
    let one = json!({ "kinds": [1], "limit": 1 });
    let bearer = |secret: &str| format!("Bearer {secret}");
    let token = bearer("bbt_b0b");
    let mut client = Client::with(addr, &[("authorization", &token)])
        .await
        .unwrap();
    assert_eq!(client.req(std::slice::from_ref(&one)).await.0.len(), 1);
    client.send(&json!(["AUTH", {}])).await;
    assert_eq!(client.next().await[0], "NOTICE");

    let wrong = bearer("bbt_wrong");
    let refused = Client::with(addr, &[("authorization", &wrong)])
        .await
        .err()
        .unwrap();
    assert_eq!(refused.status(), 401);

    let mut nobody = Client::with(addr, &[("cookie", "bigbrotr_session=x.1.0")])
        .await
        .unwrap();
    let event = answer(&nobody.challenge, URL, &signer(1), now());
    let (is_taken, text) = prove(&mut nobody, &event).await;
    assert!(!is_taken && text.starts_with("invalid: "), "{text}");
    let (_, refused) = nobody.req(&[one]).await;
    assert!(
        refused[2].as_str().unwrap().starts_with("auth-required: "),
        "{refused}"
    );
}

// Property: a connection to a private installation ends when nothing was proven in its time, and one with a token does
// not; a client of a public installation that never answers the challenge is not cut for it. Source of truth:
// docs/spec/api.md#archive-relay (the row `AUTH`): each connection that stays is older than the one that ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_challenge_without_an_answer() {
    let db = crate::record::fixture::fixture().await;
    let limits = Limits {
        auth_time: Duration::from_secs(1),
        ..Limits::START
    };
    let hurried = async |app: Arc<App>| {
        let app = Arc::into_inner(app).unwrap();
        start(Arc::new(app.relaying(Settings::default(), limits))).await
    };
    let public = hurried(common::app(&db).await).await;
    let private = hurried(private(&db, None).await).await;
    let mut anyone = Client::open(public).await;
    let bearer = [("authorization", "Bearer bbt_b0b")];
    let mut holder = Client::with(private, &bearer).await.unwrap();
    let mut nobody = Client::open(private).await;
    assert_eq!(nobody.heard().await, None);
    for client in [&mut anyone, &mut holder] {
        assert_eq!(client.req(&[json!({ "limit": 1 })]).await.1[0], "EOSE");
    }
}
