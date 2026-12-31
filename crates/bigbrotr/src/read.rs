//! The read commands of the query core: `author`, `coverage`, `query`, `kinds`, `stats` and `rank`
//! (docs/spec/cli.md#author-coverage-query, #stats, #rank), and `meta` (#short-commands). Each refuses what no retry can change
//! before it reaches an engine.

use bigbrotr_core::PubKey;
use bigbrotr_core::clock;
use bigbrotr_core::doc::{
    AccessMode, EventsDoc, FirstCount, Instead, ProblemDoc, ProblemField, ProblemType, QUESTIONS,
    Question, RankEstimateDoc, Software, Sought,
};
use bigbrotr_core::nip19::{AUTHOR_FORMS, Input, decode, encode};
use bigbrotr_core::time::DayOrMonth;
use bigbrotr_query::meta::{self, About};
use bigbrotr_query::stats::{
    self, ArrivalSpreadAsk, AuthorVolumeAsk, AuthorsAsk, CitedAsk, DelayAsk, DeletionComplianceAsk,
    DeletionsAsk, EventsAsk, GroupsAsk, NoHolderLeftAsk, OneGroupAsk, OverlapAsk, Paging, RelayAsk,
    RelayCensusAsk, RelayReachAsk, ReplicationAsk, SelectiveAbsenceAsk, Sort, SpotCheckSort,
    SpotChecksAsk, SummaryAsk, When, Zapped, ZapsAsk,
};
use bigbrotr_query::{
    Budget, By, CoverageFilter, Cursor, Filter, KindsAsk, Newest, Publication, Query, RankAsk,
    ReadError, Wait, in_a_slot, walk,
};
use bigbrotr_serve::settings::{Access, Surface};
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::page::Page;
use clap::error::{ContextKind, ContextValue, ErrorKind};
use schemars::JsonSchema;

use crate::cli::read::{
    self as args, AuthorArgs, CoverageArgs, First, KindsArgs, Periods, QueryArgs, Range, RankArgs,
    StatsArgs, StatsCmd,
};
use crate::cli::{self, Class, Failure, Global, Out, Style, relay_named};
use crate::config::Config;
use crate::date::Date;
use crate::login::User;
use crate::render;

/// The items of a page with no `--limit`, as in the API.
const PAGE: u16 = 100;

/// `author`: `bigbrotr.author/1`.
pub(crate) fn author(args: &AuthorArgs, global: &Global, out: &Out) -> u8 {
    let key = match author_reference(&args.author) {
        Ok(key) => key,
        Err(failure) => return failure.print(out),
    };
    let npub = encode(&Input::Author(key));
    on_core(global, out, async |core| {
        let doc = core.author(&key, Budget::OPERATOR).await;
        let doc = doc.map_err(|e| Failure::read(&e))?;
        Ok(out.document(&doc, |style| render::author::author(&doc, &npub, style)))
    })
}

/// `rank`: the pages of `bigbrotr.rank/1`, or with `--from` one `bigbrotr.rank_estimate/1`.
pub(crate) fn rank(args: &RankArgs, global: &Global, out: &Out) -> u8 {
    let (ask, from) = match ranking(args) {
        Ok(asked) => asked,
        Err(failure) => return failure.print(out),
    };
    let (config, derived) = crate::file_to_read(global);
    let limit = args.page.limit.unwrap_or(PAGE);
    let read = async |core: Query| {
        if let Some(from) = from {
            // The part of the memory that serve has for the same graph, so the two answer alike.
            let doc = estimate(&core, from, limit, derived.split.graph, out).await;
            let doc = doc.map_err(|e| unranked(&e))?;
            unlisted(out, || render::rank::estimate_notes(&doc, out.style()));
            return Ok(out.document(&doc, |style| render::rank::estimate(&doc, style)));
        }
        let mut is_first = true;
        out.pages(
            &args.page,
            |_| "no key is in this ranking".to_owned(),
            async |after| {
                let doc = core.rank(&ask, limit, after, Budget::OPERATOR).await;
                let doc = doc.map_err(|e| unranked(&e))?;
                if std::mem::take(&mut is_first) {
                    unlisted(out, || render::rank::notes(&doc, out.style()));
                }
                Ok(doc)
            },
            |doc| doc.page.next.as_ref(),
            render::rank::rank,
        )
        .await
    };
    with_core(&config, out, async |core| {
        or_the_first_day(out, false, read(core).await)
    })
}

