//! The read commands of the query core: `author`, `coverage`, `query` and `stats`
//! (docs/spec/cli.md#author-coverage-query, #stats), and `meta` (#short-commands). Each refuses what no retry can change
//! before it reaches an engine; this build answers `query` and `meta` alone.

use bigbrotr_core::PubKey;
use bigbrotr_core::doc::{
    AccessMode, EventsDoc, Instead, ProblemDoc, ProblemField, ProblemType, Question, Software,
    Sought,
};
use bigbrotr_core::nip19::{Bad, Input, decode};
use bigbrotr_core::time::DayOrMonth;
use bigbrotr_query::filter::Bound;
use bigbrotr_query::meta::{self, About};
use bigbrotr_query::{Budget, Cursor, Filter, Query, ReadError};
use bigbrotr_serve::settings::{Access, Surface};
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use clap::error::{ContextKind, ContextValue, ErrorKind};

use crate::cli::read::{AuthorArgs, CoverageArgs, QueryArgs, Range, StatsCmd};
use crate::cli::{Class, Failure, Global, Out, relay_url};
use crate::config::Config;
use crate::date::{Date, now_ms};
use crate::login::User;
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

/// `query`: the pages of `bigbrotr.events/1`, or with `--count` one `bigbrotr.count/1`, as `reader` when
/// `BIGBROTR_CLICKHOUSE_URL` names no user, under the budget of the operator.
pub(crate) fn query(args: &QueryArgs, global: &Global, out: &Out) -> u8 {
    let now_ms = now_ms();
    let mut filter = match asked(args, now_ms) {
        Ok(filter) => filter,
        Err(failure) => return failure.print(out),
    };
    // each page of the walk ends at the same time: the cursor has it, as that of a span back from now
    let end = filter.newest_to(now_ms).filter(|_| !args.count);
    let later = end.map(|end| filter.after(end));
    if let Some(end) = end {
        filter.until = Some(end);
        filter.written.insert(Bound::Until, "now".to_owned());
    }
    // The file says which kinds the record holds: an empty answer about the others would read as "none exist".
    let (config, _) = match crate::checked_file(global, out, "query does not run") {
        Ok(file) => file,
        Err(code) => return code,
    };
    with_core(&config, out, async |core| {
        if args.count {
            let doc = core.count(&filter, args.by.map(Into::into), Budget::OPERATOR);
            let doc = doc.await;
            let doc = doc.map_err(|e| Failure::read(&e))?;
            return Ok(out.document(&doc, |style| render::query::count(&doc, style)));
        }
        out.pages(
            &args.page,
            async |cursor| {
                let page = events(&core, &filter, cursor).await?;
                // A pipe has the rows alone, so there a short page would look like the last one.
                let style = out.style();
                if let (Some(later), None, false) = (&later, cursor, style.quiet)
                    && let Ok(doc) = core.count(later, None, Budget::OPERATOR).await
                    && let Some(said) = render::query::later(&doc, later.since)
                {
                    out.line(&said);
                }
                if !(out.json() || style.tty || style.quiet || args.page.all)
                    && let Some(short) = render::query::short(&page, filter.limit)
                {
                    out.line(&short);
                }
                Ok(page)
            },
            |page| page.page.next.as_ref(),
            |page, style, listing| render::query::events(page, filter.limit, style, listing),
        )
        .await
    })
}

