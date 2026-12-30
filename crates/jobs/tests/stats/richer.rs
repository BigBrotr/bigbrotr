//! What follows a richer row of a stored event (docs/spec/statistics.md#richer-rows).

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::{Admitted, admit};
use bigbrotr_core::{Event, KindPolicy, Level, Method, Received, RelayId, SessionId};
use bigbrotr_jobs::stats::richer::counted_again;
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit;

use crate::rebuild::{self, rows, trigger};
use crate::rig::{A, D, DAY, Ev, Rig, T, hex32};

/// The tables that `trigger` made at the day `D`.
async fn made(rig: &Rig) -> Vec<&'static str> {
    let report = trigger(rig, D).await;
    let ended = report.into_iter().flat_map(|report| {
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        report.ended
    });
    let mut tables: Vec<_> = ended.map(|ended| ended.table).collect();
    tables.sort_unstable();
    tables
}

/// Adds one richer row of each of `kinds`, as a writer of bodies does.
async fn richer(rig: &Rig, kinds: &[u16]) {
    rig.pg(&format!(
        "INSERT INTO richer_rows AS r SELECT unnest(ARRAY{kinds:?}), 1 \
         ON CONFLICT (kind) DO UPDATE SET rows = r.rows + 1"
    ))
    .await;
}

