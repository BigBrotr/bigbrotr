//! Each part, smallest and largest, in both printers.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod markup;

use bigbrotr_core::time::Date;
use bigbrotr_pages::page::*;
use bigbrotr_pages::say::Unit;
use bigbrotr_pages::text::Screen;
use bigbrotr_pages::to::Place;
use bigbrotr_pages::{html, text as screen};

const SCREEN: Screen = Screen {
    width: 60,
    color: false,
    ascii: false,
    all: false,
};
const ALL: Screen = Screen {
    all: true,
    ..SCREEN
};
/// What a stranger can send to break a page or a terminal.
const HOSTILE: &str = "</p><script>\" '&\u{202e}gpj\u{2066}\u{1b}[31m\u{7}שלום";

fn page(parts: Vec<Part>) -> Page {
    let rows = vec![vec![Section {
        asked: false,
        ..Section::new("one", "", parts)
    }]];
    Page {
        to: Place::Kinds.into(),
        title: text("T").into(),
        about: vec![],
        as_of: AsOf::Now,
        rows,
        groups: vec![],
    }
}

/// The part alone: the page between its title and its foot, the screen between its title and its last line.
fn both(part: Part, on: &Screen) -> (String, String) {
    let page = page(vec![part]);
    let markup = html::page(&page, "style", false);
    markup::check(&markup);
    let (_, body) = markup.split_once("</h1></div><div>").unwrap();
    let (body, _) = body.split_once("</div></main>").unwrap();
    let printed = screen::page(&page, on, None).unwrap();
    let printed = printed
        .strip_prefix("T\n")
        .unwrap()
        .trim_start_matches('\n');
    let (printed, _) = printed.rsplit_once("more ").unwrap();
    for line in printed.lines() {
        assert!(line.chars().count() <= on.width, "{line}");
    }
    (body.to_owned(), printed.trim_end().to_owned())
}

fn on_page(part: Part, wanted: &[&str]) {
    let (page, _) = both(part, &SCREEN);
    for wanted in wanted {
        assert!(page.contains(wanted), "no {wanted} in {page}");
    }
}

fn on_screen(part: Part, wanted: &[&str]) {
    let (_, printed) = both(part, &SCREEN);
    assert_eq!(printed.lines().collect::<Vec<_>>(), wanted);
}

fn series(values: Vec<Option<f64>>) -> Series {
    Series {
        start: Date::from_days(20_771),
        step: Step::Day,
        values,
        unit: Unit::Count,
        line: false,
        open: true,
    }
}

