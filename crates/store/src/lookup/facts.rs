//! What stays for days at the relays (`relay_fact`), for the documents that say it.

use std::collections::{BTreeMap, HashMap};
use std::time::SystemTime;

use bigbrotr_core::relay_fact::FactName;
use bigbrotr_core::unix_ms;
use serde_json::Value;

use crate::census_reads::get;
use crate::pg::Again;
use crate::pg::rows::Json;
use crate::{Error, Store, pg_error};

#[derive(Clone, Debug)]
pub struct Fact {
    pub value: Value,
    /// When it was last seen so, in Unix milliseconds.
    pub seen_ms: i64,
}

pub type Facts = BTreeMap<FactName, Fact>;

/// Of a document, what a list of relays says: a stranger decides how long the whole one is.
const IN_A_LIST: &str = "jsonb_build_object('doc', jsonb_build_object(\
     'software', value #> '{doc,software}', 'version', value #> '{doc,version}', 'pubkey', value #> '{doc,pubkey}', \
     'supported_nips', value #> '{doc,supported_nips}', 'limitation', value #> '{doc,limitation}'))";

/// The facts of the relay `of`, or of every relay those that stand in a list: another one is null there, and was seen.
pub async fn facts(store: &Store, of: Option<u32>) -> Result<HashMap<u32, Facts>, Error> {
    let at = "read the facts of the relays";
    let of = of.map(|relay| i32::try_from(relay).unwrap_or(0));
    let sql = match of {
        Some(_) => {
            "SELECT relay_url_id, name, value, seen_at FROM relay_fact WHERE relay_url_id = $1"
                .to_owned()
        }
        None => format!(
            "SELECT relay_url_id, name, CASE WHEN name = 'document' THEN {IN_A_LIST} \
                                             WHEN name IN ('network', 'country') THEN value \
                                             ELSE 'null'::jsonb END, seen_at \
             FROM relay_fact WHERE $1::integer IS NULL"
        ),
    };
    let rows = store
        .postgres_run(Again::Always, |c| {
            let sql = sql.clone();
            async move { c.query(&sql, &[&of]).await.map_err(pg_error(at)) }
        })
        .await?;
    let mut all: HashMap<u32, Facts> = HashMap::new();
    for r in &rows {
        let relay: i32 = get(r, 0, at)?;
        // the table takes no other name
        let Some(name) = FactName::of_word(get(r, 1, at)?) else {
            continue;
        };
        let fact = Fact {
            value: get::<Json>(r, 2, at)?.0,
            seen_ms: unix_ms(get::<SystemTime>(r, 3, at)?),
        };
        let relay = u32::try_from(relay).unwrap_or(0);
        all.entry(relay).or_default().insert(name, fact);
    }
    Ok(all)
}

/// How many relays state that they take no message of `size` bytes.
pub async fn with_lower_limit(store: &Store, size: u64) -> Result<u64, Error> {
    let at = "count the relays by the longest message that they take";
    let size = i64::try_from(size).unwrap_or(i64::MAX);
    let sql = "SELECT count(*) FROM (SELECT value #> '{doc,limitation,max_message_length}' AS most FROM relay_fact \
                                     WHERE name = 'document') AS stated \
               WHERE jsonb_typeof(most) = 'number' AND most >= '1'::jsonb AND most < to_jsonb($1::bigint)";
    let n: i64 = store
        .postgres_run(Again::Always, |c| async move {
            c.query_one(sql, &[&size]).await.map_err(pg_error(at))
        })
        .await
        .and_then(|r| get(&r, 0, at))?;
    Ok(u64::try_from(n).unwrap_or(0))
}
