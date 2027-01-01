use super::*;

// Property: the name of a copy is its time, and back; a name of another form is none. Source of truth: the names, by hand.
#[test]
fn a_stamp_is_the_name_of_a_copy() {
    let at = Stamp::of_unix(1_798_773_005);
    assert_eq!(at.to_string(), "2027-01-01T031005Z");
    assert_eq!(Stamp::parse("2027-01-01T031005Z"), Some(at));
    for other in [
        "2027-01-01",
        "2027-01-01T0310Z",
        "2027-13-01T031005Z",
        "2027-01-01T0310+5Z",
        "x",
    ] {
        assert_eq!(Stamp::parse(other), None, "{other}");
    }
}

// Property: a copy counts by its list, in whatever order its files are named; what is of nobody, or of another
// installation, is not seen; a month of a table that this program does not have is told. Source of truth: the paths, by hand.
#[test]
fn the_names_say_which_copies_count() {
    let shelf = Shelf::of(
        "here",
        [
            "here/days/2026-12-31/2027-01-01T031005Z/list.json",
            "here/days/2026-12-31/2027-01-01T031005Z/events-0001.parquet",
            "here/days/2026-12-31/2027-01-02T031005Z/events-0001.parquet",
            "here/months/relay_day-202611/2026-12-31T031005Z/damaged",
            "here/months/relay_day-202611/2026-12-31T031005Z/list.json",
            "here/months/later_table-202611/2026-12-31T031005Z/list.json",
            "here/months/events-x/2026-12-31T031005Z/list.json",
            "here/state/notes.txt",
            "here/list.json",
            "there/state/2026-12-31T031005Z/list.json",
        ]
        .into_iter(),
    );
    let month = What::Month(Month {
        table: "relay_day",
        partition: 202611,
    });
    let day = What::Day(Date::parse_day("2026-12-31").unwrap());
    let at = |text: &str| Stamp::parse(text).unwrap();
    let all: Vec<_> = shelf.copies().collect();
    assert_eq!(
        all,
        [
            (month, at("2026-12-31T031005Z"), Copy::Damaged),
            (day, at("2027-01-01T031005Z"), Copy::Whole),
            (day, at("2027-01-02T031005Z"), Copy::Cut),
        ]
    );
    assert_eq!(shelf.whole(day), Some(at("2027-01-01T031005Z")));
    assert_eq!(shelf.whole(month), None);
    assert_eq!(
        shelf.unknown,
        ["months/events-x", "months/later_table-202611"]
    );
}
