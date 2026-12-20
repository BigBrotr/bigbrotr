//! The alert rules of docs/spec/flow.md#alerts, each defined once: its name, its severity, a pure condition over the
//! plain data of the status lines, the time the condition must hold, what it says and its `fix`. A condition answers
//! only "holds now"; the hold time, the onset and `alert_state` belong to the evaluation of maintain (#558). v0.2 has
//! the rules and their inputs, and evaluates none (docs/spec/flow.md#alerts, Release).

use bigbrotr_store::pg::rows::relay_status::Listed;

use crate::config::Derived;
use crate::render::form::size;
use crate::status::stages::{CHAIN_HOT, PARTS_HOT};
use crate::status::{self, Rows, STALE_MS, Unread};

/// The page of the alerts in the documentation of this release.
const PAGE: &str = concat!(
    site!(),
    "/docs/",
    env!("CARGO_PKG_VERSION_MAJOR"),
    ".",
    env!("CARGO_PKG_VERSION_MINOR"),
    "/alerts"
);

/// How a rule wakes a person and sets the verdict (docs/spec/flow.md#alerts, "Severity and verdict").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Severity {
    /// The record or a role is at risk now: the verdict is `fail`.
    Critical,
    /// The installation works, and a person must act soon: the verdict is `warn`.
    Warn,
    /// A warning: it shows in `status` and on the status page, wakes nobody, and makes the verdict `warn`.
    Warning,
}

/// One rule. `says` and `fix` are the cells of its row in docs/spec/flow.md#alerts, with the commands as code spans.
#[derive(Debug)]
pub(crate) struct Rule {
    pub(crate) name: &'static str,
    pub(crate) severity: Severity,
    /// The value as shown while the condition holds now, else `None`.
    pub(crate) condition: fn(&Inputs) -> Option<String>,
    /// How long the condition holds before the rule fires, seconds.
    pub(crate) hold_s: u64,
    pub(crate) says: &'static str,
    pub(crate) fix: &'static str,
}

/// The values that the conditions read, from the status rows: `None` where the rows hold no value, and no condition
/// holds on a missing value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Inputs {
    /// `lag.live_p95_s` of the part of collect.
    pub(crate) live_lag_p95_s: Option<f64>,
    /// The history credit of the `governor` row, bytes.
    pub(crate) credit: u64,
    /// The inserts that the engine rejected in the last governor tick (`stages.store.rejected_inserts`); never the
    /// column `rejected`, the engine counter since its start, on which the rule would hold until the next start. No
    /// governor writes the key before #1773, so it is `None` and `InsertRejected` does not hold.
    pub(crate) rejected_inserts: Option<u64>,
    /// `ingest.repeated_bodies_ratio` of the part of collect.
    pub(crate) repeated_bodies: Option<f64>,
    /// The lowest free space of the policy, bytes.
    pub(crate) disk_free: u64,
    /// The alert floor of docs/spec/flow.md#disk, 2 × `disk_free_min`, bytes: the limit that `status --why disk`
    /// shows.
    pub(crate) disk_alert: u64,
    /// The offset of the host clock, seconds. No status row carries it yet (a finding on #600), so `inputs` gives
    /// `None` and `ClockOffset` does not hold.
    pub(crate) clock_offset_s: Option<f64>,
    /// The relay with the highest sole-source share (docs/spec/flow.md#sole-source), and that share; `None` while no
    /// relay has one.
    pub(crate) sole_source: Option<(i32, f64)>,
    /// Each role with a status row, and the age of that row in ms: collect only at v0.2.
    pub(crate) roles: Vec<(&'static str, i64)>,
    /// P and L of the `governor` row; `None` when its tick could not read the engine.
    pub(crate) parts: Option<f64>,
    pub(crate) chain: Option<f64>,
    /// The limit of the epoch transaction, ms (`stages.store.commit_limit_ms` of the `governor` row); `None` before
    /// the first transaction of a writer, and on a key that is no whole number of ms.
    pub(crate) commit_limit_ms: Option<u64>,
}

