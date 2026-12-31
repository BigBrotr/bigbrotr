//! What happened in the world of all questions: 40 days over the turn of a month, on three relays.

use bigbrotr_world::World;

pub(crate) const START: &str = "day 1 11:55";
const DAYS: usize = 40;

pub(crate) async fn fill(w: &World) {
    let (a, b, c) = (w.relay("a").await, w.relay("b").await, w.relay("c").await);
    let authors = [w.author(), w.author(), w.author(), w.author(), w.author()];
    for day in 1..=DAYS {
        for (n, author) in authors.iter().enumerate() {
            let at = |minute| format!("day {day} {}:{minute:02}", 12 + n);
            let note = author.note(&at(0), &format!("day {day}, author {n}"));
            a.gets(&note, &at(1)).await;
            b.gets(&note, &at(2)).await;
            // Every second author is not on c.
            if n % 2 == 0 {
                c.gets(&note, &at(3)).await;
            }
        }
    }
    w.until(&format!("day {} 01:00", DAYS + 1)).await;
}
