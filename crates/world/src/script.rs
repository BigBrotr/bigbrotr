//! What happens in a world: who writes what, which relay gets it and when, and when a relay is away. The story writes it,
//! the relays play it, and `truth` computes from it what the product has to answer.

use nostr::prelude::{Event, EventId, Kind, PublicKey, Signature, Tag, Timestamp, UnsignedEvent};
use secp256k1::{Keypair, schnorr};
use serde::{Deserialize, Serialize};

pub(crate) const DAY_MS: i64 = 86_400_000;
/// The first moment of day 1, 1 March 2026 in UTC. It is fixed, so each run of a story has the same days and months.
pub(crate) const DAY_ONE_MS: i64 = 1_772_323_200_000;

/// A moment of a world, in Unix ms. A story writes it as `day 2 01:00`, `day 1 12:00:01.500`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Moment(pub i64);

impl From<&str> for Moment {
    fn from(text: &str) -> Moment {
        let read = || -> Option<i64> {
            let (day, time) = text.strip_prefix("day ")?.split_once(' ')?;
            let (time, ms) = time.split_once('.').unwrap_or((time, "0"));
            let mut parts = time.split(':').map(|part| part.parse::<i64>().ok());
            let (hours, minutes) = (parts.next()??, parts.next()??);
            let seconds = parts.next().unwrap_or(Some(0))?;
            let seconds = (hours * 60 + minutes) * 60 + seconds;
            Some(
                DAY_ONE_MS
                    + (day.parse::<i64>().ok()? - 1) * DAY_MS
                    + seconds * 1000
                    + ms.parse::<i64>().ok()?,
            )
        };
        let ms = read();
        Moment(ms.unwrap_or_else(|| panic!("{text:?} is no moment, as \"day 1 12:00:01.500\"")))
    }
}

impl Moment {
    /// The day in UTC as a document writes it, `2026-03-01`.
    pub(crate) fn date(self) -> String {
        let (mut year, mut month) = (2026, 3);
        let mut day = self.0.div_euclid(DAY_MS) - DAY_ONE_MS / DAY_MS;
        loop {
            let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
            let days = match month {
                2 => 28 + i64::from(leap),
                4 | 6 | 9 | 11 => 30,
                _ => 31,
            };
            if day < days {
                return format!("{year}-{month:02}-{:02}", day + 1);
            }
            day -= days;
            (year, month) = if month == 12 {
                (year + 1, 1)
            } else {
                (year, month + 1)
            };
        }
    }
}

/// An event that an author signed.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Post {
    /// Lower-case hex, as `by`, the key of its author.
    pub id: String,
    pub by: String,
    pub created_at: Moment,
    pub kind: u16,
    /// The post whose deletion it asks for.
    pub(crate) deletes: Option<String>,
    pub(crate) event: Event,
}

/// Signs an event with the text `text`, or one that asks for the deletion of `deletes`. The id is that of the crate
/// `nostr`, which checks the signature too: nothing here is of the code that the world tests.
pub(crate) fn sign(
    author: &Keypair,
    created_at: Moment,
    text: &str,
    deletes: Option<&Post>,
) -> Post {
    let by = PublicKey::from_byte_array(author.x_only_public_key().0.to_byte_array());
    let at = Timestamp::from_secs(u64::try_from(created_at.0 / 1000).unwrap_or(0));
    let kind = deletes.map_or(Kind::TextNote, |_| Kind::EventDeletion);
    let tags = deletes.map(|post| Tag::event(EventId::from_byte_array(post.event.id.to_bytes())));
    let draft = UnsignedEvent::new(by, at, kind, tags, text);
    let id = draft.compute_id();
    let signature = schnorr::sign_no_aux_rand(id.as_bytes(), author).to_byte_array();
    let signed = draft.add_signature(Signature::from_byte_array(signature));
    let event = signed.unwrap_or_else(|e| panic!("sign {text:?}: {e}"));
    Post {
        id: id.to_hex(),
        by: by.to_hex(),
        created_at,
        kind: kind.as_u16(),
        deletes: deletes.map(|post| post.id.clone()),
        event,
    }
}

/// One relay got one event.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Got {
    pub(crate) relay: usize,
    pub(crate) post: Post,
    pub(crate) at: Moment,
}

/// A relay could not be reached from `from` to `to`. What its own clients wrote to it in that time it has.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct Away {
    pub(crate) relay: usize,
    pub(crate) from: Moment,
    pub(crate) to: Moment,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Script {
    /// The moment in which the installation is made.
    pub(crate) start: Moment,
    /// The URL of each relay.
    pub(crate) relays: Vec<String>,
    pub(crate) got: Vec<Got>,
    pub(crate) away: Vec<Away>,
}

impl Script {
    /// Every post that a relay got, each once, the oldest first.
    pub(crate) fn posts(&self) -> Vec<&Post> {
        let mut posts: Vec<&Post> = self.got.iter().map(|got| &got.post).collect();
        posts.sort_by_key(|post| (post.created_at, &post.id));
        posts.dedup_by_key(|post| &post.id);
        posts
    }

    /// The time in which `relay` was away at `at`.
    pub(crate) fn away_at(&self, relay: usize, at: Moment) -> Option<Away> {
        let mut times = self.away.iter().copied();
        times.find(|a| a.relay == relay && a.from <= at && at < a.to)
    }
}
