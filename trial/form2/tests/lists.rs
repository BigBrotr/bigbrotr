//! What a type for each row held, over all lists.

use form::{Cell, Column, Months, Of, Picture, QUESTIONS, Question, Table};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

/// A value that such a column has.
fn some(of: &Of) -> Value {
    match of {
        Of::Month => json!("2026-11"),
        Of::Relays(steps) => json!(steps[0]),
        Of::Kind | Of::Events | Of::Under => json!(1),
        Of::Steps => json!([[1, 1]]),
        Of::Relay | Of::Author => json!("a"),
        Of::Share => json!(0.5),
        Of::Known(of, _) => some(of),
    }
}

fn row(question: &Question) -> Map<String, Value> {
    let cell = |column: &Column| (column.name.to_owned(), some(&column.of));
    question.columns.iter().map(cell).collect()
}

fn table(question: &'static Question, row: &Map<String, Value>) -> Result<Table, String> {
    let row = RawValue::from_string(serde_json::to_string(row).unwrap()).unwrap();
    Table::of(question, &[row])
}

/// The sentence, the months and the picture name columns, and columns that hold what they show.
#[test]
fn every_name_is_a_column_of_its_question() {
    for question in QUESTIONS {
        let table = table(question, &row(question)).unwrap();
        assert!(table.said().is_some(), "{}", question.says);
        let cell = |name: &str| table.cell(&table.rows[0], name).cloned();
        assert!(match question.months {
            Months::Across { by, number, .. } => cell(by).is_some() && cell(number).is_some(),
            Months::Numbers { of, .. } => of.iter().all(|name| cell(name).is_some()),
            Months::None => true,
        });
        assert!(match question.picture {
            Picture::Within {
                of, events, within, ..
            } => {
                cell(of).is_some()
                    && matches!(cell(events), Some(Cell::Events(_)))
                    && (within.iter()).all(|name| matches!(cell(name), Some(Cell::Under(_))))
            }
            Picture::OverTime { number, .. } => matches!(cell(number), Some(Cell::Share(_))),
            Picture::None => true,
        });
    }
}

/// A row that lacks a column, or has it in another form, is an error with its name, and never a 0. A null is one too, but in
/// the columns that say why nobody knows them.
#[test]
fn a_row_of_another_form_is_an_error() {
    for question in QUESTIONS {
        for column in question.columns {
            let is_known = !matches!(column.of, Of::Known(..));
            let null = is_known.then_some(Some(Value::Null));
            for wrong in [None, Some(json!({"no": "column"}))]
                .into_iter()
                .chain(null)
            {
                let mut row = row(question);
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

/// Where nobody knows the number there is no sentence, and its cell has the reason.
#[test]
fn a_null_is_the_reason_and_no_number() {
    for question in QUESTIONS {
        for column in question.columns {
            let Of::Known(_, why) = column.of else {
                continue;
            };
            let mut row = row(question);
            row.insert(column.name.to_owned(), Value::Null);
            let table = table(question, &row).unwrap();
            let cell = table.cell(&table.rows[0], column.name);
            assert_eq!(cell, Some(&Cell::NotKnown(why)));
            let is_said = question.says.contains(&format!("{{{}}}", column.name));
            assert_eq!(table.said().is_none(), is_said, "{}", question.says);
        }
    }
}
