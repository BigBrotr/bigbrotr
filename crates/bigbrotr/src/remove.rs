//! `bigbrotr remove` and `bigbrotr removed`: a pubkey, an event or an import that a person takes out. The command says how
//! much is here, asks, and writes the rule; from then on nobody stores it, and the worker of maintain takes out what is
//! there. `removed --allow` takes the rule back.

use std::num::NonZeroU16;

use bigbrotr_core::doc::Sought;
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::{EventId, PubKey, unix_ms};
use bigbrotr_pages::say;
use bigbrotr_query::from_lookup;
use bigbrotr_store::Store;
use bigbrotr_store::door::{self, Plan, Removal, What};
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{Action, Confirm, Failure, Out, Style};
use crate::login::User;
use crate::render::form::{Columns, table};

/// `remove REF` and `remove import N`.
#[derive(clap::Args, Debug)]
pub(crate) struct RemoveArgs {
    /// npub1…, note1… or nevent1…, or the word import and its number
    // Text, not a parsed value: clap repeats a refused value in its error, and the input can be an nsec1… key.
    #[arg(value_name = "WHAT", num_args = 1..=2, required = true)]
    what: Vec<String>,
    /// The same again, in a script: --confirm=npub1…, or --confirm=7 for the import 7
    #[arg(long, value_name = "WHAT")]
    confirm: Option<String>,
}

/// `removed [--allow N]`.
#[derive(clap::Args, Debug)]
pub(crate) struct RemovedArgs {
    /// Take the removal N back: what it kept out can come in again
    #[arg(long, value_name = "N")]
    allow: Option<i32>,
}

/// `bigbrotr.remove/1`: what a person removed now.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct RemoveDoc {
    format: RemoveFormat,
    ok: bool,
    removal: Item,
    /// The events that were here when it was asked; what comes until the worker takes them goes too. Null when it was removed
    /// before: they are not counted again.
    events: Option<u64>,
    /// Their copies; of an import also those of events that stay, as somebody else brought them too. Null with `events`.
    copies: Option<u64>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum RemoveFormat {
    #[serde(rename = "bigbrotr.remove/1")]
    V1,
}

/// `bigbrotr.removed/1`: everything that a person removed, and the copies of what the engine lost, the newest first.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct RemovedDoc {
    format: RemovedFormat,
    ok: bool,
    items: Vec<Item>,
    /// Always `null`: all of them are on one page.
    next: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum RemovedFormat {
    #[serde(rename = "bigbrotr.removed/1")]
    V1,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
struct Item {
    /// Its number, for `removed --allow`.
    id: i32,
    what: Kind,
    /// `npub1…`, `note1…`, the number of the import, or the month of the lost events.
    target: String,
    asked_ms: i64,
    state: State,
    /// Since when it is so.
    since_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Pubkey,
    Event,
    Import,
    /// The copies of events that the engine lost: they go, so that a relay can give these events again.
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum State {
    /// The worker takes it out.
    Goes,
    /// The copies of an import are out, and its events go after the next start of collect. So do the copies of lost events.
    WaitsForCollect,
    /// Nothing of it is here, and nothing of it comes in.
    Gone,
    /// Taken back: it can come in again.
    Allowed,
}

impl Item {
    fn of(r: &Removal) -> Item {
        let (what, target) = match &r.what {
            What::Pubkey(pubkey) => (Kind::Pubkey, nip19::encode(&Input::Author(*pubkey))),
            What::Event(key) => (Kind::Event, nip19::encode(&Input::Event(key.id))),
            What::Import(run) => (Kind::Import, run.to_string()),
            What::Lost(month) => (Kind::Lost, bigbrotr_store::partition::name(*month)),
        };
        let (state, since) = match (r.allowed_at, r.done_at, r.deletes_at, r.copies_gone_at) {
            (Some(at), ..) => (State::Allowed, at),
            (_, Some(at), ..) => (State::Gone, at),
            (_, _, None, Some(at)) if what == Kind::Import => (State::WaitsForCollect, at),
            (_, _, None, _) if what == Kind::Lost => (State::WaitsForCollect, r.asked_at),
            _ => (State::Goes, r.asked_at),
        };
        Item {
            id: r.id,
            what,
            target,
            asked_ms: unix_ms(r.asked_at),
            state,
            since_ms: unix_ms(since),
        }
    }

    /// `the pubkey npub1…`.
    fn name(&self) -> String {
        let what = match self.what {
            Kind::Pubkey => "the pubkey",
            Kind::Event => "the event",
            Kind::Import => "the import",
            Kind::Lost => "the copies of the lost events of",
        };
        format!("{what} {}", self.target)
    }

    fn said(&self) -> &'static str {
        match self.state {
            State::Goes => "goes, since",
            State::WaitsForCollect => "waits for the next start of collect, since",
            State::Gone => "gone since",
            State::Allowed => "can come in again, since",
        }
    }
}

/// What a person names.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Named {
    Pubkey(PubKey),
    Event(EventId),
    Import(NonZeroU16),
}

