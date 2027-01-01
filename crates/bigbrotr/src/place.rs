//! The commands of the places of `bigbrotr-pages`: the question of the address in options, its answer on a terminal as the
//! page, in a pipe as the rows of its list, and with `--json` whole.

use std::time::Duration;

use bigbrotr_core::clock;
use bigbrotr_core::doc::ProblemField;
use bigbrotr_core::filter::Filter;
use bigbrotr_core::nip19::{EVENT_FORMS, Input, decode};
use bigbrotr_core::time::Axis;
use bigbrotr_pages::events::{self, Events, Row};
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::page::Page;
use bigbrotr_pages::text::{self, Screen};
use bigbrotr_pages::{event, lists};
use bigbrotr_query::{Budget, EventAsked, ReadError, invalid};
use serde::Serialize;
use serde_json::Value;

use crate::cli::place::{EventArgs, EventsArgs};
use crate::cli::{Failure, Global, Out, Style, json_line};
use crate::read::with_core;
use crate::render::inert::inert;

/// How often `--follow` asks for what came since (start value).
const AGAIN: Duration = Duration::from_secs(1);
/// The rows of one page of `--follow` and of `--all`.
const MOST: u16 = 500;

/// `event REF`: one event and where it is.
pub(crate) fn event(args: &EventArgs, global: &Global, out: &Out) -> u8 {
    let input = match reference(&args.reference) {
        Ok(input) => input,
        Err(failure) => return failure.print(out),
    };
    let asked = EventAsked {
        at_ms: args
            .at
            .map(|at| i64::try_from(at.resolve(Axis::Clock, clock::now_ms())).unwrap_or(i64::MAX)),
        every_relay: args.all_relays,
        list: args.section().map(str::to_owned),
        after: args.after.clone(),
        limit: if args.all { MOST } else { args.limit },
        ..EventAsked::default()
    };
    with_core(&crate::file_to_read(global).0, out, async |core| {
        let answer = core.event(&input, &asked, Budget::OPERATOR).await;
        let answer = answer.map_err(|e| Failure::read(&e))?;
        if args.signed {
            return json_line(&answer.event)
                .map(|line| out.raw(&line))
                .map_err(internal);
        }
        let page = match args.all_relays {
            true => event::all_relays(&answer, None),
            false => event::page(&answer),
        };
        Ok(show(out, &answer, &page, args.section(), args.all))
    })
}

/// The reference of `event`. The reason of a refusal never holds the input: it can be a secret key
/// (docs/spec/security.md#output).
fn reference(text: &str) -> Result<Input, Failure> {
    let reason = match decode(text.trim()) {
        Ok(Input::Author(_)) => "the reference names a pubkey, not an event".to_owned(),
        Ok(input) => return Ok(input),
        Err(bad) => bad.words(text.trim(), EVENT_FORMS),
    };
    Err(Failure::usage(
        "the event reference is not valid".into(),
        reason,
        vec!["write the event as hex, note1…, nevent1…, naddr1… or kind:pubkey:d".into()],
    ))
}

/// `events`: the events of a filter, or how many they are, or those that come.
pub(crate) fn events(args: &EventsArgs, global: &Global, out: &Out) -> u8 {
    let filter = match args.filter.as_deref().map(whole).transpose() {
        Ok(filter) => filter,
        Err(e) => return Failure::read(&e).print(out),
    };
    with_core(&crate::file_to_read(global).0, out, async |core| {
        let read = async |after: Option<String>, limit| {
            let mut asked = args.asked();
            asked.extend(after.map(|after| ("after", after)));
            let answer = core.all_events(Asked(asked), filter.clone(), limit, Budget::OPERATOR);
            answer.await.map_err(|e| Failure::read(&e))
        };
        if args.follow {
            return follow(out, async |after| read(after, MOST).await).await;
        }
        let limit = match (args.limit, args.all) {
            (Some(limit), _) => limit,
            (None, true) => MOST,
            (None, false) => 20,
        };
        let mut after = args.after.clone();
        let mut is_first = true;
        loop {
            let answer = read(after, limit).await?;
            after = answer.events.next.clone();
            let page = match is_first {
                true => events::page(&answer),
                false => events::rows(&answer),
            };
            let list = match answer.counted {
                Some(_) => "counted",
                None => "events",
            };
            let code = match (out.json(), out.style().tty) {
                (false, false) => out.raw(&rows(&answer, list, is_first)?),
                _ => show(out, &answer, &page, None, args.all),
            };
            // what came has always a place to go on from: an empty page is the end of now
            let is_over = after.is_none() || answer.events.rows.is_empty() && args.is_by_arrival();
            if code != 0 || !args.all || is_over {
                return Ok(code);
            }
            is_first = false;
        }
    })
}

/// A whole filter of NIP-01.
fn whole(json: &str) -> Result<Filter, ReadError> {
    let wrong = || {
        let reason = "not one JSON object, a filter of NIP-01".to_owned();
        invalid(vec![ProblemField::new("filter", reason)])
    };
    let filter = serde_json::from_str(json).map_err(|_| wrong())?;
    Filter::nostr(&filter).map_err(invalid)
}

/// The events that come from now on, until the reader goes.
async fn follow(
    out: &Out,
    read: impl AsyncFn(Option<String>) -> Result<Events, Failure>,
) -> Result<u8, Failure> {
    let mut after = None;
    let mut is_first = true;
    loop {
        let answer = read(after).await?;
        after = answer.events.next.clone();
        if answer.events.rows.is_empty() {
            tokio::time::sleep(AGAIN).await;
            continue;
        }
        let code = if out.json() {
            let lines: Result<Vec<String>, _> =
                answer.events.rows.iter().map(json_line::<Row>).collect();
            out.raw(&lines.map_err(internal)?.concat())
        } else if out.style().tty {
            let screen = screen(out.style(), true);
            let text = text::page(&events::rows(&answer), &screen, Some("events"));
            out.printed(text.unwrap_or_default())
        } else {
            out.raw(&rows(&answer, "events", is_first)?)
        };
        if code != 0 {
            return Ok(code);
        }
        is_first = false;
    }
}

fn internal(e: impl std::fmt::Display) -> Failure {
    Failure::internal("the answer cannot be written".into(), e.to_string())
}

/// `answer` whole with `--json`, else its `page`, or the one section of it that was asked for.
fn show<A: Serialize>(out: &Out, answer: &A, page: &Page, only: Option<&str>, all: bool) -> u8 {
    out.document(answer, |style| {
        text::page(page, &screen(style, all), only).unwrap_or_default()
    })
}

fn screen(style: &Style, all: bool) -> Screen {
    Screen {
        width: style.width,
        color: style.color,
        ascii: false,
        all,
    }
}

/// Each text with its controls and hidden characters written out: none breaks a line or moves a cursor.
fn harmless(value: &mut Value) {
    match value {
        Value::String(text) => *text = inert(text),
        Value::Array(all) => all.iter_mut().for_each(harmless),
        Value::Object(all) => all.values_mut().for_each(harmless),
        _ => {}
    }
}

/// The rows of a list for the next program: one line each, with tabs between the columns.
fn rows(answer: &Events, list: &str, with_names: bool) -> Result<String, Failure> {
    let list = lists::find::<Events>(list).unwrap_or_default();
    let mut answer = serde_json::to_value(answer).map_err(internal)?;
    harmless(&mut answer);
    let file = lists::file(&answer, &list, '\t').map_err(internal)?;
    let lines = file.lines().skip(usize::from(!with_names));
    Ok(lines.map(|line| format!("{line}\n")).collect())
}
