//! The parts that every page is made of. A template places them; a section with its head is the macro `block` of
//! `templates/blocks.html`.

use askama::Template;
use bigbrotr_core::doc::{Citation, MissingWord, ProblemField};
use bigbrotr_query::ReadError;

use super::address::Address;
use super::fmt::{self, To};
use super::html::Html;
use super::page::Place;
use crate::http::Problem;

/// What a number is, in one or two short sentences, behind the "i" of a title (docs/spec/web.md#text). A popover of the
/// browser: no script, and it opens with the keyboard and with a tap.
#[derive(Clone, Debug, Template)]
#[template(
    source = r#"<button type="button" class="info" popovertarget="i-{{ id }}" aria-label="What is this: {{ of }}">i</button><div class="pop" id="i-{{ id }}" popover><p>{{ text }}</p></div>"#,
    ext = "html"
)]
pub struct Info {
    /// Its own in the page.
    pub id: &'static str,
    /// The words of the title.
    pub of: String,
    /// The field `meaning` of the document, where it has one.
    pub text: String,
}

/// The answer of a page or of a block: one large number, what it is of, and its change; under it two smaller numbers at
/// most.
#[derive(Clone, Debug, Default, Template)]
#[template(
    source = r#"<p class="ans">{% if let Some(value) = value.on_page() %}<b class="ans-n">{{ value }}</b> {% endif %}<span class="ans-w">{{ words }}</span>{% if let Some(change) = change %} <span class="ans-c">{{ change }}</span>{% endif %}</p>
{%- if !also.is_empty() %}<p class="also">{% for (value, words) in also %}<span><b>{{ value }}</b> {{ words }}</span>{% endfor %}</p>{% endif %}"#,
    ext = "html"
)]
pub struct Answer {
    pub value: Shown,
    pub words: Html,
    pub change: Option<Html>,
    pub also: Vec<(Html, String)>,
}

impl Answer {
    /// The number and its words, as a line that cites them has them: "2,276,365 events seen in November 2026".
    pub(super) fn in_full(&self) -> Option<Html> {
        #[derive(Template)]
        #[template(source = "{{ value }} {{ words }}", ext = "html")]
        struct InFull<'a> {
            value: Html,
            words: &'a Html,
        }
        Some(Html::of(&InFull {
            value: self.value.in_full()?,
            words: &self.words,
        }))
    }
}

/// The large number of an answer, as the page has it and as the line that cites it has it.
#[derive(Clone, Debug, Default)]
pub enum Shown {
    /// The words of the answer say why there is none.
    #[default]
    None,
    /// So many: rounded on the page, in full in the line.
    Count(u64),
    /// A share or a time: the same in both.
    Whole(Html),
    /// Words in the place of a number: nothing to cite.
    Words(Html),
}

impl From<Html> for Shown {
    fn from(value: Html) -> Shown {
        Shown::Whole(value)
    }
}

impl Shown {
    fn on_page(&self) -> Option<Html> {
        match self {
            Shown::None => None,
            Shown::Count(n) => Some(fmt::rounded(*n)),
            Shown::Whole(value) | Shown::Words(value) => Some(value.clone()),
        }
    }

    fn in_full(&self) -> Option<Html> {
        match self {
            Shown::Count(n) => Some(fmt::number(*n)),
            Shown::Whole(value) => Some(value.clone()),
            Shown::None | Shown::Words(_) => None,
        }
    }
}

/// One value of a choice: the same page with another period, by day, of another kind.
#[derive(Clone, Debug)]
pub struct Choice {
    pub text: String,
    pub href: String,
    pub is_here: bool,
}

/// The row over a chart that changes what it shows: one group of links for each choice.
#[derive(Clone, Debug, Default, Template)]
#[template(
    source = r#"<div class="choices">{% for (name, values) in groups %}<nav aria-label="{{ name }}">{% for c in values %}<a href="{{ c.href }}"{% if c.is_here %} aria-current="true"{% endif %}>{{ c.text }}</a>{% endfor %}</nav>{% endfor %}</div>"#,
    ext = "html"
)]
pub struct Choices {
    /// What a group chooses, "Period", and its values.
    pub groups: Vec<(&'static str, Vec<Choice>)>,
}

/// One field of a form whose fields are the parameters of a document.
#[derive(Clone, Debug, Template)]
#[template(
    source = r#"<div class="f{% if is_wide %} wide{% endif %}"><label for="{{ id }}">{{ label }}</label><input class="field" id="{{ id }}" name="{{ name }}" type="text" value="{{ fmt::field(value) }}" placeholder="{{ hint }}" spellcheck="false" autocomplete="off"{% if note.is_some() %} aria-describedby="n-{{ id }}"{% endif %}>{% if let Some(note) = note %}<span class="cap" id="n-{{ id }}">{{ note }}</span>{% endif %}</div>"#,
    ext = "html"
)]
pub struct Field {
    /// Its own in the page.
    pub id: String,
    pub name: String,
    pub label: &'static str,
    pub value: String,
    /// An example.
    pub hint: &'static str,
    pub is_wide: bool,
    /// What the reader has to know before he fills it.
    pub note: Option<Html>,
}

