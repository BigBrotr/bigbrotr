//! The answer to a question of `core::questions`. It reads what counts now, which names the numbers, and sends the one
//! statement of the question, which says what it counted by: with another name the answer begins again. It knows no question
//! by its name.

use bigbrotr_core::doc::{
    Answer, AnswerFormat, CountOfAll, ProblemField, RelayMap, Source, WhyNone, slug,
};
use bigbrotr_core::questions::{After, Asked, Question, Table, month_of};
use bigbrotr_core::time::{Date, Partition};
use bigbrotr_core::{clock, csv};
use bigbrotr_store::reading::Flow;
use clickhouse::Row;
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::doors::SQL;
use crate::filter::invalid;
use crate::stats::door::Door;
use crate::{Budget, Query, ReadError};

const DAY_MS: i64 = 86_400_000;

/// What a file may take that a person asks for on the host: as much as a statement of SQL.
pub const FILE: Budget = SQL;

/// What `given`, names with a text each, asks of `question`.
pub fn read(question: &Question, given: &[(String, String)]) -> Result<Asked, ReadError> {
    Asked::of(question, given).map_err(|wrong| {
        let errors = wrong
            .into_iter()
            .map(|(name, why)| ProblemField::new(&name, why));
        invalid(errors.collect())
    })
}

/// A page of the rows that answer `question`.
pub async fn ask(
    q: &Query,
    question: &Question,
    asked: &Asked,
    budget: Budget,
) -> Result<Answer, ReadError> {
    let door = Door::new(q, budget);
    // The time of the request ends it: in each turn all was counted again since the one before.
    loop {
        let (mut answer, counted) = begin(&door, question, asked).await?;
        let Some(counted) = counted else {
            return Ok(answer);
        };
        let (limit, before) = (
            usize::from(asked.limit),
            asked.after.map_or(0, |after| after.rows),
        );
        let sql = statement(
            question,
            asked,
            &format!("LIMIT {} OFFSET {before}", limit + 1),
        );
        let rows: Vec<Line> = door.rows(question.name, &sql, &counted.params).await?;
        if rows.first().is_some_and(|row| row.1 != counted.name) {
            continue;
        }
        let has_next = rows.len() > limit;
        let rows = rows
            .into_iter()
            .take(limit)
            .map(|(row, _)| RawValue::from_string(row));
        answer.rows = rows.collect::<Result<_, _>>().map_err(no_row)?;
        answer.next = has_next.then(|| {
            let after = After {
                as_of: counted.as_of,
                rows: before + u64::from(asked.limit),
                of: counted.of,
            };
            after.to_string()
        });
        if before > 0 || !answer.rows.is_empty() {
            answer.why_none = None;
        }
        return Ok(answer);
    }
}

/// The rows of `answer` as they are shown.
pub fn table(question: &Question, answer: &Answer) -> Result<Table, ReadError> {
    (question.rows.table)(&answer.rows).map_err(no_row)
}

/// What gives every row of `answer` in the SQL of a reader; `None` before the first count.
pub fn sql(question: &Question, asked: &Asked, answer: &Answer) -> Option<String> {
    let as_of = Date::parse_day(answer.as_of.as_ref()?)?;
    let not_recorded = &answer.months_not_recorded;
    let mut sql = question.select.to_owned();
    if !not_recorded.is_empty() {
        sql = format!(
            "SELECT * FROM (\n{sql})\nWHERE NOT has({{not_recorded:Array(String)}}, month)"
        );
    }
    for (name, value) in params(question, asked, as_of, not_recorded) {
        sql = sql.replace(&format!("{{{name}:Date}}"), &format!("'{value}'"));
        for list in ["UInt16", "String"] {
            sql = sql.replace(&format!("{{{name}:Array({list})}}"), &value);
        }
    }
    Some(format!("{sql}\nORDER BY {}", asked.order.by))
}

/// Every row of an answer as the lines of a CSV file. One statement gives them as they are read, whatever their number.
pub struct File {
    /// The answer without its rows.
    pub answer: Answer,
    /// Of the installation, the question, what was asked and the day.
    pub name: String,
    pub header: String,
    fields: Vec<String>,
    first: Option<String>,
    rows: Option<Flow<Line>>,
}

