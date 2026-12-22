//! The read commands of the query core: `author`, `coverage`, `query` and `stats`
//! (docs/spec/cli.md#author-coverage-query, #stats). Each refuses what no retry can change before it reaches an engine;
//! this build does not answer them yet.

use bigbrotr_core::PubKey;
use bigbrotr_core::doc::{Instead, ProblemDoc, ProblemField, ProblemType, Question, Sought};
use bigbrotr_core::nip19::{Input, decode};
use clap::error::{ContextKind, ContextValue, ErrorKind};

use crate::cli::read::{
    ArrivedSince, Asked, AuthorArgs, CoverageArgs, EventSort, QueryArgs, Range, StatsCmd,
};
use crate::cli::{Class, Failure, Time, relay_url};
use crate::date::now_ms;

pub(crate) fn author(args: &AuthorArgs) -> Result<u8, Failure> {
    author_reference(&args.author)?;
    Err(Failure::unbuilt("author"))
}

pub(crate) fn coverage(args: &CoverageArgs) -> Result<u8, Failure> {
    in_order(&args.range)?;
    args.relay.as_deref().map(relay_url).transpose()?;
    Err(Failure::unbuilt("coverage"))
}

pub(crate) fn query(args: &QueryArgs) -> Result<u8, Failure> {
    let walks = args.arrived_since.is_some() || args.arrived_until.is_some();
    if walks && args.sort != Some(EventSort::ArrivedMs) {
        return Err(Failure::usage(
            "--arrived-since and --arrived-until bound the walk by arrival".into(),
            "a walk by created_at takes since and until in its filter".into(),
            vec!["add --sort arrived_ms".into()],
        ));
    }
    if let Some(ArrivedSince::At(since)) = args.arrived_since {
        starts_before_end(
            Some(since),
            args.arrived_until,
            ["arrived_since", "arrived_until"],
        )?;
    }
    Err(Failure::unbuilt("query"))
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
    in_order(&asked.range)?;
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

fn in_order(range: &Range) -> Result<(), Failure> {
    starts_before_end(range.since, range.until, ["since", "until"])
}

/// Refuses `since` after `until` (docs/spec/api.md#time-values); `names` are the two parameters.
pub(crate) fn starts_before_end(
    since: Option<Time>,
    until: Option<Time>,
    names: [&str; 2],
) -> Result<(), Failure> {
    let (Some(since), Some(until)) = (since, until) else {
        return Ok(());
    };
    let now = now_ms();
    if since.first_ms(now) <= until.last_ms(now) {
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
