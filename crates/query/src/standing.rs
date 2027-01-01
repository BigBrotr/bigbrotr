//! What some pubkeys say of themselves now: the newest event of a kind that a newer one replaces.

use std::collections::HashMap;

use bigbrotr_core::PubKey;
use bigbrotr_core::doc::declared;
use bigbrotr_pages::things::Names;
use bigbrotr_store::versions::can_be_newest;

use crate::ReadError;
use crate::reader::Reader;
use crate::stored::{Stored, among};

const PROFILE: u16 = 0;

impl Reader<'_> {
    /// The newest event of `kind`, a replaceable one, of each of `keys` that has one.
    pub(crate) async fn standing(
        self,
        kind: u16,
        keys: &[PubKey],
    ) -> Result<HashMap<PubKey, Stored>, ReadError> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let of = keys.iter().map(|key| {
            let key = hex::encode(key.0);
            format!("(unhex('{}'), unhex('{key}'))", &key[..8])
        });
        // of two of one second the one with the lower id stands (NIP-01); of one event its last row
        let sql = format!(
            "SELECT id, pubkey, created_at, kind, tags, if(level = 'full', content, NULL) AS content, \
                    if(level = 'meta', '', lower(hex(sig))) AS sig, insert_day FROM (\
               SELECT id, pubkey, created_at, kind, tags, content, sig, level, insert_day FROM bigbrotr.events \
               WHERE kind = {kind} AND (pk4, pubkey) IN ({}) ORDER BY ver DESC LIMIT 1 BY pubkey, created_at, id) \
             WHERE {} ORDER BY created_at DESC, id LIMIT 1 BY pubkey",
            among(of),
            can_be_newest("created_at", "insert_day")
        );
        let rows: Vec<Stored> = self.rows("newest events of pubkeys", &sql).await?;
        Ok(rows
            .into_iter()
            .map(|event| (event.pubkey, event))
            .collect())
    }

    /// The names that `keys` give themselves, by their hex.
    pub(crate) async fn names(self, keys: &[PubKey]) -> Result<Names, ReadError> {
        let profiles = self.standing(PROFILE, keys).await?;
        let name = |(key, profile): (PubKey, Stored)| {
            Some((hex::encode(key.0), declared(&profile.content?, "name")?))
        };
        Ok(profiles.into_iter().filter_map(name).collect())
    }
}
