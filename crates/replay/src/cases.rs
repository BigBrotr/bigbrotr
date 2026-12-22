//! The named cases of one test that share a fixture or a server of its own: a wrong case does not hide the ones after
//! it. Each prints its name before its first line, and the end of `Cases` fails the test with every wrong one.

use std::fmt::{Debug, Display};
use std::future::{Future, poll_fn};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::task::Poll;

/// A case is a body with its own assertions (`run`, `wait`), which ends at the first failed one, or a name (`case`) and
/// the checks after it (`eq`, `ok`), which all run. The drop is the end of the test, so a wrong case cannot be
/// forgotten.
#[derive(Default)]
pub struct Cases {
    name: String,
    wrong: Vec<String>,
}

impl Cases {
    /// The checks from here on are of the case `name`.
    pub fn case(&mut self, name: impl Display) {
        self.name = name.to_string();
        eprintln!("case: {name}");
    }

    pub fn eq<T: Debug + PartialEq<U>, U: Debug>(&mut self, got: T, want: U) {
        if got != want {
            self.wrong(format!("not equal\n  got  {got:?}\n  want {want:?}"));
        }
    }

    pub fn ok(&mut self, holds: bool, what: impl Display) {
        if !holds {
            self.wrong(what);
        }
    }

    pub fn run(&mut self, name: impl Display, case: impl FnOnce()) {
        self.case(name);
        if catch_unwind(AssertUnwindSafe(case)).is_err() {
            self.wrong("panicked");
        }
    }

    /// `run` for a case that awaits.
    pub async fn wait(&mut self, name: impl Display, case: impl Future<Output = ()>) {
        self.case(name);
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
            self.wrong("panicked");
        }
    }

    /// Printed at once too: a panic later in the test does not lose it.
    fn wrong(&mut self, what: impl Display) {
        let line = format!("{}: {what}", self.name);
        eprintln!("wrong: {line}");
        self.wrong.push(line);
    }
}

impl Drop for Cases {
    fn drop(&mut self) {
        // A second panic would end the process, and with it the removal of the server; each wrong case is printed.
        if !std::thread::panicking() {
            assert!(
                self.wrong.is_empty(),
                "cases: {} wrong:\n{}",
                self.wrong.len(),
                self.wrong.join("\n")
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::Cases;

    // Property: every case and every check runs, also after wrong ones, and the test then fails with the name of the
    // case of each wrong one, and of no other; with none it passes; a test that panics beside its cases ends with its
    // own panic. Source of truth: the cases as written here, and the message of the panic.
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
        cases.case("fifth");
        cases.eq("a", "b");
        cases.eq(5, 5);
        cases.ok(false, "no row");
        cases.case("sixth");
        cases.ok(true, "no table");
        cases.case(7);
        cases.ok(false, "no server");
        let message = |end: Box<dyn std::any::Any + Send>| *end.downcast::<String>().unwrap();
        let end = catch_unwind(AssertUnwindSafe(|| drop(cases)));
        assert_eq!(
            message(end.unwrap_err()),
            "cases: 5 wrong:\nfirst: panicked\nthird: panicked\nfifth: not equal\n  got  \"a\"\n  want \"b\"\n\
             fifth: no row\n7: no server"
        );

        let mut passed = Cases::default();
        passed.run("first", || ());
        passed.eq(1, 1);
        passed.ok(true, "");
        drop(passed);

        let own = catch_unwind(|| {
            let mut cases = Cases::default();
            cases.case("first");
            cases.eq(1, 2);
            assert_eq!(cases.wrong.len(), 2, "its own");
        });
        assert!(message(own.unwrap_err()).contains("its own"));
    }
}
