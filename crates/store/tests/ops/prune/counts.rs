//! What a removal leaves for the counts: `removed_copies`.

use bigbrotr_core::Level;
use bigbrotr_store::ops::Hooks;
use bigbrotr_store::ops::prune::{self, Action};
use bigbrotr_store::testkit::TempDb;

use super::{TWO, end_session, form_setup, kinds, two_imports};

/// The copies of `rows`, each with what the counts need of it, in order.
async fn copies(db: &TempDb, rows: &str) -> Vec<String> {
    let sql = format!(
        "SELECT toString(tuple(created_at, hex(id), relay_url_id, change_number, method, with_auth, import_id, insert_day, kind)) AS copy \
         FROM {rows} ORDER BY copy"
    );
    db.clickhouse().query(&sql).fetch_all().await.unwrap()
}

// Property: each copy that a removal takes stands in `removed_copies` once, as it was and under the number of the removal,
// also when the removal stopped and went on; with no room for it nothing is kept and nothing is removed. Source of truth:
// the rows of `copy_changes` read before the removal.
#[tokio::test]
async fn a_removed_copy_is_kept_for_the_counts() {
    for (action, which) in [
        (kinds("4", None, None, Level::Skip), "kind = 4"),
        (Action::Import(TWO), "import_id = 2"),
    ] {
        let db = match action {
            Action::Import(_) => Box::pin(two_imports()).await.0,
            _ => form_setup().await.0,
        };
        let all = copies(&db, "copy_changes FINAL").await;
        let taken = copies(&db, &format!("copy_changes FINAL WHERE {which}")).await;
        assert!(!taken.is_empty() && taken.len() < all.len(), "{which}");
        let kept = async || copies(&db, "removed_copies FINAL WHERE removal = 1").await;

        // Its keys are written, and no row is gone.
        prune::apply_with(db.store(), action, Hooks::killed(1))
            .await
            .unwrap();
        end_session(&db).await;
        let free = bigbrotr_store::disk::volume(db.store()).await.unwrap().free;
        db.refuse_inserts_under(free / 10 * 9).await;
        assert!(prune::finish_running(db.store()).await.unwrap().is_empty());
        assert_eq!(kept().await, [""; 0], "{which}");
        assert_eq!(copies(&db, "copy_changes FINAL").await, all, "{which}");

        db.refuse_inserts_under(1).await;
        assert_eq!(prune::finish_running(db.store()).await.unwrap(), [1]);
        assert_eq!(kept().await, taken, "{which}");
        let left = copies(&db, "copy_changes FINAL").await;
        assert_eq!(left.len(), all.len() - taken.len(), "{which}");
        assert!(left.iter().all(|copy| !taken.contains(copy)), "{which}");
    }
}
