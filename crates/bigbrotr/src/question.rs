//! `stats <question>` for the questions of `core::questions`: one command for all of them, made from what each takes.

use bigbrotr_core::doc::Answer;
use bigbrotr_core::questions::{Asked, QUESTIONS, Question};
use bigbrotr_query::question::{self, FILE};
use bigbrotr_query::{Budget, Query};
use clap::builder::PossibleValuesParser;
use clap::error::ErrorKind;
use clap::{Arg, ArgMatches, Command, FromArgMatches, Subcommand};

use crate::cli::read::StatsCmd;
use crate::cli::{Global, Out};
use crate::read::on_core;
use crate::render::inert::inert;
use crate::render::screen::{WIDTH, words};
use crate::render::{Failure, stats as render};

/// The bytes of a file that go out together, at least.
const PART: usize = 64 * 1024;

/// A question and what its arguments ask of it.
#[derive(Clone, Debug)]
pub(crate) struct Given {
    question: &'static Question,
    asked: Asked,
}

/// The word after `stats`.
#[derive(Debug)]
pub(crate) enum Word {
    Question(Given),
    /// A question that is still written on its own.
    Own(StatsCmd),
}

fn command(question: &'static Question) -> Command {
    let how = question
        .how
        .iter()
        .flat_map(|sentence| words(sentence, WIDTH));
    let arguments = question.parameters().map(|of| {
        let argument = Arg::new(of.name)
            .long(of.flag)
            .value_name(of.value)
            .help(of.says);
        match question.words(of.name) {
            Some(words) => argument.value_parser(PossibleValuesParser::new(words)),
            None => argument,
        }
    });
    Command::new(question.name)
        .about(question.asks)
        .args(arguments)
        .after_help(how.collect::<Vec<_>>().join("\n"))
}

impl Subcommand for Word {
    fn augment_subcommands(command: Command) -> Command {
        let command = StatsCmd::augment_subcommands(command);
        QUESTIONS.iter().fold(command, |all, question| {
            all.subcommand(self::command(question))
        })
    }

    fn augment_subcommands_for_update(command: Command) -> Command {
        Word::augment_subcommands(command)
    }

    fn has_subcommand(name: &str) -> bool {
        named(name).is_some() || StatsCmd::has_subcommand(name)
    }
}

impl FromArgMatches for Word {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Word, clap::Error> {
        let Some((question, given)) = matches
            .subcommand()
            .and_then(|(name, given)| Some((named(name)?, given)))
        else {
            return StatsCmd::from_arg_matches(matches).map(Word::Own);
        };
        let given = question.parameters().filter_map(|of| {
            let value = given.get_one::<String>(of.name)?;
            Some((of.name.to_owned(), value.clone()))
        });
        let asked = Asked::of(question, &given.collect::<Vec<_>>()).map_err(|wrong| {
            let flag = |name: &str| {
                question
                    .parameters()
                    .find(|of| of.name == name)
                    .map_or("", |of| of.flag)
            };
            let wrong = wrong
                .iter()
                .map(|(name, why)| format!("--{}: {why}\n", flag(name)));
            clap::Error::raw(ErrorKind::ValueValidation, wrong.collect::<String>())
        })?;
        Ok(Word::Question(Given { question, asked }))
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Word::from_arg_matches(matches)?;
        Ok(())
    }
}

fn named(name: &str) -> Option<&'static Question> {
    QUESTIONS
        .iter()
        .find(|question| question.name == name)
        .copied()
}

/// A page of the answer, or its file.
pub(crate) fn stats(given: &Given, global: &Global, out: &Out) -> u8 {
    let Given { question, asked } = given;
    if asked.is_file && out.json() {
        return Failure::usage(
            "--format csv and --json are two forms of one answer".into(),
            "a command prints one form".into(),
            vec!["leave out one of the two".into()],
        )
        .print(out);
    }
    on_core(global, out, async |core| match asked.is_file {
        true => file(&core, question, asked, out).await,
        false => page(&core, question, asked, out).await,
    })
}

/// On a terminal and with `--json` all in one; a pipe gets the rows, and the rest is on stderr.
async fn page(core: &Query, question: &Question, asked: &Asked, out: &Out) -> Result<u8, Failure> {
    let answer = question::ask(core, question, asked, Budget::OPERATOR).await;
    let answer = answer.map_err(|e| Failure::read(&e))?;
    let table = question::table(question, &answer).map_err(|e| Failure::read(&e))?;
    beside(&answer, out);
    Ok(out.document(&answer, |style| render::answer_of(&answer, &table, style)))
}

/// The lines as they are read. One that stops before its end says so and exits with an error.
async fn file(core: &Query, question: &Question, asked: &Asked, out: &Out) -> Result<u8, Failure> {
    let file = question::file(core, question, asked, FILE).await;
    let mut file = file.map_err(|e| Failure::read(&e))?;
    // A file has the bytes of each value; on a terminal the texts of strangers are inert.
    let shown = |line: String| match out.style().tty {
        true => inert(line.trim_end()) + "\n",
        false => line,
    };
    let mut part = shown(file.header.clone());
    loop {
        let line = file.next().await.map_err(|e| Failure::read(&e))?;
        let is_end = line.is_none();
        part.extend(line.map(shown));
        if is_end || part.len() >= PART {
            if let Err(e) = out.part(&part) {
                return Ok(crate::cli::closed(&e));
            }
            part.clear();
        }
        if is_end {
            beside(&file.answer, out);
            return Ok(0);
        }
    }
}

/// What the rows do not say, on stderr where they stand alone.
fn beside(answer: &Answer, out: &Out) {
    let style = out.style();
    if !style.tty && !style.quiet && !out.json() {
        for line in render::beside_of(answer, style).lines() {
            out.line(line);
        }
    }
}
