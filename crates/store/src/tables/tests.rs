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

// Property: each table of the schema has its line here, and only one; the column of its pubkey is named and there; and what
// the schema puts on the disk of what can be made again is never saved, all else is. Source of truth: the files of migrations/.
#[test]
fn every_table_says_how_it_is_saved() {
    for engine in [Engine::ClickHouse, Engine::Postgres] {
        let made = schema(engine);
        let ours: Vec<_> = TABLES.iter().filter(|t| t.engine == engine).collect();
        let mut names: Vec<&str> = ours.iter().map(|t| t.name).collect();
        let names_in_order = names.clone();
        names.sort_unstable();
        assert_eq!(names, made.keys().collect::<Vec<_>>());
        for t in ours {
            let sql = &made[t.name];
            // So that a removal finds each of them. The pubkeys of a zap are what the service says that signed it.
            let has = |column: &str| sql.contains(&format!("\n  {column} "));
            let is_of_one = ["pubkey", "pubkey8", "author", "service"]
                .into_iter()
                .any(has);
            if engine == Engine::ClickHouse && is_of_one && t.name != "zap_pubkey_month" {
                assert!(t.pubkey.is_some(), "{} says whose its rows are", t.name);
            }
            if let Some(column) = t.pubkey {
                assert!(has(column), "{}.{column}", t.name);
            }
            if engine == Engine::ClickHouse && !t.name.starts_with("tray_") {
                let again = sql.contains("storage_policy = 'derived'");
                assert_eq!(t.saved == Saved::Again, again, "{}", t.name);
            }
            if t.saved == Saved::Month {
                assert!(sql.contains("PARTITION BY"), "{} has no months", t.name);
            }
            // So each row is of one count; and a table of the counts that says another word would come back with half of it.
            let is_counted = engine == Engine::ClickHouse && sql.contains("counted.number.");
            if t.saved != Saved::Again {
                assert_eq!(t.saved == Saved::Count, is_counted, "{}", t.name);
            }
            if t.saved == Saved::Count {
                assert!(
                    sql.contains("\n  number ") && sql.contains("PARTITION BY month"),
                    "{}",
                    t.name
                );
            }
            if engine == Engine::Postgres && t.saved == Saved::Whole {
                // A restore fills them in this order, and a foreign key wants its row first.
                for named in sql.split("REFERENCES ").skip(1) {
                    let named = named
                        .split(|c: char| !c.is_alphanumeric() && c != '_')
                        .next()
                        .unwrap();
                    let place = |name: &str| names_in_order.iter().position(|n| *n == name);
                    assert!(place(named) <= place(t.name), "{} before {named}", t.name);
                }
            }
        }
    }
}