/// What `rank` asks, and the key of `--from`, or the refusal of what no retry can change.
fn ranking(args: &RankArgs) -> Result<(RankAsk, Option<PubKey>), Failure> {
    if let Some(day) = args.as_of {
        let instead = Instead::Methods("rank");
        return Err(last_state(day, "bigbrotr rank".to_owned(), instead));
    }
    let key = |text: &Option<String>| text.as_deref().map(author_reference).transpose();
    let ask = RankAsk {
        pubkey: key(&args.pubkey)?,
        min_rank: args.min_rank,
        as_of: None,
    };
    Ok((ask, key(&args.from)?))
}

/// The ranking from `from` over the graph of the newest converged run, which this process reads for the one answer: at
/// most `bound` bytes, counted before the read.
async fn estimate(
    core: &Query,
    from: PubKey,
    limit: u16,
    bound: u64,
    out: &Out,
) -> Result<RankEstimateDoc, ReadError> {
    let budget = Budget::OPERATOR;
    let runs = core.walked(budget).await?;
    let run = *runs.first().ok_or(ReadError::RankUnavailable {
        last: None,
        over: None,
        first: None,
        failed: None,
    })?;
    let need = run.need_bytes(1);
    if need > bound {
        return Err(core.too_large(run, (need, bound), budget).await);
    }
    let from = core.walk_source(run, from, budget).await?;
    if out.style().tty {
        out.step(|style| render::rank::reading(&run, style));
    }
    let graph = core.out_graph(run).await?;
    let walks = walk(graph, run, from, limit).await?;
    core.estimated(&walks, budget).await
}

/// A refusal of the ranking: with no seeds, the page that says how to set them too.
fn unranked(e: &ReadError) -> Failure {
    let mut failure = Failure::read(e);
    let ranking = Sought::Ranking;
    if matches!(e, ReadError::NotFound { what } if *what == ranking) {
        let page = crate::site::here("setup#rank");
        failure.problem.fix.push(page);
    }
    failure
}

/// The facts of a document that are no rows of its list, on stderr where stdout has the rows alone.
fn unlisted(out: &Out, notes: impl FnOnce() -> Vec<String>) {
    let style = out.style();
    if !(out.json() || style.tty || style.quiet) {
        for line in notes() {
            out.line(&line);
        }
    }
}

/// `coverage`: the pages of `bigbrotr.coverage/1`.
pub(crate) fn coverage(args: &CoverageArgs, global: &Global, out: &Out) -> u8 {
    let (by, filter) = match covered(args) {
        Ok(asked) => asked,
        Err(failure) => return failure.print(out),
    };
    on_core(global, out, async |core| {
        out.pages(
            &args.page,
            // before the first counted day nothing was looked for: `when_counted` says it
            |doc| match doc.first_count {
                Some(_) => String::new(),
                None => "no relay and no month matches".to_owned(),
            },
            async |after| {
                let limit = args.page.limit.unwrap_or(PAGE);
                let doc = core.coverage(by, &filter, limit, after, Budget::OPERATOR);
                let doc = doc.await.map_err(|e| Failure::read(&e))?;
                let first = doc.first_count.as_ref().filter(|_| after.is_none());
                // `-q` in a pipe has no text that could say why there is no row
                let is_silent = out.style().quiet && !out.style().tty && !out.json();
                if let Some(first) = first.filter(|_| is_silent) {
                    return Err(Failure::read(&ReadError::NoStatistics(first.clone())));
                }
                when_counted(out, first);
                Ok(doc)
            },
            |doc| doc.page.next.as_ref(),
            render::coverage::coverage,
        )
        .await
    })
}

fn covered(args: &CoverageArgs) -> Result<(By, CoverageFilter), Failure> {
    range_in_order(&args.range)?;
    let relay = args.relay.as_deref().map(relay_named).transpose()?;
    let (since, until) = ends(&args.range);
    let second = |ms: i64| u64::try_from(ms / 1_000).unwrap_or(0);
    let filter = CoverageFilter {
        relay,
        network: args
            .network
            .iter()
            .map(|n| crate::relay::network(*n))
            .collect(),
        state: args
            .state
            .iter()
            .map(|s| crate::relay::relay_state(*s))
            .collect(),
        method: args.method.map(Into::into),
        status: args.status,
        since: since.map(|day| second(day.first().start_ms())),
        // the last second of the day
        until: until.map(|day| second(day.last().start_ms()) + 86_399),
    };
    let by = match args.by {
        cli::read::By::Relay => By::Relay,
        cli::read::By::Month => By::Month,
    };
    Ok((by, filter))
}

/// The ends of a range, `--month` as both.
fn ends(range: &Range) -> (Option<DayOrMonth>, Option<DayOrMonth>) {
    match range.month {
        Some(month) => (
            Some(DayOrMonth::Month(month)),
            Some(DayOrMonth::Month(month)),
        ),
        None => (range.since, range.until),
    }
}

