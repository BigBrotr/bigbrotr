//! How far back the past of a relay is read, and the short name of a software.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// docs/spec/collect.md#history-asks.
/// Whether history goes on with a relay, as the plan of collect says it. Only `done` says that all it asks for is
/// read. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HistoryState {
    /// A part of what history asks for is not read yet, and it goes on.
    Asking,
    /// A part is not read yet, and nothing is asked now: collect does not run, the disk is too full for history, or
    /// `transfer_per_month` gives it no more bytes today.
    Stopped,
    /// All that history asks for is read, or a part is left that the relay refuses below `since`: old profiles and lists.
    Done,
    /// The relay refuses what is older by its age.
    RefusedAge,
    /// The relay asks for a login before it gives what is older.
    RefusedAuth,
    /// The relay refuses what is older by its size.
    RefusedSize,
    /// The relay answers for older times and leaves events out.
    DepthLimit,
    /// History asks nothing of the relay: `since` is `none`, the relay gives no past, or another URL of its host is
    /// asked for it.
    NotAsked,
}

impl HistoryState {
    pub const ALL: [HistoryState; 8] = [
        HistoryState::Asking,
        HistoryState::Stopped,
        HistoryState::Done,
        HistoryState::RefusedAge,
        HistoryState::RefusedAuth,
        HistoryState::RefusedSize,
        HistoryState::DepthLimit,
        HistoryState::NotAsked,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            HistoryState::Asking => "asking",
            HistoryState::Stopped => "stopped",
            HistoryState::Done => "done",
            HistoryState::RefusedAge => "refused_age",
            HistoryState::RefusedAuth => "refused_auth",
            HistoryState::RefusedSize => "refused_size",
            HistoryState::DepthLimit => "depth_limit",
            HistoryState::NotAsked => "not_asked",
        }
    }
}

/// The name of a software that a relay states, as a person reads it: `strfry` of
/// `git+https://github.com/hoytech/strfry.git`. A text that is no URL is its own name, and so is a URL with none in it.
pub fn software_name(stated: &str) -> &str {
    if !stated.contains("://") {
        return stated;
    }
    let way = stated.trim_end_matches('/');
    let last = way.rsplit('/').next().unwrap_or(way);
    let name = last.trim_end_matches(".git");
    if name.trim().is_empty() { stated } else { name }
}