/// The title line of a page: the kind of thing in words, then its id, and short facts under it.
#[derive(Clone, Debug, Default, Template)]
#[template(
    source = r#"<div class="title">
  <h1>{{ kind }}{% if let Some(id) = id %} <span class="ent">{{ id }}</span>{% endif %}</h1>
  {%- if let Some(info) = info %}{{ info }}{% endif %}
</div>{% if !facts.is_empty() %}
<ul class="inline sub">{% for fact in facts %}<li>{{ fact }}</li>{% endfor %}</ul>{% endif %}"#,
    ext = "html"
)]
pub struct Title {
    pub kind: String,
    pub id: Option<Html>,
    pub info: Option<Html>,
    pub facts: Vec<Html>,
}

impl Title {
    /// The title of the page `place`, with its name.
    pub fn at(place: Place) -> Title {
        Title {
            kind: place.name().to_owned(),
            ..Title::default()
        }
    }
}

/// How a notice reads. A warning and an error start with their mark, a note has none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Note,
    Warning,
    Error,
}

impl Tone {
    /// The class of the design system and the word for a reader who sees no mark.
    fn mark(self) -> Option<(&'static str, &'static str)> {
        match self {
            Tone::Note => None,
            Tone::Warning => Some(("warn", "Warning")),
            Tone::Error => Some(("err", "Error")),
        }
    }
}

/// One change of a request that a notice offers.
#[derive(Clone, Debug, Default)]
pub struct Add {
    /// The request with the change, or the place of the page to make it. `None`: words alone.
    pub href: Option<String>,
    pub text: String,
    /// What the change is good for; empty: the text says it.
    pub why: String,
}

/// What happened, in one bold line, then why, then what to change, then the commands that lead on.
#[derive(Clone, Debug, Default, Template)]
#[template(
    source = r##"<div class="notice{% if let Some((class, _)) = tone.mark() %} {{ class }}{% endif %}"{% if is_unread %} data-unread{% endif %}>
  {%- if let Some((class, word)) = tone.mark() -%}
  <svg class="mark sign {{ class }}" viewBox="0 0 12 12" width="12" height="12" aria-hidden="true" focusable="false"><use href="#s-mark-{{ class }}"/></svg><span class="sr">{{ word }}: </span>
  {%- endif -%}
  <div><p><b>{{ lead }}</b></p>{% for line in lines %}<p>{{ line }}</p>{% endfor %}
  {%- if !adds.is_empty() %}<ul class="adds">{% for add in adds %}<li>{% if let Some(href) = add.href %}<a href="{{ href }}">{{ add.text }}</a>{% else %}{{ add.text }}{% endif %}{% if !add.why.is_empty() %}<span class="muted">&nbsp;· {{ add.why }}</span>{% endif %}</li>{% endfor %}</ul>{% endif %}
  {%- if !ways.is_empty() %}<p class="ways">Ways forward:{% for way in ways %}<code>{{ way }}</code>{% endfor %}</p>{% endif -%}
  </div></div>"##,
    ext = "html"
)]
pub struct Notice {
    pub tone: Tone,
    pub lead: String,
    pub lines: Vec<Html>,
    pub adds: Vec<Add>,
    pub ways: Vec<String>,
    /// In the place of what was not read: nobody keeps a page that has it (`Html::into_response`).
    pub is_unread: bool,
}

/// Over a page whose address has a value that nobody can read: a sentence for each, and the page `path` without them.
pub(super) fn refused(path: &str, given: &Address, errors: &[ProblemField]) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"{% if !field.is_empty() %}<code>{{ fmt::visible(field) }}</code>: {% endif %}{{ fmt::visible(reason) }}{% if !reason.ends_with(['.', '?']) %}.{% endif %}"#,
        ext = "html"
    )]
    struct Line<'a> {
        field: &'a str,
        reason: &'a str,
    }
    let line = |error: &ProblemField| {
        Html::of(&Line {
            field: &error.field,
            reason: &error.reason,
        })
    };
    let lines = errors.iter().map(line);
    Notice {
        tone: Tone::Error,
        lead: "The address has a value that cannot be read".to_owned(),
        lines: lines.chain(without(path, given, errors)).collect(),
        ..Notice::default()
    }
    .into()
}

