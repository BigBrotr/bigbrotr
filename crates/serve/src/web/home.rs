//! The home: the universal box, what this installation has now, and the ways into it. Each number is a field of one
//! document; the page computes none.

use std::sync::Arc;

use askama::Template;
use axum::extract::State;
use bigbrotr_core::clock;
use bigbrotr_core::doc::{
    CollectionRole, RelayCountsDoc, RelayScope, RelaysBy, RoleState, Seen, Sightings, StatusDoc,
};
use bigbrotr_query::{KindsSoFar, ReadError, RelayFilter};

use super::blocks::{Notice, Source, Tile, Tiles, failed};
use super::fmt::{self, To};
use super::go;
use super::head::{Context, Share, Visit};
use super::html::Html;
use super::page::{Page, Place};
use super::relay_cells as cells;
use crate::http::params::Params;
use crate::http::{App, Problem};

pub(super) const PATH: &str = "/";
const TITLE: &str = "The Nostr network as this installation sees it";

/// The pages that the home leads to at its end.
const WAYS: [Place; 4] = [Place::Relays, Place::Coverage, Place::Ranking, Place::About];
/// The largest kinds that the page names.
const KINDS: usize = 5;

pub(super) async fn home(
    visit: Visit,
    State(app): State<Arc<App>>,
    p: Params,
) -> Result<Html, Problem> {
    p.done()?;
    let (q, budget) = (visit.query(), visit.budget());
    let roles = q.collection().await?.roles;
    let collects = roles.contains(&CollectionRole::Collect);
    let relays = RelayFilter::default();
    let up = q.relay_counts(&relays, RelaysBy::Health, budget);
    let (up, kinds) = visit.both(up, q.largest_kinds(KINDS, budget)).await;
    let (status, sightings) = tokio::join!(app.installation.status(), q.sightings());
    let mut known = Known {
        collects,
        only_checks: !collects && roles.contains(&CollectionRole::Census),
        // a status that cannot be read takes no page away
        status: status.ok(),
        sightings: Some(sightings),
        ..Known::default()
    };
    known.up = known.unless_failed("The relays that are up", up);
    known.kinds = match kinds {
        Err(ReadError::QueryTooBroad { .. }) => None,
        read => known.unless_failed("The largest kinds", read),
    };
    Ok(Html::of(&HomePage::new(
        visit.page(TITLE),
        &known,
        clock::now_ms(),
    )))
}

/// What the documents say.
#[derive(Default)]
struct Known {
    collects: bool,
    /// The census runs, and no collect: what is here is of the relays alone.
    only_checks: bool,
    up: Option<RelayCountsDoc>,
    status: Option<StatusDoc>,
    sightings: Option<Sightings>,
    kinds: Option<KindsSoFar>,
    /// A notice for each block whose read failed.
    failed: Vec<Html>,
}

impl Known {
    /// The document of one block, or `None` for one that is not there: its notice says why where the read failed.
    fn unless_failed<T>(&mut self, of: &str, read: Result<T, ReadError>) -> Option<T> {
        match read {
            Ok(doc) => Some(doc),
            Err(ReadError::NotFound { .. }) => None,
            Err(e) => {
                self.failed.push(failed(Some(of), &e));
                None
            }
        }
    }

    fn seen(&self) -> Option<&Seen> {
        self.status.as_ref()?.seen.as_ref()
    }

    /// The events that the record has got, from relays and imports; none where it has none.
    fn stored(&self) -> Option<u64> {
        self.status.as_ref()?.stored.filter(|stored| *stored > 0)
    }

    /// No event is stored, as far as the reads say: one that failed says nothing.
    fn is_empty(&self) -> bool {
        let has_no_kind = self.kinds.as_ref().is_some_and(|k| k.kinds.is_empty());
        self.stored().is_none() && has_no_kind
    }
}

struct Kind {
    kind: u16,
    name: &'static str,
    events: Html,
    href: Option<String>,
}

