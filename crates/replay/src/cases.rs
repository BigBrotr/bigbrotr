//! The cases of one test that share a server of its own: a case that fails does not hide the ones after it. Each
//! prints its name before its first line, and the end of `Cases` fails the test with the name of each failed one.

use std::future::{Future, poll_fn};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::task::Poll;

/// Its drop is the end of the test, so a failed case cannot be forgotten.
#[derive(Default)]
pub struct Cases {
    failed: Vec<&'static str>,
}

impl Cases {
    /// Runs `case` to its end, or to its first failed assertion.
    pub fn run(&mut self, name: &'static str, case: impl FnOnce()) {
        eprintln!("case: {name}");
        if catch_unwind(AssertUnwindSafe(case)).is_err() {
            self.failed.push(name);
        }
    }

    /// `run` for a case that awaits.
    pub async fn wait(&mut self, name: &'static str, case: impl Future<Output = ()>) {
        eprintln!("case: {name}");
        let mut case = pin!(case);
        let failed =
            poll_fn(
                |cx| match catch_unwind(AssertUnwindSafe(|| case.as_mut().poll(cx))) {
                    Ok(Poll::Pending) => Poll::Pending,
                    Ok(Poll::Ready(())) => Poll::Ready(false),
                    Err(_) => Poll::Ready(true),
                },
            );
        if failed.await {
            self.failed.push(name);
        }
    }
}

impl Drop for Cases {
    fn drop(&mut self) {
        if self.failed.is_empty() {
            return;
        }
        let failed = format!("{} failed: {}", self.failed.len(), self.failed.join(", "));
        // A second panic would end the process, and with it the removal of the server.
        if std::thread::panicking() {
            eprintln!("cases: {failed}");
        } else {
            assert!(self.failed.is_empty(), "cases: {failed}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Cases;

    // Property: every case runs, also after failed ones, and the test then fails with the name of each failed one and
    // of no other; with none it passes; a test that panics beside its cases ends with its own panic. Source of truth:
    // the cases as written here, and the message of the panic.
    #[tokio::test]
    async fn each_failed_case_is_named() {
        let mut ran = Vec::new();
        let mut cases = Cases::default();
        cases.run("first", || assert_eq!(1, 2));
        cases.run("second", || ran.push("second"));
        cases
            .wait("third", async {
                tokio::task::yield_now().await;
                assert_eq!(3, 4);
            })
            .await;
        cases.wait("fourth", async { ran.push("fourth") }).await;
        assert_eq!(ran, ["second", "fourth"]);
        let message = |end: Box<dyn std::any::Any + Send>| *end.downcast::<String>().unwrap();
        let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(cases)));
        assert_eq!(message(end.unwrap_err()), "cases: 2 failed: first, third");

        let mut passed = Cases::default();
        passed.run("first", || ());
        drop(passed);

        let own = std::panic::catch_unwind(|| {
            let mut cases = Cases::default();
            cases.run("first", || assert_eq!(1, 2));
            assert_eq!(cases.failed.len(), 2, "its own");
        });
        assert!(message(own.unwrap_err()).contains("its own"));
    }
}
