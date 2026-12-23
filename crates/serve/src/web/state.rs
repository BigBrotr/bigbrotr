//! Why a page has no number (docs/spec/web.md#states). One rule: unknown is not zero. The word comes from the
//! `missing` field of the document, never from the page.

use askama::Template;
use bigbrotr_core::doc::{Missing, MissingWord, VerdictState};

use super::html::Html;

/// The label of a missing word, the same on every page.
pub fn label(word: MissingWord) -> &'static str {
    match word {
        MissingWord::NotRecorded => "not recorded",
        MissingWord::NotCollected => "not collected",
        MissingWord::NotAudited => "not audited",
        MissingWord::NotMeasured => "not measured by this installation",
        MissingWord::NotKeptPerInsertDay => "not kept per insert day",
        MissingWord::OverBudget => "over budget",
    }
}

/// Why a document has the word, as one sentence for the head of a block, and the way to a number where there is one.
fn because(word: MissingWord) -> &'static str {
    match word {
        MissingWord::NotRecorded => {
            "Provenance was off for this period, so which relays had an event is not known. Turned on, it records from \
             then on."
        }
        MissingWord::NotCollected => {
            "This installation did not ask: a role, a kind, a relay or a period outside its scope."
        }
        MissingWord::NotAudited => {
            "No audit that ended ok covers it: whether the relay still has the events is not known."
        }
        MissingWord::NotMeasured => {
            "The census or the job that measures it is off, or an input kind is stored at the level meta."
        }
        MissingWord::NotKeptPerInsertDay => {
            "Only its last state is kept: the same page without as_of has it."
        }
        MissingWord::OverBudget => "The count does not fit the budget of one request.",
    }
}

#[derive(Template)]
#[template(
    source = r##"<span class="state unknown w"><span class="nowrap"><svg class="sign lens" viewBox="0 0 12 12" width="12" height="12" aria-hidden="true" focusable="false"><use href="#s-lens-dots"/></svg>{{ first }}</span>{{ rest }}</span>"##,
    ext = "html"
)]
struct Unknown<'a> {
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

/// A word of a closed list, as stored, beside its lens.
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
    }
}

/// Words in the place of a number: the dotted lens, which holds to the first word, and the words.
pub fn unknown(words: &str) -> Html {
    let (first, rest) = words.split_at(words.find(' ').unwrap_or(words.len()));
    Html::of(&Unknown { first, rest })
}

/// A field of a document in its place on a page: its value, else the label of the word that `missing` gives for `path`,
/// else `—`, a value that is not known yet.
pub fn value(shown: Option<Html>, path: &str, missing: &Missing) -> Html {
    shown.unwrap_or_else(|| match word(path, missing) {
        Some(word) => unknown(label(word)),
        None => unknown("—"),
    })
}

/// The word of `path`, or of the object or list that holds it.
fn word(path: &str, missing: &Missing) -> Option<MissingWord> {
    missing.0.iter().find_map(|(missing, word)| {
        let below = path.strip_prefix(missing.as_str())?;
        (below.is_empty() || below.starts_with(['.', '['])).then_some(*word)
    })
}

#[derive(Template)]
#[template(
    source = r#"<div class="notice"><div><p><b>{{ what }}: {{ label }}.</b></p><p>{{ because }}</p></div></div>"#,
    ext = "html"
)]
struct Why<'a> {
    what: &'a str,
    label: &'static str,
    because: &'static str,
}

/// In place of a whole block whose data are missing: what is missing, why, and what to do.
pub fn block(what: &str, word: MissingWord) -> Html {
    Html::of(&Why {
        what,
        label: label(word),
        because: because(word),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [MissingWord; 5] = [
        MissingWord::NotRecorded,
        MissingWord::NotCollected,
        MissingWord::NotAudited,
        MissingWord::NotMeasured,
        MissingWord::NotKeptPerInsertDay,
    ];

    // Property: each missing word has the label of the closed list. Source of truth: the paragraph "The six:" of
    // docs/spec/web.md#states.
    #[test]
    fn labels_are_the_closed_list() {
        let list = include_str!("../../../../docs/spec/web.md")
            .split("The six: ")
            .nth(1)
            .and_then(|rest| rest.split("The API and the CLI").next())
            .unwrap();
        for word in ALL {
            assert!(list.contains(&format!("\"{}\"", label(word))), "{word:?}");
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
        assert!(shown(None, "months[1].audited").contains("not</span> audited"));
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
