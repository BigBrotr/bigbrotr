//! The places in the terminal (docs/spec/cli.md#places). Each place of serve is a command with the word of its address:
//! `/event/{id}` is `bigbrotr event ID`, and `/event/{id}/relays` is `bigbrotr event ID --relays`. Its options are the
//! parameters of the place and the sections of its page; its answer is that of the page, and with `--json` that of `/v1`.

use std::sync::LazyLock;
use std::time::Duration;

use bigbrotr_core::doc::ProblemField;
use bigbrotr_core::filter::Filter;
use bigbrotr_query::{Installation, ReadError, Shown, invalid};
use bigbrotr_serve::access::Access;
use bigbrotr_serve::http::App;
use bigbrotr_serve::place::{self, Asked, Form, Known, Said, Section};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::{Store, interrupt};
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Args, Command, FromArgMatches, Subcommand};

use crate::cli::help::PARTS;
use crate::cli::{Failure, Global, Out, RelayCmd};
use crate::settings::show::loaded;
use crate::{User, open, read};

/// The places that this binary answers.
static PLACES: LazyLock<Vec<Known>> = LazyLock::new(place::all);

/// How often `--follow` asks for what came since.
const AGAIN: Duration = Duration::from_secs(1);
/// The time between two screens of `--watch`.
const WATCH: Duration = Duration::from_secs(2);
/// The longest wait for the graph of the ranking, which each command reads anew.
const FOR_THE_GRAPH: Duration = Duration::from_secs(600);
/// The rows of a page of `--all` and of `--follow`, the most that a place gives.
const MOST: &str = "500";

/// A command of a place, as it was typed.
#[derive(Clone, Debug)]
pub(crate) struct PlaceCmd {
    word: &'static str,
    /// The values of its names.
    names: Vec<String>,
    parameters: Vec<(String, String)>,
    /// A whole filter of NIP-01.
    filter: Option<String>,
    /// The section, or the place under this one, that an option names.
    part: Option<String>,
    rows: Option<char>,
    all: bool,
    watch: bool,
    follow: bool,
}

/// The word of the command of `known`.
fn word(known: &Known) -> &'static str {
    known.address.split('/').nth(1).unwrap_or_default()
}

/// What stands behind the names of its address: `relays` of `/event/{id}/relays`.
fn under(known: &Known) -> Option<&'static str> {
    let words = known.address.split('/').skip(2);
    words.into_iter().find(|word| !word.starts_with('{'))
}

fn of(word_asked: &str) -> impl Iterator<Item = &'static Known> {
    PLACES.iter().filter(move |known| word(known) == word_asked)
}

/// The words of all places, each once.
pub(crate) fn words() -> Vec<&'static str> {
    let mut words: Vec<&str> = PLACES.iter().map(word).collect();
    words.sort_unstable();
    words.dedup();
    words
}

/// The options that name a part of the page of `word`: its sections, and the places under it.
fn parts(word: &str) -> Vec<&'static str> {
    let mut parts: Vec<&str> = of(word)
        .flat_map(|known| known.sections.iter().map(|(id, _)| *id).chain(under(known)))
        .collect();
    parts.sort_unstable();
    parts.dedup();
    parts
}

fn parameters(word: &str) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = Vec::new();
    for (name, says) in of(word).flat_map(|known| (known.parameters)()) {
        if !all.iter().any(|(known, _)| *known == name) {
            all.push((name, says));
        }
    }
    all
}

/// The parameters that the command `word` takes as words.
fn as_words(word: &str) -> Vec<&'static str> {
    of(word).flat_map(|known| known.words).copied().collect()
}

/// The parameters of `word` that a whole filter of NIP-01 stands for.
fn of_a_filter(word: &str) -> Vec<&'static str> {
    let known = of(word).flat_map(|known| known.of_a_filter);
    known.copied().collect()
}

/// The whole filter in place of the options `same`.
fn filter_argument(same: &[&str]) -> Arg {
    let filter = Arg::new("filter").value_name("FILTER").help(
        "A whole filter of NIP-01, one JSON object in quotes, in place of the options that say the same",
    );
    filter.conflicts_with_all(same.iter().map(|name| format!("given.{name}")))
}

