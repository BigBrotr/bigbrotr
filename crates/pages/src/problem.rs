//! Pages that say one thing: log in, no such page, a failure, no data now.

use bigbrotr_core::{is_command, typed};
use schemars::JsonSchema;
use serde::Serialize;

use crate::events;
use crate::page::{AsOf, Fact, Message, Page, Part, Section, Text, code, text};
use crate::say;
use crate::to::Place;

/// The one form of a problem, on every route: `{"problem": "failed", "number": "7f3a-20c1"}`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
#[serde(tag = "problem", rename_all = "snake_case")]
pub enum Problem {
    /// Only somebody who logged in can read this.
    LogIn,
    /// The token is not one of this installation.
    WrongToken,
    NoSuchPage,
    /// No event is this one here, and those written before this second are not kept.
    EventNotKept {
        before: u64,
    },
    /// The question is not in a form that this place takes.
    NotUnderstood {
        why: String,
    },
    /// More questions than one reader can have.
    TooMany {
        wait_s: u64,
    },
    /// The question is right, and something holds its answer: what, in the words of the problem itself.
    NoAnswer {
        title: String,
        why: String,
        next: Vec<String>,
    },
    /// Ours. The operator finds it by its number.
    Failed {
        number: String,
    },
    /// The database did not answer, or not in time.
    NoDatabase {
        as_of: u64,
        since: Option<u64>,
        live_relays: Option<u64>,
        events_waiting: Option<u64>,
    },
}

pub fn page(problem: &Problem) -> Page {
    let ways = |places: &[(&str, Place)]| {
        let way = |(name, place): &(&str, Place)| text(*name).to(place.clone()).into();
        places.iter().map(way).collect::<Vec<_>>()
    };
    let overview = ("Overview", Place::Overview);
    let message = |title: &str, words: String, failed, places: &[(&str, Place)]| {
        Part::Message(Message {
            title: title.to_owned(),
            text: text(words).into(),
            ways: ways(places),
            failed,
        })
    };
    let (title, parts) = match problem {
        Problem::LogIn | Problem::WrongToken => {
            let mut parts = vec![Part::Login];
            if matches!(problem, Problem::WrongToken) {
                let words = "This installation does not know it, or it was taken away.".to_owned();
                parts.insert(0, message("The token is not right", words, true, &[]));
            }
            parts.push(Part::Line(vec![
                text("The operator of this installation gives you the token. "),
                code(typed("bigbrotr login-link")),
                text(" prints a link that logs in."),
            ]));
            ("Log in", parts)
        }
        Problem::NoSuchPage => {
            let places = [
                overview,
                ("Statistics", Place::Statistics),
                ("Data", Place::Data),
            ];
            let words =
                "An address can have a mistake, or a place has another name now.".to_owned();
            (
                "No such page",
                vec![message("Nothing is at this address", words, false, &places)],
            )
        }
        Problem::EventNotKept { before } => (
            "Not found",
            vec![message(
                "This event is not here",
                format!(
                    "A relay that was not read yet can have it. {}",
                    events::older(*before)
                ),
                false,
                &[("Events", Place::Events), overview],
            )],
        ),
        Problem::NotUnderstood { why } => (
            "Not understood",
            vec![message(
                "This question has a mistake",
                why.clone(),
                false,
                &[("Guide", Place::Guide)],
            )],
        ),
        Problem::TooMany { wait_s } => {
            let words = format!("Ask again in {}.", say::span(wait_s * 1000));
            (
                "Too many questions",
                vec![message(
                    "This installation has a limit for each reader",
                    words,
                    false,
                    &[],
                )],
            )
        }
        Problem::NoAnswer { title, why, next } => {
            let (commands, words): (Vec<&str>, Vec<&str>) = next
                .iter()
                .map(String::as_str)
                .partition(|step| is_command(step));
            // some problems have no more to say than their name
            let why = Some(why.as_str()).filter(|why| !why.eq_ignore_ascii_case(title));
            let words = why.into_iter().chain(words);
            let words: Vec<String> = words.map(|one| format!("{}.", say::capital(one))).collect();
            let mut parts = vec![message(title, words.join(" "), false, &[overview])];
            if !commands.is_empty() {
                parts.push(Part::Text(Text::Code(typed(&commands.join("\n")))));
            }
            ("No answer", parts)
        }
        Problem::Failed { number } => {
            let words = "The operator of this installation can find it by this number.".to_owned();
            (
                "This page failed",
                vec![message(
                    &format!("Error {number}"),
                    words,
                    true,
                    &[("Try again", Place::Here), overview],
                )],
            )
        }
        Problem::NoDatabase {
            as_of,
            since,
            live_relays,
            events_waiting,
        } => {
            let words = since.map_or("The database did not answer in time.".to_owned(), |since| {
                format!(
                    "No answer from the database since {} UTC, {}.",
                    say::minute(since, *as_of),
                    say::ago(since, *as_of)
                )
            });
            let facts = vec![
                Fact::of("Live", *live_relays, |n| {
                    Fact::new("Live", say::many(n, "relay", "relays"))
                }),
                Fact::of("Waiting to be stored", *events_waiting, |n| {
                    Fact::new("Waiting to be stored", say::many(n, "event", "events"))
                }),
            ];
            (
                "No data now",
                vec![
                    message("The pages wait", words, true, &[]),
                    Part::Facts(facts),
                ],
            )
        }
    };
    let to = if title == "Log in" {
        Place::Login
    } else {
        Place::Here
    };
    Page {
        to: to.into(),
        title: text(title).into(),
        about: vec![],
        as_of: AsOf::Now,
        rows: vec![vec![Section::first(parts)]],
        groups: vec![],
    }
}
