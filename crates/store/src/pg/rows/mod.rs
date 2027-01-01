//! The coordination row functions of lane store-schema: one file per table, typed rows, and the only SQL that reads
//! or writes these tables (docs/spec/code.md#lanes, docs/spec/data.md#postgresql).
//!
//! Each function takes any `GenericClient`: a plain connection, or the transaction of the caller (the epoch
//! transaction writes the counts of `seen` with the batch row). A write that
//! changes more than one row is one statement, so it is whole or absent on a plain connection too. Times are
//! arguments, never the clock of the database, so a test injects them. No business rule lives here: the census decides
//! relay state, maintain decides compaction; a function writes what its caller decided.

pub mod alert_state;
pub mod alias_journal;
pub mod batch;
pub mod candidate;
pub mod collect_fence;
pub mod collect_start;
pub mod collect_stop;
pub mod derived;
pub mod endpoint;
pub mod epoch_journal;
pub mod governor;
pub mod health;
pub mod installation;
pub mod invariant_day;
pub mod job;
pub mod keep_rule;
pub mod live_journal;
pub mod migration_announce;
pub mod named_url;
pub mod open_epoch;
pub mod own_events;
pub mod path_pace;
pub mod rank_run;
pub mod registry;
pub mod relay_compared;
pub mod relay_fact;
pub mod relay_standing;
pub mod relay_state;
pub mod relay_status;
pub mod removal;
pub mod repeats;
pub mod role_status;
pub mod seen;
pub mod statement_wait;
pub mod status_hour;

use std::error::Error as StdError;

use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, Type};

use crate::{Error, pg_error};

type BoxError = Box<dyn StdError + Sync + Send>;

/// A closed set of words in a `text` column. `as_str` is the word that a statement binds; `FromSql` refuses a word
/// outside the set, so a row read back is always a value of the enum.
macro_rules! text_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $word:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name {
            $($(#[$vmeta])* $variant,)+
        }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $word,)+
                }
            }

            /// The value whose word is `word`.
            pub fn of_word(word: &str) -> Option<$name> {
                match word {
                    $($word => Some($name::$variant),)+
                    _ => None,
                }
            }
        }

        impl<'a> tokio_postgres::types::FromSql<'a> for $name {
            fn from_sql(
                ty: &tokio_postgres::types::Type,
                raw: &'a [u8],
            ) -> Result<Self, Box<dyn std::error::Error + Sync + std::marker::Send>> {
                let word = <&str as tokio_postgres::types::FromSql>::from_sql(ty, raw)?;
                $name::of_word(word)
                    .ok_or_else(|| format!("{} is no {}", word, stringify!($name)).into())
            }

            fn accepts(ty: &tokio_postgres::types::Type) -> bool {
                <&str as tokio_postgres::types::FromSql>::accepts(ty)
            }
        }
    };
}
pub(crate) use text_enum;

/// A `jsonb` value read back. The binary form is a version byte 1 and the JSON text. A statement binds JSON as
/// text with the cast `$n::text::jsonb`: the crate has no `ToSql` of `serde_json`.
pub(crate) struct Json(pub(crate) serde_json::Value);

impl<'a> FromSql<'a> for Json {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Json, BoxError> {
        let text = match (ty, raw.split_first()) {
            (&Type::JSONB, Some((1, rest))) => rest,
            (&Type::JSONB, _) => return Err("jsonb of an unknown version".into()),
            _ => raw,
        };
        Ok(Json(serde_json::from_slice(text)?))
    }

    fn accepts(ty: &Type) -> bool {
        matches!(*ty, Type::JSONB | Type::JSON)
    }
}

/// 32 bytes in a `bytea` column, an event id or a `doc_norm`: else the read fails.
struct Id([u8; 32]);

impl<'a> FromSql<'a> for Id {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Id, BoxError> {
        let bytes = <&[u8] as FromSql>::from_sql(ty, raw)?;
        Ok(Id(bytes.try_into().map_err(|_| {
            format!("an id of {} bytes, not 32", bytes.len())
        })?))
    }

    fn accepts(ty: &Type) -> bool {
        <&[u8] as FromSql>::accepts(ty)
    }
}

/// Column `i` of `row`, with the step in the error.
pub(crate) fn get<'a, T: FromSql<'a>>(row: &'a Row, i: usize, at: &str) -> Result<T, Error> {
    row.try_get(i).map_err(pg_error(at))
}

fn json(row: &Row, i: usize, at: &str) -> Result<Option<serde_json::Value>, Error> {
    Ok(get::<Option<Json>>(row, i, at)?.map(|j| j.0))
}

/// JSON as the text that `$n::text::jsonb` binds.
fn json_text(value: Option<&serde_json::Value>) -> Option<String> {
    value.map(serde_json::Value::to_string)
}