/// What the words `what` name. Hex names nothing: nobody can tell a pubkey from an event, and what goes does not come back.
fn named(what: &[String]) -> Result<Named, Failure> {
    let refused = |why: &str| {
        Failure::usage(
            "remove needs the name of what goes".into(),
            why.to_owned(),
            vec![
                "bigbrotr remove npub1…".into(),
                "bigbrotr remove note1…".into(),
                "bigbrotr remove import 7".into(),
            ],
        )
    };
    match what {
        [word, run] if word == "import" => match run.parse() {
            Ok(run) => Ok(Named::Import(run)),
            Err(_) => Err(refused("the number of an import is 1 to 65535")),
        },
        [one] => match nip19::decode(one) {
            Ok(Input::Author(pubkey)) => Ok(Named::Pubkey(pubkey)),
            Ok(Input::Event(id)) => Ok(Named::Event(id)),
            Ok(Input::Hex(_)) => Err(refused(
                "hex can be a pubkey or an event; write it as npub1… or note1…",
            )),
            Ok(Input::Address(_)) => Err(refused(
                "an address names each version of an event; write the note1… of the one that goes",
            )),
            Err(_) => Err(refused("this is no npub1…, note1… or nevent1…")),
        },
        _ => Err(refused("one name at a time")),
    }
}

/// `named` as the record knows it.
async fn found(store: &Store, named: &Named) -> Result<What, Failure> {
    let missing = |sought, what: &str, why: &str, fix: &str| {
        Failure::not_found(sought, what.into(), why.into(), vec![fix.into()])
    };
    match named {
        Named::Pubkey(pubkey) => Ok(What::Pubkey(*pubkey)),
        Named::Event(id) => match door::find(store, *id).await {
            Err(e) => Err(Failure::read(&from_lookup(e, Sought::Event))),
            Ok(Some(key)) => Ok(What::Event(key)),
            Ok(None) => Err(missing(
                Sought::Event,
                "this event is not here",
                "nothing was changed; an event that is not here cannot be kept away by its id alone",
                "bigbrotr remove npub1…",
            )),
        },
        Named::Import(run) => match door::import_name(store, *run).await {
            Err(e) => Err(Failure::store(&e)),
            Ok(Some(_)) => Ok(What::Import(*run)),
            Ok(None) => Err(missing(
                Sought::Import,
                "there is no import of this number",
                "nothing was changed",
                "bigbrotr status",
            )),
        },
    }
}

pub(crate) fn command(args: &RemoveArgs, out: &Out) -> u8 {
    let named = match named(&args.what) {
        Ok(named) => named,
        Err(failure) => return failure.print(out),
    };
    let done = crate::with_store(User::Admin, out, async |store| {
        let what = found(&store, &named).await?;
        let stands = |r: &Removal| r.what == what && r.stands();
        let removals = door::removals(&store).await;
        let removals = removals.map_err(|e| Failure::store(&e))?;
        if let Some(removal) = removals.iter().find(|r| stands(r)) {
            return Ok(doc(removal, None));
        }
        let plan = door::plan(&store, what).await;
        let plan = plan.map_err(|e| Failure::store(&e))?;
        agreed(args, out, &named, plan)?;
        let removal = door::ask(&store, what).await;
        Ok(doc(&removal.map_err(|e| Failure::store(&e))?, Some(plan)))
    });
    match done {
        Ok(doc) => out.document(&doc, |style| text(&doc, style)),
        Err(code) => code,
    }
}

