//! The names that the holders of keys give themselves in their profiles (docs/spec/api.md#declared-name), for the keys of a
//! list in one look.

use std::collections::HashMap;

use bigbrotr_core::doc::{MissingWord, declared};
use bigbrotr_core::{Kind, Level};
use bigbrotr_store::lookup::LookupError;
use clickhouse::Row;
use serde::Deserialize;

use crate::Query;
use crate::doors::Rest;
use crate::walk::TERMS;

const PROFILE: u16 = 0;

#[derive(Debug, Row, Deserialize)]
struct Said {
    pubkey: [u8; 32],
    content: String,
    /// It is stored without its content, and not because its author asked to delete it.
    is_bare: bool,
}

/// The profiles that one part of a read finds together: more of them read the granules between their keys too.
const TOGETHER: usize = 100;

/// The declared names of some keys.
#[derive(Debug, Default)]
pub(crate) struct Names {
    /// `None`: the profile of the key is stored without its content.
    of: HashMap<[u8; 32], Option<String>>,
    /// Why a key that is not in `of` can have a name.
    word: Option<MissingWord>,
}

impl Names {
    pub(crate) fn of(&self, key: &[u8; 32]) -> Option<String> {
        self.of.get(key).cloned().flatten()
    }

    /// The word of `missing` for `field`, the names of `keys`: only where one of them can have a name that is not here.
    pub(crate) fn missing<'k>(
        &self,
        field: &str,
        mut keys: impl Iterator<Item = &'k [u8; 32]>,
    ) -> Option<(String, MissingWord)> {
        let word = keys.find_map(|key| match self.of.get(key) {
            Some(Some(_)) => None,
            Some(None) => self.word.or(Some(MissingWord::NotMeasured)),
            None => self.word,
        });
        word.map(|word| (field.to_owned(), word))
    }
}

impl Query {
    /// The names of `keys` by their current profiles, in the first half of the time that is left: an answer stands without
    /// them, and then says why.
    pub(crate) async fn names(
        &self,
        keys: impl Iterator<Item = [u8; 32]>,
        rest: Rest,
    ) -> Result<Names, LookupError> {
        let mut keys: Vec<[u8; 32]> = keys.collect();
        keys.sort_unstable();
        keys.dedup();
        let rest = rest.half();
        let read = async {
            let mut of = HashMap::new();
            for keys in keys.chunks(TERMS.into()) {
                of.extend(self.names_of(keys, rest).await?);
            }
            let word = if of.len() == keys.len() {
                None
            } else {
                self.nameless(rest).await?
            };
            Ok(Names { of, word })
        };
        match rest.within(read).await {
            Err(e) if e.limit().is_some() => Ok(Names {
                of: HashMap::new(),
                word: Some(MissingWord::OverBudget),
            }),
            read => read,
        }
    }

    /// Why nobody can say that a key without a name declares none.
    async fn nameless(&self, rest: Rest) -> Result<Option<MissingWord>, LookupError> {
        Ok(match self.kinds.level(Kind(PROFILE)) {
            Level::Skip => Some(MissingWord::NotCollected),
            Level::Full => {
                let day = self.last_day(&["current"], rest).await?;
                day.err().map(|_| MissingWord::NotYet)
            }
            _ => Some(MissingWord::NotMeasured),
        })
    }

    /// The names of `keys`, `TERMS` of them at most. An author whom a person removes by name has none from the start of the
    /// removal on, unless a later profile gives one (docs/spec/data.md#stays-removed).
    async fn names_of(
        &self,
        keys: &[[u8; 32]],
        rest: Rest,
    ) -> Result<Vec<([u8; 32], Option<String>)>, LookupError> {
        let list: Vec<String> = keys
            .iter()
            .map(|key| format!("unhex('{}')", hex::encode(key)))
            .collect();
        let current = format!(
            "WITH (SELECT groupArray((arg, toUInt64(toUnixTimestamp(at)))) FROM bigbrotr.prune_log \
                   WHERE what = 'author') AS removed \
             SELECT lower(hex(pubkey)), max(w).1 AS created_at, lower(hex(bitNot(max(w).2))) FROM bigbrotr.current \
             WHERE kind = {PROFILE} AND pubkey IN ({}) GROUP BY pubkey \
             HAVING NOT arrayExists(r -> r.1 = concat('\"', lower(hex(pubkey)), '\"') AND created_at <= r.2, removed) \
             ORDER BY pubkey",
            list.join(", ")
        );
        let current: Vec<(String, u64, String)> =
            self.read(&current, "profiles of the keys", rest).await?;
        if current.is_empty() {
            return Ok(Vec::new());
        }
        // `FINAL` gives the same rows, in ten times the time.
        let parts = current.chunks(TOGETHER).map(|part| {
            let ids = part
                .iter()
                .map(|(_, at, id)| format!("({at}, substring(unhex('{id}'), 1, 8))"));
            let keys = part.iter().map(|(key, at, id)| {
                format!("({PROFILE}, unhex('{key}'), {at}, unhex('{id}'))")
            });
            format!(
                "SELECT pubkey, content, toBool(level != 'full' AND lowered = 0) AS is_bare, ver FROM bigbrotr.events \
                 PREWHERE (created_at, substring(id, 1, 8)) IN ({}) WHERE (kind, pubkey, created_at, id) IN ({})",
                Vec::from_iter(ids).join(", "),
                Vec::from_iter(keys).join(", ")
            )
        });
        let sql = format!(
            "SELECT pubkey, content, is_bare FROM ({}) ORDER BY pubkey, ver DESC LIMIT 1 BY pubkey",
            Vec::from_iter(parts).join(" UNION ALL ")
        );
        let profiles: Vec<Said> = self.read(&sql, "names in the profiles", rest).await?;
        let names = profiles.into_iter().filter_map(|said| {
            let name = declared(&said.content, "name");
            (name.is_some() || said.is_bare).then_some((said.pubkey, name))
        });
        Ok(names.collect())
    }
}
