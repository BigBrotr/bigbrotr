//! `compose.yaml` from its template: `@name@` is a value, `#if name` … `#end` stays when that is so, and `#list name` is
//! the place of some lines.

use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default)]
pub(super) struct Template {
    values: BTreeMap<&'static str, String>,
    is: BTreeSet<&'static str>,
    lists: BTreeMap<String, Vec<String>>,
}

impl Template {
    /// A value as it is: a number, a name that this program made.
    pub(super) fn set(&mut self, name: &'static str, value: impl ToString) {
        self.values.insert(name, value.to_string());
    }

    /// A value of a person, for a place between double quotes: YAML reads it back as it is, and Compose puts no variable
    /// in it.
    pub(super) fn text(&mut self, name: &'static str, value: &str) {
        self.set(name, inside(value));
    }

    pub(super) fn is(&mut self, name: &'static str, is: bool) {
        if is {
            self.is.insert(name);
        }
    }

    pub(super) fn list(&mut self, name: impl Into<String>, lines: Vec<String>) {
        self.lists.insert(name.into(), lines);
    }

    /// The text without its `#` lines. A value that is not set stays as `@name@`.
    pub(super) fn fill(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len() * 2);
        let mut open: Vec<bool> = Vec::new();
        for line in text.lines() {
            let word = line.trim_start();
            if let Some(name) = word.strip_prefix("#if ") {
                open.push(self.is.contains(name));
            } else if word == "#end" {
                open.pop();
            } else if open.contains(&false) {
            } else if let Some(name) = word.strip_prefix("#list ") {
                let indent = &line[..line.len() - word.len()];
                for one in self.lists.get(name).into_iter().flatten() {
                    out.push_str(&format!("{indent}{one}\n"));
                }
            } else {
                out.push_str(&self.values(line));
                out.push('\n');
            }
        }
        out
    }

    fn values(&self, line: &str) -> String {
        let mut line = line.to_owned();
        for (name, value) in &self.values {
            line = line.replace(&format!("@{name}@"), value);
        }
        line
    }
}

/// `text` between the double quotes of a YAML string that Compose reads.
pub(super) fn inside(text: &str) -> String {
    let quoted = serde_json::Value::from(text).to_string().replace('$', "$$");
    quoted[1..quoted.len() - 1].to_owned()
}