#[derive(Template)]
#[template(path = "home.html")]
struct HomePage {
    page: Page,
    /// What BigBrotr does, and from how many relays this installation collects.
    does: String,
    field: Html,
    tiles: Option<Html>,
    /// Why an installation that checks relays has no event.
    beside: Option<Html>,
    notices: Vec<Html>,
    kinds: Vec<Kind>,
    /// Nothing is collected, so the kinds are those of a record from before or from an import.
    is_stored: bool,
    since: Option<Html>,
    /// The numbers of the kinds are no exact counts.
    is_about: bool,
    /// How far the past of the relays is read.
    history: Option<String>,
}

impl HomePage {
    fn new(base: Page, known: &Known, now_ms: i64) -> HomePage {
        let context = &base.context;
        let stored = known.status.as_ref().zip(known.stored());
        let stored = stored.map(|(status, stored)| stored_tile(context, known, status, stored));
        let up = known.up.as_ref().and_then(|doc| up_tile(context, doc));
        // the first number is that of what the installation does
        let tiles = if known.only_checks {
            [up, stored]
        } else {
            [stored, up]
        };
        let tiles: Vec<Tile> = tiles.into_iter().flatten().collect();
        let as_of_ms = known.up.as_ref().map_or(now_ms, |doc| doc.as_of_ms);
        let scope = if known.only_checks {
            "&scope=known"
        } else {
            ""
        };
        let mut json = vec![format!("/v1/relays/count?by=health{scope}")];
        if known.status.is_some() && context.reader.is_ops() {
            json.push("/v1/status".to_owned());
        }
        let found = known.kinds.as_ref();
        let kinds = found.into_iter().flat_map(|found| &found.kinds);
        let status = known.status.as_ref();
        HomePage {
            does: does(known),
            field: go::field("", Some("Open an event, an author, a relay or a kind")),
            tiles: (!tiles.is_empty()).then(|| {
                let what = "The headline numbers";
                Tiles { what, tiles }.into()
            }),
            // the setting is for who can change it
            beside: (known.only_checks && context.reader.is_ops()).then(|| fmt::said(LEVEL)),
            notices: notice(known)
                .into_iter()
                .chain(known.failed.iter().cloned())
                .collect(),
            kinds: kinds
                .map(|of| Kind {
                    kind: of.kind,
                    name: bigbrotr_core::Kind(of.kind).name(),
                    events: fmt::rounded(of.count),
                    href: context.kind(of.kind),
                })
                .collect(),
            is_stored: !known.collects,
            since: known
                .seen()
                .zip(status)
                .map(|(seen, status)| since(seen, status.as_of_ms)),
            is_about: found.is_some_and(|found| found.is_about),
            history: status.and_then(history),
            page: Page {
                as_of_ms: Some(as_of_ms),
                sources: vec![Source::new(
                    &["PostgreSQL: relays, status rows", "bb.events"],
                    as_of_ms,
                )],
                json,
                own_box: true,
                no_events: known.is_empty(),
                share: Some(Share {
                    path: PATH.to_owned(),
                    description: "How large and how alive the Nostr network is, as this \
                                  installation sees it."
                        .to_owned(),
                }),
                ..base
            },
        }
    }
}

const LEVEL: &str = "Every kind is skip in [collect] of the configuration, so no event is collected. With a level for a kind \
                     it collects.";

/// The line under the title, for a reader who has seen neither the project nor this installation: what BigBrotr is, and
/// what this one does.
fn does(known: &Known) -> String {
    let relays = known.up.as_ref().map(|doc| doc.total);
    let here = match relays {
        // no role asks a relay
        _ if !known.collects && !known.only_checks => {
            "asks no relay: it shows what was imported.".to_owned()
        }
        Some(0) if known.collects => "has found no relay yet.".to_owned(),
        Some(relays) if known.collects => {
            format!("collects from {}.", fmt::counted(relays, "relay"))
        }
        // the count could not be read
        None if known.collects => "collects from the relays that it finds.".to_owned(),
        // the registry has relays that the census never asks: an alias, a blocked one
        _ => "checks relays and collects no events.".to_owned(),
    };
    format!(
        "BigBrotr reads public Nostr relays, keeps their events and counts them. This installation {here}"
    )
}

