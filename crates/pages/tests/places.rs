//! What holds for every place in every state.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod markup;
mod states;

use std::collections::BTreeSet;

use bigbrotr_pages::filter::{Asked, Choice};
use bigbrotr_pages::page::Section;
use bigbrotr_pages::text::Screen;
use bigbrotr_pages::{
    changes, compare, data, event, events, groups, html, installation, kind, kinds, overview,
    pubkey, pubkeys, relay, relays, search, statistics, tag, tags, text,
};
use serde_json::Value;

fn sections(state: &states::Made) -> impl Iterator<Item = &Section> {
    let sections = state.page.sections();
    sections.filter(|section| !section.name.is_empty())
}

/// The first screen and each section alone.
fn screens(state: &states::Made, screen: &Screen) -> Vec<String> {
    let only = sections(state).map(|section| Some(section.id));
    let only = [None].into_iter().chain(only);
    only.map(|only| text::page(&state.page, screen, only).unwrap())
        .collect()
}

const SCREEN: Screen = Screen {
    width: 80,
    color: false,
    ascii: false,
    all: false,
};

#[test]
fn a_section_has_an_address_of_its_own_and_names_its_list_in_the_json() {
    for state in states::every_place() {
        let mut ids: Vec<&str> = sections(&state).map(|section| section.id).collect();
        ids.sort_unstable();
        ids.windows(2)
            .for_each(|two| assert_ne!(two[0], two[1], "{}", state.name));
        for section in sections(&state).filter(|section| !section.list.is_empty()) {
            let rows = state
                .json
                .pointer(&format!("/{}", section.list.replace('.', "/")));
            let rows = rows.unwrap_or_else(|| panic!("{}: no {}", state.name, section.list));
            let is_list = rows.is_array() || rows["rows"].is_array();
            assert!(is_list, "{}: {}", state.name, section.list);
            let file = (state.file)(&section.list);
            let file = file.unwrap_or_else(|| panic!("{}: {}", state.name, section.list));
            let rows = rows.as_array().or(rows["rows"].as_array()).unwrap();
            // the rows of a tag have no names, so no head stands over them
            let lines = file.lines().count();
            let has_rows = (rows.len()..=rows.len() + 1).contains(&lines);
            assert!(has_rows, "{}: {file}", state.name);
        }
    }
}

/// The terminal makes its options from `SECTIONS`, and the page decides which sections there are.
#[test]
fn the_sections_of_a_place_are_the_ones_that_it_names() {
    let places = [
        ("event", event::SECTIONS),
        ("events", events::SECTIONS),
        ("relay", relay::SECTIONS),
        ("relays", relays::SECTIONS),
        ("installation", installation::SECTIONS),
        ("overview", overview::SECTIONS),
        ("changes", changes::SECTIONS),
        ("compare", compare::SECTIONS),
        ("groups", groups::SECTIONS),
        ("kinds", kinds::SECTIONS),
        ("kind", kind::SECTIONS),
        ("pubkeys", pubkeys::SECTIONS),
        ("pubkey", pubkey::SECTIONS),
        ("tags", tags::SECTIONS),
        ("tag", tag::SECTIONS),
        ("value", tag::SECTIONS_OF_A_VALUE),
        ("search", search::SECTIONS),
        ("statistics", statistics::SECTIONS_OF_ALL),
        ("data", data::SECTIONS),
    ];
    for (place, named) in places {
        let states = states::every_place().into_iter();
        let states = states.filter(|state| match state.name {
            "tag-value" => place == "value",
            name => name.split('-').next() == Some(place),
        });
        let mut seen = BTreeSet::new();
        for state in states {
            // what one can type stands on the first screen, and is no option
            let parts = sections(&state).filter(|one| one.id != "what-to-type");
            for section in parts {
                let list = named.iter().find(|(id, _)| *id == section.id);
                let (id, list) = list.unwrap_or_else(|| panic!("{}: {}", state.name, section.id));
                // how many they are, in place of the events
                let counted = state.name == "events-counted" && section.list == "counted";
                assert!(
                    section.list.is_empty() || section.list == *list || counted,
                    "{}: {id}",
                    state.name
                );
                seen.insert(*id);
            }
        }
        let named: BTreeSet<&str> = named.iter().map(|(id, _)| *id).collect();
        assert_eq!(seen, named, "{place}");
    }
}

