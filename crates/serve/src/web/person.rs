//! The holder of a key as every page writes it: the avatar made from the key, the name and the NIP-05 name as the
//! profile says them, the npub.

use askama::Template;
use bigbrotr_core::PubKey;
use bigbrotr_core::doc::{Profile, declared};
use bigbrotr_core::nip19::{self, Input};

use super::avatar::avatar;
use super::fmt;
use super::html::Html;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Person {
    pub(super) npub: String,
    /// `name` of the current kind 0.
    pub(super) name: Option<String>,
    /// `nip05` of the same, which nobody checked.
    pub(super) nip05: Option<String>,
    pub(super) avatar: Html,
    /// The profile was not read this time: whether the key has a name is not known.
    pub(super) is_unread: bool,
}

impl Person {
    /// The author with the hex key `pubkey` of a document. `None`: the text is no key.
    pub(super) fn of(pubkey: &str, profile: Option<&Profile>) -> Option<Person> {
        let Ok(Input::Hex(key)) = nip19::decode(pubkey) else {
            return None;
        };
        let key = PubKey(key.0);
        let content = profile.and_then(|p| p.content.as_deref());
        let said = |field| declared(content?, field).map(|text| fmt::visible(&text));
        Some(Person {
            npub: nip19::encode(&Input::Author(key)),
            name: said("name"),
            nip05: said("nip05"),
            avatar: avatar(&key, 24),
            is_unread: false,
        })
    }

    /// Every link to an author is written here.
    pub(super) fn path(&self) -> String {
        format!("/authors/{}", self.npub)
    }

    /// `npub1wj67tmnqhygm…q7gemf6`.
    pub(super) fn short(&self) -> String {
        let (head, tail) = (self.npub.get(..17), self.npub.get(self.npub.len() - 7..));
        match (head, tail) {
            (Some(head), Some(tail)) => format!("{head}…{tail}"),
            _ => self.npub.clone(),
        }
    }

    /// The line of the author over a content.
    pub(super) fn line(&self) -> Html {
        #[derive(Template)]
        #[template(
            source = r#"<p class="author-line">{{ person.avatar }}<span>{% if let Some(name) = person.name %}<b class="d" lang="">{{ name }}</b>&nbsp;· {% else if person.is_unread %}<span class="muted">name not read</span>&nbsp;· {% endif %}<a href="{{ person.path() }}"><span class="d" title="{{ person.npub }}">{{ person.short() }}</span></a>{% if let Some(nip05) = person.nip05 %}&nbsp;· <span class="d" lang="">{{ nip05 }}</span> <span class="muted">(as written, not checked)</span>{% endif %}</span></p>"#,
            ext = "html"
        )]
        struct Line<'a> {
            person: &'a Person,
        }
        Html::of(&Line { person: self })
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use bigbrotr_core::doc::Stored;

    use super::*;

    fn person(content: &str) -> Person {
        let profile = Profile {
            id: "0".repeat(64),
            created_at: 1,
            versions: NonZeroU64::MIN,
            content: Some(content.to_owned()),
            level: Stored::Full,
        };
        Person::of(&"11".repeat(32), Some(&profile)).unwrap()
    }

    // Property: the words of a profile are one line of at most 64 characters with no hidden character, and a profile that
    // is no JSON object, or holds no text there, gives no name; one that was not read is not said to have none. Source of truth: docs/spec/security.md#output and the
    // profiles written here.
    #[test]
    fn a_name_is_one_short_line() {
        let of = |content: &str| person(content).name;
        assert_eq!(of(r#"{"name":"mara"}"#).as_deref(), Some("mara"));
        assert_eq!(of("{\"name\":\"a\\n\\n b\"}").as_deref(), Some("a b"));
        assert_eq!(of(r#"{"name":"x\u202ey"}"#).as_deref(), Some("x\\u{202e}y"));
        let long = format!(r#"{{"name":"{}"}}"#, "é".repeat(65));
        assert_eq!(of(&long), Some(format!("{}…", "é".repeat(64))));
        for none in [
            "",
            "[]",
            "\"name\"",
            r#"{"name":7}"#,
            r#"{"name":"  "}"#,
            "{",
        ] {
            assert_eq!(of(none), None, "{none}");
        }
        let mara = person(r#"{"nip05":"mara@example.org"}"#);
        assert!(!mara.line().as_str().contains("not read"));
        let unread = Person {
            is_unread: true,
            ..Person::of(&"11".repeat(32), None).unwrap()
        };
        assert!(unread.line().as_str().contains("name not read"));
        assert_eq!(mara.nip05.as_deref(), Some("mara@example.org"));
        assert_eq!(mara.short().chars().count(), 25);
        assert!(Person::of("11", None).is_none());
    }
}
