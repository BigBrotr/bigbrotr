//! What the statistics do beside a refetch (docs/spec/statistics.md#richer-rows).

use bigbrotr_core::{Kind, KindPolicy, Level};
use bigbrotr_jobs::io::refetch::{self, RefetchCmd, Step};
use bigbrotr_store::ops::prune::KindList;

use crate::rebuild::{rig, trigger};
use crate::rig::{D, Ev, Rig, T, after, hex32};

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

// Property: a table waits for the richer rows of a refetch while it is queued and while it runs, and has the targets that
// it brought once it has ended, by its end or by a cancel. Source of truth: the command and the steps of a real refetch, and
// the request written here.
#[tokio::test]
async fn a_table_waits_for_the_end_of_a_refetch() {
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

    command(&rig, false).await;
    rig.pg("INSERT INTO richer_rows VALUES (5, 1)").await;
    assert!(trigger(&rig, D).await.is_none(), "it waits");
    assert_eq!(step(&rig).await, Step::Runs(Kind(5)));
    rig.write(&[request.tag(&["e", &hex32(3, 3)])]).await;
    assert!(trigger(&rig, D).await.is_none(), "it runs");
    rig.pg("DELETE FROM refetch").await;
    let Step::Ended { end, .. } = step(&rig).await else {
        panic!("the refetch goes on");
    };
    assert_eq!((end.raised, end.left.len()), (1, 0));
    assert!(trigger(&rig, D).await.unwrap().failed.is_empty());
    let targets = "SELECT lower(hex(target)) FROM deletion";
    assert_eq!(rig.read(targets).await, [hex32(3, 3)]);

    rig.pg("UPDATE richer_rows SET rows = 2").await;
    command(&rig, false).await;
    assert!(trigger(&rig, D).await.is_none(), "it waits");
    command(&rig, true).await;
    assert!(trigger(&rig, D).await.is_some(), "cancelled");
    assert!(trigger(&rig, D).await.is_none());
}
