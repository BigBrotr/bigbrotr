//! The largest kinds of the whole record, for the home of an installation that has no closed month yet
//! (docs/spec/web.md#home): the statistics have no number, and a reader wants to see what comes in.

use bigbrotr_core::doc::{CountGroup, GroupBy, KindCount, Sought};

use crate::doors::{Rest, USE_SQL, refused};
use crate::plan::{Path, Table};
use crate::{Budget, Filter, Query, ReadError};

/// Up to so many rows the kinds are counted: it takes a tenth of a second.
const COUNTED: u64 = 500_000;

/// The kinds with the most events, the most first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KindsSoFar {
    pub kinds: Vec<KindCount>,
    /// The numbers are of the index of `events`, right to about 1 in 100, and no count.
    pub is_about: bool,
}

impl Query {
    /// The `n` largest kinds. The cost does not follow the size of the record: past `COUNTED` rows, the numbers come from
    /// the primary index of `events`, whose key starts with the kind and which has one mark for 1,024 rows.
    pub async fn largest_kinds(&self, n: usize, budget: Budget) -> Result<KindsSoFar, ReadError> {
        let every = Filter::of_parameters(&[], 0)?;
        let few = Budget {
            max_rows_to_read: COUNTED.min(budget.max_rows_to_read),
            ..budget
        };
        // The bodies, through no locator: one that waits for its repair, as each does on the first day and after an unclean
        // stop, has no answer for a count, and the home needs one.
        let bodies = Some(Path::new(Table::Events, &every));
        let counted = self.number_by(&every, Some(GroupBy::Kind), bodies, few);
        match counted.await {
            Ok(doc) => {
                let kinds = doc
                    .items
                    .into_iter()
                    .flatten()
                    .filter_map(|item| match item {
                        CountGroup::Kind(kind) => Some(kind),
                        CountGroup::Day(_) => None,
                    });
                let mut kinds: Vec<KindCount> = kinds.collect();
                kinds.sort_by_key(|k| (std::cmp::Reverse(k.count), k.kind));
                kinds.truncate(n);
                Ok(KindsSoFar {
                    kinds,
                    is_about: false,
                })
            }
            Err(ReadError::QueryTooBroad { .. }) => self.kinds_of_marks(n, budget).await,
            Err(e) => Err(e),
        }
    }

    /// The rows between two marks are of the kind of the one or of the other: each gets a half. The engine refuses the
    /// index to the user of a caller without a token, so the core of `reader` reads it, and the answer has no kind that
    /// is hidden from the caller, as the count has none.
    async fn kinds_of_marks(&self, n: usize, budget: Budget) -> Result<KindsSoFar, ReadError> {
        let hidden: Vec<String> = self.left_out(&[]).iter().map(u16::to_string).collect();
        let sql = format!(
            "SELECT k, toUInt64(sum(n) / 2) AS events FROM ( \
               SELECT rows_in_granule AS n, kind, leadInFrame(kind, 1, kind) OVER ( \
                 PARTITION BY part_name ORDER BY mark_number ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING) AS next \
               FROM mergeTreeIndex('{}', 'events')) \
             ARRAY JOIN [kind, next] AS k GROUP BY k \
             HAVING events > 0 AND NOT has(CAST([{}], 'Array(UInt16)'), k) ORDER BY events DESC, k LIMIT {n}",
            self.target.database,
            hidden.join(", ")
        );
        let rest = Rest::of(budget);
        let read = self.whole().read::<(u16, u64)>(&sql, "largest kinds", rest);
        let rows = rest.within(read).await;
        let rows =
            rows.map_err(|e| refused(e, Sought::Event, Some(budget), vec![USE_SQL.to_owned()]))?;
        Ok(KindsSoFar {
            kinds: rows
                .into_iter()
                .map(|(kind, count)| KindCount { kind, count })
                .collect(),
            is_about: true,
        })
    }
}
