//! NIP-42 on the live socket (docs/spec/collect.md#auth): the one `AUTH` of the socket after the relay refused the
//! live `REQ` or the recovery with `auth-required:` or `restricted:`, and what its `OK` decides. A challenge alone sends
//! nothing. While the `AUTH` waits, the refused requests wait with it; after `OK true` each goes out once more, as a
//! new session with `access = auth`. A refused live `REQ` whose `AUTH` the relay did not accept ends the socket as
//! one refused with no AUTH.

use std::time::Duration;

use bigbrotr_core::Access;
use bigbrotr_core::refusal::Closed;
use tokio_tungstenite::tungstenite::Message;

use super::{Actor, After, AuthWait, Cause, Conn, send};
use crate::auth;
use crate::dial::Resolve;

impl<R: Resolve + Send + Sync + 'static> Actor<R> {
    /// The relay refused the live `REQ` with `refused`, which asks for a login: the one `AUTH` of the socket goes out now.
    /// Whether the `REQ` goes out once more after `OK true`; no key, a clock that stops it (`Conn::unsigned`), no challenge
    /// or an `AUTH` that has its answer already: no.
    pub(super) async fn answer_auth(&mut self, c: &mut Conn, refused: Closed) -> bool {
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
        c.auth_wait.get_or_insert(AuthWait {
            at: self.ctx.shared.clock.now(),
            unread: Duration::ZERO,
            refused,
        });
        true
    }

    /// `OK true`: from here on the relay can send what it keeps for a login, which never mixes with what anyone may read. A
    /// reading that runs goes on as another one at the same instant.
    pub(super) async fn auth_ok(&mut self, c: &mut Conn, at: i64) {
        c.access = Access::Auth;
        let was_heard = c.live.is_heard;
        self.ends(c, at, Cause::Login).await;
        c.s.access = Access::Auth;
        if was_heard {
            self.starts(c, at).await;
        }
        c.want_live |= c.auth_wait.take().is_some();
    }

    /// The relay did not accept the login, so the live `REQ` stays refused: one that lists kinds gets the next filter, any
    /// other ends the socket (`closed_socket`).
    pub(super) async fn auth_failed(&mut self, c: &mut Conn) -> Option<After> {
        let closed = c.auth_wait.take()?.refused;
        if self.list_refused(c) {
            return None;
        }
        self.settle(c);
        Some(self.closed_socket(c, closed).await)
    }

    /// The `OK` of the `AUTH` did not come in time (`auth_due`): the refused requests wait no longer, as at `OK false`.
    /// On a socket that reads on, a later `OK true` still authenticates it (`auth_ok`).
    pub(super) async fn auth_late(&mut self, c: &mut Conn) -> Option<After> {
        let now = self.ctx.shared.clock.now();
        if auth_due(c).is_none_or(|due| now < due) {
            return None;
        }
        self.auth_failed(c).await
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