/// The way to the page `path` with the parameters of `given` that are not refused.
pub(super) fn without(path: &str, given: &Address, errors: &[ProblemField]) -> Option<Html> {
    #[derive(Template)]
    #[template(
        source = r#"<a href="{{ href }}">The same page without {% for name in names %}{% if !loop.first %}{% if loop.last %} and {% else %}, {% endif %}{% endif %}<code>{{ fmt::visible(name) }}</code>{% endfor %}</a>."#,
        ext = "html"
    )]
    struct Without<'a> {
        href: String,
        names: Vec<&'a str>,
    }
    let mut names: Vec<&str> = errors.iter().map(|error| error.field.as_str()).collect();
    names.retain(|name| given.has(name));
    names.dedup();
    (!names.is_empty()).then(|| {
        Html::of(&Without {
            href: given.to(path, &names, &[]),
            names,
        })
    })
}

/// Whether a way forward is a command for the host, or goes on from one: it stands on the pages of an operator alone
/// (docs/spec/web.md#states).
// Not a parser: the words are those of this program.
pub(super) fn is_for_host(way: &str) -> bool {
    way.contains("bigbrotr ") || way.starts_with("docker ") || way.starts_with("then ")
}

/// In the place of a block whose read failed or was refused, so that the rest of the page answers: the words of the problem
/// that a request for the document of the block would get.
pub(super) fn failed(things: Option<&str>, e: &ReadError) -> Html {
    let doc = Problem::of(e).doc("");
    let mut lines = vec![Html::text(&fmt::visible(&doc.title))];
    let way = doc.fix.first().filter(|way| !is_for_host(way));
    lines.extend(way.map(|way| fmt::said(&fmt::visible(way))));
    Notice {
        tone: Tone::Warning,
        lead: match things {
            Some(things) => format!("{things} {}.", MissingWord::NotRead.clause()),
            None => fmt::sentence(MissingWord::NotRead.label()),
        },
        lines,
        is_unread: true,
        ..Notice::default()
    }
    .into()
}

/// A block whose read failed: the word of its fields, and what stands in its place.
pub(super) struct Unread {
    pub(super) word: MissingWord,
    pub(super) notice: Html,
}

/// What the read of a block gave, or that it was not read: then the rest of the page answers. What the request has
/// wrong (`400`), or names and is not there (`404`), is the answer of the page.
pub(super) fn or_unread<T>(
    things: &str,
    read: Result<T, ReadError>,
) -> Result<Result<T, Unread>, ReadError> {
    match read {
        Err(e) if e.problem().status > 404 => Ok(Err(Unread {
            word: match e {
                ReadError::QueryTooBroad { .. } => MissingWord::OverBudget,
                _ => MissingWord::NotRead,
            },
            notice: failed(Some(things), &e),
        })),
        read => read.map(Ok),
    }
}

/// Where the numbers of a page come from: the views, "as of", and the same numbers as JSON, as a file and as SQL, where
/// there are some. The lines of a page stand together in "Cite, download, query" (`templates/folds.html`), one for each
/// document that the page read, with the line that cites this document: the request in it is the one that was read.
#[derive(Clone, Debug, Default, Template)]
#[template(
    source = r#"<div class="src">{% if !of.is_empty() %}<b>{{ of }}</b>{% endif %}{% for view in views %}<span>{{ view }}</span>{% endfor %}{% if let Some(as_of) = as_of %}<span>as of {{ as_of }}</span>{% endif %}{% if let Some(json) = json %}<span>JSON: <a href="{{ json }}"><code>{{ fmt::address(json) }}</code></a></span>{% endif %}{% if let Some(csv) = csv %}<span>CSV: <a href="{{ csv }}"><code>{{ fmt::address(csv) }}</code></a>{% if let Some((rows, next)) = rest %}, the first {{ rows }} rows; {% if let Some(next) = next %}<a href="{{ next }}">the next page</a>{% else %}the next page has the others{% endif %}{% endif %}</span>{% endif %}
{%- if let Some(sql) = sql %}<pre>{{ sql }}</pre>{% endif -%}
</div>
{%- if let Some(cite) = cite %}<p class="cite-s"><code>{{ cite }}</code></p>{% if let Some(command) = self::command_of(cite) %}<p class="twin">in a terminal: <code>{{ command }}</code></p>{% endif %}{% endif %}"#,
    ext = "html"
)]
pub struct Source {
    /// What the page has from it, where it reads more than one: "The chart".
    pub of: &'static str,
    /// The field `cite` of the document, unchanged; `None` for one that was not read, or that another line cites.
    pub cite: Option<String>,
    pub views: Vec<String>,
    /// `None` before the first acknowledged row.
    pub as_of: Option<Html>,
    pub json: Option<String>,
    /// The page of a list as a file (docs/spec/api.md#res-stats).
    pub csv: Option<String>,
    /// The rows of the file, where the list goes on, and the page after it, whose address can be too long to stand here.
    pub rest: Option<(u16, Option<String>)>,
    pub sql: Option<String>,
}

