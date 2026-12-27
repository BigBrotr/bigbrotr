//! NIP-42 on the live socket (docs/spec/collect.md#auth): the one `AUTH` of the socket after the relay refused the
//! live `REQ` or the recovery with `auth-required:` or `restricted:`, and what its `OK` decides. A challenge alone sends
//! nothing. While the `AUTH` waits, the refused requests wait with it; after `OK true` each goes out once more, as a
//! new session with `access = auth`. A refused live `REQ` whose `AUTH` the relay did not accept ends the socket as
//! one refused with no AUTH.

use std::time::Duration;

use bigbrotr_core::Access;
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::session::Status;
use tokio_tungstenite::tungstenite::Message;

use super::{Actor, After, AuthWait, Cause, Conn, req_close, send};
use crate::auth;
use crate::dial::Resolve;

impl<R: Resolve + Send + Sync + 'static> Actor<R> {
    /// After a refusal for AUTH, of the live `REQ` with its prefix `live`, or of the recovery (`None`): the one `AUTH`
    /// of the socket goes out now, with `Shared::auth` and a challenge of the relay on the socket, and its `OK` is
    /// waited for (`auth_due`); a refusal while it waits joins it. Whether the refused request goes out once more
    /// after `OK true`. No key, a clock that stops it (`Conn::unsigned`), no challenge, or the `AUTH` of the socket
    /// already got its answer: no. A send that fails marks the socket broken.
    pub(super) async fn answer_auth(&mut self, c: &mut Conn, live: Option<Closed>) -> bool {
        if c.auth_wait.is_none() {
            let Some(identity) = self.ctx.shared.auth.as_ref() else {
                return false;
            };
            let Some(signer) = identity.signer() else {
                c.unsigned = c.nip42.can_answer();
                self.unsigned |= c.unsigned;
                return false;
            };
            let now_ms = self.ctx.shared.clock.unix_ms();
            let Some(frame) = c.nip42.answer(signer, &self.ctx.url, now_ms) else {
                return false;
            };
            if send(c, Message::text(frame)).await.is_err() {
                return false;
            }
        }
        let wait = c.auth_wait.get_or_insert(AuthWait {
            at: self.ctx.shared.clock.now(),
            unread: Duration::ZERO,
            live: None,
        });
        wait.live = wait.live.or(live);
        true
    }

    /// `OK true` to the `AUTH` of the socket, at `at`, in time or after `auth_late`: from here on the relay can send
    /// what it sends to the key only, so every session that reads anonymously on the socket ends, and each that opens
    /// on it has `access = auth` (docs/spec/collect.md#auth: copies seen only behind AUTH never mix with anonymous
    /// ones). A live session goes on at the same instant under the next id, with no gap, and one that waits for its
    /// start (`Live::next`) ends, and another waits: the copies that came so far carry its id. The live `REQ` that the
    /// relay refused goes out once more when its slot comes (`asked`), and so does the recovery of the gap that is
    /// left, whether it was refused or ran anonymously. A wish of collect that came meanwhile (`Handle::live`) still
    /// holds them. `Some` when a send fails, which ends the socket.
    pub(super) async fn auth_ok(&mut self, c: &mut Conn, at: i64) -> Option<After> {
        c.access = Access::Auth;
        let live_refused = c.auth_wait.take().is_some_and(|w| w.live.is_some());
        if let Some(early) = c.live.early.take() {
            self.end(c, early, Status::Interrupted, at).await;
        }
        if let Some(live) = c.live.session.take() {
            self.end(c, live, Status::Ok, at).await;
            self.open_live(c, "resume", at).await;
        }
        if c.live.next.is_some() {
            self.end_waiting(c, Status::Ok, at, Cause::Stop).await;
            self.stage_next_live(c, at).await;
        }
        if let Some(gap) = c.gap.take() {
            self.end(c, gap, Status::Interrupted, at).await;
            let sub = c.gap_sub.clone();
            if req_close(c, &sub).await.is_err() {
                return Some(self.lost(c).await);
            }
        }
        if live_refused {
            c.want_live = true;
        }
        c.want_gap = self.gap_from_ms.is_some();
        None
    }

    /// The relay did not accept the `AUTH` of the socket, at `at`: the refused requests stay refused. A refused live
    /// `REQ` that lists kinds gets the next filter, any other ends the socket (`closed_socket`); a refused recovery
    /// alone leaves its gap for the next connection, and the socket reads on anonymously.
    pub(super) async fn auth_failed(&mut self, c: &mut Conn, at: i64) -> Option<After> {
        let closed = c.auth_wait.take()?.live?;
        if self.list_refused(c) {
            return None;
        }
        self.settle(c);
        Some(self.closed_socket(c, closed, at).await)
    }

    /// The `OK` of the `AUTH` did not come in time (`auth_due`): the refused requests wait no longer, as at `OK false`.
    /// On a socket that reads on, a later `OK true` still authenticates it (`auth_ok`).
    pub(super) async fn auth_late(&mut self, c: &mut Conn) -> Option<After> {
        let now = self.ctx.shared.clock.now();
        if auth_due(c).is_none_or(|due| now < due) {
            return None;
        }
        let at = self.ctx.shared.clock.unix_ms();
        self.auth_failed(c, at).await
    }
}

/// While the socket is read: the clock time at which the `AUTH` that waits has had `auth::OK_WAIT` of reading with no
/// `OK`. Reading that stopped is no silence of the relay, as in `silence_at`.
pub(super) fn auth_due(c: &Conn) -> Option<Duration> {
    let wait = c.auth_wait?;
    c.pauses
        .stopped_ms()
        .is_none()
        .then(|| wait.at + wait.unread + auth::OK_WAIT)
}