/// Runs `ask` on the query core, as `reader` when the URL names no user.
fn on_core(global: &Global, out: &Out, ask: impl AsyncFnOnce(Query) -> Result<u8, Failure>) -> u8 {
    // The file says which kinds the record holds: an empty answer about the others would read as "none exist".
    let (config, _) = crate::file_to_read(global);
    with_core(&config, out, ask)
}

/// `query`: the pages of `bigbrotr.events/1`, or with `--count` one `bigbrotr.count/1`, as `reader` when
/// `BIGBROTR_CLICKHOUSE_URL` names no user, under the budget of the operator.
pub(crate) fn query(args: &QueryArgs, global: &Global, out: &Out) -> u8 {
    let now_ms = clock::now_ms();
    let filter = match asked(args, now_ms) {
        Ok(filter) => filter,
        Err(failure) => return failure.print(out),
    };
    let newest = Newest::ToNow(now_ms);
    let later = newest.end(&filter).map(|end| (end, filter.after(end)));
    on_core(global, out, async |core| {
        if args.count {
            let budget = Budget::OPERATOR;
            let (number, behind) = core.count_parts(&filter, args.by.map(Into::into), budget);
            let parts = async { tokio::join!(number, in_a_slot(behind)) };
            let doc = core.counted(budget, parts).await;
            let doc = doc.map_err(|e| Failure::read(&e))?;
            let style = out.style();
            // a pipe has the number alone
            if !(out.json() || style.tty || style.quiet) {
                for line in render::query::beside_count(&doc, style) {
                    out.line(&line);
                }
            }
            return Ok(out.document(&doc, |style| render::query::count(&doc, style)));
        }
        out.pages(
            &args.page,
            render::query::no_event,
            async |cursor| {
                let page = events(&core, &filter, newest, cursor).await?;
                // A pipe has the rows alone, so there a short page would look like the last one.
                let style = out.style();
                if let (Some((end, later)), None, false) = (&later, cursor, style.quiet)
                    && let Ok(doc) = core.count(later, None, Budget::OPERATOR).await
                    && let Some(said) = render::query::later(&doc, *end, style)
                {
                    out.line(&said);
                }
                let is_piped = !(out.json() || style.tty || style.quiet);
                if let Some(why) = render::query::no_list(&page).filter(|_| is_piped) {
                    out.line(&why);
                }
                if is_piped
                    && !args.page.all
                    && let Some(short) = render::query::short(&page, filter.limit)
                {
                    out.line(&short);
                }
                if is_piped && (!args.page.all || page.page.next.is_none()) {
                    let missed = render::query::missed(&page);
                    for line in missed.into_iter().chain(render::query::searched(&page)) {
                        out.line(&line);
                    }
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
    from_core(config, out, work).unwrap_or_else(|code| code)
}

/// `with_core` for a command that goes on with what `work` read: `Err` is the exit code after the problem.
pub(crate) fn from_core<T>(
    config: &Config,
    out: &Out,
    work: impl AsyncFnOnce(Query) -> Result<T, Failure>,
) -> Result<T, u8> {
    let ((ch, pg), runtime) = crate::engines_and_runtime(User::Reader, out)?;
    let read = runtime.block_on(async {
        let core = open(&ch, &pg, config).await;
        work(core.map_err(|e| Failure::read(&e))?).await
    });
    read.map_err(|failure| failure.print(out))
}

/// The query core on the engines `ch` and `pg`, as the user of the URL.
pub(crate) async fn open(ch: &str, pg: &str, config: &Config) -> Result<Query, ReadError> {
    let store = Store::connect(ch, pg).await?.ending_dropped_reads();
    on(store, pg, config).await
}

/// The query core on `store`, whose PostgreSQL is `pg`.
pub(crate) async fn on(store: Store, pg: &str, config: &Config) -> Result<Query, ReadError> {
    let coordination = Coordination::connect(pg).await?;
    let collect = crate::relay::collect(config);
    let source = crate::config::source(&config.identity, |key| std::env::var(key).ok());
    let kinds = config.kinds.policy().clone();
    let core = Query::new(store, coordination, collect, kinds, source).await?;
    let core = core.ranking(!config.rank.seeds.is_empty());
    let publications = [
        (Publication::Nip66, config.publish.enabled),
        (Publication::Nip85, config.rank.publish.enabled),
    ];
    let on = publications.into_iter().filter(|(_, on)| *on);
    let on: Vec<Publication> = on.map(|(publication, _)| publication).collect();
    Ok(core.with_own_events(&on))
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
        relay: serves(Surface::Relay),
        geo: config.census.geo_database.is_some() || config.census.asn_database.is_some(),
        nip66: config.publish.enabled,
        nip85: config.rank.publish.enabled,
        nip85_served: serves(Surface::Relay),
        nip85_relays: !config.rank.publish.relays.is_empty(),
    }
}

/// `meta`: what this installation is and has, with the limits of a request with a token.
pub(crate) fn meta(global: &Global, out: &Out) -> u8 {
    let (config, _) = crate::file_to_read(global);
    with_core(&config, out, async |core| {
        let budget = Budget::OPERATOR;
        let limits = meta::limits(budget, None, None);
        let doc = core.meta(&about(&config), limits, budget).await;
        let doc = doc.map_err(|e| Failure::read(&e))?;
        Ok(out.document(&doc, |style| render::meta::meta(&doc, style)))
    })
}

/// The page of the events of `filter` after `cursor`.
async fn events(
    core: &Query,
    filter: &Filter,
    newest: Newest,
    cursor: Option<&str>,
) -> Result<EventsDoc, Failure> {
    let after = cursor.map(Cursor::parse).transpose();
    let after = after.map_err(|e| Failure::read(&e))?;
    let (budget, wait) = (Budget::OPERATOR, Wait::of(Budget::OPERATOR));
    let rows = core.rows(filter, newest, after.as_ref(), None, budget, &wait);
    let both = async { tokio::join!(rows, in_a_slot(core.matching(budget, &wait))) };
    core.paged(budget, both)
        .await
        .map_err(|e| Failure::read(&e))
}

/// The filter of `query` at `now_ms`: the JSON or its fields as flags, then the order and the page size of the flags
/// that go with both.
fn asked(args: &QueryArgs, now_ms: i64) -> Result<Filter, Failure> {
    let mut filter = match &args.filter {
        Some(json) => Filter::parse(json.as_bytes(), now_ms),
        None => {
            let mut fields = args.fields.parameters();
            // its number is a name that the core does not read
            for (_, relay) in fields.iter_mut().filter(|(name, _)| name == "relay") {
                if cli::is_relay_number(relay) {
                    *relay = relay_named(relay)?.as_str().to_owned();
                }
            }
            Filter::of_parameters(&fields, now_ms)
        }
    }
    .and_then(|filter| match &args.with {
        Some(names) => filter.with(names),
        None => Ok(filter),
    })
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

/// `kinds`: `bigbrotr.kinds/1` from the build and the configuration, no engine.
pub(crate) fn kinds(args: &KindsArgs, global: &Global, out: &Out) -> u8 {
    let (config, _) = match crate::checked_file(global, out, "kinds does not run") {
        Ok(file) => file,
        Err(code) => return code,
    };
    let ask = KindsAsk {
        kinds: args.kinds.kinds.clone(),
        families: args.families.family.clone(),
    };
    match bigbrotr_query::kinds(&ask, config.kinds.policy(), clock::now_ms()) {
        Ok(doc) => out.document(&doc, |style| render::kinds::kinds(&doc, style)),
        Err(e) => Failure::read(&e).print(out),
    }
}

/// `stats`: `bigbrotr.stats/1`, every question with its answer now; `stats <question>`: the pages of the document of the
/// question, or its one document.
pub(crate) fn stats(args: &StatsArgs, global: &Global, out: &Out) -> u8 {
    let Some(cmd) = &args.question else {
        return stats_index(global, out);
    };
    let ask = match question(cmd) {
        Ok(ask) => ask,
        Err(failure) => return failure.print(out),
    };
    let is_csv = cmd.file().map_or(Ok(false), |file| file.is_csv(out.json()));
    let is_csv = match is_csv {
        Ok(is_csv) => is_csv,
        Err(failure) => return failure.print(out),
    };
    let budget = Budget::OPERATOR;
    let read = async |core| match &ask {
        Ask::Events(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::events(&core, ask, after, budget).await
            })
            .await
        }
        Ask::Replication(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::replication(&core, ask, after, budget).await
            })
            .await
        }
        Ask::Authors(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::authors(&core, ask, after, budget).await
            })
            .await
        }
        Ask::AuthorVolume(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::author_volume(&core, ask, after, budget).await
            })
            .await
        }
        Ask::Cited(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::cited(&core, ask, after, budget).await
            })
            .await
        }
        Ask::Delay(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::delay(&core, ask, after, budget).await
            })
            .await
        }
        Ask::Deletions(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::deletions(&core, ask, after, budget).await
            })
            .await
        }
        Ask::Overlap(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::overlap(&core, ask, after, budget).await
            })
            .await
        }
        Ask::Summary(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::summary(&core, ask, after, budget).await
            })
            .await
        }
        Ask::ArrivalSpread(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::arrival_spread(&core, ask, after, budget).await
            })
            .await
        }
        Ask::SpotChecks(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::spot_checks(&core, ask, after, budget).await
            })
            .await
        }
        Ask::DeletionCompliance(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::deletion_compliance(&core, ask, after, budget).await
            })
            .await
        }
        Ask::NoHolderLeft(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::no_holder_left(&core, ask, after, budget).await
            })
            .await
        }
        Ask::SelectiveAbsence(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::selective_absence(&core, ask, after, budget).await
            })
            .await
        }
        Ask::RelayReach(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::relay_reach(&core, ask, after, budget).await
            })
            .await
        }
        Ask::RelayCensus(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::relay_census(&core, ask, after, budget).await
            })
            .await
        }
        Ask::OneGroup(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::one_group(&core, ask, after, budget).await
            })
            .await
        }
        Ask::Zaps(ask, page) => {
            answer(out, page, is_csv, async |after| {
                stats::zaps(&core, ask, after, budget).await
            })
            .await
        }
        Ask::Relay(ask) => {
            let doc = stats::relay(&core, ask, budget).await;
            let doc = doc.map_err(|e| Failure::read(&e))?;
            if notes_apart(out, false) {
                for line in render::stats::notes(&doc, out.style()) {
                    out.line(&line);
                }
            }
            Ok(out.document(&doc, |style| render::stats::relay(&doc, style)))
        }
    };
    on_core(global, out, async |core| {
        or_the_first_day(out, is_csv, read(core).await)
    })
}

