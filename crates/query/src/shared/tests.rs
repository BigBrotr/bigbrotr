use super::*;

#[test]
fn equal_questions_share_the_read_that_runs_and_no_later_one() {
    let running = Running::default();
    let (first, second) = (running.place("a"), running.place("a"));
    assert!(Arc::ptr_eq(&first, &second));
    assert!(!Arc::ptr_eq(&first, &running.place("b")));
    first.set(1).unwrap();
    assert!(!running.place("a").initialized());
    drop((first, second));
    drop(running.place("c"));
    let held = running.0.lock().unwrap().len();
    assert_eq!(held, 1, "nobody waits for a and b any more");
}

#[tokio::test(start_paused = true)]
async fn the_windows_are_read_once_a_minute_for_one_state_of_the_record() {
    let shared = Shared::default();
    let ask = |state, read: Result<Option<CoverageAt>, &'static str>| {
        shared.windows(state, async |_| read)
    };
    let one = || Ok(Some(CoverageAt::default()));
    assert!(ask(1, Err("failed")).await.is_err());
    let first = ask(1, one()).await.unwrap().unwrap();
    tokio::time::advance(MINUTE - Duration::from_millis(1)).await;
    let again = ask(1, Err("not read")).await.unwrap().unwrap();
    assert!(Arc::ptr_eq(&first, &again));
    tokio::time::advance(Duration::from_millis(1)).await;
    assert_eq!(ask(1, Err("read")).await.err(), Some("read"));
    ask(1, one()).await.unwrap();
    assert_eq!(ask(2, Err("read")).await.err(), Some("read"));
    // too large is an answer too
    assert!(ask(2, Ok(None)).await.unwrap().is_none());
    assert!(ask(2, Err("not read")).await.unwrap().is_none());
}
