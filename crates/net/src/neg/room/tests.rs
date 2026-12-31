#![allow(clippy::unwrap_used)]

use std::time::Duration;

use super::*;

/// A room of `ids` ids.
fn room(ids: u64) -> ListRoom {
    ListRoom::new(ids * ID_BYTES)
}

fn resize(room: &ListRoom, ids: u64) {
    room.resize(ids * ID_BYTES * PART_OF_REST);
}

// Property: a room that gets smaller takes nothing from the permits that are out, and gives nothing until they fit in
// it; what comes back above its size is gone; one that gets larger again gives the rest at once. Source of truth:
// docs/spec/flow.md#neg-lists, the counts by hand.
#[test]
fn a_smaller_room_waits_for_its_permits() {
    let room = room(100);
    let (a, part) = (room.try_take(10).unwrap(), room.try_take(50).unwrap());
    let b = room.try_take(30).unwrap();
    resize(&room, 50);
    assert_eq!((room.ids(), room.in_use()), (50, 90));
    assert!(room.try_take(1).is_none());
    drop(part);
    assert_eq!(room.in_use(), 40);
    assert!(room.try_take(11).is_none());
    let c = room.try_take(10).unwrap();
    resize(&room, 20);
    resize(&room, 80);
    assert_eq!((room.ids(), room.in_use()), (80, 50));
    let d = room.try_take(30).unwrap();
    assert!(room.try_take(1).is_none());
    drop((a, b, c, d));
    assert_eq!(room.in_use(), 0);
    drop(room.try_take(80).unwrap());
    resize(&room, 0);
    assert_eq!((room.ids(), room.in_use()), (1, 0));
}

// Property: a wait for more than a smaller room can ever hold gets all of that room, and stops nobody behind it.
// Source of truth: docs/spec/flow.md#neg-lists, rule 4 (one session may have the whole room).
#[tokio::test(start_paused = true)]
async fn a_wait_above_the_smaller_room_ends() {
    let room = room(100);
    let held = room.try_take(40).unwrap();
    let all = tokio::spawn(room.clone().take(1_000));
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!all.is_finished());
    resize(&room, 50);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!all.is_finished());
    drop(held);
    let all = all.await.unwrap();
    assert_eq!(room.in_use(), 50);
    let behind = tokio::spawn(room.clone().take(10));
    drop(all);
    drop(behind.await.unwrap());
    assert_eq!(room.in_use(), 0);
}
