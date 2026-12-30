//! Why a page has no number (docs/spec/web.md#states). One rule: unknown is not zero. The word comes from the
//! `missing` field of the document, never from the page.

use askama::Template;
use bigbrotr_core::doc::{Missing, MissingWord, VerdictState};
use bigbrotr_core::{Method, session::Status};
use bigbrotr_query::missing::Reason;

use super::fmt;
use super::html::Html;

#[derive(Template)]
#[template(
    source = r##"<span class="state {{ class }} w"><span class="nowrap"><svg class="sign lens" viewBox="0 0 12 12" width="12" height="12" aria-hidden="true" focusable="false"><use href="#s-lens-{{ form }}"/></svg>{{ first }}</span>{{ rest }}</span>"##,
    ext = "html"
)]
struct Words<'a> {
    class: &'static str,
    form: &'static str,
    first: &'a str,
    rest: &'a str,
}

/// How a word of a closed list stands: the form and the colour of the lens beside it. The word says the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lens {
    /// Seen, up, running.
    Ok,
    /// Works in part, a warning.
    Part,
    /// Seen in part, and nothing is wrong: `announced`.
    Open,
    /// Looked, and saw nothing: `absent`.
    None,
    /// `down`, `fail`.
    Down,
    /// Not running, by choice.
    Off,
    /// Did not look.
    Unknown,
}

impl Lens {
    /// The class of the design system and the form of the lens.
    fn form(self) -> (&'static str, &'static str) {
        match self {
            Lens::Ok => ("ok", "full"),
            Lens::Part => ("part", "half"),
            Lens::Open => ("open", "half"),
            Lens::None => ("none", "ring"),
            Lens::Down => ("down", "ring"),
            Lens::Off => ("off", "ring"),
            Lens::Unknown => ("unknown", "dots"),
        }
    }
}

/// How an event or a session came, in the words of the pages (docs/spec/web.md#words).
pub fn method(method: Method) -> &'static str {
    match method {
        Method::Live => "live",
        Method::Req => "history",
        Method::Neg => "comparison of ids",
        Method::Import => "import",
    }
}

/// How a session ended, in the words of the pages (docs/spec/web.md#words).
pub fn session(status: Status) -> &'static str {
    match status {
        Status::Open => "still running",
        Status::Ok => "ok",
        Status::Interrupted => "interrupted",
        Status::Saturated => "the relay sent its most",
        Status::RefusedAuth => "refused: login",
        Status::RefusedSize => "refused: size",
        Status::RefusedAge => "refused: age",
        Status::Refused => "refused",
        Status::Violation => "violation",
        Status::NoCredit => "no credit given",
        Status::Inconsistent => "inconsistent",
    }
}

/// A word of a closed list beside its lens.
pub fn lens(lens: Lens, word: &str) -> Html {
    #[derive(Template)]
    #[template(
        source = r##"<span class="state {{ class }}"><svg class="sign lens" viewBox="0 0 12 12" width="12" height="12" aria-hidden="true" focusable="false"><use href="#s-lens-{{ form }}"/></svg>{{ word }}</span>"##,
        ext = "html"
    )]
    struct Word<'a> {
        class: &'static str,
        form: &'static str,
        word: &'a str,
    }
    let (class, form) = lens.form();
    Html::of(&Word { class, form, word })
}

/// The verdict of the installation (docs/spec/flow.md#alerts).
pub fn verdict(state: VerdictState) -> Html {
    match state {
        VerdictState::Ok => lens(Lens::Ok, "ok"),
        VerdictState::Warn => lens(Lens::Part, "warn"),
        VerdictState::Fail => lens(Lens::Down, "fail"),
        VerdictState::Starting => lens(Lens::Unknown, "starting"),
        VerdictState::Unknown => lens(Lens::Unknown, "unknown"),
    }
}

/// Words beside their lens, which holds to the first of them: `served by`.
pub fn words(lens: Lens, words: &str) -> Html {
    let (class, form) = lens.form();
    let (first, rest) = words.split_at(words.find(' ').unwrap_or(words.len()));
    Html::of(&Words {
        class,
        form,
        first,
        rest,
    })
}

