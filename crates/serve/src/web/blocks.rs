//! The parts that every page is made of. A template places them; a section with its head is the macro `block` of
//! `templates/blocks.html`.

use askama::Template;

use super::fmt::{self, To};
use super::html::Html;

/// The title line of a page: the kind of thing in words, then its id, and short facts under it.
#[derive(Clone, Debug, Default, Template)]
#[template(
    source = r#"<div class="title">
  <h1>{{ kind }}{% if let Some(id) = id %} <span class="ent">{{ id }}</span>{% endif %}</h1>
  {% if let Some(json) = json %}<a class="twin" href="{{ json }}">JSON</a>{% endif %}
</div>{% if !facts.is_empty() %}
<ul class="inline sub">{% for fact in facts %}<li>{{ fact }}</li>{% endfor %}</ul>{% endif %}"#,
    ext = "html"
)]
pub struct Title {
    pub kind: String,
    pub id: Option<Html>,
    /// The document of the thing, as a path of the API.
    pub json: Option<String>,
    pub facts: Vec<Html>,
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
    source = r##"<div class="notice{% if let Some((class, _)) = tone.mark() %} {{ class }}{% endif %}">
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
}

/// The source line of a block: the views it reads, "as of", and the same numbers as JSON and as SQL, where there are
/// some. Blocks of one document have one line between them.
#[derive(Clone, Debug, Default, Template)]
#[template(
    source = r#"{% if !views.is_empty() %}<div class="src">{% for view in views %}<span>{{ view }}</span>{% endfor %}{% if let Some(as_of) = as_of %}<span>as of {{ as_of }}</span>{% endif %}{% if json.is_some() || sql.is_some() %}<span class="twins">
{%- if let Some(json) = json %}<a href="{{ json }}">JSON</a>{% endif -%}
{%- if let Some(sql) = sql %}<details><summary>SQL</summary><pre>{{ sql }}</pre></details>{% endif -%}
</span>{% endif %}</div>{% endif %}"#,
    ext = "html"
)]
pub struct Source {
    /// None: another line of the page names them, and this one is not drawn.
    pub views: Vec<String>,
    /// `None` before the first acknowledged row.
    pub as_of: Option<Html>,
    pub json: Option<String>,
    pub sql: Option<String>,
}

impl Source {
    /// The line of a block that reads `views`, whose document says `as_of_ms`.
    pub fn new(views: &[&str], as_of_ms: i64) -> Source {
        Source {
            views: views.iter().map(|v| (*v).to_owned()).collect(),
            as_of: (as_of_ms > 0).then(|| fmt::instant(as_of_ms, To::Minute)),
            json: None,
            sql: None,
        }
    }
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
as_html!(Title, Notice, Source);
