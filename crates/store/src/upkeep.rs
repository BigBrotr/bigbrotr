//! The one worker of `maintain`: one act at a time, at each tick and in each night. It decides what is due and asks for the
//! acts of `door` and `save` by their functions; what stands inside them it never knows. Its own act is C, which brings
//! the record to the rule.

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
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Waits {
    /// So many epochs or blocks that were on their way when the rule was written.
    Writers(u64),
    /// The next start of collect: until then it calls events known that are about to go.
    CollectStart,
    /// So many bytes of free disk, to write a month again.
    Room(u64),
    /// The target of the backups does not answer.
    Target(String),
}