/// Words in the place of a number.
pub fn unknown(text: &str) -> Html {
    words(Lens::Unknown, text)
}

/// A field of a document in its place on a page: its value, else the label of the word that `missing` gives for `path`,
/// else `—`, a value that is not known yet.
pub fn value(shown: Option<Html>, path: &str, missing: &Missing) -> Html {
    shown.unwrap_or_else(|| match word(path, missing) {
        Some(word) => unknown(word.label()),
        None => unknown("—"),
    })
}

/// The word of `path`, or of the object or list that holds it.
pub fn word(path: &str, missing: &Missing) -> Option<MissingWord> {
    missing.0.iter().find_map(|(missing, word)| {
        let below = path.strip_prefix(missing.as_str())?;
        (below.is_empty() || below.starts_with(['.', '['])).then_some(*word)
    })
}

#[derive(Template)]
#[template(
    source = r#"<div class="notice"><div><p><b>{{ said }}</b></p><p>{{ why }}</p>{% if let Some(fix) = fix %}<p><code>{{ fix }}</code></p>{% endif %}</div></div>"#,
    ext = "html"
)]
struct Why {
    said: String,
    why: Html,
    fix: Option<&'static str>,
}

/// In the place of numbers that are not there, a sentence each: which `things` ("The events of each kind"; `None` under a
/// head that names them), why here (`missing::reason`), and what to do.
pub fn block(things: Option<&str>, word: MissingWord, why: &Reason) -> Html {
    let said = match things {
        Some(things) => format!("{things} {}", word.clause()),
        None => word.label().to_owned(),
    };
    Html::of(&Why {
        said: fmt::sentence(&said),
        why: fmt::said(&fmt::sentence(&why.text)),
        fix: why.fix,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [MissingWord; 13] = [
        MissingWord::NotRecorded,
        MissingWord::NotCollected,
        MissingWord::NotAudited,
        MissingWord::NotTested,
        MissingWord::NotMeasured,
        MissingWord::NotYet,
        MissingWord::Failed,
        MissingWord::NotKeptPerInsertDay,
        MissingWord::OverBudget,
        MissingWord::NotRead,
        MissingWord::NoLogin,
        MissingWord::RestrictedKind,
        MissingWord::NotScanned,
    ];

    // Property: each missing word has the label of the closed list, of four words at most, and its form in a sentence. Source
    // of truth: the table after "The thirteen:" of docs/spec/web.md#states.
    #[test]
    fn labels_are_the_closed_list() {
        let list = include_str!("../../../../docs/spec/web.md")
            .split("The thirteen: ")
            .nth(1)
            .and_then(|rest| rest.split("The API and the CLI").next())
            .unwrap();
        for word in ALL {
            let token = serde_json::to_string(&word).unwrap();
            let token = token.trim_matches('"');
            let row = format!("| `{token}` | \"{}\" | {} |", word.label(), word.clause());
            assert!(list.contains(&row), "{row}");
            assert!(word.label().split(' ').count() <= 4, "{row}");
        }
    }

    // Property: a value is shown as it is, a null field says its word, also when the word stands on the object that
    // holds the field, and a null field with no word says that it is not known; none of them says 0. Source of truth:
    // "Missing words" of docs/spec/api.md#conventions and "unknown is not zero" of docs/spec/web.md#states.
    #[test]
    fn a_missing_value_says_why() {
        let missing = Missing(vec![
            ("presence".to_owned(), MissingWord::NotRecorded),
            ("months[1].audited".to_owned(), MissingWord::NotAudited),
        ]);
        let shown =
            |value: Option<Html>, path: &str| super::value(value, path, &missing).to_string();
        assert!(shown(None, "presence").contains("not</span> recorded"));
        assert!(shown(None, "presence.served").contains("not</span> recorded"));
        assert!(shown(None, "months[1].audited").contains("not</span> asked again yet"));
        for unnamed in ["presence_words", "months[1]", "months[11].audited", ""] {
            let shown = shown(None, unnamed);
            assert!(
                shown.contains('—') && !shown.contains("not<"),
                "{unnamed}: {shown}"
            );
        }
        let zero = unknown("0");
        assert_eq!(super::value(Some(zero.clone()), "presence", &missing), zero);
    }
}