/// The rules of v0.2 and `CommitSlow` of v0.3. The conditions are start values; a rule of two conditions in
/// docs/spec/flow.md#alerts holds the one that the inputs can read.
pub(crate) const RULES: &[Rule] = &[
    Rule {
        name: "LiveLagHigh",
        severity: Severity::Warn,
        condition: |i| {
            let lag = i.live_lag_p95_s.filter(|s| *s > 5.0)?;
            Some(format!("live lag p95 {lag:.2} s"))
        },
        hold_s: 5 * 60,
        says: "the chain or the engine cannot keep up, or the epoch has grown",
        fix: "`bigbrotr status --stages` names the slow stage; with parts high, `bigbrotr status --why credit`",
    },
    Rule {
        name: "HistoryCreditZero",
        severity: Severity::Warn,
        condition: |i| (i.credit == 0).then(|| "credit 0".to_owned()),
        hold_s: 30 * 60,
        says: "the engine has been saturated for half an hour: parts, merges or disk",
        fix: "`bigbrotr status --why credit`",
    },
    Rule {
        name: "InsertRejected",
        severity: Severity::Critical,
        condition: |i| {
            let n = i.rejected_inserts.filter(|n| *n > 0)?;
            Some(format!("rejected inserts in the last governor tick: {n}"))
        },
        hold_s: 0,
        says: "the engine refused an insert: its last defence fired",
        fix: "`bigbrotr status --why disk`; free space with `bigbrotr prune --before` or more disk",
    },
    Rule {
        name: "RepeatedBodies",
        severity: Severity::Warn,
        condition: |i| {
            let r = i.repeated_bodies.filter(|r| *r > 0.01)?;
            Some(format!("repeated bodies {:.2}%", r * 100.0))
        },
        hold_s: 0,
        says: "the dedupe map leaks: memory or a bug",
        fix: "`bigbrotr status --stages` (dedupe line); report it with the output of `bigbrotr doctor`",
    },
    // v0.2 reads the free space; the time left to the history guard comes with the 7-day growth (v0.3).
    Rule {
        name: "DiskLow",
        severity: Severity::Warn,
        condition: |i| {
            (i.disk_free < i.disk_alert)
                .then(|| format!("free {} below {}", size(i.disk_free), size(i.disk_alert)))
        },
        hold_s: 10 * 60,
        says: "history stops at the history guard, then live at the collection guard",
        fix: "`bigbrotr status --why disk`",
    },
    Rule {
        name: "ClockOffset",
        severity: Severity::Warn,
        condition: |i| {
            let s = i.clock_offset_s.filter(|s| s.abs() > 0.1)?;
            Some(format!("clock offset {:.0} ms", s * 1000.0))
        },
        hold_s: 0,
        says: "first-seen times can no longer be compared across relays",
        fix: "check time synchronisation on the host (`timedatectl status`)",
    },
    // The relay by its id alone: its URL holds bytes that a relay list chose, and no notification carries them
    // (docs/spec/security.md#outbound, `notify_has_no_relay_bytes`).
    Rule {
        name: "SoleSourceHigh",
        severity: Severity::Warn,
        condition: |i| {
            let (relay, share) = i.sole_source.filter(|(_, s)| *s > 0.25)?;
            Some(format!("relay {relay}: sole source {:.1}%", share * 100.0))
        },
        hold_s: 0,
        says: "past the history guard its live subscription closes first; keep, ask for fewer kinds, or block: the \
               person decides",
        fix: "`bigbrotr status relay <url>` shows its kinds; `bigbrotr relay block <url>` if the person decides so",
    },
    // v0.2 reads the age of the status rows; the restart count comes with the status row of each role (v0.3).
    Rule {
        name: "RoleDown",
        severity: Severity::Critical,
        condition: |i| {
            let stale: Vec<String> = i
                .roles
                .iter()
                .filter(|(_, age_ms)| *age_ms > STALE_MS)
                .map(|(role, age_ms)| format!("{role} status row {} s old", age_ms / 1000))
                .collect();
            (!stale.is_empty()).then(|| stale.join(", "))
        },
        hold_s: 0,
        says: "the role is down or restarts again and again",
        fix: "`docker compose ps`; `docker compose logs <role>`",
    },
    // 5 s is the floor of the limit (docs/spec/flow.md#commit-limit): above it, the p99 of the last commits has
    // raised it.
    Rule {
        name: "CommitSlow",
        severity: Severity::Warn,
        condition: |i| {
            let ms = i.commit_limit_ms.filter(|ms| *ms > 5_000)?;
            Some(format!("epoch transaction limit {ms} ms"))
        },
        hold_s: 10 * 60,
        says: "epoch transactions in PostgreSQL take seconds at p99: a slow or full disk, or a busy PostgreSQL; each \
               one can now hold the chain up to the limit",
        fix: "`bigbrotr status --stages` (chain line); check the disk and the load of PostgreSQL",
    },
    Rule {
        name: "PartsHigh",
        severity: Severity::Warning,
        condition: |i| {
            let p = i.parts.filter(|p| *p > PARTS_HOT)?;
            Some(format!("parts {p:.0}"))
        },
        hold_s: 10 * 60,
        says: "merges fall behind the inserts: the parts of one partition pile up",
        fix: "`bigbrotr status --stages` (engine line); `bigbrotr status --why credit`",
    },
    Rule {
        name: "ChainSlow",
        severity: Severity::Warning,
        condition: |i| {
            let l = i.chain.filter(|l| *l > CHAIN_HOT)?;
            Some(format!("chain {:.0}% of the epoch", l * 100.0))
        },
        hold_s: 10 * 60,
        says: "the chain uses more than half of each epoch: the engine or the disk slows the writer",
        fix: "`bigbrotr status --stages` (chain line); with parts high, `bigbrotr status --why credit`",
    },
];

