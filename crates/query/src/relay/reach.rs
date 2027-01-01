//! How far back a relay was read, from the stretches of time that its readings got through.

use bigbrotr_core::num;
use bigbrotr_core::time::Date;
use bigbrotr_pages::page::Step;
use bigbrotr_pages::relay::{NotWhole, ReadBack};
use bigbrotr_pages::shape::{Count, Course, Moved, OverTime};

use super::rows::CutShort;
use super::standing::seconds;
use crate::windows::{self, Range, cut};

const DAY: u64 = 86_400;
/// So many months that are not whole are named, the newest.
const NAMED: usize = 6;

/// `read`: a union, without what comes live. `first_event`: the oldest event of the relay.
pub(crate) fn read_back(
    read: &[Range],
    cut_short: &[CutShort],
    first_event: Option<u64>,
    live_since: Option<u64>,
    refused_at: Option<u64>,
    now: u64,
) -> ReadBack {
    let live = live_since.map(|since| (since, now));
    let read = windows::union(read.iter().copied().chain(live));
    let oldest = read.first().map(|(from, _)| *from);
    // a relay that was asked for everything has nothing before its first event
    let to = oldest.and_then(|from| Some(from.max(first_event?)));
    let is_first_event = oldest
        .zip(first_event)
        .is_some_and(|(from, first)| from <= first);
    let mut months = Vec::new();
    if let Some(to) = to {
        let mut month = month_of(to);
        while start(month) < now {
            let next = month.next_month();
            let asked = (start(month).max(to), start(next).min(now));
            months.push((month, asked));
            month = next;
        }
    }
    let share = |asked: Range| {
        let all = asked.1.saturating_sub(asked.0).max(1);
        num::float(windows::seconds(&cut(&read, asked))) / num::float(all)
    };
    let shares: Vec<f64> = months.iter().map(|(_, asked)| share(*asked)).collect();
    // the month that is not over is read as it goes on
    let ended = months.iter().zip(&shares).rev().skip(1);
    let not_whole = ended.filter(|(_, share)| **share < 1.0).take(NAMED);
    let not_whole = not_whole.map(|((month, asked), share)| {
        let last = cut_short
            .iter()
            .find(|(_, from, back_to, _)| *from < asked.1 && *back_to > asked.0);
        NotWhole {
            month: start(*month),
            share: *share,
            last_reading_at: last.map(|(at_ms, ..)| seconds(*at_ms)),
            words: last
                .map_or("", |(.., reason)| why_cut_short(reason))
                .to_owned(),
        }
    });
    ReadBack {
        to,
        is_first_event,
        not_whole: not_whole.collect(),
        by_month: months.first().zip(to).map(|((first, _), to)| OverTime {
            start: *first,
            step: Step::Month,
            open: true,
            counts: vec![Course {
                count: Count::share("read", "Read"),
                now: Some(Moved {
                    now: share((to, now)),
                    before: None,
                }),
                values: shares.iter().copied().map(Some).collect(),
            }],
            read_from: None,
        }),
        live_since,
        refused_at,
    }
}

fn month_of(at: u64) -> Date {
    Date::from_days(i64::try_from(at / DAY).unwrap_or(0)).month_start()
}

fn start(month: Date) -> u64 {
    u64::try_from(month.days()).unwrap_or(0).saturating_mul(DAY)
}

/// Why a reading did not get to its end.
fn why_cut_short(reason: &str) -> &'static str {
    match reason {
        "connection-lost" => "the connection was lost",
        "no-answer" | "timeout" => "no answer",
        "gave-nothing" => "the relay gave nothing",
        "too-old" => "the relay does not go back so far",
        "too-large" => "an answer was too large",
        "bad-events" => "too many events that are not valid",
        "turn-ended" => "its time was over, it goes on later",
        "our-limit" => "a limit of this installation",
        "program-stopped" => "this installation was stopped",
        "lost-in-restore" => "lost when a backup was restored",
        "auth-required" | "restricted" | "http-401" => "the relay asked for auth",
        "payment-required" | "http-402" => "the relay asked for payment",
        "rate-limited" | "http-429" | "http-503" => "too many requests, says the relay",
        "blocked" | "http-403" | "http-451" => "the relay refused us",
        _ => "the relay closed it",
    }
}
