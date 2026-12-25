//! The views of the schema file that take parameters, as text for a statement of the core.
//!
//! The engine learns the columns of such a view by a plan of its whole body, and then plans the statement that holds
//! it: a read of a view plans the body twice, a view inside a view more often still, and for one event the plan is most
//! of the time. With the body in the statement the engine plans it once. The rule stays in one place, the schema file.

use std::collections::HashMap;
use std::sync::LazyLock;

use super::{CLICKHOUSE, statements};

/// The body of each view, by the name that the file gives it.
static BODIES: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    CLICKHOUSE
        .iter()
        .flat_map(|m| statements(m.parts().0))
        .filter_map(body)
        .collect()
});

/// The name and the body of the statement of a view, without its columns and its comment.
fn body(statement: &'static str) -> Option<(&'static str, &'static str)> {
    let (_, view) = statement.split_once("CREATE OR REPLACE VIEW ")?;
    let (name, _) = view.split_once(|c: char| c.is_whitespace())?;
    let (_, body) = view.split_once(" AS\n")?;
    Some((name, body.split("\nCOMMENT '").next().unwrap_or(body)))
}

/// The view `name` of the schema file in brackets, as a table of a statement: `values` has the SQL of each of its
/// parameters. The file writes the body, so a `?` in it is no place for a bound value.
pub fn view(name: &str, values: &[(&str, &str)]) -> String {
    let mut sql = format!("({})", BODIES.get(name).unwrap_or(&name)).replace('?', "??");
    for (parameter, value) in values {
        let place = format!("{{{parameter}:");
        while let Some((before, after)) = sql.split_once(&place) {
            let (kind, after) = after.split_once('}').unwrap_or((after, ""));
            sql = format!("{before}CAST({value}, '{kind}'){after}");
        }
    }
    sql
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the text of a view is its body with each parameter as its value in the type that the view names, and
    // with none of its columns, its comment and the statements beside it. Source of truth: the statement written here.
    #[test]
    fn a_view_is_its_body() {
        let (name, body) = body(
            "-- Its {id}.\nCREATE OR REPLACE VIEW bb.x (\n  id String COMMENT 'It''s.'\n) AS\n\
             SELECT {id:String} AS id, {of:Array(UInt16)} AS a -- why?\nCOMMENT 'The x of {id}.'",
        )
        .unwrap();
        assert_eq!(name, "bb.x");
        assert_eq!(
            body,
            "SELECT {id:String} AS id, {of:Array(UInt16)} AS a -- why?"
        );
    }

    // Property: every view that takes parameters has a body here, and the values of its parameters leave no place open.
    // Source of truth: the schema file, whose places are `{name:Type}`.
    #[test]
    fn every_place_gets_its_value() {
        let mut views = 0;
        for (name, body) in BODIES.iter() {
            let places = body.match_indices('{').map(|(i, _)| &body[i + 1..]);
            let names: Vec<&str> = places
                .filter_map(|p| p.split_once(':'))
                .map(|(name, _)| name)
                .filter(|n| n.bytes().all(|b| b.is_ascii_lowercase()))
                .collect();
            if names.is_empty() {
                continue;
            }
            views += 1;
            let values: Vec<(&str, &str)> = names.iter().map(|n| (*n, "1")).collect();
            let sql = view(name, &values);
            assert!(sql.contains("CAST(1, '"), "{name}");
            for parameter in names {
                assert!(
                    !sql.contains(&format!("{{{parameter}:")),
                    "{name}: {parameter}"
                );
            }
        }
        assert!(views > 10, "{views}");
    }
}
