//! `bigbrotr event <ref> [--at T] [--raw] [--relays …] [--scan --since D]` (docs/spec/cli.md#event): one event with its
//! provenance and presence, read through the query core (docs/spec/api.md#res-event, #res-event-relays). The text is
//! `render::event` of `bigbrotr.event/1` and the first page of its `bigbrotr.event_relays/1`; `--json` prints the event
//! document, `--relays` the pages of its relays, `--raw` the signed event as one line.

use bigbrotr_core::EventId;
use bigbrotr_core::clock;
use bigbrotr_core::doc::{self, EventDoc, EventRelay, EventRelaysDoc, Sought, Stored};
use bigbrotr_core::nip19::{Input, ShortId};
use bigbrotr_core::time::{Axis, Time};
use bigbrotr_query::filter::DEFAULT_LIMIT;
use bigbrotr_query::{Budget, Query, ReadError};
use bigbrotr_store::lookup::EventRelayFilter;
use serde::Serialize;

use crate::cli::{EventArgs, Failure, Global, Out, PresenceWord, json_line, relay_reference};
use crate::config::Config;
use crate::read::with_core;
use crate::render;

/// How a person names the event.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Named {
    Whole(Input),
    /// The form of a table row.
    Short(ShortId),
}

/// What one run of `event` read.
#[derive(Debug)]
pub(crate) enum Read {
    /// The event document and the first relays that served or announced it.
    Event(Box<EventDoc>, Vec<EventRelay>),
    /// `--relays`: the event whose relays the pages of `relays` list.
    Relays(EventId),
    /// `--raw`: the signed event of a `full` row.
    Raw(Box<EventDoc>),
}

/// The command: exit 0 with the event; 4 when the record holds no such event and the id index is complete; 1 while
/// an insert day of the id index waits for its rebuild, never 4 then; 2 for a reference that names no event and for
/// `--raw` on a `lean` or `meta` row (docs/spec/cli.md#exit-codes).
pub(crate) fn command(args: &EventArgs, global: &Global, out: &Out) -> u8 {
    // The reference first: a reference that names no event fails the same with or without the engines.
    let named = match crate::event_reference(&args.reference) {
        Ok(named) => named,
        Err(failure) => return failure.print(out),
    };
    let one = args.relay.as_ref().map(|r| relay_reference(r, out));
    let filter = match one {
        Some(Ok(relay)) => EventRelayFilter::Relay(relay),
        Some(Err(exit)) => return exit,
        None => words(args),
    };
    // The file says what the marks and the references can know; the signed event and its relays do not need it.
    let config = if args.raw || args.relays {
        Config::default()
    } else {
        crate::file_to_read(global).0
    };
    with_core(&config, out, async |core| {
        let input = match &named {
            Named::Whole(input) => input.clone(),
            Named::Short(short) => {
                let id = core.event_of(short, Budget::OPERATOR).await;
                Input::Event(id.map_err(|e| refused(&e, None))?)
            }
        };
        match read(&core, &input, args, clock::now_ms()).await? {
            Read::Relays(id) => {
                out.pages(
                    &args.page,
                    |page| render::event::no_relay(page, &filter, out.style()),
                    async |cursor| relays(&core, &id, &filter, args, cursor).await,
                    |page| page.next.as_ref(),
                    |page, style, listing| render::event::relays(page, &filter, style, listing),
                )
                .await
            }
            Read::Event(doc, relays) => {
                Ok(out.document(&doc, |style| render::event::event(&doc, &relays, style)))
            }
            // A verifier reads the escaped form as the same string; a terminal shows it as text.
            Read::Raw(doc) => json_line(&Signed::of(&doc))
                .map(|line| out.raw(&line))
                .map_err(|e| {
                    Failure::internal("the event cannot be written as JSON".into(), e.to_string())
                }),
        }
    })
}

