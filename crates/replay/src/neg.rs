//! NIP-77 serving: one negentropy reconciliation per `NEG-OPEN`, by the `negentropy` crate, for set
//! reconciliation only (docs/spec/code.md#replay). The messages around it are `wire`'s.

use bigbrotr_core::{Event, EventId};
use negentropy::{Id, Negentropy, NegentropyStorageVector};

use crate::Nip77;
use crate::wire::Filter;

/// The relay side of one open reconciliation.
pub(crate) struct Session(Negentropy<'static, NegentropyStorageVector>);

impl Session {
    /// The set of the relay is its stored events that match the filter; `limit` does not cut it. Above `max_sync`
    /// events the answer is the strfry refusal. An event at `created_at` 2^64 - 1 is left out: negentropy reads
    /// that time as the open upper bound, so it cannot be a member (docs/spec/collect.md#req-walk, rule 10).
    pub(crate) fn open(stored: &[Event], filter: &Filter, limits: Nip77) -> Result<Self, String> {
        let members = || {
            stored
                .iter()
                .filter(|e| e.created_at != u64::MAX && filter.matches(e))
        };
        if members().count() > limits.max_sync {
            return Err("blocked: too many query results".to_owned());
        }
        let mut set = NegentropyStorageVector::with_capacity(members().count());
        for e in members() {
            set.insert(e.created_at, Id::from_byte_array(e.id.0))
                .map_err(failed)?;
        }
        set.seal().map_err(failed)?;
        Negentropy::owned(set, limits.frame_max)
            .map(Self)
            .map_err(failed)
    }

    /// The answer to one client message, and the ids it announces: those in its `IdList` ranges.
    pub(crate) fn answer(&mut self, query: &[u8]) -> Result<(Vec<u8>, Vec<EventId>), String> {
        let out = self.0.reconcile(query).map_err(failed)?;
        let ids = announced(&out);
        Ok((out, ids))
    }
}

fn failed(e: negentropy::Error) -> String {
    format!("error: negentropy: {e}")
}

/// The ids of the `IdList` ranges of a negentropy v1 message: the version byte, then ranges of an upper bound
/// (timestamp varint, prefix length varint, prefix bytes), a mode varint (0 skip, 1 fingerprint of 16 bytes, 2 id
/// list: a count varint and 32 bytes per id). The message is the crate's own output; a cut one ends the list at the
/// last whole id.
fn announced(msg: &[u8]) -> Vec<EventId> {
    let mut ids = Vec::new();
    let mut rest = msg.get(1..).unwrap_or_default();
    while !rest.is_empty() && range(&mut rest, &mut ids).is_some() {}
    ids
}

/// Reads one range and adds the ids of an `IdList` to `ids`.
fn range(rest: &mut &[u8], ids: &mut Vec<EventId>) -> Option<()> {
    varint(rest)?;
    let prefix = usize::try_from(varint(rest)?).ok()?;
    take(rest, prefix)?;
    match varint(rest)? {
        0 => {}
        1 => {
            take(rest, 16)?;
        }
        2 => {
            for _ in 0..varint(rest)? {
                ids.push(EventId(take(rest, 32)?.try_into().ok()?));
            }
        }
        _ => return None,
    }
    Some(())
}

/// Base 128, most significant group first, the high bit set on every byte but the last.
fn varint(rest: &mut &[u8]) -> Option<u64> {
    let mut n = 0u64;
    loop {
        let (&b, tail) = rest.split_first()?;
        *rest = tail;
        n = n.checked_shl(7)? | u64::from(b & 0x7f);
        if b & 0x80 == 0 {
            return Some(n);
        }
    }
}

fn take<'a>(rest: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = rest.split_at_checked(n)?;
    *rest = tail;
    Some(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Property: `announced` reads the ids of every `IdList` range of a message and none of a fingerprint range.
    /// Source of truth: the negentropy crate as the client, whose `need` list on an empty local set is every id
    /// the relay put in an `IdList`; and a message written here by hand in the layout of the protocol.
    #[test]
    fn announced_reads_id_lists() {
        let mut relay = NegentropyStorageVector::new();
        let mut ids = Vec::new();
        for i in 0..100u8 {
            let id = [i; 32];
            relay.insert(u64::from(i), Id::from_byte_array(id)).unwrap();
            ids.push(EventId(id));
        }
        relay.seal().unwrap();
        let mut empty = NegentropyStorageVector::new();
        empty.seal().unwrap();
        let mut client = Negentropy::owned(empty, 0).unwrap();
        let mut server = Negentropy::owned(relay, 0).unwrap();
        let out = server.reconcile(&client.initiate().unwrap()).unwrap();
        let (mut have, mut need) = (Vec::new(), Vec::new());
        client
            .reconcile_with_ids(&out, &mut have, &mut need)
            .unwrap();
        // The crate gives need in no order.
        let mut need: Vec<EventId> = need.iter().map(|id| EventId(id.to_bytes())).collect();
        need.sort_unstable();
        assert_eq!(announced(&out), need);
        assert_eq!(need, ids);

        // version, a fingerprint range (bound: time 5, no prefix; mode 1; 16 bytes), an id list of one id with a
        // two-byte count varint of 1 written long (0x80 0x01), then a skip range.
        let mut msg = vec![0x61, 5, 0, 1];
        msg.extend([0xaa; 16]);
        msg.extend([0, 1, 0x07, 2, 0x80, 0x01]);
        msg.extend([0x42; 32]);
        msg.extend([0, 0, 0]);
        assert_eq!(announced(&msg), [EventId([0x42; 32])]);
        // A cut id list ends the list at the last whole id.
        assert!(announced(&msg[..msg.len() - 20]).is_empty());
    }
}
