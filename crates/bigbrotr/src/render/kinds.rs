//! The text of `kinds` (docs/spec/cli.md#kinds): what a kind number is, and what this installation keeps of it.

use bigbrotr_core::doc::KindsDoc;

use super::form::{Columns, or_dash, table, word};
use super::inert::inert_line;
use crate::cli::Style;

pub(crate) fn kinds(doc: &KindsDoc, style: &Style) -> String {
    let rows: Vec<Vec<String>> = doc
        .items
        .iter()
        .map(|i| {
            let kinds = if i.kind_min == i.kind_max {
                i.kind_min.to_string()
            } else {
                format!("{}-{}", i.kind_min, i.kind_max)
            };
            let marks: Vec<&str> = i.marks.iter().map(|m| m.as_str()).collect();
            vec![
                kinds,
                or_dash(i.name.as_deref(), inert_line),
                or_dash(i.nip.as_deref(), inert_line),
                i.family.as_str().to_owned(),
                or_dash(i.class, |class| word(&class)),
                word(&i.level),
                marks.join(" "),
            ]
        })
        .collect();
    let columns = Columns {
        header: &["KIND", "NAME", "NIP", "FAMILY", "CLASS", "KEPT", "MARKS"],
        right: &[],
        from: &[(6, 100)],
        cut: Some(1),
    };
    let mut s = String::new();
    table(&mut s, style, "", &columns, &rows);
    s
}