/// What `read` gives; before the first counted day the text says when that is, and nothing is wrong. A program that asked
/// for a document gets the problem, as over HTTP, and so does everybody when that count failed.
fn or_the_first_day(out: &Out, is_csv: bool, read: Result<u8, Failure>) -> Result<u8, Failure> {
    let failure = match read {
        // `-q` in a pipe has no text that could say it
        Err(failure) if !out.json() && !is_csv && (out.style().tty || !out.style().quiet) => {
            failure
        }
        read => return read,
    };
    let first = failure.problem.first_count.as_ref();
    let Some(first) = first.filter(|first| first.failed.is_none()) else {
        return Err(failure);
    };
    let is_rank = failure.problem.is(ProblemType::RankUnavailable);
    let text = |style: &Style| match is_rank {
        true => render::rank::first_day(&failure.problem.detail),
        false => render::stats::first_day(first, style),
    };
    if out.style().tty {
        return Ok(out.document(first, text));
    }
    out.line(text(out.style()).trim_end());
    Ok(0)
}

/// On stderr of a pipe, for a document that an installation has before its first counted day: when that day is counted.
fn when_counted(out: &Out, first: Option<&FirstCount>) {
    let style = out.style();
    if let Some(first) = first
        && !(style.tty || style.quiet || out.json())
    {
        out.line(render::stats::first_day(first, style).trim_end());
    }
}