fn option(name: &str, says: String) -> Arg {
    let option = Arg::new(format!("given.{name}")).long(name.replace('_', "-"));
    // some can be given again: the place says which
    let option = option.action(ArgAction::Append);
    let option = option.value_name(name.to_uppercase()).help(says);
    option.allow_hyphen_values(true)
}

/// Which events: the options of `events` that choose them, for a command that does something else with these events.
#[derive(Clone, Debug)]
pub(crate) struct Question {
    /// Each option as it was typed, and `filter` for a whole one.
    pub(crate) given: Vec<(String, String)>,
}

impl Question {
    fn options() -> Vec<(String, String)> {
        let of_a_filter = of_a_filter("events");
        let mut all = parameters("events");
        all.retain(|(name, _)| of_a_filter.contains(&name.as_str()) || name == "relay");
        all
    }

    /// Its filter at `now_ms`.
    pub(crate) fn filter(&self, now_ms: i64) -> Result<Filter, ReadError> {
        let given = self.given.iter();
        let given = given.map(|(name, value)| (name.as_str(), value.as_str()));
        let (whole, options): (Vec<_>, Vec<_>) = given.partition(|(name, _)| *name == "filter");
        let options = Filter::asked(options, now_ms).map_err(invalid)?;
        let Some((_, json)) = whole.first() else {
            return Ok(options);
        };
        let wrong = || {
            let reason = "not one JSON object, a filter of NIP-01".to_owned();
            invalid(vec![ProblemField::new("filter", reason)])
        };
        let whole = serde_json::from_str(json).map_err(|_| wrong())?;
        Ok(Filter {
            relay: options.relay,
            ..Filter::nostr(&whole).map_err(invalid)?
        })
    }
}

impl Args for Question {
    fn augment_args(command: Command) -> Command {
        let command = command.arg(filter_argument(&of_a_filter("events")));
        let options = Question::options().into_iter();
        command.args(options.map(|(name, says)| option(&name, says)))
    }

    fn augment_args_for_update(command: Command) -> Command {
        Question::augment_args(command)
    }
}

impl FromArgMatches for Question {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Question, clap::Error> {
        let whole = matches.get_one::<String>("filter").into_iter();
        let whole = whole.map(|filter| ("filter".to_owned(), filter.clone()));
        let options = Question::options().into_iter().flat_map(|(name, _)| {
            let values = matches.get_many::<String>(&format!("given.{name}"));
            let values = values.into_iter().flatten();
            values.map(move |value| (name.clone(), value.clone()))
        });
        Ok(Question {
            given: whole.chain(options).collect(),
        })
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Question::from_arg_matches(matches)?;
        Ok(())
    }
}

/// `command` with what the places of `word` take.
fn arguments(mut command: Command, word: &str) -> Command {
    let mut names: &[(&str, &str)] = &[];
    let mut least = usize::MAX;
    for known in of(word) {
        command = match command.get_about() {
            Some(_) => command,
            None => command.about(known.says),
        };
        least = least.min(known.names.len());
        if known.names.len() > names.len() {
            names = known.names;
        }
    }
    for (n, (name, says)) in names.iter().enumerate() {
        let name = Arg::new(format!("name.{n}"))
            .value_name(name.to_uppercase())
            .help(*says);
        command = command.arg(name.required(n < least));
    }
    let as_words = as_words(word);
    let (first, options): (Vec<_>, Vec<_>) = parameters(word)
        .into_iter()
        .partition(|(name, _)| as_words.contains(&name.as_str()));
    for (name, says) in first {
        let argument = Arg::new(format!("given.{name}")).value_name(name.to_uppercase());
        // where one thing is asked, several words are that one
        let most = if as_words.len() == 1 { usize::MAX } else { 1 };
        command = command.arg(argument.help(says).num_args(1..=most));
    }
    let of_a_filter = of_a_filter(word);
    let is_by_filter = !of_a_filter.is_empty();
    if is_by_filter {
        command = command.arg(filter_argument(&of_a_filter));
    }
    let has_pages = options.iter().any(|(name, _)| name == "after");
    for (name, says) in options {
        command = command.arg(option(&name, says));
    }
    let parts = parts(word);
    for part in &parts {
        let option = Arg::new(format!("part.{part}"))
            .long(*part)
            .action(ArgAction::SetTrue);
        command = command.arg(option.help_heading(PARTS));
    }
    let group = ArgGroup::new("part").args(parts.iter().map(|part| format!("part.{part}")));
    let flag = |name: &'static str, says: &'static str| {
        let flag = Arg::new(name).long(name).action(ArgAction::SetTrue);
        flag.help(says)
    };
    if is_by_filter {
        let follow = flag("follow", "Go on with what comes from now on, one line each");
        let others = ["all", "watch", "given.order", "given.by"];
        command = command.arg(follow.conflicts_with_all(others));
    }
    command
        .group(group)
        .arg(flag(
            "csv",
            "The rows of its list, or of the part that has one, as CSV",
        ))
        .arg(flag("tsv", "The same with tabs").conflicts_with("csv"))
        .arg(flag("all", "Without a limit").conflicts_with_all(has_pages.then_some("given.after")))
        .arg(flag("watch", "Renew every 2 s").conflicts_with_all(["csv", "tsv", "all"]))
}

