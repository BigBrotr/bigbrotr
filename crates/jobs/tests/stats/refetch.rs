//! What the statistics do beside a refetch (docs/spec/statistics.md#level-raise).

use std::time::{Duration, SystemTime};

use bigbrotr_core::{Kind, KindPolicy, Level};
use bigbrotr_jobs::io::refetch::{self, RefetchCmd, Step};
use bigbrotr_store::ops::prune::KindList;

use crate::rebuild::{rig, trigger};
use crate::rig::{D, DAY, Ev, Rig, T, after, hex32};

async fn command(rig: &Rig, cancel: bool) {
    let cmd = RefetchCmd {
        kinds: Some(KindList::parse("5").unwrap()),
        since: None,
        dry_run: false,
        cancel,
    };
    let run = refetch::Run {
        job: rig.job(),
        policy: &KindPolicy::all(Level::Full),
        now: after(D),
    };
    assert_eq!(cmd.run(run).await.unwrap().kinds.len(), 1);
}

async fn step(rig: &Rig) -> Step {
    refetch::step(rig.job(), after(D)).await.unwrap()
}

/// The mark of kind 5 at a raise `ago` before the clock of the test, waiting.
async fn mark(rig: &Rig, ago: Duration) {
    let raised = (after(D) - ago)
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap();
    rig.pg(&format!(
        "DELETE FROM level_raise; INSERT INTO level_raise (tbl, kind, raised, state) \
         VALUES ('deletion', 5, to_timestamp({}), 'waiting')",
        raised.as_secs()
    ))
    .await;
}

async fn state(rig: &Rig) -> String {
    let sql = "SELECT concat_ws(' ', state, late) FROM level_raise";
    rig.db.postgres().query_one(sql, &[]).await.unwrap().get(0)
}

// Property: the mark of a kind raised from `meta` stays `waiting` while a refetch of the kind waits or runs, also past
// the day that a mark waits with none, and richer rows that came late wait too; the rebuild runs as soon as the refetch
// has ended, with the targets that it brought, and at once after a cancel. A refetch that started before the raise read
// the old levels and ends no wait, also when it ended after it. Source of truth: docs/spec/statistics.md#level-raise, with the times and the rows of this test.
#[tokio::test]
async fn level_raise_waits() {
    let rig = rig().await;
    rig.pg(
        "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
         VALUES ('wss://r1', 1, 'clearnet', 'active', now(), now(), 'operator')",
    )
    .await;
    rig.ch("INSERT INTO config_log (at, provenance, levels, since) VALUES (now64(3), 'all', '{\"default\":\"full\"}', 0)")
        .await;
    let request = Ev::new(5, &hex32(1, 1), T, &hex32(2, 2), D);
    rig.write(&[request.clone().level("meta")]).await;
    rig.run(D).await;
    let targets = "SELECT lower(hex(target)) FROM deletion";
    let (day, hour) = (Duration::from_secs(DAY), Duration::from_secs(3_600));

    mark(&rig, 2 * day).await;
    command(&rig, false).await;
    assert!(trigger(&rig, D).await.is_none(), "it waits");
    assert_eq!(step(&rig).await, Step::Runs(Kind(5)));
    assert!(trigger(&rig, D).await.is_none(), "it runs");
    assert_eq!(state(&rig).await, "waiting 0");
    rig.write(&[request.tag(&["e", &hex32(3, 3)])]).await;
    rig.pg("DELETE FROM refetch").await;
    let Step::Ended { end, .. } = step(&rig).await else {
        panic!("the refetch goes on");
    };
    assert_eq!((end.raised, end.left.len()), (1, 0));
    assert_eq!(rig.read(targets).await, Vec::<String>::new());
    assert!(trigger(&rig, D).await.unwrap().failed.is_empty());
    assert_eq!(rig.read(targets).await, [hex32(3, 3)]);
    assert_eq!(state(&rig).await, "done 0");

    rig.pg("UPDATE job SET started = started - interval '2 hours' WHERE name = 'refetch:5'")
        .await;
    mark(&rig, hour).await;
    assert!(
        trigger(&rig, D).await.is_none(),
        "the refetch started before the raise"
    );
    command(&rig, false).await;
    command(&rig, true).await;
    assert!(trigger(&rig, D).await.is_some(), "cancelled");
    assert_eq!(state(&rig).await, "done 0");

    rig.pg("UPDATE level_raise SET late = 3, rebuilt_at = rebuilt_at - interval '7 days'")
        .await;
    command(&rig, false).await;
    assert!(
        trigger(&rig, D).await.is_none(),
        "late rows beside a refetch"
    );
    command(&rig, true).await;
    assert!(trigger(&rig, D).await.is_some());
    assert_eq!(state(&rig).await, "done 0");
}