impl Source {
    /// The line of what reads `views`, whose document says `as_of_ms`.
    pub fn new(views: &[&str], as_of_ms: i64) -> Source {
        Source {
            of: "",
            cite: None,
            views: views.iter().map(|v| (*v).to_owned()).collect(),
            as_of: (as_of_ms > 0).then(|| fmt::instant(as_of_ms, To::Minute)),
            json: None,
            csv: None,
            rest: None,
            sql: None,
        }
    }

    /// The same for `of`, a part of the page, by the document `read`.
    pub(super) fn of_part(self, of: &'static str, read: Option<&Citation>) -> Source {
        Source {
            of,
            cite: read.map(|read| read.cite.clone()),
            ..self
        }
    }

    /// The same for a list, whose page is a file too: `document` is its JSON, if this serve answers it.
    pub fn of_list(self, document: Option<String>) -> Source {
        let sign = |json: &str| if json.contains('?') { '&' } else { '?' };
        Source {
            csv: document
                .as_ref()
                .map(|json| format!("{json}{}format=csv", sign(json))),
            json: document,
            ..self
        }
    }
}

/// The parts of a page that more than one document gives (`Source::of`).
pub(super) const ANSWER: &str = "The number";
pub(super) const CHART: &str = "The chart";
pub(super) const TABLE: &str = "The table";
pub(super) const BESIDE: &str = "The number beside it";

/// The command that gives the numbers of `cite` again: its last part.
pub(super) fn command_of(cite: &str) -> Option<&str> {
    Some(cite.rsplit_once(" · ")?.1)
}

/// The end of a list: how many rows the page has, and the way to the others.
#[derive(Clone, Debug, Template)]
#[template(
    source = r#"<div class="pager"><span>{{ fmt::number(rows) }} on this page{% if next.is_none() %}&nbsp;· the end of the list{% endif %}</span><span class="pager-r">{% if let Some(first) = first %}<a class="btn" href="{{ first }}">First page</a>{% endif %}{% if let Some(next) = next %}<a class="btn" href="{{ next }}">Next page</a>{% endif %}</span></div>"#,
    ext = "html"
)]
pub struct Pager {
    pub rows: usize,
    /// `None` on the first page.
    pub first: Option<String>,
    /// `None` on the last page.
    pub next: Option<String>,
}

/// One of the numbers that a page opens with: what was observed and in which period, the number as large as a title, its
/// change, then short lines and a small series.
#[derive(Clone, Debug)]
pub struct Tile {
    pub label: Html,
    /// The page of the number, where this serve has it.
    pub href: Option<String>,
    pub value: Html,
    pub change: Option<Html>,
    pub lines: Vec<Html>,
    pub chart: Option<Html>,
}

impl Tile {
    pub fn of(label: Html, value: Html) -> Tile {
        Tile {
            label,
            href: None,
            value,
            change: None,
            lines: Vec::new(),
            chart: None,
        }
    }
}

/// The tiles of a page beside each other.
#[derive(Clone, Debug, Template)]
#[template(
    source = r#"<div class="figs tiles n{{ tiles.len() }}" role="group" aria-label="{{ what }}">
{%- for tile in tiles -%}
<div><p class="fig-label">{% if let Some(href) = tile.href %}<a href="{{ href }}">{{ tile.label }}</a>{% else %}{{ tile.label }}{% endif %}</p><p class="fig-num">{{ tile.value }}</p>{% if let Some(change) = tile.change %}<p class="fig-sub">{{ change }}</p>{% endif %}{% for line in tile.lines %}<p class="fig-sub">{{ line }}</p>{% endfor %}{% if let Some(chart) = tile.chart %}{{ chart }}{% endif %}</div>
{%- endfor -%}
</div>"#,
    ext = "html"
)]
pub struct Tiles {
    /// What they are together, for a reader who does not see them.
    pub what: &'static str,
    pub tiles: Vec<Tile>,
}

macro_rules! as_html {
    ($($block:ty),+) => {$(
        impl From<$block> for Html {
            fn from(block: $block) -> Html {
                Html::of(&block)
            }
        }
    )+};
}
as_html!(
    Title, Notice, Source, Info, Answer, Choices, Field, Pager, Tiles
);

