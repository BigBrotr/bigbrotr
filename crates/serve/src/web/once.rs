//! The words that every row of a table has in the place of a number (docs/spec/web.md#said-once): once above the table with
//! the name of their column, and a dash in the cells.

use askama::Template;

use super::html::{self, Html};

/// The columns of a table whose cells hold no number and say the same words.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Once(Vec<Column>);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Column {
    at: usize,
    name: String,
    words: Html,
}

#[derive(Template)]
#[template(
    source = r#"<ul class="inline once">{% for (names, words) in said %}<li><b>{{ names.join(", ") }}:</b> {{ words }}</li>{% endfor %}</ul>"#,
    ext = "html"
)]
struct Line<'a> {
    /// The names of the columns with the same words, and the words.
    said: Vec<(Vec<&'a str>, &'a Html)>,
}

impl Once {
    /// `columns`: the place and the name of each column of numbers, and what its cells hold. An empty cell is no number and
    /// says nothing, so it does not count.
    pub(super) fn of<'a, C>(columns: impl IntoIterator<Item = (usize, &'a str, C)>) -> Once
    where
        C: IntoIterator<Item = &'a Html>,
    {
        let same = |(at, name, cells): (usize, &str, C)| {
            let mut cells = cells.into_iter().filter(|cell| !cell.as_str().is_empty());
            let words = cells.next().filter(|first| has_no_number(first))?;
            let mut others = cells.peekable();
            others.peek()?;
            others.all(|cell| cell == words).then(|| Column {
                at,
                name: name.to_owned(),
                words: words.clone(),
            })
        };
        Once(columns.into_iter().filter_map(same).collect())
    }

    /// Whether the cells of the column `at` have a dash.
    pub(super) fn holds(&self, at: usize) -> bool {
        self.0.iter().any(|column| column.at == at)
    }

    /// The line above the table.
    pub(super) fn line(&self) -> Option<Html> {
        let mut said: Vec<(Vec<&str>, &Html)> = Vec::new();
        for column in &self.0 {
            match said.iter_mut().find(|(_, words)| **words == column.words) {
                Some((names, _)) => names.push(&column.name),
                None => said.push((vec![&column.name], &column.words)),
            }
        }
        (!said.is_empty()).then(|| Html::of(&Line { said }))
    }
}

/// Words and no value: a dash is none, and neither is a word with a number in it.
fn has_no_number(cell: &Html) -> bool {
    let text = html::read(cell.as_str());
    text.contains(char::is_alphabetic) && !text.contains(|c: char| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::state;

    // Property: a column is said once only when at least two cells have words and every cell with something in it has the same
    // ones; a number, a dash and a second word keep their cells. Source of truth: docs/spec/web.md#said-once.
    #[test]
    fn only_the_same_words_are_said_once() {
        let unknown = state::unknown("not asked again yet");
        let cells = |texts: &[&str]| -> Vec<Html> { texts.iter().map(|t| Html::text(t)).collect() };
        let once = |cells: &[Html]| Once::of([(3, "Removed", cells)]);
        let said = once(&[unknown.clone(), unknown.clone()]);
        assert!(said.holds(3) && !said.holds(2));
        let line = html::read(said.line().unwrap().as_str());
        assert_eq!(line, "Removed: not asked again yet");
        let same = cells(&["", "not shown", "", "not shown"]);
        assert!(once(&same).holds(3));
        // the columns with the same words stand in one entry
        let audits = [unknown.clone(), unknown.clone()];
        let three = Once::of([
            (1, "Told", &audits),
            (2, "Shown", &[same[1].clone(), same[3].clone()]),
            (3, "Removed", &audits),
        ]);
        let line = html::read(three.line().unwrap().as_str());
        assert_eq!(line, "Told, Removed: not asked again yetShown: not shown");
        for keeps in [
            vec![unknown.clone()],
            vec![unknown, Html::text("not measured")],
            cells(&["not shown", "12"]),
            cells(&["12", "12"]),
            cells(&["99 % of it", "99 % of it"]),
            cells(&["\u{2013}", "\u{2013}"]),
            cells(&["", ""]),
            Vec::new(),
        ] {
            assert_eq!(once(&keeps), Once::default(), "{keeps:?}");
            assert_eq!(once(&keeps).line(), None);
        }
    }
}
