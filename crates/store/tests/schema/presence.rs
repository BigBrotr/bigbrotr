//! The presence rule of v0.3 as the views `bb.presence` and `bb.presence_of` give it (docs/spec/data.md#presence).

use bigbrotr_store::testkit::TempDb;

use crate::fixture::{self, AT, C1, E1, E2, E4, E5, E7, E8, F1, HOUR, S0};

/// One answer: relay, presence, reason, absent_as_of in ms, proof.
type Answer = (String, String, String, Option<i64>, String);

async fn presence_of(db: &TempDb, id: &str, at: i64) -> Vec<Answer> {
    db.clickhouse_as("reader")
        .query(&fixture::views(
            db,
            &format!(
                "SELECT relay_url, presence, reason, toUnixTimestamp64Milli(absent_as_of), proof \
                 FROM bb.presence_of(id = '{id}', at = {at}) ORDER BY relay_url"
            ),
        ))
        .fetch_all()
        .await
        .unwrap()
}

async fn presence(db: &TempDb, relay: &str, id: &str, at: i64) -> Vec<Answer> {
    db.clickhouse_as("reader")
        .query(&fixture::views(
            db,
            &format!(
                "SELECT relay_url, presence, reason, toUnixTimestamp64Milli(absent_as_of), proof \
                 FROM bb.presence(relay_url = '{relay}', id = '{id}', at = {at})"
            ),
        ))
        .fetch_all()
        .await
        .unwrap()
}

fn answer(
    relay: &str,
    presence: &str,
    reason: &str,
    absent_as_of: Option<i64>,
    proof: &str,
) -> Answer {
    (
        relay.to_owned(),
        presence.to_owned(),
        reason.to_owned(),
        absent_as_of,
        proof.to_owned(),
    )
}

/// The proof of a session, as the views write it.
fn session(id: u64, method: &str, t_from: u64, t_to: u64, status: &str, ended_h: i64) -> String {
    format!(
        r#"{{"session":{{"id":{id},"method":"{method}","access":"anon","t_from":{t_from},"t_to":{t_to},"status":"{status}","ended_ms":{}}}}}"#,
        S0 + ended_h * HOUR
    )
}

fn sighting(method: &str, src: u16, first_seen: i64) -> String {
    format!(
        r#"{{"sighting":{{"method":"{method}","access":"anon","src":{src},"first_seen_ms":{first_seen}}}}}"#
    )
}

