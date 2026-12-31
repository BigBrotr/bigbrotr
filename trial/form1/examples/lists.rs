//! For check.sh: the select of each question, and the names and types that its list promises.
use form::QUESTIONS;
fn main() {
    let dir = std::env::args().nth(1).unwrap();
    for question in QUESTIONS {
        let promised: String = question
            .columns
            .iter()
            .map(|c| format!("{}\t{}\n", c.name, c.sql()))
            .collect();
        let by = question
            .orders
            .iter()
            .map(|order| format!("{}\n", order.by))
            .collect::<String>();
        std::fs::write(format!("{dir}/{}.promised", question.name), promised).unwrap();
        std::fs::write(format!("{dir}/{}.sql", question.name), question.select).unwrap();
        std::fs::write(format!("{dir}/{}.by", question.name), by).unwrap();
        for column in question.columns {
            println!("{}", column.schema());
        }
    }
}