#[test]
fn a_text_is_large_when_short_and_opens_when_long() {
    let prose = |n: usize| Part::Text(Text::Prose("word ".repeat(n)));
    on_page(prose(1), &[r#"<p class="text short" dir="auto">word </p>"#]);
    on_page(prose(100), &[r#"<p class="text" dir="auto">word"#]);
    on_page(
        prose(1_000),
        &[r#"<details class="rest"><summary>All 5,000 characters</summary>"#],
    );
    on_page(
        Part::Text(Text::Code("{}".into())),
        &[r#"<pre class="code wrap">{}</pre>"#],
    );
    on_screen(prose(1), &["word"]);
    let (_, long) = both(prose(1_000), &SCREEN);
    assert_eq!(long.lines().count(), 25);
    assert!(long.ends_with("the first 24 lines of 5,000 characters; --all"));
    assert_eq!(both(prose(1_000), &ALL).1.matches("word").count(), 1_000);
}

#[test]
fn the_field_has_one_square_for_each_relay() {
    let places = |relays| {
        let key = vec![
            (Sign::Yes, "found", Some(Place::Events.into())),
            (Sign::No, "not found", None),
            (Sign::Was, "no longer found", None),
        ];
        Part::Where(Where {
            relays,
            key,
            small: false,
        })
    };
    on_screen(places(vec![]), &["■ 0 found"]);
    on_screen(
        places(vec![Sign::Yes, Sign::No, Sign::No]),
        &["■ 1 found   · 2 not found", "", "■··"],
    );
    on_page(
        places(vec![Sign::Yes, Sign::No, Sign::No]),
        &[
            r#"<div><dt><i class="m"></i>found</dt><dd><a href="/events">1</a></dd></div>"#,
            r#"<div><dt><i class="m no"></i>not found</dt><dd>2</dd></div>"#,
        ],
    );
    let (page, printed) = both(places(vec![Sign::Yes; 2_585]), &SCREEN);
    assert!(page.contains(">2,585</a>"));
    assert!(
        printed.ends_with("the first 240 of 2,585 relays; --all"),
        "{printed}"
    );
    assert_eq!(
        both(places(vec![Sign::Yes; 2_585]), &ALL)
            .1
            .matches('■')
            .count(),
        2_586
    );
}

#[test]
fn a_fact_keeps_its_name_beside_all_its_lines() {
    on_screen(Part::Facts(vec![]), &[]);
    let long = Fact::new("Found on", vec![strong("214"), text(" relays")])
        .more(quiet("no longer on 4, and a long remark that goes on"));
    on_page(
        Part::Facts(vec![Fact::new("Cited by", no_data())]),
        &[r#"<dt>Cited by</dt><dd><span class="unk">No data</span></dd>"#],
    );
    on_screen(
        Part::Facts(vec![Fact::new("Cited by", no_data()), long]),
        &[
            "Cited by                    ░ No data",
            "Found on                    214 relays  no longer on 4, and",
            "                            a long remark that goes on",
        ],
    );
}

#[test]
fn a_table_gives_up_its_lesser_columns_first() {
    let columns = || {
        vec![
            Column::new("Relay", Role::Name),
            Column::number("Events", Role::Main).ordered(Order::Down),
            Column::number("Nothing", Role::Side),
            Column::new("Software", Role::Less),
        ]
    };
    let row = |name: &str| {
        vec![
            text(name).to(Place::Kind(1)).into(),
            "1,204".into(),
            "".into(),
            "strfry, a version with a long name".into(),
        ]
    };
    let table = |rows: Vec<Vec<Cell>>| Table::new(columns(), rows);
    on_page(Part::Table(table(vec![])), &["<p>None.</p>"]);
    on_screen(
        Part::Table(table(vec![row("tide.example")])),
        &[
            "Relay         Events ↓  Software",
            "tide.example     1,204  strfry, a version with a long name",
        ],
    );
    let (page, printed) = both(Part::Table(table(vec![row(&"long".repeat(20))])), &SCREEN);
    assert_eq!(
        printed.lines().last().unwrap().trim_end(),
        format!("{}…     1,204", "long".repeat(20).split_at(49).0)
    );
    assert!(
        !page.contains("Nothing"),
        "a column that is empty in every row stands there"
    );
    assert!(
        page.contains(r#"<th scope="col" class="n main nb" aria-sort="descending">Events ↓</th>"#)
    );
    assert!(page.contains(r#"<td class="lo nb" data-l="software">"#));

    // the column that the rows stand by stays, though it is the last
    let columns = ["Relay", "Kind", "Found on"].map(|name| Column::new(name, Role::Side));
    let written = Column::number("Written", Role::Main).ordered(Order::Down);
    let wide = || "w".repeat(20);
    let long = [wide(), wide(), wide(), "9 s ago".into()]
        .map(Cell::from)
        .into();
    let narrow = Table::new(columns.into_iter().chain([written]).collect(), vec![long]);
    on_screen(
        Part::Table(narrow),
        &[
            &format!("{:<20}  {:<20}  Written ↓", "Relay", "Kind"),
            &format!("{0}  {0}    9 s ago", wide()),
        ],
    );

    let many = || {
        table((0..50).map(|i| row(&format!("r{i}"))).collect()).pages(
            51,
            1_234,
            Some(Place::Events.into()),
        )
    };
    on_page(
        Part::Table(many()),
        &[
            "51 to 100 of 1,234",
            r#"<a class="btn" href="/events">Next: 101 to 150</a>"#,
        ],
    );
    assert!(
        both(Part::Table(many()), &SCREEN)
            .1
            .ends_with("51 to 62 of 1,234; --all")
    );
    assert!(
        both(Part::Table(many()), &ALL)
            .1
            .ends_with("51 to 100 of 1,234; --all")
    );
}

#[test]
fn what_a_reader_cannot_see_stands_right_for_a_screen_reader() {
    // no step is missing between the title of the page and the head of a part
    on_page(Part::Title("Text".into()), &["<h2>Text</h2>"]);
    // a tag can have an empty name
    let (page, _) = both(Part::Line(text("").to(Place::Kind(1)).into()), &SCREEN);
    assert_eq!(page, "<p></p>");
}

#[test]
fn a_share_is_counted_from_its_number() {
    let parts = vec![(text("Reaction"), 2_402), (text("Repost"), 1)];
    on_screen(
        Part::Table(Table::shares(["Kind", "Events"], parts, 2_403)),
        &[
            "Kind      Events   Share",
            "Reaction   2,402  99.9 %  ■■■■■■■■■■■■■■■■■■■■",
            "Repost         1  0.04 %  ■",
        ],
    );
}

#[test]
fn a_time_without_data_is_a_gap_and_no_zero() {
    on_screen(
        Part::Chart(series(vec![Some(4.0), None, Some(0.0)])),
        &["▆░▁", "14 Nov", "most 4", "░ no data"],
    );
    on_page(
        Part::Chart(series(vec![Some(4.0), None, Some(0.0)])),
        &["url(#", ">14 Nov</text>"],
    );
    on_screen(Part::Chart(series(vec![None, None])), &["░ No data"]);
    let (_, year) = both(
        Part::Chart(series(vec![Some(1_204.0); 365])),
        &Screen {
            width: 80,
            ..SCREEN
        },
    );
    assert_eq!(year.lines().next().unwrap(), "▆".repeat(72));

    let row = |name: &str| {
        (
            text(name).into(),
            "9".to_owned(),
            "+5".to_owned(),
            series(vec![Some(4.0), None, Some(9.0)]),
        )
    };
    let table = || Part::Table(Table::over_time("Count", vec![row("Relays")]));
    on_page(
        table(),
        &["<small", "No data"].map(|_| ">4<span class=\"mu\"> · 14 Nov 2026</span>"),
    );
    on_screen(
        table(),
        &[
            "Count   Now  Change            First  14 Nov",
            "Relays    9      +5  4 · 14 Nov 2026  ▃░▆",
            "░ no data",
        ],
    );

    let layers = Layers {
        start: Date::from_days(20_771),
        step: Step::Month,
        names: vec!["Notes", "Others"],
        values: vec![Some(vec![1.0, 1.0]), None, Some(vec![3.0, 1.0])],
    };
    on_screen(
        Part::Layers(layers),
        &[
            "Notes                 75.0 %  ▅░▆",
            "Others                25.0 %  ▆░▄",
            "                              Nov 2026",
            "░ no data",
        ],
    );
}

// Source of truth: a reader sees what there is, and a long time without data takes no room from it.
#[test]
fn a_drawing_begins_at_the_first_step_with_data() {
    let chart = |values| Part::Chart(series(values));
    on_screen(
        chart(vec![None, None, Some(4.0), Some(2.0)]),
        &["▆▄", "16 Nov", "most 4", "", "No data before 16 Nov 2026."],
    );
    // one step alone is a fact
    on_screen(
        chart(vec![None, Some(4.0)]),
        &["15 Nov 2026 4 up to now", "", "No data before 15 Nov 2026."],
    );
    // the counts of a table keep one time
    let row = |name: &str, values| {
        let name = text(name).into();
        (name, "9".to_owned(), String::new(), series(values))
    };
    let rows = vec![
        row("Zaps", vec![None, None, None, Some(1.0)]),
        row("Notes", vec![None, None, Some(4.0), Some(1.0)]),
    ];
    on_screen(
        Part::Table(Table::over_time("Count", rows)),
        &[
            "Count  Now            First  16 Nov",
            "Zaps     9  1 · 17 Nov 2026  ░▆",
            "Notes    9  4 · 16 Nov 2026  ▆▂",
            "░ no data",
            "",
            "No data before 16 Nov 2026.",
        ],
    );
}

#[test]
fn no_word_stands_out_of_a_drawing_or_runs_into_the_next() {
    let months = |n: usize| {
        let series = Series {
            start: Date::new(2021, 1, 1).unwrap(),
            step: Step::Month,
            values: vec![Some(1.0); n],
            ..series(vec![])
        };
        let wide = Screen {
            width: 80,
            ..SCREEN
        };
        both(Part::Chart(series), &wide)
    };
    // the last month is January
    let (page, printed) = months(73);
    assert!(page.contains(r#"<text y="12" x="100%" text-anchor="end">2027</text>"#));
    assert!(
        printed.lines().any(|line| line.ends_with("2026     2027")),
        "{printed}"
    );
    // two months do not fill the width
    assert!(months(2).0.contains(r#"viewBox="0 0 12 100""#));

    let hours = || {
        Part::Grid(Grid {
            columns: (0..24).map(|hour| hour.to_string()).collect(),
            rows: vec![("Mon".into(), vec![Dot::Amount(1.0); 24])],
        })
    };
    on_page(
        hours(),
        &[r#"<th scope="col">9</th><th scope="col"><span class="vh">10</span></th>"#],
    );
    let row = format!("Mon {}", "▆".repeat(24));
    on_screen(hours(), &[&row, "    0  3  6  9  12 15 18 21"]);
}

#[test]
fn a_grid_tells_no_data_from_nothing() {
    let grid = || {
        Part::Grid(Grid {
            columns: vec!["a".into(), "b".into(), "c".into()],
            rows: vec![
                (
                    "first".into(),
                    vec![Dot::Nothing, Dot::NoData, Dot::Amount(8.0)],
                ),
                (
                    "last".into(),
                    vec![Dot::Amount(0.0), Dot::Amount(1.0), Dot::Nothing],
                ),
            ],
        })
    };
    on_page(
        grid(),
        &[
            r#"<td class="self"></td><td class="not">no data</td><td class="g0">4</td>"#,
            r#"<td>0</td><td class="g3">1</td>"#,
        ],
    );
    on_screen(grid(), &["first  ░▆", "last  ·▁", "      a c", "░ no data"]);
    on_screen(
        Part::Grid(Grid {
            columns: vec![],
            rows: vec![],
        }),
        &[],
    );
}

#[test]
fn a_reply_stands_under_what_it_replies_to() {
    let post = |depth, here| Post {
        depth,
        by: text("Marta · 14 Nov").into(),
        text: text("Yes").into(),
        here,
    };
    on_page(
        Part::Thread(vec![post(0, false), post(9, true)]),
        &[
            r#"<li><p class="sm mu">"#,
            r#"<li class="d4" aria-current="true">"#,
        ],
    );
    on_screen(
        Part::Thread(vec![post(0, false), post(9, true)]),
        &[
            "  Marta · 14 Nov",
            "  Yes",
            "        ■ Marta · 14 Nov",
            "          Yes",
        ],
    );
}

#[test]
fn a_message_says_what_can_be_done() {
    let message = |ways, failed| {
        Part::Message(Message {
            title: "No answer".into(),
            text: vec![],
            ways,
            failed,
        })
    };
    on_page(
        message(vec![], false),
        &[r#"<div class="msg"><h2>No answer</h2></div>"#],
    );
    on_page(
        message(vec![text("Try again").to(Place::Events).into()], true),
        &[
            r#"<div class="msg err">"#,
            r#"<ul><li><a href="/events">Try again</a></li></ul>"#,
        ],
    );
    on_screen(
        message(vec![text("Try again").into()], true),
        &["No answer", "Try again"],
    );
}

#[test]
fn what_only_a_browser_can_use_is_not_printed() {
    let choice = Input::Choice(
        vec![
            ("7".into(), "7 days".into()),
            ("30".into(), "30 days".into()),
        ],
        1,
    );
    let fields = vec![
        Field {
            label: "Words",
            name: "q",
            less: false,
            input: Input::Words(HOSTILE.into()),
        },
        Field {
            label: "Since",
            name: "since",
            less: true,
            input: choice,
        },
        Field {
            label: "SQL",
            name: "sql",
            less: false,
            input: Input::Long("\nselect 1".into()),
        },
    ];
    for (part, wanted) in [
        (
            Part::Filter(fields),
            vec![
                r#"<option value="30" selected>30 days</option>"#,
                "All filters",
                "rows=\"6\">\n\nselect 1</textarea>",
            ],
        ),
        (
            Part::Filter(vec![]),
            vec![r#"<form class="filter"><button>Show</button></form>"#],
        ),
        (
            Part::Tabs(vec![
                (text("All"), 3),
                (text("Online").to(Place::Relays), 2),
            ]),
            vec![
                r#"<a aria-current="true">All <span>3</span></a><a href="/relays">Online <span>2</span></a>"#,
            ],
        ),
        (
            Part::Search(HOSTILE.into()),
            vec![r#"value="&lt;/p&gt;&lt;script&gt;"#],
        ),
        (
            Part::Line(vec![way("Compare").to(Place::Events)]),
            vec![r#"<a href="/events">Compare</a>"#],
        ),
        (
            Part::Ways(vec![text("All 214").to(Place::Events), text("None")]),
            vec![r#"<p class="more"><a href="/events">All 214</a> · None</p>"#],
        ),
    ] {
        let (page, printed) = both(part, &SCREEN);
        assert!(printed.is_empty(), "{printed}");
        wanted
            .iter()
            .for_each(|wanted| assert!(page.contains(wanted), "no {wanted} in {page}"));
    }
}

#[test]
fn a_strange_text_breaks_no_part() {
    let strange = || text(HOSTILE).to(Place::TagValue(HOSTILE.into(), HOSTILE.into()));
    let many = || text(HOSTILE.repeat(10_000));
    let table = |bit: Bit| Part::Table(Table::shares(["Kind", "Events"], vec![(bit, 1)], 1));
    for part in [
        Part::Text(Text::Prose(HOSTILE.into())),
        Part::Text(Text::Code(HOSTILE.repeat(10_000))),
        Part::Line(vec![
            strange(),
            code(HOSTILE),
            care(HOSTILE),
            sign(Sign::Was, HOSTILE),
        ]),
        Part::Facts(vec![Fact::new("Name", strange()).more(many())]),
        table(strange()),
        table(many()),
        Part::Thread(vec![Post {
            depth: 1,
            by: strange().into(),
            text: many().into(),
            here: false,
        }]),
        Part::Message(Message {
            title: HOSTILE.into(),
            text: strange().into(),
            ways: vec![many().into()],
            failed: false,
        }),
        Part::Grid(Grid {
            columns: vec![HOSTILE.into()],
            rows: vec![(HOSTILE.into(), vec![Dot::NoData])],
        }),
    ] {
        let (page, printed) = both(part, &SCREEN);
        assert!(
            !page.contains("<script") && !page.contains(['\u{1b}', '\u{202e}', '\u{2066}']),
            "{page:.300}"
        );
        assert_eq!(
            printed
                .chars()
                .find(|c| *c != '\n' && bigbrotr_core::is_hidden(*c)),
            None
        );
    }
}

#[test]
fn a_screen_without_colour_and_without_these_signs_is_ascii() {
    let parts = || {
        vec![
            Part::Line(vec![sign(Sign::Was, "gone"), care(" · late …")]),
            Part::Chart(series(vec![Some(1.0), None])),
        ]
    };
    let plain = Screen {
        ascii: true,
        ..SCREEN
    };
    let printed = screen::page(&page(parts()), &plain, None).unwrap();
    assert!(printed.is_ascii(), "{printed}");
    let colored = screen::page(
        &page(parts()),
        &Screen {
            color: true,
            ..SCREEN
        },
        None,
    )
    .unwrap();
    assert!(colored.contains("\u{1b}[33m") && colored.contains("\u{1b}[0m"));
}

// Property: a scale of shares ends at 100 %, whatever its line is. Source of truth: what a share is.
#[test]
fn a_share_is_never_above_all() {
    for values in [[1.0, 1.0], [0.5, 1.0], [0.98, 0.99], [0.0, 0.0]] {
        let series = Series {
            start: Date::new(2026, 12, 1).unwrap(),
            step: Step::Month,
            values: values.map(Some).to_vec(),
            unit: Unit::Share,
            line: true,
            open: true,
        };
        let (page, _) = both(Part::Chart(series), &SCREEN);
        let shares = page
            .split(" %</text>")
            .filter_map(|before| before.rsplit('>').next());
        let shares: Vec<f64> = shares.filter_map(|share| share.parse().ok()).collect();
        assert!(!shares.is_empty(), "{page}");
        assert!(shares.iter().all(|share| *share <= 100.0), "{shares:?}");
    }
}

// Property: a reader with a token can log out from every page and is not asked to log in, and the other way round.
// Source of truth: docs/spec/web.md#access.
#[test]
fn the_foot_knows_who_reads() {
    let page = page(vec![]);
    for has_token in [false, true] {
        let markup = html::page(&page, "style", has_token);
        markup::check(&markup);
        assert_eq!(markup.contains("Log out"), has_token);
        assert_eq!(markup.contains("Log in"), !has_token);
    }
}
