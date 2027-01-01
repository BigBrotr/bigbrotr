//! The registry writes of one relay URL (docs/spec/census.md#registry-writes): the entry of a URL and the user
//! transitions of `relay add`, `relay block` and `relay unblock`. Each writer of a URL takes its URL lock first and
//! reads its rows only then, so one URL has one row, in `relay` or `candidate`, in each order of its writers. A user
//! transition writes PostgreSQL only, through `Coordination`: `crates/bigbrotr` needs no engine client for it
//! (docs/spec/code.md#dependency-rules, rule 7), and the census copies its log row to ClickHouse
//! (`CensusLock::copy_missing`).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::RelayState;
use bigbrotr_core::relay_state::UNBLOCKED;
use bigbrotr_core::url::RelayUrl;
use tokio_postgres::{Client, GenericClient};

use crate::alias::{Decision, METHOD};
use crate::chain::Clock;
use crate::coordination::Coordination;
use crate::pg::rows::candidate::{self, Attempt, Candidate, Status};
use crate::pg::rows::registry::{self as rows, Discovery};
use crate::pg::rows::relay_state;
use crate::pg::{Again, relay_key};
use crate::{Error, pg_error};

/// The next attempt of a URL that `relay add` queues is this far after its time: the CLI makes the first attempt at
/// once, so the census never tries the URL during it, and tries it after a CLI that stopped.
pub const ADD_HOLD: Duration = Duration::from_secs(600);

/// The result of one validation attempt of a candidate, as the census or the CLI decided it
/// (docs/spec/census.md#validation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Validation {
    /// Steps 1 to 3 passed and no alias test applies: the candidate enters the registry. With one it enters by its
    /// decision (`CensusLock::tested`).
    Passed,
    /// The attempt failed: its columns, the status `expired` after the last one. Its `attempts` is the count that its
    /// maker read plus one, and the write holds only while the row has that count: another attempt that counted
    /// meanwhile overlapped this one and was its step of the ladder, so this one writes nothing.
    Failed(Attempt),
    /// A refused answer, no attempt: the next one comes at this time.
    Refused(SystemTime),
}

/// What `relay add` found for its URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Added {
    /// A new candidate, source `operator`.
    New,
    /// A candidate with the status `was` before; it is `waiting` now. `attempts` is its count of failures, read under
    /// the URL lock: the failure of the first attempt counts on it (`Validation::Failed`).
    Candidate { was: Status, attempts: i16 },
    /// A relay of the registry: nothing is written.
    Known { relay: RelayId, state: RelayState },
}

/// What `relay block` found for its URL; a relay that was `blocked` already gets no write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Blocked {
    pub relay: RelayId,
    pub was: Was,
}

/// The row of a URL before `relay block`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Was {
    Relay(RelayState),
    /// A candidate, `waiting` or `expired`: the `blocked` relay took its place and its discovery columns.
    Candidate,
    /// No row: a `blocked` relay, source `operator`, so discovery skips the URL.
    Unknown,
}

/// What `relay unblock` found for its URL; only a `blocked` relay is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unblocked {
    /// It has the same id and this state now, `active` or `dormant`, and is due at once.
    Back(RelayId, RelayState),
    NotBlocked {
        relay: RelayId,
        state: RelayState,
    },
    /// No relay has the URL.
    NoRelay,
}

impl Coordination {
    /// `relay add` (docs/spec/census.md#validation): a relay of the URL is `Known` with its id and state, and nothing
    /// is written; a candidate is `waiting` again; else a new candidate, source `operator`. A written candidate has
    /// its next attempt `ADD_HOLD` after the time. One transaction: the URL lock, the row lock, then its time from
    /// `clock`. A transaction whose answer was lost is not sent again: its error is the answer (`pg::Again::Unless`).
    pub async fn relay_add(&self, url: &RelayUrl, clock: &dyn Clock) -> Result<Added, Error> {
        self.run(Again::Unless, |mut c| async move {
            let added = add(&mut c, url, clock).await;
            (c, added)
        })
        .await
    }