/// The words that `--presence` lists, or the default ones.
pub(crate) fn words(args: &EventArgs) -> EventRelayFilter {
    if args.presence.is_empty() {
        return EventRelayFilter::default();
    }
    let word = |w: &PresenceWord| match w {
        PresenceWord::Served => doc::PresenceWord::Served,
        PresenceWord::Announced => doc::PresenceWord::Announced,
        PresenceWord::Absent => doc::PresenceWord::Absent,
        PresenceWord::Unknown => doc::PresenceWord::Unknown,
    };
    EventRelayFilter::Words(args.presence.iter().map(word).collect())
}

/// The page of the relays of `id` that `filter` names, after the `cursor` of an earlier page, at the instant of that
/// page: `--at` as page 1 read it. With no `--at` each page is at the newest `as_of`.
pub(crate) async fn relays(
    core: &Query,
    id: &EventId,
    filter: &EventRelayFilter,
    args: &EventArgs,
    cursor: Option<&str>,
) -> Result<EventRelaysDoc, Failure> {
    let limit = args.page.limit.unwrap_or(DEFAULT_LIMIT);
    let input = Input::Event(*id);
    let page = async {
        core.check_relays(&input, args.at, filter, limit, cursor)?;
        let found = core.event_found(&input, None, Budget::OPERATOR).await?;
        core.event_relays(&found, args.at, filter, limit, cursor)
            .await
    };
    page.await.map_err(|e| refused(&e, Some(&input)))
}

/// The documents of `args` for the reference `input`, as of `now_ms` (the instant of a `--since` duration).
pub(crate) async fn read(
    core: &Query,
    input: &Input,
    args: &EventArgs,
    now_ms: i64,
) -> Result<Read, Failure> {
    let at_ms = args.at.map(|t| instant(t, now_ms));
    if args.relays {
        let id = core.id_of(input, Budget::OPERATOR).await;
        return id.map(Read::Relays).map_err(|e| refused(&e, Some(input)));
    }
    if args.scan {
        let (Input::Event(id) | Input::Hex(id)) = input else {
            return Err(Failure::usage(
                "--scan reads an event by its id".into(),
                "an address names the current version of a coordinate, which the scan cannot choose".into(),
                vec!["write the event as hex, note1… or nevent1…".into()],
            ));
        };
        let since = args.since.map_or(0, |t| t.resolve(Axis::CreatedAt, now_ms));
        let doc = core.event_scan(id, since).await;
        let doc = doc.map_err(|e| refused(&e, Some(input)))?;
        // The scan reads no locator, and the relays read through the id index (`Query::event_scan`).
        return shown(args, doc, Vec::new());
    }
    let read = async {
        let found = core.event_found(input, at_ms, Budget::OPERATOR).await?;
        if args.raw {
            return Ok((found.into_doc(), Vec::new()));
        }
        let seen = core.event_seen(&found, Some((&EventRelayFilter::DEFAULT, DEFAULT_LIMIT)));
        let (seen, doc) = tokio::try_join!(seen, core.event_marked(&found))?;
        let (doc, relays) = seen.complete(doc);
        Ok((doc, relays.items))
    };
    let (doc, relays) = read.await.map_err(|e| refused(&e, Some(input)))?;
    shown(args, doc, relays)
}

/// What `args` prints of `doc` and `relays`, the first that served or announced it.
fn shown(args: &EventArgs, doc: EventDoc, relays: Vec<EventRelay>) -> Result<Read, Failure> {
    if !args.raw {
        return Ok(Read::Event(Box::new(doc), relays));
    }
    if doc.level != Stored::Full {
        return Err(Failure::usage(
            format!(
                "--raw needs a full event; this one is stored at level {}",
                render::form::word(&doc.level)
            ),
            "a lean or meta row no longer matches its id and signature, so it is no signed event"
                .into(),
            vec!["bigbrotr event <ref> --json prints the stored row".into()],
        ));
    }
    Ok(Read::Raw(Box::new(doc)))
}

/// The signed event of NIP-01: its seven fields, in the order of the NIP.
#[derive(Serialize)]
struct Signed<'d> {
    id: &'d str,
    pubkey: &'d str,
    created_at: u64,
    kind: u16,
    tags: &'d [Vec<String>],
    content: &'d str,
    sig: &'d str,
}

