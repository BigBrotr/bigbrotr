//! The read commands of the query core: `author`, `coverage`, `query` and `stats`
//! (docs/spec/cli.md#author-coverage-query, #stats). Each refuses what no retry can change before it reaches an engine;
//! this build answers `query` alone.

use bigbrotr_core::PubKey;
use bigbrotr_core::doc::{
    EventsDoc, Instead, ProblemDoc, ProblemField, ProblemType, Question, Sought, Source,
};
use bigbrotr_core::nip19::{Input, decode};
use bigbrotr_core::time::{Axis, DayOrMonth};
use bigbrotr_query::{Budget, Cursor, Filter, Query, ReadError};
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use clap::error::{ContextKind, ContextValue, ErrorKind};

use crate::cli::read::{
    ArrivedSince, Asked, AuthorArgs, CoverageArgs, EventSort, QueryArgs, Range, StatsCmd,
};
use crate::cli::{Class, Failure, Global, Out, relay_url};
use crate::config::Config;
use crate::date::now_ms;
use crate::render;

pub(crate) fn author(args: &AuthorArgs) -> Result<u8, Failure> {
    author_reference(&args.author)?;
    Err(Failure::unbuilt("author"))
}

pub(crate) fn coverage(args: &CoverageArgs) -> Result<u8, Failure> {
    range_in_order(&args.range)?;
    args.relay.as_deref().map(relay_url).transpose()?;
    Err(Failure::unbuilt("coverage"))
}

