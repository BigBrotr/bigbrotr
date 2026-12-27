//! NIP-77 on one connection: the open sessions, and the two reads of one. The set of a session is what a `REQ` of its
//! filter serves; the reconciliation is `net::neg`.

use std::time::Duration;

use bigbrotr_net::neg::{NegError, Refused, Seat, Session};
use bigbrotr_query::{Filter, ReadError};
use tokio::time::Instant;

use super::frame::{Reason, reason};
use super::{Place, Reader};
use crate::http::Open;

/// A session whose client says nothing for this long ends: it holds one of few places, and its set (start value).
const IDLE: Duration = Duration::from_secs(60);

/// One session of a connection.
pub(super) struct Sync {
    pub(super) sub: String,
    /// The number of the message that is answered now, or was the last.
    pub(super) of: u64,
    /// `None` while a message is answered.
    pub(super) at_rest: Option<Rest>,
    /// Among those of its address.
    _place: Place,
}

/// A session between two messages.
pub(super) struct Rest {
    session: Session,
    records: u64,
    since: Instant,
}

impl Sync {
    pub(super) fn new(sub: String, of: u64, place: Place) -> Sync {
        Sync {
            sub,
            of,
            at_rest: None,
            _place: place,
        }
    }

    pub(super) fn is_forgotten(&self) -> bool {
        let rest = self.at_rest.as_ref();
        rest.is_some_and(|rest| rest.since.elapsed() > IDLE)
    }
}

/// A message of a session on its way.
pub(super) enum Message {
    Open {
        seat: Seat,
        filter: Box<Filter>,
        text: Vec<u8>,
    },
    Next {
        rest: Rest,
        text: Vec<u8>,
    },
}

/// The session after its answer, and the answer.
pub(super) struct Answered {
    pub(super) rest: Rest,
    pub(super) text: Vec<u8>,
    pub(super) open: Option<Open>,
}

/// The refusal of a session; `cap`: the most records of one, where a smaller set would pass.
pub(super) struct Ended {
    pub(super) why: Reason,
    pub(super) cap: Option<usize>,
}

impl From<Reason> for Ended {
    fn from(why: Reason) -> Ended {
        Ended { why, cap: None }
    }
}

impl From<Refused> for Ended {
    fn from(refused: Refused) -> Ended {
        let cap = match refused {
            Refused::Records { cap, .. } => Some(cap),
            _ => None,
        };
        Ended {
            why: Reason::new(&refused.to_string()),
            cap,
        }
    }
}

impl From<NegError> for Ended {
    fn from(_: NegError) -> Ended {
        Reason::new("invalid: the message is not of the negentropy protocol, version 1").into()
    }
}

/// Answers `message`. The records of a new session are read inside the budget of a request. Each message goes over all
/// of them, so they count as rows of the quota: a short message that comes again and again is not free.
pub(super) async fn answer(message: Message, reader: &Reader) -> Result<Answered, Ended> {
    let (records, work): (u64, Box<dyn FnOnce() -> Worked + Send>) = match message {
        Message::Open {
            mut seat,
            filter,
            text,
        } => {
            let ids = records(&filter, reader, &mut seat).await?;
            let n = u64::try_from(ids.len()).unwrap_or(u64::MAX);
            let work = move || {
                let mut session = seat.open(ids)?;
                Ok((session.message(&text)?, session))
            };
            (n, Box::new(work))
        }
        Message::Next { rest, text } => {
            let mut session = rest.session;
            let work = move || Ok((session.message(&text)?, session));
            (rest.records, Box::new(work))
        }
    };
    let (worked, open) = reader.work(records, work).await.map_err(|e| reason(&e))?;
    let (text, session) = worked?;
    Ok(Answered {
        rest: Rest {
            session,
            records,
            since: Instant::now(),
        },
        text,
        open,
    })
}

type Worked = Result<(Vec<u8>, Session), Ended>;

/// The records of `filter`, as many as `seat` has room for, or the refusal: with their number when they are more than a
/// session takes. The room is taken when the read has its slot: a session that waits for one holds nothing.
async fn records(
    filter: &Filter,
    reader: &Reader,
    seat: &mut Seat,
) -> Result<Vec<(u64, bigbrotr_core::EventId)>, Ended> {
    reader.admit(std::iter::once(filter)).await?;
    let _floor_set = reader.floor_set_of(std::slice::from_ref(filter)).await?;
    let cap = reader.app.relay().limits.sessions.of_one();
    let mut room = 0;
    let read = reader.ask(async |core, budget| {
        room = seat.room();
        core.served_ids(filter, &reader.party, room, budget).await
    });
    let (ids, open) = read.await.map_err(|e| reason(&e))?;
    if ids.len() <= room {
        return Ok(ids);
    }
    drop((ids, open));
    if room < cap {
        return Err(Refused::Memory { room }.into());
    }
    let count = reader.ask(async |core, budget| {
        match core.served_count(filter, &reader.party, budget).await {
            Err(ReadError::QueryTooBroad { .. }) => Ok(None),
            count => count.map(|n| Some(n.count)),
        }
    });
    let (count, _) = count.await.map_err(|e| reason(&e))?;
    Err(match count {
        Some(count) => Refused::Records {
            count: usize::try_from(count).unwrap_or(usize::MAX),
            cap,
        }
        .into(),
        // too many to count inside the budget
        None => Ended {
            why: Reason::new(&format!(
                "blocked: more than {cap} records, limit {cap}; narrow the filter"
            )),
            cap: Some(cap),
        },
    })
}
