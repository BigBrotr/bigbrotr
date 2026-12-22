//! The named cases of one test on one fixture. A wrong case does not hide the ones after it: each prints its name, and
//! `end` fails with every wrong one.

// Each test binary uses a part of this module.
#![allow(dead_code)]

use std::fmt::{Debug, Display};

#[derive(Default)]
pub(crate) struct Cases {
    name: String,
    wrong: Vec<String>,
}

impl Cases {
    /// The checks from here on are of the case `name`.
    pub(crate) fn case(&mut self, name: impl Display) {
        self.name = name.to_string();
        eprintln!("case: {name}");
    }

    pub(crate) fn eq<T: Debug + PartialEq<U>, U: Debug>(&mut self, got: T, want: U) {
        if got != want {
            self.wrong(format!("\n  got  {got:?}\n  want {want:?}"));
        }
    }

    pub(crate) fn ok(&mut self, holds: bool, what: impl Display) {
        if !holds {
            self.wrong(what.to_string());
        }
    }

    /// Printed at once too: a panic later in the test does not lose it.
    fn wrong(&mut self, what: String) {
        let line = format!("{}: {what}", self.name);
        eprintln!("wrong: {line}");
        self.wrong.push(line);
    }

    pub(crate) fn end(self) {
        assert!(
            self.wrong.is_empty(),
            "{} wrong:\n{}",
            self.wrong.len(),
            self.wrong.join("\n")
        );
    }
}