/// Runs `work` on the query core of the engines of the environment, as `reader` when the URL names no user.
pub(crate) fn with_core(
    config: &Config,
    out: &Out,
    work: impl AsyncFnOnce(Query) -> Result<u8, Failure>,
) -> u8 {
    let ((ch, pg), runtime) = match crate::engines_and_runtime(User::Reader, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let answered = runtime.block_on(async {
        let core = open(&ch, &pg, config).await;
        work(core.map_err(|e| Failure::read(&e))?).await
    });
    answered.unwrap_or_else(|failure| failure.print(out))
}

/// The query core on the engines `ch` and `pg`, as the user of the URL.
pub(crate) async fn open(ch: &str, pg: &str, config: &Config) -> Result<Query, ReadError> {
    on(Store::connect(ch, pg).await?, pg, config).await
}

/// The query core on `store`, whose PostgreSQL is `pg`.
pub(crate) async fn on(store: Store, pg: &str, config: &Config) -> Result<Query, ReadError> {
    let coordination = Coordination::connect(pg).await?;
    let collect = crate::relay::collect(config);
    let source = crate::config::source(&config.identity, |key| std::env::var(key).ok());
    let kinds = config.kinds.policy().clone();
    Query::new(store, coordination, collect, kinds, source).await
}

/// What `bigbrotr.meta/1` says of this build and of the file.
pub(crate) fn about(config: &Config) -> About {
    let (version, commit) = match bigbrotr_net::VERSION.split_once('+') {
        Some((version, commit)) => (version, Some(commit.to_owned())),
        None => (bigbrotr_net::VERSION, None),
    };
    let serves = |surface| config.serve.surfaces.contains(&surface);
    About {
        software: Software {
            version: version.to_owned(),
            commit,
        },
        access_mode: match config.serve.access {
            Access::Private => AccessMode::Private,
            Access::Public => AccessMode::Public,
        },
        contact: config.identity.contact.clone(),
        api: serves(Surface::Api),
        web: serves(Surface::Web),
        geo: config.census.geo_database.is_some() || config.census.asn_database.is_some(),
        nip66: config.publish.enabled,
        nip85: config.rank.publish.enabled,
        has_seeds: !config.rank.seeds.is_empty(),
    }
}

/// `meta`: what this installation is and has, with the limits of a request with a token.
pub(crate) fn meta(global: &Global, out: &Out) -> u8 {
    let (config, _) = match crate::checked_file(global, out, "meta does not run") {
        Ok(file) => file,
        Err(code) => return code,
    };
    with_core(&config, out, async |core| {
        let budget = Budget::OPERATOR;
        let limits = meta::limits(budget, None, None);
        let doc = core.meta(&about(&config), limits, budget).await;
        let doc = doc.map_err(|e| Failure::read(&e))?;
        Ok(out.document(&doc, |style| render::meta::meta(&doc, style)))
    })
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
    // The bounds of a later page are in its cursor: the core judges them there.
    if args.page.cursor.is_none() {
        filter.check().map_err(|e| Failure::read(&e))?;
    }
    Ok(filter)
}

pub(crate) fn stats(cmd: &StatsCmd) -> Result<u8, Failure> {
    let (question, range, as_of) = cmd.asked();
    let command = format!("stats {}", question.word());
    if let Some(range) = range {
        range_in_order(range)?;
    }
    kept_per_insert_day(question, as_of, &command)?;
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
        Err(bad) => refused_reference(text.trim(), bad, ["a pubkey", "npub1… or nprofile1…"]),
    };
    Err(Failure::usage(
        "the author reference is not valid".into(),
        reason,
        vec!["write the author as hex, npub1… or nprofile1…".into()],
    ))
}

/// Why `text` names nothing: what the object, `what` (`an id`, `a pubkey`), has as hex and as one of its `forms`, and
/// how long `text` is, never `text` itself.
pub(crate) fn refused_reference(text: &str, bad: Bad, [what, forms]: [&str; 2]) -> String {
    let long = text.chars().count();
    match bad {
        Bad::Hex if text.contains(':') => {
            "the pubkey of kind:pubkey:d has 64 lowercase hex characters".to_owned()
        }
        Bad::Hex if long == 64 => {
            format!("{what} has lowercase hex characters, and this has uppercase ones")
        }
        Bad::Hex => format!("{what} has 64 hex characters, and this has {long}"),
        Bad::MixedCase => "this mixes uppercase and lowercase letters".to_owned(),
        Bad::Coordinate => {
            "kind:pubkey:d has the kind of a replaceable event, with no d, or of an addressable one"
                .to_owned()
        }
        Bad::SecretKey => {
            "this is a secret key, which names nothing: never give it to a command as an argument"
                .to_owned()
        }
        Bad::TooLong | Bad::Checksum | Bad::Prefix | Bad::Tlv | Bad::KeyRange => format!(
            "{what} has 64 hex characters, or is a whole {forms}; this has {long} characters and is neither"
        ),
    }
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
fn kept_per_insert_day(
    question: Question,
    as_of: Option<Date>,
    command: &str,
) -> Result<(), Failure> {
    let Some(day) = as_of.filter(|_| !question.per_insert_day()) else {
        return Ok(());
    };
    let ask = format!("bigbrotr {command}");
    let (ask, instead) = match question {
        Question::Authors => (ask, Instead::Recipe(12)),
        Question::Overlap => (ask, Instead::Recipe(13)),
        _ => (
            format!("{ask} --count-by seen_at_any_time --as-of {day}"),
            Instead::Methods("/docs/methods#replication-month"),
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
