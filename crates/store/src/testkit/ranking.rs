//! A run of the ranking as maintain leaves it, with scores and edges that the test chooses: the reader of a run is under
//! test, not its computation.

use std::cmp::Ordering;

use super::TempDb;

/// The insert day of the cut of a run that names none: 2026-12-09.
pub const CUT: u16 = 20_796;

/// A run and its rows in `rank_runs`, `rank` and `rank_edges`.
#[derive(Clone, Debug)]
pub struct Ranking {
    pub run: u32,
    pub as_of: u16,
    pub converged: bool,
    pub seeds: Vec<[u8; 32]>,
    pub keys: Vec<Ranked>,
    /// Follower and followed key.
    pub edges: Vec<([u8; 32], [u8; 32])>,
}

/// A key of the graph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ranked {
    pub pubkey: [u8; 32],
    pub score: f64,
    pub rank: u8,
}

impl Ranking {
    /// The converged run `run` with these keys, the first of them its seed.
    pub fn of(run: u32, keys: Vec<Ranked>, edges: Vec<([u8; 32], [u8; 32])>) -> Ranking {
        Ranking {
            run,
            as_of: CUT,
            converged: true,
            seeds: keys.first().map(|key| key.pubkey).into_iter().collect(),
            keys,
            edges,
        }
    }

    /// The keys by position: the largest score first, equal scores by key.
    pub fn by_position(&self) -> Vec<Ranked> {
        let mut keys = self.keys.clone();
        keys.sort_by(|a, b| {
            let by_score = b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal);
            by_score.then(a.pubkey.cmp(&b.pubkey))
        });
        keys
    }

    /// The keys by node: in byte order.
    pub fn by_node(&self) -> Vec<[u8; 32]> {
        let mut keys: Vec<[u8; 32]> = self.keys.iter().map(|key| key.pubkey).collect();
        keys.sort_unstable();
        keys
    }

    /// The edges as pairs of nodes, by source and target.
    ///
    /// # Panics
    ///
    /// An edge names a key that is not in `keys`.
    pub fn pairs(&self) -> Vec<(u32, u32)> {
        let nodes = self.by_node();
        let node = |key: &[u8; 32]| {
            let at = nodes
                .binary_search(key)
                .expect("an edge of a key of the run");
            u32::try_from(at).expect("a small graph")
        };
        let mut pairs: Vec<(u32, u32)> = self
            .edges
            .iter()
            .map(|(from, to)| (node(from), node(to)))
            .collect();
        pairs.sort_unstable();
        pairs
    }

    /// The keys with a score above 1 / nodes.
    #[allow(clippy::as_conversions, clippy::cast_precision_loss)] // a small number of keys
    pub fn floor(&self) -> usize {
        let n = self.keys.len() as f64;
        self.keys
            .iter()
            .filter(|key| n * key.score > 1.000_000_001)
            .count()
    }

    /// Writes the run. One that did not converge has its row of `rank_runs` alone.
    ///
    /// # Panics
    ///
    /// The engine refuses a statement.
    pub async fn write(&self, db: &TempDb) {
        let list = |keys: &[[u8; 32]]| -> String {
            let keys: Vec<String> = keys
                .iter()
                .map(|k| format!("'{}'", hex::encode(k)))
                .collect();
            keys.join(", ")
        };
        let mut seeds = self.seeds.clone();
        seeds.sort_unstable();
        let pairs = self.pairs();
        let follows = |node: usize| {
            pairs
                .iter()
                .any(|(from, _)| usize::try_from(*from) == Ok(node))
        };
        let dangling = (0..self.keys.len()).filter(|node| !follows(*node)).count();
        let max = self.keys.iter().map(|key| key.score).fold(0.0, f64::max);
        let started = i64::from(self.as_of) * 86_400_000 + 90_000_000;
        let run = format!(
            "INSERT INTO rank_runs SELECT {}, {}, fromUnixTimestamp64Milli({started}), \
                    fromUnixTimestamp64Milli({started} + 60000), \
                    CAST(arrayMap(k -> unhex(k), [{}]) AS Array(FixedString(32))) AS seeds, \
                    SHA256(arrayStringConcat(seeds)), 1, {}, {}, {dangling}, {}, 2, 41, {}, {}, {}, {max}, \
                    toFixedString('', 32)",
            self.run,
            self.as_of,
            list(&seeds),
            self.keys.len(),
            self.keys.len() - dangling,
            pairs.len(),
            if self.converged { 9e-11 } else { 0.5 },
            u8::from(self.converged),
            self.floor(),
        );
        self.statement(db, &run).await;
        if !self.converged {
            return;
        }
        let nodes = self.by_node();
        let floor = self.floor();
        let rows: Vec<String> = (1..)
            .zip(self.by_position())
            .map(|(position, key)| {
                let node = nodes.binary_search(&key.pubkey).unwrap_or(0);
                let followers = pairs.iter().filter(|(_, to)| usize::try_from(*to) == Ok(node));
                format!(
                    "({}, {}, unhex('{}'), {node}, {}, {}, {position}, {}, {NO_EVENT}, 0, 0, 0, 0, 0)",
                    self.run,
                    u8::from(position > floor),
                    hex::encode(key.pubkey),
                    key.score,
                    key.rank,
                    followers.count(),
                )
            })
            .collect();
        for rows in rows.chunks(5_000) {
            let sql = format!("INSERT INTO rank VALUES {}", rows.join(", "));
            self.statement(db, &sql).await;
        }
        for pairs in pairs.chunks(20_000) {
            let rows: Vec<String> = pairs
                .iter()
                .map(|(from, to)| format!("({}, {from}, {to})", self.run))
                .collect();
            let sql = format!("INSERT INTO rank_edges VALUES {}", rows.join(", "));
            self.statement(db, &sql).await;
        }
    }

    async fn statement(&self, db: &TempDb, sql: &str) {
        let done = db.clickhouse().query(sql).execute().await;
        done.unwrap_or_else(|e| panic!("run {}: {e}", self.run));
    }
}

/// `first_ca` of a key with no event.
const NO_EVENT: u64 = u64::MAX;
