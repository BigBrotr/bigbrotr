//! What an action leaves in `lists` and `ids`: the rows that the stored events give, and no other.

use bigbrotr_core::{Event, Kind, Level};
use bigbrotr_replay::fixtures::{keys, signed, synthetic_at};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::ops::Hooks;
use bigbrotr_store::ops::prune::{self, Action, Poorer};
use bigbrotr_store::ops::rebuild::{self, Step};
use bigbrotr_store::pg::rows::derived::{self, State};
use bigbrotr_store::testkit::TempDb;

use super::{ONE, end_session, form_events, import_block, imported, kinds, month, record};

/// An event of the `n`th test key with the tag `topic`.
fn tagged(n: usize, kind: u16, at: u64, topic: &str) -> Event {
    let tags = [["d", topic], ["t", topic]].map(|tag| tag.map(str::to_owned).to_vec());
    signed(&keys()[n], at, Kind(kind), tags.to_vec(), topic.to_owned())
}

/// Stores `like` once more with another tag, under `id` and `pubkey`. The bytes that the tables hold are the first ones,
/// and no two signed events share them, so this one is written by SQL.
async fn store_like(db: &TempDb, like: &Event, id: [u8; 32], pubkey: [u8; 32]) {
    let [of, id, pubkey] = [like.id.0, id, pubkey].map(hex::encode);
    let event = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, level, insert_day) \
         SELECT kind, unhex('{pubkey}'), created_at, unhex('{id}'), [['d', 'like'], ['t', 'like']], level, insert_day \
         FROM events WHERE id = unhex('{of}')"
    );
    let ids = format!(
        "INSERT INTO ids SELECT toFixedString(substring(id, 1, 8), 8), created_at, kind, pk4 \
         FROM events WHERE id = unhex('{id}')"
    );
    for sql in [event, ids] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
}

/// `to` with the first `n` bytes of `of`.
fn begins(n: usize, of: [u8; 32], mut to: [u8; 32]) -> [u8; 32] {
    to[..n].copy_from_slice(&of[..n]);
    to
}

// Property: after each action that takes events or their tags, `lists` and `ids` have the rows of the events that are
// stored now and no other, also where one that went and one that stays share the first bytes of their id or of their
// pubkey. A stop before the end leaves rows too many and never one too few, and no action queues a rebuild of the two.
// Source of truth: the events that are stored, read back by SQL.
#[tokio::test]
async fn an_action_takes_its_rows_out_of_the_lists() {
    let db = TempDb::new().await;
    let [november, december] = ["2024-11", "2024-12"].map(|m| month(m).start_s());
    let mut events = form_events(&[1, 4, 30_023]);
    let goes = tagged(3, 1, december, "goes");
    events.push(goes.clone());
    let relay = record(&db, &events).await[0];
    // One that shares its row of `ids` and those of its pubkey and its kind with the one that goes by its id, and one that
    // shares the first bytes of its pubkey with the one that goes by its author.
    store_like(&db, &goes, begins(8, goes.id.0, [9; 32]), goes.pubkey.0).await;
    let author = events[1].pubkey;
    store_like(&db, &events[1], [8; 32], begins(4, author.0, [7; 32])).await;
    let of_one = synthetic_at(4, november + 50_000);
    imported(
        &db,
        ONE,
        import_block(&[&of_one[..], &events[..3]].concat(), relay),
    )
    .await;
    let actions = [
        (Action::Id(goes.id), [true, false]),
        (Action::Import(ONE), [true, true]),
        (
            kinds("30023", Some(Poorer::Meta), None, Level::Meta),
            [true, false],
        ),
        (
            kinds("4", None, Some(month("2025-01")), Level::Skip),
            [true, true],
        ),
        (Action::Author(author), [true, true]),
        (
            Action::Before {
                month: month("2024-12"),
                since: prune::History::LiveOnly,
            },
            [true, true],
        ),
    ];
    assert_eq!(db.lists_differ().await, [(0, 0); 2]);
    for (id, (action, takes)) in (1u64..).zip(actions) {
        let name = action.name();
        prune::apply_with(db.store(), action, Hooks::killed(3))
            .await
            .unwrap();
        end_session(&db).await;
        let stopped = db.lists_differ().await;
        assert_eq!(
            stopped.map(|(more, _)| more > 0),
            takes,
            "{name}: {stopped:?}"
        );
        assert_eq!(stopped.map(|(_, lacks)| lacks), [0; 2], "{name}");
        assert_eq!(prune::finish_running(db.store()).await.unwrap(), [id]);
        assert_eq!(db.lists_differ().await, [(0, 0); 2], "{name}");
    }
    let asked = "SELECT count(*) FROM job WHERE name IN ('rebuild:lists', 'rebuild:ids')";
    let asked: i64 = db.postgres().query_one(asked, &[]).await.unwrap().get(0);
    assert_eq!(asked, 0);
}

// Property: an action beside a rebuild of `lists`, which has read events that go, leaves the table `rebuilding` until a
// rebuild has read the events of after it. Source of truth: the events that are stored, read back by SQL.
#[tokio::test]
async fn an_action_beside_a_rebuild_has_the_lists_built_again() {
    let db = TempDb::new().await;
    let events = form_events(&[1, 4]);
    record(&db, &events).await;
    let removed = async {
        let name = Action::Author(events[0].pubkey);
        let doc = super::confirmed(db.store(), name).await;
        assert!(
            doc.rebuilds.contains(&"rebuild:lists".to_owned()),
            "{doc:?}"
        );
        assert!(!doc.rebuilds.contains(&"rebuild:ids".to_owned()), "{doc:?}");
    };
    let state = async || {
        let row = derived::get(db.postgres(), "lists").await.unwrap();
        row.unwrap().state
    };
    let build = async |hooks| {
        let room = bigbrotr_store::disk::DiskFreeMin::Bytes(1);
        rebuild::run_with(db.store(), Locator::Lists, room, &mut |_| {}, hooks)
            .await
            .unwrap()
    };
    build(Hooks::awaiting(Step::Month(2), removed)).await;
    assert_eq!(state().await, State::Rebuilding);
    assert!(db.lists_differ().await[0].0 > 0);
    build(Hooks::default()).await;
    assert_eq!(state().await, State::Ok);
    assert_eq!(db.lists_differ().await, [(0, 0); 2]);
}
