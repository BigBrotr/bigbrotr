use std::collections::BTreeMap;

use super::{Saved, TABLES};
use crate::Engine;
use crate::migrations::{STATISTICS, list};

/// The text of each `CREATE TABLE` of the files of `engine`, by the name of the table.
fn schema(engine: Engine) -> BTreeMap<String, String> {
    let mut files: Vec<&str> = list(engine).iter().map(|m| m.sql).collect();
    if engine == Engine::ClickHouse {
        files.push(STATISTICS);
    }
    let made = files
        .iter()
        .flat_map(|sql| sql.split("\nCREATE TABLE ").skip(1));
    made.map(|made| {
        let made = made.trim_start_matches("IF NOT EXISTS ");
        let name = made.split([' ', '(']).next().unwrap();
        (
            name.to_owned(),
            made.split("\nCREATE ").next().unwrap().to_owned(),
        )
    })
    .collect()
}

// Property: each table of the schema has its line here, and only one; the column of its pubkey is there; and what the schema
// puts on the disk of what can be made again is never saved, all else is. Source of truth: the files of migrations/.
#[test]
fn every_table_says_how_it_is_saved() {
    for engine in [Engine::ClickHouse, Engine::Postgres] {
        let made = schema(engine);
        let ours: Vec<_> = TABLES.iter().filter(|t| t.engine == engine).collect();
        let mut names: Vec<&str> = ours.iter().map(|t| t.name).collect();
        names.sort_unstable();
        assert_eq!(names, made.keys().collect::<Vec<_>>());
        for t in ours {
            let sql = &made[t.name];
            if let Some(column) = t.pubkey {
                assert!(
                    sql.contains(&format!("\n  {column} ")),
                    "{}.{column}",
                    t.name
                );
            }
            if engine == Engine::ClickHouse
                && !t.name.starts_with("tray_")
                && t.name != "undone_events"
            {
                let again = sql.contains("storage_policy = 'derived'");
                assert_eq!(t.saved == Saved::Again, again, "{}", t.name);
            }
            if t.saved == Saved::Month {
                assert!(sql.contains("PARTITION BY"), "{} has no months", t.name);
            }
        }
    }
}