/// The link to the section of the rule `name` on the alerts page: the name in lower case with a hyphen before each
/// inner capital (`DiskLow` → `…/alerts#disk-low`).
pub(crate) fn anchor(name: &str) -> String {
    let mut s = format!("{PAGE}#");
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            s.push('-');
        }
        s.push(c.to_ascii_lowercase());
    }
    s
}

/// The inputs of the rules at `now_ms`: the rows that `status` reads, through the same `status::build`, so a rule
/// and `status` read one value the same way, and the `relay_status` rows. No write. `Err` is the answer of `status`
/// on the same rows (no row, or a part that no collect writes): no inputs, which a caller takes as a failure, never
/// as "no rule holds".
pub(crate) fn inputs(
    rows: &Rows,
    relays: &[Listed],
    derived: &Derived,
    now_ms: i64,
) -> Result<Inputs, Unread> {
    let view = status::build(rows, derived, now_ms)?;
    let collect = view.collect.as_ref();
    Ok(Inputs {
        live_lag_p95_s: collect.map(|c| c.lag.live_p95_s),
        credit: view.governor.credit,
        rejected_inserts: view.governor.rejected,
        repeated_bodies: collect.map(|c| c.ingest.repeated_bodies_ratio),
        disk_free: view.governor.disk_free,
        disk_alert: view.limits.alert,
        clock_offset_s: None,
        // A share that is not a number is no share: it never hides the share of another relay.
        sole_source: relays
            .iter()
            .filter_map(|l| Some((l.row.tick.relay, f64::from(l.row.tick.sole_source?))))
            .filter(|(_, share)| share.is_finite())
            .max_by(|a, b| a.1.total_cmp(&b.1)),
        roles: collect
            .map(|c| ("collect", now_ms.saturating_sub(c.at_ms)))
            .into_iter()
            .collect(),
        parts: view.governor.parts,
        chain: view.governor.chain,
        commit_limit_ms: view.governor.commit_limit_ms,
    })
}

#[cfg(test)]
mod tests;
