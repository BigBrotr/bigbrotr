//! Which version of a profile, a list or an address counts as the newest. An author can write any date: one in the year
//! 2100 would stay the newest for ever. So a version that is dated more than a day after the day on which it came is none.

/// The condition that a version can be the newest, from the columns with its time and with the insert day of its event.
pub fn can_be_newest(created_at: &str, insert_day: &str) -> String {
    format!("{created_at} <= (toUInt64({insert_day}) + 2) * 86400")
}

#[cfg(test)]
mod tests {
    use super::can_be_newest;

    // Property: the nightly counts leave out the same versions as the reads. Source of truth: views.sql.
    #[test]
    fn the_counts_go_by_the_same_rule() {
        let views = include_str!("../../../migrations/clickhouse/views.sql");
        assert!(views.contains(&can_be_newest("created_at", "insert_day")));
        let other = can_be_newest("ca", "event.7").replace("<=", ">");
        assert!(views.contains(&other), "{other}");
    }
}