    /// The result of the first attempt of `relay add`, written as `CensusLock::validated` writes it, with its time
    /// from `clock` after the locks. Returns whether it wrote: not when the URL has no `waiting` candidate, nor for a
    /// failure whose count moved since `relay_add` read it (a census attempt counted meanwhile).
    pub async fn relay_added(
        &self,
        url: &RelayUrl,
        clock: &dyn Clock,
        result: &Validation,
    ) -> Result<bool, Error> {
        self.run(Again::Unless, |mut c| async move {
            let written = async {
                let tx = c.transaction().await.map_err(pg_error(ADDED))?;
                let written = validated(&tx, url, result, || time(clock)).await?;
                tx.commit().await.map_err(pg_error(ADDED))?;
                Ok(written)
            }
            .await;
            (c, written)
        })
        .await
    }

    /// `relay block` (docs/spec/census.md#life-cycle): a relay in another state becomes `blocked` with health
    /// `unknown`; a candidate gives way to a `blocked` relay with its discovery columns; an unknown URL gets its host
    /// when new and a `blocked` relay, source `operator`. Each change writes a `relay-block` log row. One transaction:
    /// the URL lock, the row lock, then its time from `clock`, so a judgement of the census that waits on the row
    /// finds it `blocked`, and a block that waits on a judgement logs the judged state.
    pub async fn relay_block(&self, url: &RelayUrl, clock: &dyn Clock) -> Result<Blocked, Error> {
        self.run(Again::Unless, |mut c| async move {
            let blocked = block(&mut c, url, clock).await;
            (c, blocked)
        })
        .await
    }

    /// `relay unblock` (docs/spec/census.md#life-cycle): a `blocked` relay that was `active` before is `active` again,
    /// any other one is `dormant` with `recheck_at` at its time, with the same id and a `relay-unblock` log row; a relay
    /// in another state is not written. One transaction, as `relay_block`.
    pub async fn relay_unblock(
        &self,
        url: &RelayUrl,
        clock: &dyn Clock,
    ) -> Result<Unblocked, Error> {
        self.run(Again::Unless, |mut c| async move {
            let unblocked = unblock(&mut c, url, clock).await;
            (c, unblocked)
        })
        .await
    }
}

const ADDED: &str = "write the attempt of relay add";

/// The time of `clock` now.
pub(crate) fn time(clock: &dyn Clock) -> SystemTime {
    let ms = clock.now_ms();
    let span = Duration::from_millis(ms.unsigned_abs());
    if ms >= 0 {
        UNIX_EPOCH + span
    } else {
        UNIX_EPOCH - span
    }
}

/// The id of a registry row as a relay id: identity ids start at 1.
pub(crate) fn relay_id(id: i32) -> RelayId {
    RelayId(u32::try_from(id).unwrap_or(0))
}

async fn add(c: &mut Client, url: &RelayUrl, clock: &dyn Clock) -> Result<Added, Error> {
    let at = "relay add";
    let tx = c.transaction().await.map_err(pg_error(at))?;
    rows::lock(&tx, url).await?;
    let added = match rows::relay_for_update(&tx, url).await? {
        Some(l) => Added::Known {
            relay: relay_id(l.id),
            state: l.state,
        },
        None => match rows::candidate_for_update(&tx, url).await? {
            Some((was, attempts)) => {
                rows::requeue(&tx, url, time(clock) + ADD_HOLD).await?;
                Added::Candidate { was, attempts }
            }
            None => {
                let now = time(clock);
                let new = Candidate {
                    url: url.clone(),
                    discovered_at: now,
                    discovered_source: "operator".to_owned(),
                    discovered_from: None,
                    last_mentioned_at: now,
                    attempts: 0,
                    next_attempt_at: Some(now + ADD_HOLD),
                    last_reason: None,
                    status: Status::Waiting,
                };
                candidate::upsert(&tx, &new).await?;
                Added::New
            }
        },
    };
    tx.commit().await.map_err(pg_error(at))?;
    Ok(added)
}

