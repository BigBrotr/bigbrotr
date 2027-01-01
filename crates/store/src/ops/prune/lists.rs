//! What an action takes out of `lists` and `ids`: each row that no stored event gives any more. It comes after the change
//! of `events`, so a stop leaves rows too many, which lead nowhere, and never too few; the run that goes on finds the
//! same ones. Both tables hold the first bytes of an id, so two events can give one row: what goes is told by the events
//! that are stored now, and never by the keys of those that went.

use std::hash::{BuildHasher, RandomState};

use super::Lock;
use crate::locator::Locator;
use crate::ops::rebuild::{self, IDS, LISTS, SMALL_BLOCKS};
use crate::ops::{PER_PARTITION, bulk};
use crate::{Error, Store, ch_error};

/// The keys and the rows that one statement holds in memory (start value): some 200 MB. A delete reads each part that it
/// changes whole, so the fewer statements the better.
const MOST: u64 = 4_000_000;

/// The events that an action changed.
pub(super) enum Of {
    /// By a condition on `kind`, `created_at` and `pk4`, which `events` and both tables have.
    Where(String),
    /// Those of the keys of this run.
    Keys(u64),
}

/// What they lost.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Lost {
    /// They are gone.
    All,
    /// They are still in the list of their pubkey and in that of their kind.
    Tags,
}

struct Table {
    locator: Locator,
    /// The columns, and what a row of `from` gives for them.
    row: (&'static str, &'static str),
    from: &'static str,
    /// The column with the first bytes of the id, and their number.
    id: (&'static str, u8),
}

const OF_LISTS: Table = Table {
    locator: Locator::Lists,
    row: LISTS,
    from: "events FINAL ARRAY JOIN lists AS l",
    id: ("id4", 4),
};
const OF_IDS: Table = Table {
    locator: Locator::Ids,
    row: IDS,
    from: "events",
    id: ("id8", 8),
};

/// Takes the rows of `of`. Returns the tables that are to be built again instead: one whose rebuild runs can get a row
/// of an event that it read before the event went. One that starts after this look reads the events of now.
pub(super) async fn take(
    store: &Store,
    lock: &Lock,
    of: &Of,
    lost: Lost,
) -> Result<Vec<Locator>, Error> {
    let tables = match lost {
        Lost::All => &[OF_LISTS, OF_IDS][..],
        Lost::Tags => &[OF_LISTS],
    };
    let built = rebuild::lacking(store).await?;
    let mut again = Vec::new();
    for table in tables {
        if built.contains(&table.locator) {
            again.push(table.locator);
            continue;
        }
        let name = table.locator.as_str();
        let ch = bulk::limited(store.clickhouse());
        let held: u64 = ch
            .query(&table.held(of, lost))
            .fetch_one()
            .await
            .map_err(ch_error(format!("count the rows of {name} that stay")))?;
        let parts = held.div_ceil(MOST).max(1);
        // Nobody can choose events that all fall into one part.
        let key = [0, 1].map(|n| RandomState::new().hash_one(n));
        for part in 0..parts {
            lock.prove().await?;
            ch.query(&table.delete(of, lost, key, (part, parts)))
                .execute()
                .await
                .map_err(ch_error(format!(
                    "delete the rows of {name} that no event gives"
                )))?;
        }
    }
    Ok(again)
}

impl Table {
    /// The rows of `of`, as a condition: on the table with `id` its own column, on `events` with `id` worked out.
    fn of(&self, of: &Of, id: &str) -> String {
        match of {
            Of::Where(of) => of.clone(),
            Of::Keys(run) => format!(
                "(created_at, {id}) IN (SELECT created_at, {} FROM prune_keys WHERE run = {run})",
                self.start()
            ),
        }
    }

    /// The column `id` from a whole one.
    fn start(&self) -> String {
        let (_, bytes) = self.id;
        format!("toFixedString(substring(id, 1, {bytes}), {bytes})")
    }

    /// The rows that the events of `of` give now.
    fn given(&self, what: &str, of: &Of, lost: Lost) -> String {
        format!(
            "SELECT {what} FROM {} PREWHERE {} WHERE {}",
            self.from,
            self.of(of, &self.start()),
            lost.among("l.name")
        )
    }

    /// How many rows and keys the deletes hold.
    fn held(&self, of: &Of, lost: Lost) -> String {
        let rows = self.given("count()", of, lost);
        let keys = match of {
            Of::Where(_) => "0".to_owned(),
            Of::Keys(run) => format!("(SELECT count() FROM prune_keys WHERE run = {run})"),
        };
        format!("SELECT assumeNotNull(({rows}) + {keys}) {PER_PARTITION}, {SMALL_BLOCKS}")
    }

    /// Deletes the part `part` of `parts` of the rows of `of` that no event gives. A row is compared by its hash: a
    /// value has any length, and two rows of one hash leave one too many.
    fn delete(&self, of: &Of, lost: Lost, [a, b]: [u64; 2], (part, parts): (u64, u64)) -> String {
        let hash = |row: &str| format!("sipHash64Keyed((toUInt64({a}), toUInt64({b})), {row})");
        let (have, give) = (hash(self.row.0), hash(self.row.1));
        format!(
            "DELETE FROM {} WHERE {} AND {} AND {have} % {parts} = {part} AND {have} NOT IN ( \
               {} AND {give} % {parts} = {part} {PER_PARTITION}, {SMALL_BLOCKS})",
            self.locator.as_str(),
            self.of(of, self.id.0),
            lost.among("name"),
            self.given(&give, of, lost)
        )
    }
}

impl Lost {
    /// The other locators with a row of them, which a rebuild makes new.
    pub(super) fn queued(self) -> &'static [Locator] {
        match self {
            Lost::All => &super::REBUILDS,
            Lost::Tags => &[Locator::Tags],
        }
    }

    /// The lists that the events are no longer in, by the column `name`.
    fn among(self, name: &str) -> String {
        match self {
            Lost::All => "true".to_owned(),
            Lost::Tags => format!("{name} NOT IN ('.', ':')"),
        }
    }
}