/// How much of the past is read: "12 of 92 relays done, 30 begun".
fn history(status: &StatusDoc) -> Option<String> {
    let relays = &status.roles.collect.as_ref()?.relays;
    (relays.history > 0).then(|| relays.history_words(fmt::count))
}

/// The line under a number that is not of the network yet.
fn since(seen: &Seen, as_of_ms: i64) -> Html {
    #[derive(Template)]
    #[template(source = "so far, since {{ at }}", ext = "html")]
    struct Since {
        at: Html,
    }
    let at = match fmt::day_of(seen.since_ms) == fmt::day_of(as_of_ms) {
        true => fmt::said(&format!("{} UTC", fmt::clock(seen.since_ms, To::Minute))),
        false => fmt::instant(seen.since_ms, To::Minute),
    };
    Html::of(&Since { at })
}

/// The events that the record has got, with the one count of their sightings and how fast they come.
fn stored_tile(context: &Context, known: &Known, status: &StatusDoc, stored: u64) -> Tile {
    let collect = status.roles.collect.as_ref();
    let rate = collect
        .filter(|collect| collect.state == RoleState::Running)
        .map(|collect| {
            let rate = collect.ingest.events_per_s;
            fmt::said(&format!("{rate:.1} new events a second now"))
        });
    let on_relays = known.sightings.as_ref().and_then(|of| {
        let until = of.as_of.as_deref().map(|day| format!(" up to {day}"));
        let until = until.unwrap_or_default();
        let (most, count) = of.number()?;
        let count = fmt::count(count);
        Some(fmt::said(&format!(
            "on relays: {most}{count} sightings{until}"
        )))
    });
    let label = match status.seen {
        None => "Events imported",
        _ => "Events stored",
    };
    Tile {
        href: context.to("/events", ""),
        lines: status
            .seen
            .iter()
            .map(|seen| since(seen, status.as_of_ms))
            .chain(on_relays)
            .chain(rate)
            .collect(),
        ..Tile::of(Html::text(label), fmt::number(stored))
    }
}

/// `None` while the census judges no relay, which is no zero: it is off or gone, or its first round has not ended.
fn up_tile(context: &Context, doc: &RelayCountsDoc) -> Option<Tile> {
    let [up, down, unknown] = cells::by_health(doc);
    if up + down == 0 {
        return None;
    }
    let is_known = doc.scope == RelayScope::Known;
    // the total has relays that no check has judged yet, so the words of the census stand in a line of their own
    let (of_these, by_census, rest) = match is_known {
        true => (
            " known",
            Some(Html::text("checked by the census")),
            "&scope=known",
        ),
        false => ("", None, ""),
    };
    let words = format!(
        "of {}{of_these}, {} down{}",
        fmt::count(doc.total),
        fmt::count(down),
        cells::and_not_judged(unknown)
    );
    Some(Tile {
        href: context.to("/relays", &format!("?health=up{rest}")),
        lines: std::iter::once(fmt::said(&words))
            .chain(by_census)
            .collect(),
        ..Tile::of(Html::text("Relays up, now"), fmt::number(up))
    })
}

/// What stands in the place of the events of an installation that collects and has none. The line under the title says what
/// one that does not collect does.
fn notice(known: &Known) -> Option<Html> {
    let first = "The first events usually arrive within seconds of the first connection to a relay. Load this page again in \
                 a minute.";
    (known.collects && known.is_empty()).then(|| {
        Notice {
            lead: "No event is stored yet".to_owned(),
            lines: vec![Html::text(first)],
            ..Notice::default()
        }
        .into()
    })
}

#[cfg(test)]
mod tests;
