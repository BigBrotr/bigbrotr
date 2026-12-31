//! The filters over a list whose parameters are those of its document: each value of a filter is a link that makes the
//! request with it (docs/spec/web.md#no-script).

use askama::Template;

use super::address::Address;
use super::fmt;
use super::html::Html;

/// The filters of the list at `path`.
#[derive(Template)]
#[template(path = "filters.html")]
pub(super) struct Filters<'a> {
    address: &'a Address,
    path: &'a str,
    /// The parameters that no link keeps: a cursor is of one filter.
    without: &'a [&'a str],
    /// The narrow form of the design system, for a list with many filters.
    is_two: bool,
    rows: Vec<Row>,
    /// The first row of those that stand closed under "More filters".
    more: Option<usize>,
    /// A term and its description after the others: a form.
    last: Html,
}

struct Row {
    name: String,
    values: Vec<Value>,
    /// What the values mean, beside them.
    note: Option<&'static str>,
}

struct Value {
    text: String,
    /// A word of the API, and not one of the page.
    is_word: bool,
    count: Option<u64>,
    href: String,
    is_on: bool,
}

impl<'a> Filters<'a> {
    pub(super) fn new(address: &'a Address, path: &'a str, without: &'a [&'a str]) -> Self {
        Filters {
            address,
            path,
            without,
            is_two: false,
            rows: Vec::new(),
            more: None,
            last: Html::default(),
        }
    }

    pub(super) fn two(self) -> Self {
        Filters {
            is_two: true,
            ..self
        }
    }

    /// The filters after this one are for few readers: closed, while none of them is in force.
    pub(super) fn more(&mut self) {
        self.more = Some(self.rows.len());
    }

    /// What the values of the last filter mean.
    pub(super) fn note(&mut self, note: &'static str) {
        if let Some(row) = self.rows.last_mut() {
            row.note = Some(note);
        }
    }

    /// The rows that stand open, and those under "More filters".
    fn parts(&self) -> (&[Row], &[Row]) {
        self.rows.split_at(self.more.unwrap_or(self.rows.len()))
    }

    /// A filter under "More filters" is in force.
    fn is_open(&self) -> bool {
        let is_all = |row: &Row| row.values.first().is_none_or(|all| all.is_on);
        !self.parts().1.iter().all(is_all)
    }

    pub(super) fn ending(self, last: Html) -> Self {
        Filters { last, ..self }
    }

    /// The values of `name` that the reader gave.
    pub(super) fn given(&self, name: &'a str) -> Vec<&'a str> {
        let values = self.address.values(name);
        values.flat_map(|value| value.split(',')).collect()
    }

    fn to(&self, name: &str, value: &str) -> String {
        self.address.to(self.path, self.without, &[(name, value)])
    }

    fn all(&self, name: &str, is_on: bool) -> Value {
        Value {
            text: "all".to_owned(),
            is_word: false,
            count: None,
            href: self.to(name, ""),
            is_on,
        }
    }

    fn word(&self, name: &str, text: &str, value: &str, is_on: bool) -> Value {
        Value {
            text: text.to_owned(),
            is_word: true,
            count: None,
            href: self.to(name, value),
            is_on,
        }
    }

    /// A choice of the page with no "all": each value with its text and, where the document has one, its count.
    pub(super) fn choice(&mut self, name: &str, here: &str, values: &[(&str, &str, Option<u64>)]) {
        let of = |(value, text, count): &(&str, &str, Option<u64>)| Value {
            is_word: value == text,
            count: *count,
            ..self.word(name, text, value, *value == here)
        };
        let values = values.iter().map(of).collect();
        self.push(name, values);
    }

    /// A filter that takes several of `words`: a link adds its value, or takes it away.
    pub(super) fn several(&mut self, name: &'a str, words: &[&str]) {
        let on = self.given(name);
        let mut values = vec![self.all(name, on.is_empty())];
        for text in words {
            let is_on = on.contains(text);
            let mut with: Vec<&str> = on.iter().copied().filter(|v| v != text).collect();
            with.extend((!is_on).then_some(*text));
            values.push(self.word(name, text, &with.join(","), is_on));
        }
        self.push(name, values);
    }

    /// A filter that takes one of `words`.
    pub(super) fn one(&mut self, name: &'a str, words: &[&str]) {
        let words: Vec<(&str, &str)> = words.iter().map(|word| (*word, *word)).collect();
        self.named(name, name, &words);
    }

    /// `one` under the name `label`, each value with its text; a value that the page has no link of stands too while it
    /// is the filter.
    pub(super) fn named(&mut self, label: &str, name: &'a str, words: &[(&str, &str)]) {
        let on = self.given(name);
        let mut values = vec![self.all(name, on.is_empty())];
        let is_stored = words.iter().all(|(value, text)| value == text);
        values.extend(words.iter().map(|(value, text)| Value {
            is_word: is_stored,
            ..self.word(name, text, value, on.contains(value))
        }));
        let is_other = |v: &&&str| words.iter().all(|(value, _)| *value != **v);
        for other in on.iter().filter(is_other) {
            values.push(self.word(name, &fmt::visible(other), other, true));
        }
        self.push(label, values);
    }

    /// A filter that the page has no list of, only while the request has it: its `value`, `shown`, and the way out.
    pub(super) fn only(&mut self, name: &str, shown: &str, value: &str) {
        let here = self.word(name, shown, value, true);
        let values = vec![self.all(name, false), here];
        self.push(name, values);
    }

    fn push(&mut self, name: &str, values: Vec<Value>) {
        self.rows.push(Row {
            name: name.to_owned(),
            values,
            note: None,
        });
    }
}

impl From<Filters<'_>> for Html {
    fn from(filters: Filters<'_>) -> Html {
        Html::of(&filters)
    }
}
