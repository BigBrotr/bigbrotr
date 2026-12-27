//! `stats_command` (docs/spec/code.md#fuzz): the command that a document gives a reader, to repeat an answer or to widen
//! it, from any arguments and any day. No panic; the command is the question, then the arguments as they were given, and
//! the day last; with no argument it holds no word more.
#![no_main]

use bigbrotr_core::doc::{CountBy, Question};
use libfuzzer_sys::fuzz_target;

const QUESTIONS: [(Question, &str); 4] = [
    (Question::Events, "bigbrotr stats events"),
    (
        Question::Replication(CountBy::ContentGroups),
        "bigbrotr stats replication",
    ),
    (Question::AuthorVolume, "bigbrotr stats author-volume"),
    (Question::Summary, "bigbrotr stats summary"),
];

fuzz_target!(|text: &str| {
    let (args, day) = text.split_once('\n').unwrap_or((text, ""));
    for (question, start) in QUESTIONS {
        let command = question.command(args, None);
        let rest = command.strip_prefix(start).expect("the question is first");
        if args.is_empty() {
            assert_eq!(rest, "");
        } else {
            assert_eq!(rest.strip_prefix(' '), Some(args));
        }
        let at_day = question.command(args, Some(day));
        let day_of = at_day.strip_prefix(command.as_str());
        let day_of = day_of.and_then(|rest| rest.strip_prefix(" --as-of "));
        assert_eq!(day_of, Some(day));
    }
});