/// `ask` for a file. The statement has begun when this returns, so a request that does not fit is refused here.
pub async fn file(
    q: &Query,
    question: &Question,
    asked: &Asked,
    budget: Budget,
) -> Result<File, ReadError> {
    let door = Door::new(q, budget);
    loop {
        let (mut answer, counted) = begin(&door, question, asked).await?;
        let (mut first, mut rows) = (None, None);
        if let Some(counted) = counted {
            let sql = statement(question, asked, "");
            let mut flow: Flow<Line> = door.flow(question.name, &sql, &counted.params);
            let line = flow.next().await.map_err(Door::stopped)?;
            if line.as_ref().is_some_and(|row| row.1 != counted.name) {
                continue;
            }
            first = line.map(|(row, _)| row);
            rows = Some(flow);
        }
        if first.is_some() {
            answer.why_none = None;
        }
        let of = [
            door.source().slug(),
            question.name.to_owned(),
            words(&answer),
        ];
        let fields = (question.rows.names)();
        return Ok(File {
            answer,
            name: format!("bigbrotr-{}.csv", of.join("-")),
            header: csv::header(&fields),
            fields,
            first,
            rows,
        });
    }
}

impl File {
    /// The next line; `None` after the last one. An error means that the file is not whole.
    pub async fn next(&mut self) -> Result<Option<String>, ReadError> {
        let row = match (self.first.take(), &mut self.rows) {
            (Some(first), _) => Some(first),
            (None, Some(rows)) => (rows.next().await.map_err(Door::stopped)?).map(|(row, _)| row),
            (None, None) => None,
        };
        let line = row.map(|row| csv::row(&self.fields, &row)).transpose();
        line.map_err(no_row)
    }
}

/// What was asked and the day of the numbers, in the characters of a file name.
fn words(answer: &Answer) -> String {
    let kinds: Vec<String> = answer.kinds.iter().map(u16::to_string).collect();
    let kinds = (!kinds.is_empty()).then(|| format!("kinds-{}", slug(&kinds.join("-"), 64)));
    let day = answer.as_of.as_ref().map(|day| format!("as-of-{day}"));
    let months = Some(format!("{}-{}", answer.since, answer.until));
    let words: Vec<String> = [months, kinds, day].into_iter().flatten().collect();
    words.join("-")
}

fn no_row(e: serde_json::Error) -> ReadError {
    ReadError::Row {
        view: "the rows of a question",
        detail: e.to_string(),
    }
}

/// A row as JSON, and the name of what counts in the state of the tables that the statement read (`NAME`).
type Line = (String, u64);

/// What counts in one number: another one when the relay map, the rule or the count of all is another one. A day more
/// changes no number of the days before it, so it changes no name.
const NAME: &str = "cityHash64(map, rule, fills[1])";
/// The row of `counted` that every reader sees.
const STANDS: &str =
    "bigbrotr.counted FINAL WHERE table = {table:String} AND state = 'stands' AND day > toDate(0)";

/// The statement of the rows as JSON lines, `page` of them. What the engine has to do for it stands here and in no default: a
/// number of 64 bits is a number, what is no number is null, and all that one statement reads of a table is of one state, so
/// the name is that of the rows.
fn statement(question: &Question, asked: &Asked, page: &str) -> String {
    format!(
        "SELECT formatRowNoNewline('JSONEachRow', *), assumeNotNull((SELECT {NAME} FROM {STANDS})) FROM ({select}) \
         WHERE NOT has({{not_recorded:Array(String)}}, month) ORDER BY {by} {page} \
         SETTINGS output_format_json_quote_64bit_integers = 0, output_format_json_quote_denormals = 0, \
                  enable_shared_storage_snapshot_in_query = 1",
        select = question.select,
        by = asked.order.by,
    )
}

#[derive(Row, Deserialize)]
struct Stands {
    /// Days since 1970-01-01.
    day: u16,
    map: u32,
    rule: u64,
    name: u64,
}