// Property: bb.presence gives each of the four words and each of the five reasons of unknown by the rule of
// docs/spec/data.md#presence: served from a live, req or import sighting, announced from neg sightings only, absent
// from a closed walk over created_at with absent_as_of the end of the latest such session, and unknown with
// not_asked, refused, not_provable (a skipped kind, by skipped or kept; a saturated second; an inconsistent session),
// restricted_kind (kind 4 under an ok session) and removed (a month of a running prune_log row), while a sighting
// written after the prune day is served. Each answer holds at its instant: earlier, the sessions had not ended and
// the sightings had not arrived. Source of truth: the case table below, written from that section and the fixture.
#[tokio::test]
async fn presence_view_cases() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    fixture::again(&db).await;
    let none = "{}";

    assert_eq!(
        presence_of(&db, E1, AT).await,
        [
            answer(
                "wss://a.example",
                "served",
                "",
                None,
                &sighting("live", 0, F1)
            ),
            answer(
                "wss://b.example",
                "served",
                "",
                None,
                &sighting("req", 0, F1 + 2_000)
            ),
            answer(
                "wss://c.example",
                "absent",
                "",
                Some(S0 + 4 * HOUR),
                &session(21, "req", C1 - 1_000, C1 + 1_000, "ok", 4)
            ),
            answer(
                "wss://d.example",
                "unknown",
                "refused",
                None,
                &session(30, "req", C1 + 100, C1 + 100, "refused_auth", 3)
            ),
            answer(
                "wss://e.example",
                "unknown",
                "not_provable",
                None,
                &session(40, "req", C1 - 100, C1 + 100, "ok", 3)
            ),
            answer(
                "wss://f.example",
                "unknown",
                "not_provable",
                None,
                &session(50, "req", C1 - 100, C1 + 100, "saturated", 3)
            ),
            answer(
                "wss://g.example",
                "unknown",
                "not_provable",
                None,
                &session(60, "neg", C1 + 100, C1 + 100, "inconsistent", 3)
            ),
            answer("wss://h.example", "unknown", "not_asked", None, none),
            answer(
                "wss://i.example",
                "unknown",
                "not_provable",
                None,
                &session(80, "req", C1 - 100, C1 + 100, "ok", 3)
            ),
            answer("wss://k.example", "unknown", "not_asked", None, none),
        ]
    );

    // half an hour after the sessions started: every relay is collected, none of their sessions has ended
    let early = S0 + HOUR / 2;
    let words: Vec<(String, String, String)> = presence_of(&db, E1, early)
        .await
        .into_iter()
        .map(|(r, p, x, _, _)| (r, p, x))
        .collect();
    let mut want: Vec<(String, String, String)> = ["c", "d", "e", "f", "g", "h", "i", "k"]
        .iter()
        .map(|r| {
            (
                format!("wss://{r}.example"),
                "unknown".to_owned(),
                "not_asked".to_owned(),
            )
        })
        .collect();
    want.insert(
        0,
        (
            "wss://b.example".to_owned(),
            "served".to_owned(),
            String::new(),
        ),
    );
    want.insert(
        0,
        (
            "wss://a.example".to_owned(),
            "served".to_owned(),
            String::new(),
        ),
    );
    assert_eq!(words, want);
    // before any session started and before the first sighting: no relay is collected yet
    assert_eq!(presence_of(&db, E1, F1 - 1).await, Vec::<Answer>::new());
    assert_eq!(
        presence(&db, "wss://a.example", E1, F1 - 1).await,
        [answer(
            "wss://a.example",
            "unknown",
            "not_asked",
            None,
            none
        )]
    );

    // the other words and reasons; an alias address answers as its canonical relay
    assert_eq!(
        presence(&db, "ws://b.example", E2, AT).await,
        [answer(
            "wss://b.example",
            "announced",
            "",
            None,
            &sighting("neg", 0, F1 + 20_000)
        )]
    );
    assert_eq!(
        presence(&db, "wss://b.example", E7, AT).await,
        [answer(
            "wss://b.example",
            "served",
            "",
            None,
            &sighting("req", 0, F1 + 7_000)
        )],
        "a sighting on the alias address 3 only"
    );
    assert_eq!(
        presence(&db, "wss://c.example", E4, AT).await,
        [answer(
            "wss://c.example",
            "unknown",
            "restricted_kind",
            None,
            none
        )]
    );
    // E8 shares the first 8 bytes of E1: its own created_at decides, C1 + 1, which sessions 20 and 21 cover
    assert_eq!(
        presence(&db, "wss://c.example", E8, AT).await,
        [answer(
            "wss://c.example",
            "absent",
            "",
            Some(S0 + 4 * HOUR),
            &session(21, "req", C1 - 1_000, C1 + 1_000, "ok", 4)
        )]
    );
    let removed = format!(
        r#"{{"prune":{{"id":1,"what":"months","at_ms":{}}}}}"#,
        i64::from(fixture::PRUNE_DAY) * 86_400_000 + HOUR
    );
    assert_eq!(
        presence(&db, "wss://a.example", E5, AT).await,
        [answer(
            "wss://a.example",
            "unknown",
            "removed",
            None,
            &removed
        )]
    );
    assert_eq!(
        presence(&db, "wss://b.example", E5, AT).await,
        [answer(
            "wss://b.example",
            "served",
            "",
            None,
            &sighting("live", 0, S0 + 10 * HOUR)
        )]
    );
    // before the sighting written after the prune arrived, the marker holds
    assert_eq!(
        presence(&db, "wss://b.example", E5, S0).await,
        [answer(
            "wss://b.example",
            "unknown",
            "removed",
            None,
            &removed
        )]
    );
    // an id the record does not hold, and a relay the registry does not hold: no row
    assert_eq!(
        presence_of(&db, &"0".repeat(64), AT).await,
        Vec::<Answer>::new()
    );
    assert_eq!(
        presence(&db, "wss://nowhere.example", E1, AT).await,
        Vec::<Answer>::new()
    );
}