/// The yes of the person, who sees how much goes.
fn agreed(args: &RemoveArgs, out: &Out, named: &Named, plan: Plan) -> Result<(), Failure> {
    let typed = args.what.first().map(String::as_str);
    let (name, also, asks) = match named {
        Named::Pubkey(pubkey) => (nip19::encode(&Input::Author(*pubkey)), typed, "the npub1…"),
        Named::Event(id) => (nip19::encode(&Input::Event(*id)), typed, "the note1…"),
        Named::Import(run) => (run.to_string(), None, "the number of the import"),
    };
    let action = Action {
        title: "remove",
        effect: "takes events out of the record",
        command: &format!("bigbrotr remove {}", args.what.join(" ")),
        name: &name,
        also,
        asks,
    };
    match action.confirm(args.confirm.as_deref())? {
        Confirm::Given => Ok(()),
        Confirm::Ask => action.ask(out, |_| question(named, plan)),
    }
}

/// What goes, before the yes.
fn question(named: &Named, plan: Plan) -> String {
    let events = say::many(plan.events, "event", "events");
    let copies = say::many(plan.copies, "copy", "copies");
    match named {
        Named::Import(_) => format!(
            "{events} that only this import brought, and {copies} that it says of events.\n\
             Its copies go at once, its events after the next start of collect.\n"
        ),
        _ => format!(
            "{events}, found {} on relays.\nFrom now on they stay away.\n",
            say::many(plan.copies, "time", "times")
        ),
    }
}

fn doc(removal: &Removal, plan: Option<Plan>) -> RemoveDoc {
    RemoveDoc {
        format: RemoveFormat::V1,
        ok: true,
        removal: Item::of(removal),
        events: plan.map(|plan| plan.events),
        copies: plan.map(|plan| plan.copies),
    }
}

fn text(doc: &RemoveDoc, style: &Style) -> String {
    let (ok, of) = (style.ok(), &doc.removal);
    format!(
        "{ok} {}: {} {}\nbigbrotr removed: how far it is\n",
        of.name(),
        of.said(),
        say::moment(u64::try_from(of.since_ms).unwrap_or(0)),
    )
}

pub(crate) fn list(args: &RemovedArgs, out: &Out) -> u8 {
    let done = crate::with_store(User::Admin, out, async |store| {
        if let Some(id) = args.allow {
            allow(&store, id).await?;
        }
        let removals = door::removals(&store).await;
        removals.map_err(|e| Failure::store(&e))
    });
    let removals = match done {
        Ok(removals) => removals,
        Err(code) => return code,
    };
    let doc = RemovedDoc {
        format: RemovedFormat::V1,
        ok: true,
        items: removals.iter().rev().map(Item::of).collect(),
        next: None,
    };
    out.document(&doc, |style| list_text(&doc, style))
}

/// Takes the removal `id` back. One that still goes ends first: what is half out has to be out.
async fn allow(store: &Store, id: i32) -> Result<(), Failure> {
    let failed = |e| Failure::store(&e);
    if door::allow(store, id).await.map_err(failed)? {
        return Ok(());
    }
    let removals = door::removals(store).await.map_err(failed)?;
    let fix = || vec!["bigbrotr removed".to_owned()];
    match removals.iter().find(|r| r.id == id) {
        Some(r) if !r.stands() || matches!(r.what, What::Lost(_)) => Ok(()),
        Some(_) => Err(Failure::usage(
            format!("the removal {id} still goes"),
            "it can be taken back once it is done; nothing was changed".into(),
            fix(),
        )),
        None => Err(Failure::not_found(
            Sought::Removal,
            format!("there is no removal {id}"),
            "nothing was changed".into(),
            fix(),
        )),
    }
}

fn list_text(doc: &RemovedDoc, style: &Style) -> String {
    if doc.items.is_empty() {
        return "nothing was removed\n".to_owned();
    }
    let rows: Vec<Vec<String>> = (doc.items.iter())
        .map(|item| {
            let since = say::moment(u64::try_from(item.since_ms).unwrap_or(0));
            vec![
                item.id.to_string(),
                item.name(),
                format!("{} {since}", item.said()),
            ]
        })
        .collect();
    let mut text = String::new();
    let columns = Columns {
        header: &["", "what", "state"],
        ..Columns::default()
    };
    table(&mut text, style, "", &columns, &rows);
    text
}

#[cfg(test)]
mod tests;
