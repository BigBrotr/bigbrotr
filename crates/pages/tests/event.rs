//! The event in each of its states, as page, as screen and as JSON.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod markup;
mod states;

use bigbrotr_pages::page::{Page, Section};
use bigbrotr_pages::text::Screen;
use bigbrotr_pages::{data, event, html, say, text};
use serde_json::Value;

const SCREEN: Screen = Screen {
    width: 80,
    color: false,
    ascii: false,
    all: false,
};

fn sections(page: &Page) -> impl Iterator<Item = &Section> {
    page.rows
        .iter()
        .flatten()
        .filter(|section| !section.name.is_empty())
}

fn screen(page: &Page, only: Option<&str>) -> String {
    text::page(page, &SCREEN, only).unwrap()
}

#[test]
fn page_screen_and_json_have_the_same_numbers() {
    for (name, event) in states::all() {
        let page = event::page(&event);
        let markup = html::page(&page, "style");
        let all = sections(&page).map(|section| screen(&page, Some(section.id)));
        let screens = screen(&page, None) + &all.collect::<String>();
        let json: Value = serde_json::to_value(&event).unwrap();
        let mut numbers: Vec<&Value> = json["copies"]
            .as_object()
            .into_iter()
            .flat_map(|states| states.values())
            .collect();
        numbers.extend(
            [
                "/cited_by/events",
                "/cited_by/pubkeys",
                "/versions/total",
                "/relay_list/relays",
            ]
            .iter()
            .filter_map(|path| json.pointer(path)),
        );
        for number in numbers
            .into_iter()
            .filter_map(Value::as_u64)
            .filter(|n| *n > 0)
        {
            let number = say::count(number);
            let is_there = |text: &str| {
                text.split(|c: char| !c.is_ascii_digit() && c != ',')
                    .any(|word| word == number)
            };
            assert!(
                is_there(&markup::text(&markup)),
                "{name}: {number} on the page"
            );
            assert!(is_there(&screens), "{name}: {number} on the screen");
        }
    }
}

#[test]
fn a_section_names_its_list_in_the_json() {
    let lists = data::lists::<event::Event>();
    for (name, event) in states::all() {
        for section in sections(&event::page(&event)).filter(|section| !section.list.is_empty()) {
            let is_there = lists.iter().any(|(list, _)| list == section.list);
            assert!(is_there, "{name}: {}", section.list);
        }
    }
}

#[test]
fn a_list_is_a_file_with_a_row_for_each_thing() {
    let (_, event) = states::all()
        .into_iter()
        .find(|(name, _)| *name == "event")
        .unwrap();
    let lists = data::lists::<event::Event>();
    let file = |name: &str| {
        let list = lists.iter().find(|(list, _)| list == name).unwrap();
        data::file(&event, list, ',').unwrap()
    };
    assert_eq!(
        file("cited_by.kinds"),
        "\"kind\",\"events\"\r\n7,2402\r\n6,388\r\n9735,61\r\n1,53\r\n"
    );
    let thread = file("thread");
    assert!(thread.starts_with(
        "\"depth\",\"id\",\"event.pubkey\",\"event.created_at\",\"event.text\"\r\n0,"
    ));
    assert!(file("event.tags").starts_with("\""));
    assert!(
        file("versions").ends_with("\"tags\"\r\n"),
        "no data: the names stand alone"
    );

    let alone = data::json(&event, "cited_by.kinds").unwrap();
    assert_eq!(alone["cited_by.kinds"][0]["kind"], 7);
    assert_eq!(alone["as_of"], event.as_of);
}

#[test]
fn the_relays_of_an_event_are_shown_by_state() {
    for (name, event) in states::all() {
        for state in [None].into_iter().chain(event::ALL.map(Some)) {
            let page = event::all_relays(&event, state);
            let html = html::page(&page, "style");
            let shown = event.relays.as_ref().map_or(0, |list| list.rows.len());
            assert_eq!(
                html.matches("<tr").count(),
                if shown == 0 { 0 } else { shown + 1 },
                "{name}"
            );
            let here = state.map_or(0, |_| 1);
            let tabs = html.split("<nav class=\"tabs\"").nth(1);
            let tabs = tabs.map_or("", |rest| rest.split("</nav>").next().unwrap());
            assert!(tabs.matches("aria-current").count() <= here, "{name}");
        }
    }
}

#[test]
fn a_block_without_data_says_so_and_the_others_stand() {
    let page = event::page(&states::without_data());
    let ids: Vec<&str> = sections(&page).map(|section| section.id).collect();
    assert_eq!(ids, ["relays", "thread", "cited-by", "signed"]);
    for id in ["relays", "thread", "cited-by"] {
        assert!(screen(&page, Some(id)).contains("░ No data"), "{id}");
    }
    let first = screen(&page, None);
    assert!(
        first.contains("Took the early ferry") && !first.contains(" 0 "),
        "{first}"
    );
    assert!(html::page(&page, "style").contains(r#"<span class="unk">No data</span>"#));
}

#[test]
fn what_strangers_wrote_is_text_and_nothing_else() {
    let event = states::hostile();
    let page = event::page(&event);
    let markup = html::page(&page, "style");
    markup::check(&markup);
    assert!(!markup.contains("<script") && !markup.contains(['\u{1b}', '\u{202e}', '\u{2066}']));
    for only in [None]
        .into_iter()
        .chain(sections(&page).map(|section| Some(section.id)))
    {
        let printed = screen(&page, only);
        let hidden = printed
            .chars()
            .find(|c| *c != '\n' && bigbrotr_core::is_hidden(*c));
        assert_eq!(hidden, None, "{only:?}");
    }
}

#[test]
fn every_state_is_a_whole_document_and_fits_80_columns() {
    for (name, event) in states::all()
        .into_iter()
        .filter(|(name, _)| *name != "event-hostile")
    {
        let page = event::page(&event);
        markup::check(&html::page(&page, "style"));
        for only in [None]
            .into_iter()
            .chain(sections(&page).map(|section| Some(section.id)))
        {
            let printed = screen(&page, only);
            let long = printed.lines().find(|line| line.chars().count() > 80);
            assert_eq!(long, None, "{name} {only:?}");
        }
    }
}

#[test]
fn a_text_of_500_kb_opens_whole_on_the_page_and_shows_its_start_on_the_screen() {
    for content in ["x".repeat(500_000), "a word and a word\n".repeat(28_000)] {
        let event = states::plain("Marta Quill", 1, 1_794_647_560, &content);
        let page = event::page(&event);
        assert!(
            markup::text(&html::page(&page, "style"))
                .matches(['x', 'w'])
                .count()
                >= 56_000
        );
        assert!(screen(&page, None).lines().count() < 60);
        let whole = text::page(
            &page,
            &Screen {
                all: true,
                ..SCREEN
            },
            None,
        )
        .unwrap();
        assert!(whole.matches(['x', 'w']).count() >= 56_000);
    }
}