/// `query`: the pages of `bigbrotr.events/1`, or with `--count` one `bigbrotr.count/1`, as the user of
/// `BIGBROTR_CLICKHOUSE_URL`, under the budget of the operator.
pub(crate) fn query(args: &QueryArgs, global: &Global, out: &Out) -> u8 {
    let filter = match asked(args, now_ms()) {
        Ok(filter) => filter,
        Err(failure) => return failure.print(out),
    };
    // The file says which kinds the record holds: an empty answer about the others would read as "none exist".
    let (config, _) = match crate::checked_file(global, out, "query does not run") {
        Ok(file) => file,
        Err(code) => return code,
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let answered = runtime.block_on(async {
        let core = open(&ch, &pg, &config).await;
        let core = core.map_err(|e| Failure::read(&e))?;
        if args.count {
            let doc = core.count(&filter, Budget::OPERATOR).await;
            let doc = doc.map_err(|e| Failure::read(&e))?;
            return Ok(out.document(&doc, |style| render::query::count(&doc, style)));
        }
        out.pages(
            &args.page,
            async |cursor| events(&core, &filter, cursor).await,
            |page| page.page.next.as_ref(),
            render::query::events,
        )
        .await
    });
    answered.unwrap_or_else(|failure| failure.print(out))
}

/// The query core on the engines `ch` and `pg`, as the user of the URL.
async fn open(ch: &str, pg: &str, config: &Config) -> Result<Query, ReadError> {
    let store = Store::connect(ch, pg).await?;
    let coordination = Coordination::connect(pg).await?;
    let collect = crate::relay::collect(&config.relays);
    // No page of events and no count of them names the installation.
    let source = Source {
        name: None,
        npub: None,
    };
    let kinds = config.kinds.policy().clone();
    Query::new(store, coordination, collect, kinds, source).await
}

/// The page of the events of `filter` after `cursor`.
async fn events(core: &Query, filter: &Filter, cursor: Option<&str>) -> Result<EventsDoc, Failure> {
    let after = cursor.map(Cursor::parse).transpose();
    let after = after.map_err(|e| Failure::read(&e))?;
    core.events(filter, after.as_ref(), Budget::OPERATOR)
        .await
        .map_err(|e| Failure::read(&e))
}

/// The filter of `query` at `now_ms`: the JSON or its fields as flags, then the order and the page size of the flags
/// that go with both.
fn asked(args: &QueryArgs, now_ms: i64) -> Result<Filter, Failure> {
    if args.arrived_since.is_some() || args.arrived_until.is_some() {
        if args.sort != Some(EventSort::ArrivedMs) {
            return Err(Failure::usage(
                "--arrived-since and --arrived-until bound the walk by arrival".into(),
                "a walk by created_at takes since and until in its filter".into(),
                vec!["add --sort arrived_ms".into()],
            ));
        }
        let since = match args.arrived_since {
            Some(ArrivedSince::At(since)) => Some(since),
            _ => None,
        };
        let [since, until] =
            [since, args.arrived_until].map(|t| t.map(|t| t.resolve(Axis::Clock, now_ms)));
        in_order(since, until, ["arrived_since", "arrived_until"])?;
        return Err(Failure::unbuilt("query --arrived-since"));
    }
    let mut filter = match &args.filter {
        Some(json) => Filter::parse(json.as_bytes(), now_ms),
        None => Filter::of_parameters(&args.fields.parameters(), now_ms),
    }
    .map_err(|e| Failure::read(&e))?;
    if let Some(sort) = args.sort {
        filter.sort = sort.into();
    }
    if let Some(limit) = args.page.limit {
        filter.limit = limit;
    }
    Ok(filter)
}

pub(crate) fn stats(cmd: &StatsCmd) -> Result<u8, Failure> {
    let (question, asked) = cmd.asked();
    let command = format!("stats {}", question.word());
    if question == Question::Delay {
        return Err(Failure::not_found(
            Sought::Question,
            format!("bigbrotr {command} comes with v0.5"),
            "the table that it reads is not in this release; nothing was read".into(),
            vec!["bigbrotr stats --help".into()],
        ));
    }
    range_in_order(&asked.range)?;
    kept_per_insert_day(question, asked, &command)?;
    let relays = match cmd {
        StatsCmd::Relay { url, .. } => [Some(url), None, None],
        StatsCmd::Overlap {
            relay,
            relay_a,
            relay_b,
            ..
        } => [relay.as_ref(), relay_a.as_ref(), relay_b.as_ref()],
        _ => [None; 3],
    };
    for url in relays.into_iter().flatten() {
        relay_url(url)?;
    }
    Err(Failure::unbuilt(&command))
}

/// The failure of `stats <word>` with a word that is no question of this release (docs/spec/api.md#res-stats: a question
/// of a later release is not found); `None` for another error of clap.
pub(crate) fn no_question(e: &clap::Error) -> Option<Failure> {
    // The usage line is where clap names the command that the word was given to.
    let of_stats = e.kind() == ErrorKind::InvalidSubcommand
        && matches!(
            e.get(ContextKind::Usage),
            Some(ContextValue::StyledStr(line)) if line.to_string().contains("bigbrotr stats")
        );
    of_stats.then(|| {
        Failure::not_found(
            Sought::Question,
            "stats has no such question".into(),
            "the word after stats is no question of this release".into(),
            vec!["bigbrotr stats --help".into()],
        )
    })
}

/// The reference of `author`: a key, never an event. The reason of a refusal never holds the input: it can be a
/// secret key (docs/spec/security.md#output).
fn author_reference(text: &str) -> Result<PubKey, Failure> {
    let reason = match decode(text.trim()) {
        Ok(Input::Author(key)) => return Ok(key),
        // 64 hex characters are an event or an author: the command says which.
        Ok(Input::Hex(id)) => return Ok(PubKey(id.0)),
        Ok(Input::Event(_) | Input::Address(_)) => {
            "the reference names an event: bigbrotr event takes it".to_owned()
        }
        Err(bad) => format!("the reference is refused: {bad}"),
    };
    Err(Failure::usage(
        "the author reference is not valid".into(),
        reason,
        vec!["write the author as hex, npub1… or nprofile1…".into()],
    ))
}

fn range_in_order(range: &Range) -> Result<(), Failure> {
    let (since, until) = (
        range.since.map(DayOrMonth::first),
        range.until.map(DayOrMonth::last),
    );
    in_order(since, until, ["since", "until"])
}

/// Refuses `since` after `until` (docs/spec/api.md#time-values); `names` are the two parameters.
pub(crate) fn in_order<T: Ord>(
    since: Option<T>,
    until: Option<T>,
    names: [&str; 2],
) -> Result<(), Failure> {
    if since.zip(until).is_none_or(|(since, until)| since <= until) {
        return Ok(());
    }
    let [start, end] = names.map(|name| format!("--{}", name.replace('_', "-")));
    Err(invalid_filter(
        (names[0], format!("after {}", names[1])),
        format!("{start} is after {end}"),
        "a range starts at or before its end".into(),
        format!("give a {start} that is not after {end}"),
    ))
}

/// The problem of a refused parameter, as the query core gives it (docs/spec/api.md#errors): `field` is its name and
/// the reason.
fn invalid_filter(
    (field, reason): (&str, String),
    title: String,
    detail: String,
    fix: String,
) -> Failure {
    let mut failure = Failure::new(
        Class::Usage,
        ProblemType::InvalidFilter,
        title,
        detail,
        vec![fix],
    );
    failure.problem.errors = vec![ProblemField::new(field, reason)];
    failure
}

/// Refuses `--as-of` for a question that keeps only its last state (docs/spec/api.md#cut, "Where it is not").
fn kept_per_insert_day(question: Question, asked: &Asked, command: &str) -> Result<(), Failure> {
    let Some(day) = asked.as_of.filter(|_| !question.per_insert_day()) else {
        return Ok(());
    };
    let ask = format!("bigbrotr {command}");
    let (ask, instead) = match question {
        Question::Authors => (ask, Instead::Recipe(12)),
        Question::Overlap => (ask, Instead::Recipe(13)),
        _ => (
            format!("{ask} --count-by seen_at_any_time --as-of {day}"),
            Instead::Methods("statistics.md#replication-month"),
        ),
    };
    Err(Failure {
        class: Class::Usage,
        problem: Box::new(ProblemDoc::cut_not_kept(
            day.to_string(),
            None,
            ask,
            instead,
        )),
    })
}