/// What the rows of an answer are of.
struct Counted {
    /// `NAME`.
    name: u64,
    as_of: Date,
    /// The answer as a number, for its cursors.
    of: u64,
    params: Vec<(&'static str, String)>,
}

/// What stands beside the numbers.
#[derive(Default, Row, Deserialize)]
struct Beside {
    /// The day of the relay map, days since 1970-01-01; 0 without one.
    map_of: u16,
    /// The day on which collect first ran; 0: never.
    began: u16,
    /// The partitions that a removal took.
    removed: Vec<u32>,
}

/// What an answer is made of, beside its rows.
struct Read {
    /// `None`: nothing is counted.
    stands: Option<Stands>,
    /// The last day of the answer; today where nothing is counted.
    as_of: Date,
    beside: Beside,
    /// The months of the request without provenance, as `YYYY-MM`.
    not_recorded: Vec<String>,
    /// This installation stores one of the kinds.
    is_collected: bool,
    counting: Option<CountOfAll>,
    source: Source,
}

/// All of an answer but its rows, and what they are of; `None`: nothing is counted.
async fn begin(
    door: &Door<'_>,
    question: &Question,
    asked: &Asked,
) -> Result<(Answer, Option<Counted>), ReadError> {
    const BESIDE: &str = "SELECT map_of, began, months AS removed \
         FROM (SELECT toUInt16(toDate(max(at), 'UTC')) AS map_of FROM bigbrotr.relay_canon WHERE version = {map:UInt32}) AS canon \
         CROSS JOIN (SELECT toUInt16(toDate(min(at), 'UTC')) AS began FROM bigbrotr.config_log) AS starts \
         CROSS JOIN bigbrotr.removed_whole AS gone";
    let table = [("table", question.count.table.to_owned())];
    let stands = format!("SELECT day, map, rule, {NAME} AS name FROM {STANDS}");
    let stands: Option<Stands> = door.rows("what counts", &stands, &table).await?.pop();
    let as_of = match &stands {
        Some(stands) => day_of(asked, Date::from_days(stands.day.into()))?,
        None => Date::from_days(clock::now_ms().div_euclid(DAY_MS)),
    };
    let map = stands.as_ref().map_or(0, |stands| stands.map);
    let map = [("map", map.to_string())];
    let beside = door.rows("what stands beside the numbers", BESIDE, &map);
    let read = Read {
        as_of,
        beside: beside.await?.pop().unwrap_or_default(),
        not_recorded: door.not_recorded(asked.months(as_of), as_of).await?,
        is_collected: door.collects(&asked.kinds),
        counting: door.counting(question.count.table).await?,
        source: door.source().clone(),
        stands,
    };
    frame(question, asked, read)
}

fn frame(
    question: &Question,
    asked: &Asked,
    read: Read,
) -> Result<(Answer, Option<Counted>), ReadError> {
    let Read {
        stands,
        as_of,
        beside,
        not_recorded,
        ..
    } = read;
    let (since, until) = asked.months(as_of);
    let is_counted = stands.is_some();
    let removed = std::iter::successors(Some(since), |month| Some(month.next_month()))
        .take_while(|month| *month <= until)
        .filter(|month| beside.removed.contains(&partition_of(*month)));
    let answer = Answer {
        format: AnswerFormat::V1,
        question: question.name.to_owned(),
        as_of: is_counted.then(|| as_of.to_string()),
        counted_to: is_counted.then(|| counted_to(question, as_of).to_string()),
        relay_map: stands
            .as_ref()
            .filter(|_| beside.map_of > 0)
            .map(|stands| RelayMap {
                version: stands.map,
                of: Date::from_days(beside.map_of.into()).to_string(),
            }),
        rule: stands.as_ref().map(rule),
        since: month_of(since),
        until: month_of(until),
        kinds: asked.kinds.clone(),
        rows: Vec::new(),
        why_none: Some(if !read.is_collected {
            WhyNone::NotCollected
        } else if beside.began == 0 {
            WhyNone::NotCountedYet { first_day: None }
        } else {
            let first = i64::from(beside.began) + i64::from(question.count.waits_days);
            why_none(is_counted, as_of, Date::from_days(first), &not_recorded)
        }),
        months_removed: removed.map(month_of).collect(),
        counting: read.counting,
        cite: (stands.as_ref()).map(|stands| cite(&read.source, question, asked, as_of, stands)),
        next: None,
        months_not_recorded: not_recorded,
    };
    let Some(stands) = stands else {
        return Ok((answer, None));
    };
    let of = number_of(question, asked, (since, until), stands.name);
    if asked.after.is_some_and(|after| after.of != of) {
        let why = "it is of another request, or all was counted again since: ask without it";
        return Err(wrong("cursor", why.to_owned()));
    }
    let mut params = params(question, asked, as_of, &answer.months_not_recorded);
    params.push(("table", question.count.table.to_owned()));
    let counted = Counted {
        name: stands.name,
        as_of,
        of,
        params,
    };
    Ok((answer, Some(counted)))
}

/// Why an answer that goes to `as_of` has no row, where events of its kinds are collected: the end of the day `first` brings
/// the first ones.
fn why_none(is_counted: bool, as_of: Date, first: Date, not_recorded: &[String]) -> WhyNone {
    if !is_counted || as_of < first {
        WhyNone::NotCountedYet {
            // A count of all goes on where it went by.
            first_day: (first >= as_of).then(|| first.to_string()),
        }
    } else if not_recorded.is_empty() {
        WhyNone::NothingFound
    } else {
        WhyNone::NotRecorded
    }
}

/// The partition of `created_at` of a month, by its first day.
fn partition_of(month: Date) -> u32 {
    let second = u64::try_from(month.start_ms() / 1_000).unwrap_or_default();
    Partition::of(second).value()
}

fn cite(
    source: &Source,
    question: &Question,
    asked: &Asked,
    as_of: Date,
    stands: &Stands,
) -> String {
    let (software, map, rule) = (env!("CARGO_PKG_VERSION"), stands.map, rule(stands));
    let command = format!("bigbrotr stats {}", question.name);
    let given = asked.repeated(question, as_of);
    let command = given.iter().fold(command, |command, (name, value)| {
        format!("{command} --{} {value}", name.replace('_', "-"))
    });
    format!(
        "{source} · bigbrotr {software} · as of {as_of} · relay map {map} · rule {rule} · {command}"
    )
}

fn wrong(name: &str, why: String) -> ReadError {
    invalid(vec![ProblemField::new(name, why)])
}

/// The first 8 hex digits of what counts.
fn rule(stands: &Stands) -> String {
    format!("{:08x}", stands.rule >> 32)
}

/// The last day of the answer: that of the request or of the pages before, else `counted`, the last one that there is.
fn day_of(asked: &Asked, counted: Date) -> Result<Date, ReadError> {
    match (asked.after.map(|after| after.as_of), asked.as_of) {
        (Some(after), Some(day)) if after != day => {
            Err(wrong("cursor", format!("it is of a walk as of {after}")))
        }
        (Some(day), _) | (None, Some(day)) if day > counted => {
            Err(wrong("as_of", format!("the numbers go to {counted}")))
        }
        (after, day) => Ok(after.or(day).unwrap_or(counted)),
    }
}

/// The last day whose events are in an answer that goes to `as_of`.
fn counted_to(question: &Question, as_of: Date) -> Date {
    as_of.days_ago(question.count.waits_days.into())
}

/// The values of `Question::select` and of `statement`.
fn params(
    question: &Question,
    asked: &Asked,
    as_of: Date,
    not_recorded: &[String],
) -> Vec<(&'static str, String)> {
    let (since, until) = asked.months(as_of);
    let list = |values: Vec<String>| format!("[{}]", values.join(","));
    let not_recorded = not_recorded.iter().map(|month| format!("'{month}'"));
    vec![
        ("to", counted_to(question, as_of).to_string()),
        ("since", since.to_string()),
        ("until", until.to_string()),
        (
            "kinds",
            list(asked.kinds.iter().map(u16::to_string).collect()),
        ),
        ("not_recorded", list(not_recorded.collect())),
    ]
}

/// Another number for another request, another order and other numbers.
fn number_of(question: &Question, asked: &Asked, (since, until): (Date, Date), name: u64) -> u64 {
    let (kinds, order) = (&asked.kinds, asked.order.word);
    let of = format!("{} {since} {until} {kinds:?} {order} {name}", question.name);
    let hash = blake3::hash(of.as_bytes());
    let head = hash.as_bytes().iter().take(8);
    head.fold(0, |n, byte| n << 8 | u64::from(*byte))
}

#[cfg(test)]
mod tests;
