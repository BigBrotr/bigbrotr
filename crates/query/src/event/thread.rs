//! The thread of an event in the order of reading: what it replies to, the event, and the replies under it, each under
//! the one that it answers. Who replies to what is said by NIP-10 and, for a comment, by NIP-22.

use std::collections::{HashMap, HashSet};

use clickhouse::Row;
use serde::Deserialize;

/// The kinds that reply: a note and a comment.
pub(super) const REPLIES: [u16; 2] = [1, COMMENT];
const COMMENT: u16 = 1111;

#[derive(Clone, Debug, Row, Deserialize)]
pub(super) struct Post {
    pub(super) id: String,
    pub(super) pubkey: String,
    pub(super) created_at: u64,
    pub(super) kind: u16,
    /// Those that name an event.
    pub(super) tags: Vec<Vec<String>>,
    /// The start of its content.
    pub(super) text: String,
}

/// A place in the thread; `None`: others name this event, and it was not found.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Step {
    pub(super) depth: usize,
    pub(super) id: String,
    pub(super) is_found: bool,
}

/// The start of the thread of an event, and the event that it answers; for an answer to the start they are one.
pub(super) fn answers(kind: u16, tags: &[Vec<String>]) -> Option<(&str, &str)> {
    if !REPLIES.contains(&kind) {
        return None;
    }
    let named = |name: &'static str| {
        let of = move |tag: &&Vec<String>| tag.first().is_some_and(|first| first == name);
        tags.iter().filter(of).filter_map(|tag| {
            let id = tag.get(1).filter(|id| is_id(id))?;
            Some((id.as_str(), tag.get(3).map_or("", String::as_str)))
        })
    };
    if kind == COMMENT {
        let parent = named("e").next()?.0;
        return Some((named("E").next().map_or(parent, |(id, _)| id), parent));
    }
    let marked = |mark: &str| named("e").find(|(_, is)| *is == mark).map(|(id, _)| id);
    let mut bare = named("e")
        .filter(|(_, mark)| mark.is_empty())
        .map(|(id, _)| id);
    let root = marked("root")
        .or_else(|| bare.clone().next())
        .or(marked("reply"))?;
    let parent = marked("reply")
        .or(marked("root"))
        .or(bare.next_back())
        .unwrap_or(root);
    Some((root, parent))
}

pub(super) fn is_id(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The thread of `here`, whose posts are the ones above it that were found, `here` itself, and those that name it.
pub(super) fn order(here: &Post, posts: &[Post]) -> Vec<Step> {
    let found: HashSet<&str> = posts.iter().map(|post| post.id.as_str()).collect();
    let mut out: Vec<Step> = Vec::new();
    let step = |depth, id: &str| Step {
        depth,
        id: id.to_owned(),
        is_found: id == here.id || found.contains(id),
    };
    let above = answers(here.kind, &here.tags);
    if let Some((root, parent)) = above {
        out.push(step(0, root));
        out.extend((parent != root).then(|| step(1, parent)));
    }

    let mut replies: Vec<&Post> = posts.iter().filter(|post| post.id != here.id).collect();
    replies.sort_by_key(|post| (post.created_at, &post.id));
    let mut under: HashMap<&str, Vec<&str>> = HashMap::new();
    for post in replies {
        let Some((root, parent)) = answers(post.kind, &post.tags) else {
            continue;
        };
        // an answer to one that nobody has still belongs to the thread that it names
        if parent != here.id && !found.contains(parent) {
            if root != here.id {
                continue;
            }
            let lost = under.entry(&here.id).or_default();
            if !lost.contains(&parent) {
                lost.push(parent);
            }
        }
        under.entry(parent).or_default().push(&post.id);
    }
    let mut next = vec![(out.len(), here.id.as_str())];
    while let Some((depth, id)) = next.pop() {
        out.push(step(depth, id));
        let below = under.remove(id).unwrap_or_default();
        next.extend(below.into_iter().rev().map(|id| (depth + 1, id)));
    }
    out
}