/// The bytes of a row with names of ordinary length, and those of a row beside its names and links.
const ORDINARY: usize = 800;
const ROW: usize = 350;

/// The first rows of a list, on a page that has a budget (docs/spec/web.md#first-rows): fewer where their names are long.
pub struct First<T> {
    pub rows: Vec<T>,
    /// How many the list has beside them.
    pub more: usize,
}

impl<T> First<T> {
    /// Of the first `most` rows, those that fit in the bytes of so many ordinary ones. The small ones take the room first, so
    /// a long one hides none of them: a URL can take 40 KB. `bytes`: what the names and links of a row need.
    pub fn of(
        all: impl ExactSizeIterator<Item = T>,
        most: usize,
        bytes: impl Fn(&T) -> usize,
    ) -> First<T> {
        let count = all.len();
        let rows: Vec<T> = all.take(most).collect();
        let mut sizes: Vec<(usize, usize)> =
            (rows.iter().map(|row| ROW + bytes(row))).zip(0..).collect();
        sizes.sort_unstable();
        let mut left = most * ORDINARY;
        let mut standing: Vec<usize> = (sizes.into_iter())
            .map_while(|(size, at)| {
                left = left.checked_sub(size)?;
                Some(at)
            })
            .collect();
        standing.sort_unstable();
        let rows = (rows.into_iter().zip(0..))
            .filter(|(_, at)| standing.binary_search(at).is_ok())
            .map(|(row, _)| row);
        let rows: Vec<T> = rows.collect();
        let more = count - rows.len();
        First { rows, more }
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.more == 0
    }

    /// The line under the rows (`more_in`).
    pub fn line(&self, words: &[&str; 2], json: Option<&str>) -> Html {
        more_in(self.more, false, words, json)
    }
}

/// "1,080 more relays in the JSON.", with a link to the document that has them all; nothing where the page has them all.
/// `is_least`: the page did not read how many there are, so it says "At least".
pub(super) fn more_in(
    more: usize,
    is_least: bool,
    [one, many]: &[&str; 2],
    json: Option<&str>,
) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"<p class="cap">{% if is_least %}At least {% endif %}{{ fmt::number(more) }} more {{ things }} in {% if let Some(json) = json %}<a href="{{ json }}">the JSON</a>{% else %}the JSON{% endif %}.</p>"#,
        ext = "html"
    )]
    struct More<'a> {
        more: usize,
        is_least: bool,
        things: &'a str,
        json: Option<&'a str>,
    }
    let things = if more == 1 { one } else { many };
    let line = (more > 0).then(|| {
        Html::of(&More {
            more,
            is_least,
            things,
            json,
        })
    });
    line.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the notice of a block that was not read says what to do to every reader, and names no command for the host.
    // Source of truth: docs/spec/web.md#states, "A command for the host", and the fixes of the two problems.
    #[test]
    fn a_failed_block_names_no_command() {
        let of = |e: &ReadError| {
            let fix = e.problem().fix[0].clone();
            (failed(None, e).as_str().to_owned(), fix)
        };
        let (away, fix) = of(&ReadError::Row {
            view: "bb.kind_day",
            detail: String::new(),
        });
        assert!(
            fix.contains("bigbrotr ") && !away.contains("bigbrotr "),
            "{away}"
        );
        assert!(away.contains("The store did not answer"), "{away}");
        let (none, fix) = of(&ReadError::SearchUnavailable(
            bigbrotr_query::NoSearch::NoToken,
        ));
        assert!(none.contains(&fix), "{none}: {fix}");
    }

    // Property: the rows stand in their order, a long one hides no small one before or after it, and the number of the rest
    // counts those that do not stand; with no room for any row the number alone is there. Source of truth: the rows here.
    #[test]
    fn a_row_without_room_is_counted() {
        let of = |rows: &[usize]| {
            let of = First::of(rows.iter().copied(), 3, |bytes| *bytes);
            (of.rows, of.more)
        };
        assert_eq!(of(&[100, 40_000, 200]), (vec![100, 200], 1));
        assert_eq!(of(&[40_000, 40_000]), (vec![], 2));
        assert_eq!(of(&[1_900, 200, 100]), (vec![200, 100], 1));
        assert_eq!(of(&[1_000, 200]), (vec![1_000, 200], 0));
        assert_eq!(of(&[1, 2, 3, 4]), (vec![1, 2, 3], 1));
        assert!(First::of([0; 0].into_iter(), 3, |_| 0).is_empty());
    }
}