impl<'d> Signed<'d> {
    /// A `full` row has every field.
    fn of(doc: &'d EventDoc) -> Signed<'d> {
        let e = &doc.event;
        Signed {
            id: &e.id,
            pubkey: &e.pubkey,
            created_at: e.created_at,
            kind: e.kind,
            tags: e.tags.as_deref().unwrap_or_default(),
            content: e.content.as_deref().unwrap_or_default(),
            sig: e.sig.as_deref().unwrap_or_default(),
        }
    }
}

/// The instant of `--at` in the form of the lookups.
fn instant(t: Time, now_ms: i64) -> i64 {
    i64::try_from(t.resolve(Axis::Clock, now_ms)).unwrap_or(i64::MAX)
}

/// The hex of an id, for a command to copy.
fn hex(id: &EventId) -> String {
    id.0.iter().map(|b| format!("{b:02x}")).collect()
}

/// The failure of a read of `input`, `None` for a short id. The texts never repeat the reference as typed: it can be a secret key
/// (docs/spec/security.md#output); an id is printed from its decoded bytes.
fn refused(e: &ReadError, input: Option<&Input>) -> Failure {
    match e {
        ReadError::NotFound {
            what: Sought::Relay,
        } => Failure::not_found(
            Sought::Relay,
            "not found: collect never read this relay, and no import names it for this event".into(),
            "the presence of an event is known for the relays that collect read up to that instant, and for those that an \
             import says had it"
                .into(),
            vec!["bigbrotr relay list prints the relays".into()],
        ),
        ReadError::NotFound { what } => {
            let by = match what {
                Sought::Coordinate => "coordinate",
                _ => "id",
            };
            Failure::not_found(
                *what,
                format!("not found: no event with this {by} in the record"),
                "an event of a skipped kind, or of a removed period, is never found".into(),
                Vec::new(),
            )
        }
        // An event that is being stored has the answer of every read: no scan finds it sooner.
        ReadError::IndexIncomplete(lacks) if lacks.progress.is_some() => {
            let scan = match input {
                Some(Input::Event(id) | Input::Hex(id)) => {
                    format!("bigbrotr event {} --scan --since 30d", hex(id))
                }
                _ => "bigbrotr event <id> --scan --since 30d".to_owned(),
            };
            let mut failure = Failure::read(e);
            failure.problem.title = "cannot answer now: the id index is being rebuilt".into();
            failure.problem.detail =
                "the record may hold this event; retry later, or search the record directly (slow)"
                    .into();
            failure.problem.fix = vec![scan];
            failure
        }
        e => Failure::read(e),
    }
}

#[cfg(test)]
mod tests {
    use crate::cli::Class;
    use crate::event_reference;

    // Property: a text that names no event is refused with what an id is and how long the text was, and the refusal holds
    // no byte of it. Source of truth: docs/spec/cli.md#grammar (the forms of a reference) and docs/spec/security.md#output;
    // each text here has a word that no message has.
    #[test]
    fn reference_text_never_echoes() {
        let refused = |text: &str| {
            let failure = event_reference(text).unwrap_err();
            assert_eq!(failure.class, Class::Usage);
            let problem = failure.problem;
            format!(
                "{}\n{}\n{}",
                problem.title,
                problem.detail,
                problem.fix.join("\n")
            )
        };
        assert!(refused("abc").contains("\nan id has 64 hex characters, and this has 3\n"));
        assert!(refused("zq7").contains("; this has 3 characters and is neither\n"));
        let upper = format!("ZQ7{}", "A".repeat(61));
        for text in [
            "zq7".to_owned(),
            upper,
            "ABCDEF01".repeat(8),
            format!("note1zq7{}", "q".repeat(50)),
            "Note1Zq7".to_owned(),
            format!("nsec1zq7{}", "q".repeat(50)),
            "zq7:zq7:zq7".to_owned(),
            "30023:zq7:zq7".to_owned(),
            "zq7".repeat(1000),
        ] {
            let said = refused(&text).to_lowercase();
            assert!(
                !said.contains("zq7") && !said.contains("abcdef01"),
                "{said}"
            );
        }
    }
}