impl PlaceCmd {
    /// Every place but the one of the installation itself, whose text is all ours.
    pub(crate) fn shows_strangers(&self) -> bool {
        self.word != "installation"
    }

    fn read(word: &'static str, given: &ArgMatches) -> PlaceCmd {
        let text = |id: String| given.try_get_one::<String>(&id).ok().flatten().cloned();
        let texts = |id: String| given.try_get_many::<String>(&id).ok().flatten();
        let has = |id: &str| given.get_flag(id);
        PlaceCmd {
            word,
            names: (0..).map_while(|n| text(format!("name.{n}"))).collect(),
            parameters: parameters(word)
                .into_iter()
                .flat_map(|(name, _)| {
                    let values = texts(format!("given.{name}")).into_iter().flatten();
                    let mut values: Vec<String> = values.cloned().collect();
                    if as_words(word) == [name.as_str()] && !values.is_empty() {
                        values = vec![values.join(" ")];
                    }
                    values.into_iter().map(move |value| (name.clone(), value))
                })
                .collect(),
            filter: text("filter".to_owned()),
            part: parts(word)
                .into_iter()
                .find(|part| has(&format!("part.{part}")))
                .map(str::to_owned),
            rows: if has("csv") {
                Some(',')
            } else {
                has("tsv").then_some('\t')
            },
            all: has("all"),
            watch: has("watch"),
            follow: matches!(given.try_get_one("follow"), Ok(Some(true))),
        }
    }

    /// The place that answers, and the section of its page that is asked for.
    fn place(&self) -> Option<(&'static Known, Option<Section>)> {
        let part = self.part.as_deref();
        let same = || of(self.word).filter(|known| known.names.len() == self.names.len());
        if let Some(known) = same().find(|known| part.is_some() && under(known) == part) {
            return Some((known, None));
        }
        let known = same().find(|known| under(known).is_none())?;
        let section = known.sections.iter().find(|(id, _)| Some(*id) == part);
        Some((known, section.copied()))
    }
}

/// Joined into the command tree with one flatten line. `relay` is not here: it has commands of its own (`RelayArgs`).
impl Subcommand for PlaceCmd {
    fn augment_subcommands(command: Command) -> Command {
        let words = words().into_iter().filter(|word| *word != "relay");
        words.fold(command, |command, word| {
            command.subcommand(arguments(Command::new(word), word))
        })
    }

    fn augment_subcommands_for_update(command: Command) -> Command {
        PlaceCmd::augment_subcommands(command)
    }

    fn has_subcommand(name: &str) -> bool {
        name != "relay" && words().contains(&name)
    }
}

impl FromArgMatches for PlaceCmd {
    fn from_arg_matches(matches: &ArgMatches) -> Result<PlaceCmd, clap::Error> {
        let asked = matches.subcommand().and_then(|(name, given)| {
            let word = words().into_iter().find(|word| *word == name)?;
            Some(PlaceCmd::read(word, given))
        });
        asked.ok_or_else(|| clap::Error::new(clap::error::ErrorKind::MissingSubcommand))
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = PlaceCmd::from_arg_matches(matches)?;
        Ok(())
    }
}

