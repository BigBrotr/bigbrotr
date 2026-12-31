#![allow(clippy::unwrap_used)]

use std::future::pending;

use super::*;

// Property: an extra has half of the time that is left. Where it does not end in it, or a limit of the budget ends it, the
// answer goes on with its word, and with no time left nothing is read. An engine that does not give it is said in its place too.
// Any other error is that of the answer. The clock is paused.
#[tokio::test(start_paused = true)]
async fn an_extra_never_ends_the_answer() {
    const HOUR: Duration = Duration::from_secs(3_600);
    let rest = |max_time| {
        Rest::of(Budget {
            max_time,
            ..Budget::OPERATOR
        })
    };
    let over = |read| assert!(matches!(read, Some(MissingWord::OverBudget)), "{read:?}");

    let given = rest(HOUR).extra(async |rest| Ok::<_, LookupError>(rest.ends));
    let given = given.await.unwrap().unwrap() - Instant::now();
    assert!(given <= HOUR / 2 && given > HOUR / 4, "{given:?}");

    let read = async |_| pending::<Result<(), LookupError>>().await;
    over(rest(HOUR).extra(read).await.unwrap().err());
    let read = async |_| Err::<(), _>(late("a table"));
    over(rest(HOUR).extra(read).await.unwrap().err());
    let read = async |_| Err::<(), _>(refused(late("a table"), Sought::Author, None, Vec::new()));
    over(rest(HOUR).extra(read).await.unwrap().err());

    let mut is_begun = false;
    let read = async |_| {
        is_begun = true;
        Ok::<_, LookupError>(())
    };
    over(rest(Duration::ZERO).extra(read).await.unwrap().err());
    assert!(!is_begun);

    let gone = |at: &str| {
        let source =
            clickhouse::error::Error::BadResponse("Code: 60. DB::Exception: no table".into());
        unread(at, source)
    };
    let read = async |_| Err::<(), _>(gone("a table that is gone"));
    let word = rest(HOUR).extra(read).await.unwrap().err();
    assert_eq!(word, Some(MissingWord::NotRead));

    let read = async |_| Err::<(), _>(LookupError::NotFound);
    let failed = rest(HOUR).extra(read).await.unwrap_err();
    assert!(matches!(failed, LookupError::NotFound), "{failed}");
}