#[test]
fn a_page_is_a_whole_document_and_a_screen_has_80_columns() {
    let whole = Screen {
        all: true,
        ..SCREEN
    };
    for state in states::every_place() {
        markup::check(&html::page(&state.page, "style", false));
        // a stranger's address of 200 characters stands on a line of its own
        for printed in [&SCREEN, &whole]
            .into_iter()
            .flat_map(|on| screens(&state, on))
        {
            let long = printed.lines().find(|line| line.chars().count() > 80);
            assert!(
                long.is_none() || state.name == "event-hostile",
                "{}: {long:?}",
                state.name
            );
        }
    }
}

/// The list of the product decides which lines there are, not what an answer found.
#[test]
fn each_statistic_is_a_line_with_its_link_whatever_is_known_of_it() {
    for state in states::every_place() {
        if !["statistics", "statistics-small"].contains(&state.name) {
            continue;
        }
        let page = html::page(&state.page, "style", false);
        assert_eq!(statistics::words().count(), 17);
        for word in statistics::words() {
            let address = match word {
                "groups-of-relays" => "/groups-of-relays".to_owned(),
                word => format!("/statistic/{word}"),
            };
            let link = format!("href=\"{address}\"");
            assert!(page.contains(&link), "{}: {word}", state.name);
            for list in ["/statistics", "/over_time/now"] {
                let in_json = state.json.pointer(list).and_then(|list| list.get(word));
                assert!(in_json.is_some(), "{}: {list} {word}", state.name);
            }
        }
    }
}

/// `OBSERVATORY.md`: what Nostr names has the name of Nostr, and a page gives no verdict.
#[test]
fn a_page_says_the_words_of_nostr() {
    const NEVER: [&str; 14] = [
        "user", "users", "person", "people", "account", "post", "posts", "message", "messages",
        "app", "login", "down", "topic", "sync",
    ];
    /// Where the word is a name of a NIP or the word itself.
    const NAMES: [&str; 15] = [
        // of an author
        "one person who mended",
        "i will post",
        "login-link",
        "log in at /login",
        "login link",
        "clickhouse_user",
        "user metadata",
        "direct message",
        "direct messages",
        "max message length",
        "chat message",
        "channel message",
        "user status",
        "user emoji",
        "user trusted",
    ];
    for state in states::every_place()
        .iter()
        .filter(|state| state.name != "event-hostile")
    {
        let printed = screens(state, &SCREEN).concat()
            + &markup::text(&html::page(&state.page, "style", false));
        let printed = printed
            .to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let printed = NAMES
            .iter()
            .fold(printed, |text, name| text.replace(name, ""));
        let mut words = printed.split(|c: char| !c.is_alphanumeric());
        let found = words.find(|word| NEVER.contains(word));
        assert_eq!(found, None, "{}", state.name);
    }
}

// Property: a link to a list asks it only for what the place takes, so no link of a page ends in an error.
#[test]
fn a_link_asks_only_what_its_place_takes() {
    let of = |place: &str| -> Option<&[Choice]> {
        Some(match place {
            "changes" => &changes::CHOICES,
            "compare" => &compare::CHOICES,
            "groups" => &groups::CHOICES,
            "kind" => &kind::CHOICES,
            "kinds" => &kinds::CHOICES,
            "pubkey" => &pubkey::CHOICES,
            "pubkeys" => &pubkeys::CHOICES,
            "relay" => &relay::CHOICES,
            "relays" => &relays::CHOICES,
            "statistics" => &statistics::CHOICES,
            "tag" => &tag::CHOICES,
            "tags" => &tags::CHOICES,
            _ => return None,
        })
    };
    let mut seen = 0;
    for state in states::every_place() {
        let page = html::page(&state.page, "style", false);
        for link in page.split("href=\"/").skip(1) {
            let address = link.split(['"', '#']).next().unwrap();
            let Some((path, asked)) = address.split_once('?') else {
                continue;
            };
            let Some(choices) = of(path.split('/').next().unwrap()) else {
                continue;
            };
            for one in asked.split("&amp;") {
                let name = one.split('=').next().unwrap();
                let is_known = ["after", "limit", "list", "format"].contains(&name)
                    || choices.iter().any(|choice| choice.name == name);
                assert!(is_known, "{}: {address}", state.name);
                seen += 1;
            }
        }
    }
    assert!(seen > 10, "{seen}");
}