async fn block(c: &mut Client, url: &RelayUrl, clock: &dyn Clock) -> Result<Blocked, Error> {
    let at = "relay block";
    let tx = c.transaction().await.map_err(pg_error(at))?;
    rows::lock(&tx, url).await?;
    let blocked = match rows::relay_for_update(&tx, url).await? {
        Some(l) => block_row(&tx, l, clock).await?,
        None => {
            let taken = rows::take_candidate(&tx, url).await?;
            let now = time(clock);
            let was = match taken {
                Some(_) => Was::Candidate,
                None => Was::Unknown,
            };
            let discovery = taken.unwrap_or_else(|| operator(now));
            match enter(&tx, url, RelayState::Excluded, now, &discovery).await? {
                Some(id) => {
                    relay_state::log(
                        &tx,
                        id,
                        now,
                        None,
                        RelayState::Excluded,
                        None,
                        "relay-block",
                    )
                    .await?;
                    Blocked {
                        relay: relay_id(id),
                        was,
                    }
                }
                // A writer without the URL lock (a restore) committed a row of the URL meanwhile: block that row.
                None => match rows::relay_for_update(&tx, url).await? {
                    Some(l) => block_row(&tx, l, clock).await?,
                    None => return Err(Error::NoRelay { relay: 0 }),
                },
            }
        }
    };
    tx.commit().await.map_err(pg_error(at))?;
    Ok(blocked)
}

/// Blocks the locked relay row `l` with a `relay-block` log row; a row that is `blocked` already gets no write.
async fn block_row(
    c: &impl GenericClient,
    l: rows::Locked,
    clock: &dyn Clock,
) -> Result<Blocked, Error> {
    if l.state != RelayState::Excluded {
        let now = relay_state::after_newest(c, l.id, time(clock)).await?;
        rows::set_state(c, l.id, RelayState::Excluded, now, None).await?;
        relay_state::log(
            c,
            l.id,
            now,
            Some(l.state),
            RelayState::Excluded,
            None,
            "relay-block",
        )
        .await?;
    }
    Ok(Blocked {
        relay: relay_id(l.id),
        was: Was::Relay(l.state),
    })
}

async fn unblock(c: &mut Client, url: &RelayUrl, clock: &dyn Clock) -> Result<Unblocked, Error> {
    let at = "relay unblock";
    let tx = c.transaction().await.map_err(pg_error(at))?;
    rows::lock(&tx, url).await?;
    let unblocked = match rows::relay_for_update(&tx, url).await? {
        Some(l) if l.state == RelayState::Excluded => {
            let now = relay_state::after_newest(&tx, l.id, time(clock)).await?;
            let state = match relay_state::was_active(&tx, l.id).await? {
                true => RelayState::Active,
                false => RelayState::Dormant,
            };
            let recheck_at = (state == RelayState::Dormant).then_some(now);
            rows::set_state(&tx, l.id, state, now, recheck_at).await?;
            let blocked = Some(RelayState::Excluded);
            relay_state::log(&tx, l.id, now, blocked, state, None, UNBLOCKED).await?;
            Unblocked::Back(relay_id(l.id), state)
        }
        Some(l) => Unblocked::NotBlocked {
            relay: relay_id(l.id),
            state: l.state,
        },
        None => Unblocked::NoRelay,
    };
    tx.commit().await.map_err(pg_error(at))?;
    Ok(unblocked)
}

/// The discovery columns of a URL that the user names and that no source found before.
fn operator(at: SystemTime) -> Discovery {
    Discovery {
        at,
        source: "operator".to_owned(),
        from: None,
        last_mentioned_at: None,
    }
}

/// The `relay` row of `url` in `state` since `at`, on its host (inserted when new), with the discovery columns `d`, and
/// its id. The caller holds the URL lock and found no relay of the URL; `None` when a writer without that lock (a
/// restore) committed a row of the URL meanwhile, which stays as it is.
async fn enter(
    c: &impl GenericClient,
    url: &RelayUrl,
    state: RelayState,
    at: SystemTime,
    d: &Discovery,
) -> Result<Option<i32>, Error> {
    let host = rows::host(c, url).await?;
    rows::insert_relay(c, url, host, state, at, d).await
}

