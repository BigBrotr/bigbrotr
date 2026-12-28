//! `path_pace` of `store::pg::rows` (docs/spec/data.md#postgresql, docs/spec/collect.md#learned-pace). The rows are written
//! and read with SQL here where a function is not the one under test.

use bigbrotr_core::path::{Kept, Learned, Opens, Path, Tried};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::{governor, path_pace};
use bigbrotr_store::testkit::TempDb;

use crate::pg::dump;
use crate::rows::{DAY_START, gov, t};

const DAY_MS: i64 = 86_400_000;

// Property: the row is what the last probe left: each part of it comes back as it was, a probe that finds the path as
// good as the key takes the row away, and a row that no probe renewed for 24 h says nothing; no writer can leave a pace
// with no break, or two rows. Source of truth: docs/spec/data.md#postgresql, and docs/spec/collect.md#learned-pace.
#[tokio::test]
async fn path_rows() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let at_ms = i64::try_from(DAY_START * 1_000).unwrap();
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    assert_eq!(c.path(at_ms).await.unwrap(), Kept::default());
    let learned = Some(Learned {
        pace: 1,
        broke: 20,
        broke_at_ms: at_ms - 1,
    });
    let holds = Some(320);
    for kept in [
        Kept {
            learned,
            ..Kept::default()
        },
        Kept {
            learned,
            holds,
            path: Path::Broken,
        },
        Kept {
            holds,
            ..Kept::default()
        },
        Kept {
            path: Path::BrokenV4,
            ..Kept::default()
        },
    ] {
        c.keep_path(kept, t(DAY_START)).await.unwrap();
        assert_eq!(path_pace::read(pg).await.unwrap(), Some((at_ms, kept)));
        assert_eq!(c.path(at_ms + 899_999).await.unwrap(), kept);
        // What the probe said of the path counts for three rounds, the pace for a day.
        let pace = Kept {
            learned: kept.learned,
            ..Kept::default()
        };
        assert_eq!(c.path(at_ms + 900_000).await.unwrap(), pace);
        assert_eq!(c.path(at_ms + DAY_MS - 1).await.unwrap(), pace);
        assert_eq!(c.path(at_ms + DAY_MS).await.unwrap(), Kept::default());
        assert_eq!(dump(pg, "path_pace").await.len(), 1);
    }
    for sql in [
        "INSERT INTO path_pace VALUES (2, now(), NULL, 1, 20, now(), NULL)",
        "UPDATE path_pace SET pace = 1, broke = NULL, broke_at = now()",
        "UPDATE path_pace SET broken = 'v6'",
        "UPDATE path_pace SET pace = 0, broke = 20, broke_at = now()",
    ] {
        let refused = pg.execute(sql, &[]).await.unwrap_err();
        assert_eq!(refused.code().unwrap().code(), "23514", "{sql}");
    }
    c.keep_path(Kept::default(), t(DAY_START)).await.unwrap();
    assert_eq!(path_pace::read(pg).await.unwrap(), None);
    c.keep_path(Kept::default(), t(DAY_START)).await.unwrap();
}

// Property: the counts of collect are those of its part of the governor row; a row with no such part, or with one of
// another version, gives none.
#[tokio::test]
async fn opens_of_collect() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    assert_eq!(c.collect_opens().await.unwrap(), None);
    let opens = Opens {
        turns: 7,
        v4: Tried {
            asked: 6,
            passed: 5,
        },
        live: 3,
        ..Opens::default()
    };
    for (part, want) in [
        (
            serde_json::json!({"collect": {"opens": opens}}),
            Some(opens),
        ),
        (
            serde_json::json!({"collect": {"stopped": false, "opens": opens}}),
            Some(opens),
        ),
        (
            serde_json::json!({"collect": {"stopped": true, "opens": opens}}),
            Some(Opens { live: 0, ..opens }),
        ),
        (
            serde_json::json!({"collect": {"opens": {"turns": 1}}}),
            None,
        ),
        (serde_json::json!({"collect": {}}), None),
    ] {
        let mut row = gov(DAY_START);
        row.stages = part;
        governor::upsert(pg, &row).await.unwrap();
        assert_eq!(c.collect_opens().await.unwrap(), want);
    }
}
