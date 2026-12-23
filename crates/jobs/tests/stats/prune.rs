//! `prune --import` and the statistics (docs/spec/statistics.md#rebuild, "When a table is rebuilt").

use std::num::NonZeroU16;

use bigbrotr_store::ops::prune::{self, Action};

use crate::rebuild::{every_row, every_table, months, rig, trigger};
use crate::rig::{A, D, DAY, Ev, Rig, Seen, T, hex32};

/// What import 2 brings on the insert day `D + 1`: events of its own, of the kinds that the tables read, in a month of the
/// others and in one that no other source has, and a sighting of an event of October that collect has.
async fn import_two(rig: &Rig) {
    let [author, other] = [hex32(0xa1, 1), hex32(0xc1, 1)];
    let (october, may) = (T - 60 * DAY, T - 200 * DAY);
    let two = |relay: u32| Seen {
        relay,
        method: "req",
        src: 2,
        at: october,
        ins: D + 1,
    };
    let own = |kind: u16, author: &str, at: u64, n: u64, relays: &[u32]| {
        let mut event = Ev::new(kind, author, at, &hex32(0xc0, n), D + 1);
        event.seen = relays.iter().map(|relay| two(*relay)).collect();
        event
    };
    rig.write(&[
        own(1, &author, october, 1, &[1, 2]),
        own(1, &other, may, 2, &[2]),
        own(0, &other, may, 3, &[4]),
        own(3, &author, october + 9, 4, &[1]).tag(&["p", &other]),
        own(10_002, &other, october, 5, &[2]).tag(&["r", A]),
        own(5, &author, october + 9, 6, &[1]).tag(&["e", &hex32(0xb0, 7)]),
        own(7, &other, T, 7, &[1, 3]).tag(&["e", &hex32(0xb0, 7)]),
    ])
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
         ({}, unhex('{}'), 2, 'req', 2, toDateTime64({october}, 3, 'UTC'), {}, 1)",
        october + 1,
        hex32(0xb0, 7),
        D + 1
    ))
    .await;
    rig.ch("INSERT INTO imports (id, source) VALUES (1, 'jsonl:corpus'), (2, 'export:unnamed')")
        .await;
}

// Property: after `prune --import 2` and the rebuild that it queued, each statistics table equals the one of an
// installation that never ran import 2, though its rows were counted before: events of its own on relays and authors that
// others have and on some that only it has, and one more relay of an event of collect. No job is left, and import 1 is the
// one run that a cut names (`imports`). Source of truth: a twin record written with no import 2 and the rows that its
// jobs count, docs/spec/data.md#prune ("What a prune does not remove"), docs/spec/api.md#cut (`imports`).
#[tokio::test]
async fn import_rebuilds_statistics() {
    let counted_with = async |two: bool| {
        let rig = rig().await;
        every_table(&rig).await;
        if two {
            import_two(&rig).await;
        }
        rig.run(D + 2).await;
        months(&rig).await;
        let rows = every_row(&rig).await;
        (rig, rows)
    };
    let ((_, want), (rig, counted)) = tokio::join!(counted_with(false), counted_with(true));
    for table in [
        "kind_day",
        "relay_day",
        "author_kind",
        "replication",
        "deletion",
        "seen_only_here",
    ] {
        assert_ne!(counted[table], want[table], "{table}");
    }

    let run = Action::Import(NonZeroU16::new(2).unwrap());
    let doc = prune::apply(rig.db.store(), run, Some("2"), false)
        .await
        .unwrap();
    assert_eq!(doc.events, Some(7));
    for table in want.keys() {
        let job = format!("rebuild:{table}");
        assert!(doc.rebuilds.contains(&job), "{job}");
    }
    let report = trigger(&rig, D + 2).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let after = every_row(&rig).await;
    for (table, rows) in &want {
        assert_eq!(&after[table], rows, "{table}");
    }
    assert!(trigger(&rig, D + 2).await.is_none());
    let imports = "SELECT toString(id) FROM imports FINAL ORDER BY id";
    assert_eq!(rig.read(imports).await, ["1"]);
}
