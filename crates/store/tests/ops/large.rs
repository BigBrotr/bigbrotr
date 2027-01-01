//! What a limit on the content would leave out of an archive (docs/spec/config.md#content-max).

use bigbrotr_core::Kind;
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_store::ops::large;
use bigbrotr_store::testkit::TempDb;

// large::is_what_the_limit_leaves_out. Property: of the stored contents those above the limit count, of a kind that
// people do not read; not one at the limit, of a kind that people read, or that is stored without its content. Their
// bytes are their share of the compressed bytes of the column. An archive with no part that gives the size of a column
// has no answer. Source of truth: the lengths of the contents written here, and `system.parts_columns`.
#[tokio::test]
async fn is_what_the_limit_leaves_out() {
    let db = TempDb::new().await;
    let wide =
        "ALTER TABLE events MODIFY SETTING min_bytes_for_wide_part = 0, min_rows_for_wide_part = 0";
    let event = |n: u64, kind: u16, len: usize| {
        let content = "a".repeat(len);
        signed(
            &keys()[0],
            1_733_011_200 + n,
            Kind(kind),
            Vec::new(),
            content,
        )
    };
    super::rebuild::commit(&db, 1, &[event(0, 30_078, 16_385)], 20_796).await;
    assert_eq!(large::read(db.store(), 16_384).await.unwrap(), None);

    db.clickhouse().query(wide).execute().await.unwrap();
    let events = [
        event(1, 30_078, 16_385),
        event(2, 30_078, 16_384),
        event(3, 1, 20_000),
        event(4, 7, 40_000),
        event(5, 30_078, 30_000),
    ];
    super::rebuild::commit(&db, 2, &events, 20_796).await;
    db.without_text(&events[4].id).await;
    let merge = "OPTIMIZE TABLE events FINAL";
    db.clickhouse().query(merge).execute().await.unwrap();
    let column = "SELECT sum(column_data_compressed_bytes) FROM system.parts_columns \
                  WHERE database = currentDatabase() AND table = 'events' AND active AND column = 'content'";
    let bytes: u64 = db.clickhouse().query(column).fetch_one().await.unwrap();
    let above = 2 * 16_385 + 40_000;
    let read = large::read(db.store(), 16_384).await.unwrap().unwrap();
    assert_eq!(read.events, 3);
    assert_eq!(read.bytes, bytes * above / (above + 16_384 + 20_000));
}