// Property: the tables that read tags have, once a refetch gave the stored events those that `meta` left out, the rows of a
// record that had them from the start, and each was made once. Source of truth: that second record, with the same events.
#[tokio::test]
async fn tables_follow_the_tags_of_a_refetch() {
    const TABLES: [&str; 10] = [
        "author_counts",
        "cited_day",
        "deletion",
        "facet_day",
        "facet_month",
        "list_span",
        "write_relay_span",
        "zap_invoice",
        "zap_month",
        "zap_signer_month",
    ];
    const KINDS: [u16; 7] = [1, 3, 5, 7, 62, 9735, 10_002];
    let (event, author) = (hex32(8, 1), hex32(9, 1));
    let request = format!(r#"{{"kind":9734,"pubkey":"","tags":[["p","{author}"]]}}"#);
    let tags = |kind: u16| -> Vec<Vec<&str>> {
        match kind {
            1 => vec![vec!["t", "bitcoin"]],
            3 => vec![vec!["p", &author]],
            5 => vec![vec!["e", &event]],
            7 => vec![vec!["e", &event], vec!["p", &author]],
            62 => vec![vec!["relay", "ALL_RELAYS"]],
            9735 => vec![
                vec!["p", &author],
                vec!["bolt11", "lnbc10n1pvjluez"],
                vec!["description", &request],
            ],
            _ => vec![vec!["r", A]],
        }
    };
    let full: Vec<Ev> = (KINDS.into_iter().zip(1..))
        .map(|(kind, n)| {
            let e = Ev::new(kind, &hex32(1, n), T, &hex32(2, n), D);
            tags(kind).iter().fold(e, |e, tag| e.tag(tag))
        })
        .collect();
    let direct = Rig::new().await;
    direct.write(&full).await;
    direct.run(D).await;

    let rig = rebuild::rig().await;
    let poor = full.iter().cloned().map(|e| Ev {
        tags: Vec::new(),
        ..e.level("meta")
    });
    rig.write(&poor.collect::<Vec<_>>()).await;
    rig.run(D).await;
    for table in TABLES {
        assert_ne!(
            rows(&rig, table).await,
            rows(&direct, table).await,
            "{table}"
        );
    }
    rig.write(&full).await;
    richer(&rig, &KINDS).await;
    rig.pg(&format!(
        "INSERT INTO job (name, state, started, ended) \
         SELECT 'refetch:' || unnest(ARRAY{KINDS:?}), 'done', now(), now()"
    ))
    .await;
    assert_eq!(counted_again(&KINDS), TABLES);
    assert_eq!(made(&rig).await, TABLES);
    for table in TABLES {
        assert_eq!(
            rows(&rig, table).await,
            rows(&direct, table).await,
            "{table}"
        );
    }
    assert_eq!(made(&rig).await, [""; 0]);
}

// Property: a richer row that no job brought waits until the last count of the table is seven days old, to the
// millisecond, and longer while an import runs, which can bring more; one that a job brought waits for its end alone, also
// where the job failed; a refetch has the table counted once also when it brought nothing, and one of a kind that the
// table does not read changes nothing. Source of truth: docs/spec/statistics.md#richer-rows, and the times written here.
#[tokio::test]
async fn a_richer_row_waits_for_more() {
    let rig = rebuild::rig().await;
    let request = Ev::new(5, &hex32(1, 1), T, &hex32(2, 2), D);
    rig.write(&[request.clone().level("meta")]).await;
    rig.run(D).await;
    rig.write(&[request.tag(&["e", &hex32(3, 3)])]).await;
    let is_made = async || made(&rig).await.contains(&"deletion");
    let older = async |ms: u64| {
        rig.pg(&format!(
            "UPDATE job SET checkpoint = jsonb_set(checkpoint, '{{at}}', to_jsonb((checkpoint ->> 'at')::bigint - {ms})) \
             WHERE name = 'richer:deletion'"
        ))
        .await;
    };
    let job = async |name: &str, state: &str| {
        rig.pg(&format!(
            "INSERT INTO job (name, state, started, ended) VALUES ('{name}', '{state}', now(), \
             CASE '{state}' WHEN 'running' THEN NULL ELSE now() END)"
        ))
        .await;
    };
    richer(&rig, &[5]).await;
    assert!(is_made().await, "no count of it is known");
    let targets = "SELECT lower(hex(target)) FROM deletion";
    assert_eq!(rig.read(targets).await, [hex32(3, 3)]);

    richer(&rig, &[5]).await;
    older(7 * DAY * 1_000 - 1).await;
    assert!(!is_made().await);
    older(1).await;
    job("import:1", "running").await;
    rig.pg("SELECT pg_advisory_lock(hashtext('import:1')::bigint)")
        .await;
    assert!(!is_made().await, "an import runs");
    // Its process is gone: it goes on only when a person asks for it.
    rig.pg("SELECT pg_advisory_unlock(hashtext('import:1')::bigint)")
        .await;
    assert!(is_made().await);
    assert!(!is_made().await);

    richer(&rig, &[5]).await;
    job("refetch:9", "done").await;
    assert!(!is_made().await, "another kind");
    job("refetch:5", "failed").await;
    assert!(is_made().await);

    // It found nothing, and only a count after it says that no tag is missing.
    job("refetch:5", "done").await;
    assert!(is_made().await);
    assert!(!is_made().await);
}

/// The live copy of `e` that relay 1 served at `recv_ms`, kept at `level`.
fn live(e: &Event, recv_ms: i64, level: Level) -> Admitted {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let received = Received {
        relay: RelayId(1),
        session: SessionId(1),
        method: Method::Live,
        access: bigbrotr_core::Access::Anon,
        raw: raw.into(),
        recv_ms,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    admit(&received, &KindPolicy::all(level), 1 << 20, |_| None).unwrap()
}

// Property: an event stored at `lean` whose `Unsure` copy at `full` comes on the next insert day is new on its first day
// only: after the merge that keeps the richer row, each counting table of the day job has on the second day the one
// event that is new.
// Source of truth: docs/spec/statistics.md#new, and the two epochs that the test commits with the writer of collect.
#[tokio::test]
async fn richer_unsure_copy_is_not_new() {
    let rig = Rig::new().await;
    let mut ev = synthetic(20);
    ev.retain(|e| e.kind.0 == 1);
    // The writer copies the relay of an epoch from the registry.
    let relay = canonical(A).unwrap();
    let relay = rig.db.store().relay_id(&relay, "operator").await.unwrap();
    assert_eq!(relay, RelayId(1));
    let mut writer = rig.db.writer().await;
    let days = [
        (D, vec![(&ev[0], Level::Lean, Seen::New)]),
        (
            D + 1,
            vec![
                (&ev[0], Level::Full, Seen::Unsure),
                (&ev[1], Level::Full, Seen::New),
            ],
        ),
    ];
    for (number, (day, copies)) in (1..).zip(days) {
        let noon = i64::from(day) * 86_400_000 + 43_200_000;
        let mut epoch = testkit::epoch(number);
        for (e, level, seen) in copies {
            epoch.push(live(e, noon - 1_000, level), seen);
        }
        testkit::seal(&mut epoch, noon, noon);
        writer.commit(&epoch).await.unwrap();
        rig.ch("OPTIMIZE TABLE events FINAL").await;
        rig.pg("UPDATE collect_stop SET clean = true").await;
        rig.run(day).await;
    }
    let stored = "SELECT level, ins FROM events FINAL ORDER BY ins";
    assert_eq!(
        rig.read(stored).await,
        [format!("full {D}"), format!("full {}", D + 1)]
    );
    for counts in [
        "sum(n) FROM kind_day FINAL",
        "sum(events) FROM facet_month FINAL WHERE facet = 'level'",
        "sum(posts + replies) FROM author_counts FINAL",
    ] {
        let counts = format!("SELECT ins, {counts} GROUP BY ins ORDER BY ins");
        assert_eq!(
            rig.read(&counts).await,
            [format!("{D} 1"), format!("{} 1", D + 1)],
            "{counts}"
        );
    }
    assert_eq!(rig.read("SELECT sum(n) FROM author_kind").await, ["2"]);
}