/// Writes the result `v` of a validation attempt of `url` in the transaction `c`: the URL lock, the candidate row
/// lock, then the time `at()`. Only a `waiting` candidate is written: `Failed` writes its attempt when the row still has
/// the count it was made from, `Refused` moves its next attempt, `Passed` removes it and enters the relay (`active`,
/// health `unknown`, its discovery columns) with a `validated` log row. A candidate of a URL that is a relay already
/// (two rows that an older binary left) goes, and the relay stays as it is. Returns whether it wrote.
pub(crate) async fn validated(
    c: &impl GenericClient,
    url: &RelayUrl,
    v: &Validation,
    at: impl FnOnce() -> SystemTime,
) -> Result<bool, Error> {
    rows::lock(c, url).await?;
    let Some((Status::Waiting, count)) = rows::candidate_for_update(c, url).await? else {
        return Ok(false);
    };
    let now = at();
    match v {
        // Saturating, as the ladder counts: a row at the top of the range still takes its next attempt.
        Validation::Failed(attempt) if attempt.attempts != count.saturating_add(1) => Ok(false),
        Validation::Failed(attempt) => {
            if attempt.status == Status::Expired {
                let reason = attempt.last_reason.as_deref().unwrap_or_default();
                candidate::count_expired(c, url.network(), reason, now).await?;
            }
            candidate::attempt(c, url, attempt).await
        }
        Validation::Refused(until) => rows::refused(c, url, *until).await,
        Validation::Passed => {
            entered(c, url, now, None).await?;
            Ok(true)
        }
    }
}

/// Enters the candidate `url`, locked in the transaction `c`, at `now`: its row goes, and the relay comes with its
/// discovery columns and one log row, `active` with the reason `validated`, or an `alias` with `alias-test` when the
/// alias test of `decision` says so; `decision` also gives the alias columns. A URL that is a relay already (two rows
/// that an older binary left) stays that relay.
pub(crate) async fn entered(
    c: &impl GenericClient,
    url: &RelayUrl,
    now: SystemTime,
    decision: Option<&Decision>,
) -> Result<(), Error> {
    let taken = rows::take_candidate(c, url).await?;
    if rows::relay_of(c, url).await?.is_some() {
        return Ok(());
    }
    let discovery = taken.unwrap_or_else(|| operator(now));
    let alias_of = match decision.and_then(|d| d.alias_of) {
        Some(target) => Some(relay_key(target)?),
        None => None,
    };
    let (state, reason) = match alias_of {
        Some(_) => (RelayState::Alias, "alias-test"),
        None => (RelayState::Active, "validated"),
    };
    let Some(id) = enter(c, url, state, now, &discovery).await? else {
        return Ok(());
    };
    if let Some(d) = decision {
        c.execute(
            "UPDATE relay_url SET alias_of = $2, alias_method = $3, alias_at = $4, recheck_at = $5 WHERE id = $1",
            &[&id, &alias_of, &METHOD, &now, &d.recheck_at],
        )
        .await
        .map_err(pg_error("write the alias decision of a new relay"))?;
    }
    relay_state::log(c, id, now, None, state, alias_of, reason).await
}

/// The id and host of the relay of `url` in the transaction `c`, entered when new (`Store::relay_host`): the URL lock,
/// then the relay; with none, the host when new and an `active` relay at `at`, with the discovery columns of a
/// candidate of the URL, `waiting` or `expired`, which goes, else of `source` at `at`. A relay entered so is a URL of
/// a `[collect] relays` list, the user's permission: its log row has the round 0 reason `listed`
/// (docs/spec/data.md#relays, docs/spec/census.md#scope).
pub(crate) async fn relay_of_url(
    c: &impl GenericClient,
    url: &RelayUrl,
    source: &str,
    at: SystemTime,
) -> Result<(i32, Option<i32>), Error> {
    rows::lock(c, url).await?;
    if let Some(known) = rows::relay_of(c, url).await? {
        return Ok(known);
    }
    let discovery = rows::take_candidate(c, url)
        .await?
        .unwrap_or_else(|| Discovery {
            at,
            source: source.to_owned(),
            from: None,
            last_mentioned_at: None,
        });
    let host = rows::host(c, url).await?;
    match rows::insert_relay(c, url, host, RelayState::Active, at, &discovery).await? {
        Some(id) => {
            relay_state::log(c, id, at, None, RelayState::Active, None, "listed").await?;
            Ok((id, Some(host)))
        }
        // A writer without the URL lock (a restore) committed a row of the URL meanwhile: its id and host.
        None => rows::relay_of(c, url)
            .await?
            .ok_or(Error::NoRelay { relay: 0 }),
    }
}
