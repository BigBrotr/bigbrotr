//! The newest events of a place, as its list begins (`events`), and the pubkeys that have some words in their name.

use std::collections::{BTreeSet, HashSet};

use bigbrotr_core::PubKey;
use bigbrotr_core::doc::declared;
use bigbrotr_core::filter::Filter;
use bigbrotr_pages::events::Latest;
use bigbrotr_pages::list::List;
use bigbrotr_pages::things::Names;

use crate::lists::{By, Found, Page};
use crate::pubkey::PROFILE;
use crate::reader::{Reader, whole};
use crate::search::{Question, Words};
use crate::stored::{Kept, Stored};
use crate::{Query, ReadError};

/// The most bytes of the texts of such a list.
const BYTES: u64 = 1 << 20;
/// So many profiles with the words are looked at.
const PROFILES: usize = 500;
/// Where a person says what they are called.
const CALLED: [&str; 3] = ["name", "display_name", "nip05"];

/// The pubkeys whose name has some words.
pub(crate) struct Called {
    pub(crate) pubkeys: Vec<PubKey>,
    /// There are more profiles with the words than were looked at.
    pub(crate) is_cut: bool,
}

impl Query {
    /// The newest `n` events of `f`, with the names of their authors put into `names`; `None`: they could not be read.
    pub(crate) async fn newest_events(
        &self,
        f: &Filter,
        n: usize,
        names: &mut Names,
        db: Reader<'_>,
    ) -> Option<Latest> {
        let page = Page {
            after: None,
            limit: n,
            bytes: BYTES,
        };
        let found = db.part(|db| db.list::<Stored>(f, Kept::Any, page)).await?;
        let Found { events, next } = found;
        let (total, approximate) = match next {
            None => (Some(whole(events.len())), false),
            // no list has the number of those with a word
            Some(_) if f.words.is_some() => (None, false),
            Some(_) => {
                let counts = db.part(|db| db.count(f, By::All)).await;
                let is_about = counts.as_ref().is_some_and(|counts| counts.is_about);
                (counts.map(|counts| counts.sum()), is_about)
            }
        };
        let keys: BTreeSet<PubKey> = events.iter().map(|event| event.pubkey).collect();
        let keys: Vec<PubKey> = keys.into_iter().collect();
        names.extend(db.part(|db| db.names(&keys)).await.unwrap_or_default());
        let not_kept = match events.is_empty() {
            true => db.part(|_| self.not_kept(f)).await?.before,
            false => None,
        };
        Some(Latest {
            list: List {
                total,
                approximate,
                first: 1,
                rows: self.event_rows(db, events, false).await,
                next: None,
            },
            not_kept_before: not_kept,
        })
    }
}

impl Reader<'_> {
    /// Those that have `text` in the name that they give themselves now.
    pub(crate) async fn called(self, text: &str) -> Result<Called, ReadError> {
        let words = Question::parse(text)?;
        let of = Filter {
            kinds: vec![PROFILE],
            words: Some(text.to_owned()),
            ..Filter::default()
        };
        let page = Page {
            after: None,
            limit: PROFILES,
            bytes: 8 * BYTES,
        };
        let found = self.list::<Stored>(&of, Kept::Any, page).await?;
        let keys: HashSet<PubKey> = found.events.iter().map(|event| event.pubkey).collect();
        let keys: Vec<PubKey> = keys.into_iter().collect();
        // a profile that was found can be an old one
        let now = self.standing(PROFILE, &keys).await?;
        let pubkeys = now
            .into_iter()
            .filter(|(_, profile)| is_called(profile.content.as_deref(), &words))
            .map(|(key, _)| key);
        Ok(Called {
            pubkeys: pubkeys.collect(),
            is_cut: found.next.is_some(),
        })
    }
}

/// Whether a profile has the words in a name, not in its biography or in the address of its picture.
fn is_called(profile: Option<&str>, words: &Question) -> bool {
    let Some(profile) = profile else {
        return false;
    };
    let names = CALLED.iter().filter_map(|field| declared(profile, field));
    words.is_in(&Words::of(&Vec::from_iter(names).join(" ")))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    // Property: a pubkey is found by what it is called, never by what it says of itself beside. Source of truth: NIP-01 and
    // NIP-24, the fields of user metadata.
    #[test]
    fn a_name_is_a_name() {
        let profile = r#"{"name":"Marta Quill","display_name":"La Fotografa","nip05":"mq@quill.example","about":"ferry"}"#;
        for (words, is) in [
            ("marta", true),
            ("quill marta", true),
            ("\"marta quill\"", true),
            ("fotografa", true),
            ("quill.example", true),
            ("ferry", false),
            ("marta ferry", false),
        ] {
            let question = Question::parse(words).unwrap();
            assert_eq!(is_called(Some(profile), &question), is, "{words}");
        }
        assert!(!is_called(None, &Question::parse("marta").unwrap()));
    }
}