/// `bigbrotr relay URL`, the place, and `bigbrotr relay add` and the others, which change something.
#[derive(Debug)]
pub(crate) enum RelayArgs {
    Place(PlaceCmd),
    Command(RelayCmd),
}

impl Args for RelayArgs {
    fn augment_args(command: Command) -> Command {
        RelayCmd::augment_subcommands(arguments(command, "relay"))
            .args_conflicts_with_subcommands(true)
            .subcommand_negates_reqs(true)
    }

    fn augment_args_for_update(command: Command) -> Command {
        RelayArgs::augment_args(command)
    }
}

impl FromArgMatches for RelayArgs {
    fn from_arg_matches(matches: &ArgMatches) -> Result<RelayArgs, clap::Error> {
        match matches.subcommand_name() {
            Some(_) => RelayCmd::from_arg_matches(matches).map(RelayArgs::Command),
            None => Ok(RelayArgs::Place(PlaceCmd::read("relay", matches))),
        }
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = RelayArgs::from_arg_matches(matches)?;
        Ok(())
    }
}

/// The command: 0 with the answer, 4 when the record does not have what is named, 2 for a question that the place does not
/// take, 1 when the engines do not answer, 130 after Ctrl-C.
pub(crate) fn command(cmd: &PlaceCmd, global: &Global, out: &Out) -> u8 {
    let Some((known, section)) = cmd.place() else {
        let fix = vec![format!("bigbrotr {} --help", cmd.word)];
        let why = "these words name no place together".to_owned();
        return Failure::usage("wrong usage".to_owned(), why, fix).print(out);
    };
    // a page asks for them in a form, and a terminal has none
    let given = |name: &&str| cmd.parameters.iter().any(|(given, _)| given == name);
    if cmd.word == "compare" && !["relay", "with"].iter().all(given) {
        let fix = vec!["bigbrotr compare nos.lol relay.example".to_owned()];
        let why = "it takes the addresses of two to four relays".to_owned();
        return Failure::usage("which relays?".to_owned(), why, fix).print(out);
    }
    let form = match cmd.rows {
        Some(separator) => Form::Rows(separator),
        None if cmd.follow && out.json() => Form::Lines,
        None if cmd.follow => Form::More(out.screen(true)),
        None if out.json() => Form::Json,
        None => Form::Screen(out.screen(cmd.all)),
    };
    let (config, fit) = crate::settings_to_read(global);
    let mut asked = Asked {
        names: cmd.names.clone(),
        parameters: cmd.parameters.clone(),
        filter: cmd.filter.clone(),
        section,
        form,
        origin: config.serve.url.text().map(str::to_owned),
    };
    if cmd.follow {
        asked
            .parameters
            .push(("order".to_owned(), "arrival".to_owned()));
    }
    if (cmd.all || cmd.follow) && !asked.parameters.iter().any(|(name, _)| name == "limit") {
        asked.parameters.push(("limit".to_owned(), MOST.to_owned()));
    }
    let shown = Shown {
        limits: config.limits(&fit),
        loaded: loaded(&config, &fit),
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(User::Reader, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let answered = async {
        // How the installation is, is asked when an engine is down: that is the answer, and no reason to wait.
        let store = match cmd.word {
            "installation" => Store::connect_now(&ch, &pg).await,
            _ => Store::connect(&ch, &pg).await,
        };
        let store = store
            .map_err(|e| Failure::store(&e))?
            .ending_dropped_reads();
        let query = read::on(store, &pg, &config).await;
        let query = query.map_err(|e| Failure::read(&e))?;
        let coordination = Coordination::connect(&pg).await;
        let coordination = coordination.map_err(|e| Failure::store(&e))?;
        let (about, name) = (read::about(&config), config.identity.name.0.clone());
        let installation = Installation::new(coordination, shown, about, name);
        // the tokens are of serve: where this process cannot read them, the answer has none
        let tokens = open::read(&open::file(|name| std::env::var(name).ok())).unwrap_or_default();
        let app = App::private(Access::new(tokens, [0; 32]), query, installation);
        let app = app.walking(fit.split.graph, FOR_THE_GRAPH);
        print(cmd, known, asked, &app, out).await
    };
    match runtime.block_on(interrupt::until(interrupt::ctrl_c(), answered)) {
        Some(answered) => answered.unwrap_or_else(|failure| failure.print(out)),
        None => 130,
    }
}

async fn ask(cmd: &PlaceCmd, known: &Known, asked: &Asked, app: &App) -> Result<Said, Failure> {
    let said = known.ask(app, asked).await;
    said.map_err(|problem| {
        let names = known.names.iter().map(|(name, _)| *name);
        let names = names.zip(asked.names.iter().map(String::as_str));
        let given = asked.parameters.iter();
        let given = given.map(|(name, value)| (name.as_str(), value.as_str()));
        let given = given.chain(asked.filter.iter().map(|text| ("", text.as_str())));
        Failure::place(problem.into_doc(), cmd.word).finds(names.chain(given))
    })
}

/// Prints the answer, page after page with `--all` and `--follow`, again and again with `--watch`.
async fn print(
    cmd: &PlaceCmd,
    known: &Known,
    mut asked: Asked,
    app: &App,
    out: &Out,
) -> Result<u8, Failure> {
    let mut is_first = true;
    loop {
        let mut said = ask(cmd, known, &asked, app).await?;
        // a page goes to the one thing that the words name, and so does a screen
        let to = said.goes.take();
        let to = to.filter(|_| cmd.part.is_none() && matches!(asked.form, Form::Screen(_)));
        let to = to.and_then(|address| {
            let found = PLACES.iter().map(|known| (known, known.names_in(&address)));
            found
                .into_iter()
                .find_map(|(known, names)| Some((known, names?)))
        });
        if let Some((known, names)) = to {
            let asked = Asked {
                names,
                parameters: Vec::new(),
                filter: None,
                ..asked.clone()
            };
            said = ask(cmd, known, &asked, app).await?;
            said.next = None;
        }
        // one head over all the rows
        let text = match (asked.form, is_first) {
            (Form::Rows(_), false) => said.text.split_once("\r\n").map_or("", |(_, rows)| rows),
            _ => said.text.as_str(),
        };
        if let Err(code) = out.place(text, asked.form, cmd.watch) {
            return Ok(code);
        }
        is_first = false;
        if cmd.watch {
            tokio::time::sleep(WATCH).await;
            continue;
        }
        let Some(next) = said.next else {
            return Ok(0);
        };
        if cmd.follow && !said.has_rows {
            tokio::time::sleep(AGAIN).await;
        }
        // what came has always a place to go on from: an empty page is the end of now
        if cmd.all && !said.has_rows {
            return Ok(0);
        }
        if !(cmd.all || cmd.follow) {
            // a screen says itself how many there are
            if !matches!(asked.form, Form::Screen(_)) {
                out.line(&format!("more: --all, or --after {next}"));
            }
            return Ok(0);
        }
        if let Form::Screen(screen) = asked.form {
            asked.form = Form::More(screen);
        }
        asked.parameters.retain(|(name, _)| name != "after");
        asked.parameters.push(("after".to_owned(), next));
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::cli::{Cli, Command as Typed};

    fn typed(words: &str) -> Result<PlaceCmd, clap::Error> {
        let words = ["bigbrotr"].into_iter().chain(words.split(' '));
        match Cli::try_parse_from(words)?.command {
            Typed::Place(cmd) | Typed::Relay(RelayArgs::Place(cmd)) => Ok(cmd),
            other => panic!("{other:?}"),
        }
    }

    fn asked(words: &str) -> (&'static str, Option<Section>) {
        let cmd = typed(words).unwrap_or_else(|e| panic!("{words}: {e}"));
        let (known, section) = cmd.place().unwrap();
        (known.address, section)
    }

    /// A refused field has the command that finds what it wants, and a secret key is repeated nowhere.
    #[test]
    fn a_refused_field_says_what_finds_it() {
        let secret = format!("nsec1{}", "q".repeat(58));
        for (name, value, way) in [
            ("author", "fiatjaf", Some("bigbrotr search fiatjaf")),
            ("author", "two words", Some("bigbrotr search 'two words'")),
            ("author", &secret, None),
            ("kind", "note", Some("bigbrotr kinds")),
            ("since", "yesterday", None),
        ] {
            let given = vec![(name.to_owned(), value.to_owned())];
            let refused = Question { given }.filter(0).unwrap_err();
            let failure = Failure::read(&refused).finds([(name, value)].into_iter());
            let ways = failure.problem.fix.iter().map(String::as_str);
            let ways: Vec<&str> = ways.filter(|way| way.starts_with("bigbrotr ")).collect();
            assert_eq!(ways, Vec::from_iter(way), "{name}");
        }
    }

    /// A screen names its parts as options, so none of them is the name of a parameter.
    #[test]
    fn a_part_and_a_parameter_have_two_names() {
        for word in words() {
            let parts = parts(word);
            let given = parameters(word);
            let both = given.iter().filter(|(name, _)| {
                let name = name.replace('_', "-");
                parts.contains(&name.as_str())
            });
            assert_eq!(
                both.collect::<Vec<_>>(),
                Vec::<&(String, String)>::new(),
                "{word}"
            );
        }
    }

    /// The address of a place, its section and its parameters, each as a person types it.
    #[test]
    fn a_command_is_the_address_of_its_place() {
        let (event, every) = ("/event/{id}", "/event/{id}/relays");
        for (words, path, section) in [
            ("event note1x", event, None),
            ("event note1x --relays", every, None),
            ("event note1x --relays --csv", every, None),
            ("event note1x --relays --state not_found", every, None),
            ("event note1x --versions", event, Some("versions")),
            ("event --signed note1x --json", event, Some("signed")),
            ("relay nos.lol", "/relay/{*url}", None),
            (
                "relay nos.lol --checks --csv",
                "/relay/{*url}",
                Some("checks"),
            ),
            ("relays --no-answer-for 7d", "/relays", None),
            ("relays --csv --all", "/relays", None),
            ("installation --watch", "/installation", None),
            ("events --follow", "/events", None),
            ("events --by day", "/events", None),
            ("overview --kinds", "/overview", Some("kinds")),
            ("compare nos.lol relay.example", "/compare", None),
            ("kinds --csv", "/kinds", None),
            ("kind 7 --relays --json", "/kind/{kind}", Some("relays")),
            ("tag t --values", "/tag/{name}", Some("values")),
            ("tag t ferry", "/tag/{name}/{value}", None),
            ("pubkeys --rank-up-to 1000 --csv", "/pubkeys", None),
            (
                "statistic events-in-common --pairs",
                "/statistic/{name}",
                Some("pairs"),
            ),
        ] {
            let (at, of) = asked(words);
            assert_eq!((at, of.map(|(id, _)| id)), (path, section), "{words}");
        }
        let cmd = typed("relays --no-answer-for 7d --limit 5").unwrap();
        let given = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        assert_eq!(
            cmd.parameters,
            [given("no_answer_for", "7d"), given("limit", "5")]
        );
        let cmd = typed("compare nos.lol relay.example").unwrap();
        assert_eq!(
            cmd.parameters,
            [given("relay", "nos.lol"), given("with", "relay.example")]
        );
        assert_eq!(
            typed("search the ferry of 9").unwrap().parameters,
            [given("q", "the ferry of 9")]
        );
        let cmd = typed("events --tag t=a,b --tag t=c --kind 1").unwrap();
        assert_eq!(
            cmd.parameters,
            [
                given("kind", "1"),
                given("tag", "t=a,b"),
                given("tag", "t=c")
            ]
        );
        let cmd = typed(r##"events {"kinds":[1]} --relay nos.lol"##).unwrap();
        assert_eq!(cmd.filter.as_deref(), Some(r#"{"kinds":[1]}"#));
        for words in [
            "events {} --kind 1",
            "events --follow --all",
            "event note1x --follow",
            "event",
            "relay",
            "event note1x --versions --thread",
            "relays --all --after x",
            "relays --none",
        ] {
            assert!(typed(words).is_err(), "{words}");
        }
        let words = ["bigbrotr", "relay", "add", "nos.lol"];
        let added = Cli::try_parse_from(words).unwrap().command;
        let is_add = matches!(added, Typed::Relay(RelayArgs::Command(RelayCmd::Add(_))));
        assert!(is_add, "{added:?}");
    }
}
