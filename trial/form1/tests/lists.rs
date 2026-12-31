//! What a type for each row held, over all lists.

use form::{Cell, Column, Of, Picture, QUESTIONS, Question, Table};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

/// A value that the column has.
fn some(column: &Column) -> Value {
    match column.of {
        Of::Month => json!("2026-11"),
        Of::Relays(steps) => json!(steps[0]),
        Of::Kind | Of::Events | Of::Under => json!(1),
        Of::Steps => json!([[1, 1]]),
    }
}

fn table(question: &'static Question, row: &Map<String, Value>) -> Result<Table, String> {
    let row = RawValue::from_string(serde_json::to_string(row).unwrap()).unwrap();
    Table::of(question, &[row])
}

/// The sentence, the months and the picture name columns, and columns that hold what they show.
#[test]
fn every_name_is_a_column_of_its_question() {
    for question in QUESTIONS {
        let row = question
            .columns
            .iter()
            .map(|column| (column.name.to_owned(), some(column)))
            .collect();
        let table = table(question, &row).unwrap();
        assert!(
            table.said().is_some(),
            "{}: {}",
            question.name,
            question.says
        );
        let cell = |name: &str| table.cell(&table.rows[0], name).cloned();
        assert!(cell(question.months.by).is_some() && cell(question.months.number).is_some());
        let Picture::Within {
            of, events, within, ..
        } = question.picture;
        assert!(cell(of).is_some() && matches!(cell(events), Some(Cell::Events(_))));
        assert!(
            within
                .iter()
                .all(|name| matches!(cell(name), Some(Cell::Under(_))))
        );
    }
}

/// A row that lacks a column, or has it as null or as text, is an error with its name, and never a 0.
#[test]
fn a_row_of_another_form_is_an_error() {
    for question in QUESTIONS {
        let row: Map<String, Value> = question
            .columns
            .iter()
            .map(|column| (column.name.to_owned(), some(column)))
            .collect();
        for column in question.columns {
            for wrong in [None, Some(Value::Null), Some(json!({"no": "column"}))] {
                let mut row = row.clone();
                match wrong {
                    None => row.remove(column.name),
                    Some(wrong) => row.insert(column.name.to_owned(), wrong),
                };
                let error = table(question, &row).unwrap_err();
                assert!(error.starts_with(column.name), "{error}");
            }
        }
    }
}