// Property: the rows behind the first ones are one link away, the same choice of the reader with them.
// Source of truth: the `next` of the list, docs/spec/api.md.
#[test]
fn a_long_list_of_a_relay_goes_on_page_after_page() {
    let mut one = states::relay::many();
    one.asked = Asked(vec![("type", "live".into()), ("after", "c0".into())]);
    let page = html::page(&relay::page(&one), "style", false);
    for (list, rows) in [
        ("checks", 3),
        ("versions", one.versions.unwrap().rows.len()),
    ] {
        let next = format!("?type=live&amp;after=c{rows}#{list}\"");
        assert!(page.contains(&next), "{next}");
    }
}

// Property: before the first count a page has one sentence that says when it is made, and no block, number or day to
// choose that waits for it; what is known without the count stays. Source of truth: the answers with `counted_to` null.
#[test]
fn before_the_first_count_one_sentence_stands_for_all_that_waits() {
    let mut seen = Vec::new();
    for state in states::every_place() {
        // the page of the installation says it in the line of the statistics
        if state.json.get("counted_to") != Some(&Value::Null) || state.name.starts_with("install") {
            continue;
        }
        let page = html::page(&state.page, "style", false);
        let printed = screens(&state, &SCREEN)[0].clone();
        for shown in [&page, &printed] {
            assert_eq!(
                shown.matches("Nothing is counted yet").count(),
                1,
                "{}",
                state.name
            );
            assert!(!shown.contains("No data"), "{}: {shown}", state.name);
        }
        assert!(!page.contains("name=\"as_of\""), "{}", state.name);
        assert!(!page.contains("class=\"axis\""), "{}", state.name);
        seen.push((state.name, page));
    }
    assert!(seen.len() > 7, "{}", seen.len());
    let page = |name: &str| &seen.iter().find(|(of, _)| *of == name).unwrap().1;
    assert!(page("kind-uncounted").contains("NIP-10"));
    assert!(page("statistics-small").contains("/statistic/copies-per-event"));
}

// Property: where the address of its own relay is not known, the installation and the guide say that the relay is on and
// which setting gives the address, and never that there is no relay. Source of truth: the two answers with no address.
#[test]
fn a_relay_with_no_address_is_still_a_relay() {
    let all = states::every_place();
    for name in ["installation-no-address", "guide-no-address"] {
        let state = all.iter().find(|state| state.name == name).unwrap();
        let printed = screens(state, &SCREEN).concat();
        assert!(printed.contains("[serve]"), "{name}: {printed}");
        assert!(!printed.contains("is no relay"), "{name}: {printed}");
    }
}

// Property: with a list of relays by hand the place promises no try to the addresses that nobody asks, and says so in one
// line in place of the table, in the browser and in the terminal. Source of truth: a list in `collect.relays` is all that
// is asked.
#[test]
fn a_list_by_hand_promises_nothing_to_the_others() {
    let said = "Only the relays listed in the settings are asked. 722 other addresses are known.";
    let all = states::every_place();
    for (name, is_listed) in [("relays-only-listed", true), ("relays", false)] {
        let state = all.iter().find(|state| state.name == name).unwrap();
        for text in [
            html::page(&state.page, "style", false),
            screens(state, &SCREEN).concat(),
        ] {
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            assert_eq!(text.contains(said), is_listed, "{name}: {text}");
            assert_eq!(text.contains("the first try"), !is_listed, "{name}: {text}");
        }
    }
}
