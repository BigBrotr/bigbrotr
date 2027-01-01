//! What can wait, and what the one worker of `maintain` needs to know of it: how far an act came, and whether it may start
//! at this free disk (`room`). Its own act is C, which brings the record to the rule (`keep`, `fit`); the acts of `door` and
//! `save` it calls by their functions and never looks inside.

use serde::{Deserialize, Serialize};

pub mod fit;
pub mod floor;
pub mod join;
pub mod keep;
pub mod room;
pub mod told;
pub mod wish;

/// How far an act came when it gave the worker back. Every act stops between two months and goes on from the record when
/// it is called again, also after a kill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Turn {
    Done,
    /// It goes on when it is called again.
    More,
    Waits(Waits),
}

/// What an act waits for, as `status` says it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Waits {
    /// Live, which is late.
    Live,
    /// The engine: its merges do not keep up, or what was written again is still there twice.
    Engine,
    /// So many bytes of free disk.
    Room(u64),
    /// So many epochs or blocks that were on their way when the rule was written.
    Writers(u64),
    /// The next start of collect: until then it calls events known that are about to go, or that are lost.
    CollectStart,
    /// The mend of a month that lost a part: what is out of it now can come back.
    Mend,
    /// The end of an import that is undone: its events are still there.
    Undo,
    /// The counts, which do not hold all of a month that goes.
    Counts,
    /// The target of the backups does not answer.
    Target(String),
    /// Another process, which does the same.
    Other,
}