/// `stats` with no question.
fn stats_index(global: &Global, out: &Out) -> u8 {
    on_core(global, out, async |core| {
        let doc = stats::index(&core, Budget::OPERATOR).await;
        let doc = doc.map_err(|e| Failure::read(&e))?;
        when_counted(out, doc.first_count.as_ref());
        let is_counted = doc.first_count.is_none();
        if is_counted && !out.style().tty && !out.style().quiet && !out.json() {
            for line in render::stats::no_answer(&doc) {
                out.line(&line);
            }
        }
        Ok(out.document(&doc, |style| render::stats::index(&doc, style)))
    })
}

/// A question as the query core takes it.
enum Ask<'a> {
    Events(EventsAsk, &'a Page),
    Replication(ReplicationAsk, &'a Page),
    Authors(AuthorsAsk, &'a Page),
    AuthorVolume(AuthorVolumeAsk, &'a Page),
    Cited(CitedAsk, &'a Page),
    Delay(DelayAsk, &'a Page),
    Deletions(DeletionsAsk, &'a Page),
    Overlap(OverlapAsk, &'a Page),
    Summary(SummaryAsk, &'a Page),
    ArrivalSpread(ArrivalSpreadAsk, &'a Page),
    SpotChecks(SpotChecksAsk, &'a Page),
    DeletionCompliance(DeletionComplianceAsk, &'a Page),
    NoHolderLeft(NoHolderLeftAsk, &'a Page),
    SelectiveAbsence(SelectiveAbsenceAsk, &'a Page),
    RelayReach(RelayReachAsk, &'a Page),
    RelayCensus(RelayCensusAsk, &'a Page),
    OneGroup(OneGroupAsk, &'a Page),
    Zaps(ZapsAsk, &'a Page),
    Relay(RelayAsk),
}

/// The pages of an answer. A pipe and a file have its rows alone, so what stands under them goes to stderr after the last
/// page, each line once.
async fn answer<D: render::stats::Paged + JsonSchema>(
    out: &Out,
    page: &Page,
    is_csv: bool,
    read: impl AsyncFn(Paging<'_>) -> Result<D, ReadError>,
) -> Result<u8, Failure> {
    let limit = page.limit.unwrap_or(PAGE);
    let mut said = Vec::new();
    let read = async |after: Option<&str>| {
        let doc = read(Paging { limit, after }).await;
        let doc = doc.map_err(|e| Failure::read(&e))?;
        if notes_apart(out, is_csv) {
            render::stats::notes_of_walk(&mut said, render::stats::notes(&doc, out.style()));
        }
        Ok(doc)
    };
    let none = render::stats::none::<D>;
    let code = match is_csv {
        true => out.csv(page, read, |doc| doc.next()).await,
        false => {
            let rows = render::stats::answer;
            out.pages(page, none, read, |doc| doc.next(), rows).await
        }
    };
    // also when a later page failed: the rows before it are printed
    for line in &said {
        out.line(line);
    }
    code
}

/// Whether the lines of an answer that are no rows go to stderr.
fn notes_apart(out: &Out, is_csv: bool) -> bool {
    let style = out.style();
    (is_csv || !style.tty) && !out.json() && !style.quiet
}

/// The question of `cmd`, or the refusal of what no retry can change.
fn question(cmd: &StatsCmd) -> Result<Ask<'_>, Failure> {
    let (question, range, as_of) = cmd.asked();
    let command = format!("stats {}", question.word());
    let (since, until) = range.map_or((None, None), Periods::ends);
    let named = match since {
        Some(First::At(since)) => Some(since),
        _ => None,
    };
    let (first, last) = (named.map(DayOrMonth::first), until.map(DayOrMonth::last));
    in_order(first, last, ["since", "until"])?;
    kept_per_insert_day(question, as_of, &command)?;
    let when = |end: Option<DayOrMonth>, field: &str| {
        end.map(|end| When::of(end).map_err(|e| out_of_range(e, end.first(), field)))
            .transpose()
    };
    let range = stats::Range {
        since: match (since, when(named, "since")?) {
            (Some(First::All), _) => stats::Since::All,
            (_, named) => named.map_or(stats::Since::Recent, stats::Since::At),
        },
        until: when(until, "until")?,
    };
    let as_of = as_of
        .map(|day| stats::day_number(day).map_err(|e| out_of_range(e, day, "as_of")))
        .transpose()?;
    let url = |url: &Option<String>| url.as_deref().map(relay_named).transpose();
    Ok(match cmd {
        StatsCmd::Cited {
            reference,
            only,
            page,
            ..
        } => {
            let ask = CitedAsk {
                reference: (*reference).into(),
                only: only.map(Into::into),
                as_of,
            };
            Ask::Cited(ask, page)
        }
        StatsCmd::Events {
            kinds,
            groups,
            period,
            against,
            page,
            ..
        } => {
            let (groups, sort) = grouped(kinds, groups);
            let period = period.map(Into::into);
            let compare = against.compare.map(Into::into);
            Ask::Events(
                EventsAsk {
                    range,
                    groups,
                    sort,
                    period,
                    compare,
                    as_of,
                    without_disk: false,
                },
                page,
            )
        }
        StatsCmd::Replication {
            kinds,
            count_by,
            order,
            against,
            page,
            ..
        } => {
            let compare = against.compare.map(Into::into);
            let kinds = kinds.kinds.clone();
            let count_by = (*count_by).into();
            let sort = sorted(order);
            Ask::Replication(
                ReplicationAsk {
                    range,
                    kinds,
                    count_by,
                    sort,
                    compare,
                    as_of,
                },
                page,
            )
        }
        StatsCmd::Authors {
            period,
            against,
            page,
            ..
        } => {
            let period = period.map(Into::into);
            let compare = against.compare.map(Into::into);
            Ask::Authors(
                AuthorsAsk {
                    range,
                    period,
                    compare,
                    as_of,
                },
                page,
            )
        }
        StatsCmd::AuthorVolume {
            kinds,
            groups,
            against,
            page,
            ..
        } => {
            let (groups, sort) = grouped(kinds, groups);
            let compare = against.compare.map(Into::into);
            Ask::AuthorVolume(
                AuthorVolumeAsk {
                    range,
                    groups,
                    sort,
                    compare,
                    as_of,
                },
                page,
            )
        }
        StatsCmd::Delay {
            kinds, order, page, ..
        } => {
            let kinds = kinds.kinds.clone();
            let sort = sorted(order);
            Ask::Delay(
                DelayAsk {
                    range,
                    kinds,
                    sort,
                    as_of,
                },
                page,
            )
        }
        StatsCmd::Deletions { against, page, .. } => {
            let compare = against.compare.map(Into::into);
            Ask::Deletions(
                DeletionsAsk {
                    range,
                    compare,
                    as_of,
                },
                page,
            )
        }
        StatsCmd::Overlap {
            relay,
            relay_a,
            relay_b,
            group_containment,
            group_min_shared,
            largest,
            order,
            page,
            ..
        } => {
            let start = OverlapAsk::default();
            let ask = OverlapAsk {
                range,
                relay: url(relay)?,
                pair: url(relay_a)?.zip(url(relay_b)?),
                largest: *largest,
                sort: sorted(order),
                group_containment: group_containment.unwrap_or(start.group_containment),
                group_min_shared: group_min_shared.unwrap_or(start.group_min_shared),
                as_of,
            };
            Ask::Overlap(ask, page)
        }
        StatsCmd::Summary { name, page, .. } => {
            let names = name.clone();
            Ask::Summary(
                SummaryAsk {
                    names,
                    range,
                    as_of,
                },
                page,
            )
        }
        StatsCmd::ArrivalSpread {
            kinds, order, page, ..
        } => {
            let kinds = kinds.kinds.clone();
            let ask = ArrivalSpreadAsk {
                range,
                kinds,
                sort: sorted(order),
                as_of,
            };
            Ask::ArrivalSpread(ask, page)
        }
        StatsCmd::SpotChecks {
            relay,
            min_answers,
            sort,
            page,
            ..
        } => {
            let start = SpotChecksAsk::default();
            let ask = SpotChecksAsk {
                range,
                relay: url(&relay.relay)?,
                min_answers: min_answers.unwrap_or(start.min_answers),
                sort: sort.map_or(start.sort, Into::into),
                as_of,
            };
            Ask::SpotChecks(ask, page)
        }
        StatsCmd::DeletionCompliance {
            relay,
            kinds,
            order,
            page,
            ..
        } => {
            let ask = DeletionComplianceAsk {
                range,
                relay: url(&relay.relay)?,
                kinds: kinds.kinds.clone(),
                sort: sorted(order),
                as_of,
            };
            Ask::DeletionCompliance(ask, page)
        }
        StatsCmd::NoHolderLeft {
            kinds, order, page, ..
        } => {
            let kinds = kinds.kinds.clone();
            let ask = NoHolderLeftAsk {
                range,
                kinds,
                sort: sorted(order),
                as_of,
            };
            Ask::NoHolderLeft(ask, page)
        }
        StatsCmd::SelectiveAbsence {
            relay,
            kinds,
            author_share,
            relay_share,
            order,
            page,
            ..
        } => {
            let start = SelectiveAbsenceAsk::default();
            let ask = SelectiveAbsenceAsk {
                range,
                relay: url(&relay.relay)?,
                kinds: kinds.kinds.clone(),
                author_share: author_share.unwrap_or(start.author_share),
                relay_share: relay_share.unwrap_or(start.relay_share),
                sort: sorted(order),
                as_of,
            };
            Ask::SelectiveAbsence(ask, page)
        }
        StatsCmd::RelayReach {
            relay,
            days,
            min_checks,
            network,
            page,
            ..
        } => {
            let start = RelayReachAsk::default();
            let ask = RelayReachAsk {
                days: days.map_or(start.days, Into::into),
                min_checks: min_checks.unwrap_or(start.min_checks),
                network: network.map(crate::relay::network),
                relay: url(&relay.relay)?,
                as_of,
            };
            Ask::RelayReach(ask, page)
        }
        StatsCmd::RelayCensus {
            by, scope, page, ..
        } => {
            let ask = RelayCensusAsk {
                range,
                by: by.unwrap_or_default(),
                scope: scope.unwrap_or_default(),
                as_of,
            };
            Ask::RelayCensus(ask, page)
        }
        StatsCmd::OneGroup { by, page, .. } => {
            let by = *by;
            Ask::OneGroup(OneGroupAsk { range, by, as_of }, page)
        }
        StatsCmd::Zaps {
            target_type,
            target,
            page,
            ..
        } => {
            let target = target.as_deref().map(|text| Zapped::parse(text.trim()));
            let ask = ZapsAsk {
                range,
                target_type: target_type.map(Into::into),
                target: target.transpose().map_err(|why| {
                    Failure::usage(
                        "the target is not valid".into(),
                        why,
                        vec!["write a key as hex, npub1… or nprofile1…, an event as hex, note1… or nevent1…".into()],
                    )
                })?,
                as_of,
            };
            Ask::Zaps(ask, page)
        }
        StatsCmd::Relay { url, .. } => {
            let url = relay_named(url)?;
            Ask::Relay(RelayAsk { url, range, as_of })
        }
    })
}

/// The groups and the order that the flags of a question by kind ask for.
fn grouped(kinds: &args::Kinds, groups: &args::KindGroups) -> (GroupsAsk, Sort) {
    let ask = GroupsAsk {
        by: groups.by.map(Into::into).unwrap_or_default(),
        kinds: kinds.kinds.clone(),
        families: groups.families.family.clone(),
    };
    (ask, sorted(&groups.order))
}

fn sorted(order: &args::Order) -> Sort {
    match order.sort {
        None | Some(args::Sort::Start) => Sort::Start,
        Some(args::Sort::Events) => Sort::Events,
    }
}

impl From<args::SpotCheckSort> for SpotCheckSort {
    fn from(sort: args::SpotCheckSort) -> SpotCheckSort {
        match sort {
            args::SpotCheckSort::NotServedShare => SpotCheckSort::NotServedShare,
            args::SpotCheckSort::ServedShare => SpotCheckSort::ServedShare,
            args::SpotCheckSort::Relay => SpotCheckSort::Relay,
        }
    }
}

/// A day that the statistics cannot hold.
fn out_of_range(reason: String, day: impl std::fmt::Display, field: &str) -> Failure {
    invalid_filter(
        (field, reason),
        format!("{day} is out of the range of the statistics"),
        "a day of the statistics is from 1970-01-01 to 2149-06-06".into(),
        "give a day in this range".into(),
    )
}

/// The failure of `stats <word>` with a word that is no question of this release (docs/spec/api.md#res-stats: a question
/// of a later release is not found), and of `--compare` on a question that takes none; `None` for another error of clap.
pub(crate) fn no_question(e: &clap::Error) -> Option<Failure> {
    // The usage line is where clap names the command that the word was given to.
    let of_stats = matches!(
        e.get(ContextKind::Usage),
        Some(ContextValue::StyledStr(line)) if line.to_string().contains("bigbrotr stats")
    );
    let flag = matches!(e.get(ContextKind::InvalidArg), Some(ContextValue::String(arg)) if arg == "--compare");
    match e.kind() {
        ErrorKind::InvalidSubcommand if of_stats => Some(Failure::not_found(
            Sought::Question,
            "stats has no such question".into(),
            "the word after stats is no question of this release".into(),
            vec!["bigbrotr stats --help".into()],
        )),
        ErrorKind::UnknownArgument if of_stats && flag => {
            let with = QUESTIONS
                .iter()
                .filter(|q| q.built.is_some_and(|b| b.field.is_some()));
            let with: Vec<String> = with.map(|q| q.name.replace('_', "-")).collect();
            Some(invalid_filter(
                ("compare", "no number stands for this command".into()),
                "this stats command takes no --compare".into(),
                format!(
                    "a change is of the one number that stands for a question: {} have one",
                    with.join(", ")
                ),
                "leave out --compare".into(),
            ))
        }
        _ => None,
    }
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
        Err(bad) => bad.words(text.trim(), AUTHOR_FORMS),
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
fn kept_per_insert_day(
    question: Question,
    as_of: Option<Date>,
    command: &str,
) -> Result<(), Failure> {
    let Some(day) = as_of.filter(|_| !question.per_insert_day()) else {
        return Ok(());
    };
    let ask = format!("bigbrotr {command}");
    let ask = match question {
        // its default count keeps the insert days
        Question::Replication(_) => format!("{ask} --count-by seen_at_any_time --as-of {day}"),
        _ => ask,
    };
    Err(last_state(day, ask, question.instead()))
}

/// The refusal of `--as-of` where only the last state is kept; `ask`: the command that answers.
fn last_state(day: Date, ask: String, instead: Instead) -> Failure {
    let problem = ProblemDoc::cut_not_kept(day.to_string(), None, ask, instead);
    Failure {
        class: Class::Usage,
        problem: Box::new(problem),
    }
}
