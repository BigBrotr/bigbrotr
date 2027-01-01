//! Each table of the two engines, once: how it is saved, and which of its columns says whose a row is. Saving, bringing
//! back and removing read this list and name no table themselves.

use crate::Engine;

/// How a table goes to the target of a backup, and how it comes back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Saved {
    /// The record: each day by its tray, and each month of it anew in turn.
    Tray,
    /// By month too, and with no tray: its partitions are its months, and one that changed goes in the same night.
    Month,
    /// By count: the rows of one `number` are written once and change no more, but a night adds some to nearly every month.
    Count,
    /// Whole, each night.
    Whole,
    /// Never: it is made again from the others, or it is of a process that runs.
    Again,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Table {
    pub engine: Engine,
    pub name: &'static str,
    pub saved: Saved,
    /// The column with the pubkey, or with its first bytes, of whom the row is. Another pubkey in a row, as the one that a
    /// list names, is what its author says.
    pub pubkey: Option<&'static str>,
}

const fn ch(name: &'static str, saved: Saved, pubkey: Option<&'static str>) -> Table {
    Table {
        engine: Engine::ClickHouse,
        name,
        saved,
        pubkey,
    }
}

const fn pg(name: &'static str, saved: Saved) -> Table {
    Table {
        engine: Engine::Postgres,
        name,
        saved,
        pubkey: None,
    }
}

use Saved::{Again, Count, Month, Tray, Whole};

pub const TABLES: &[Table] = &[
    // The record, the tray before it, and the indexes that lead to it.
    ch("events", Tray, Some("pubkey")),
    ch("copy_changes", Tray, Some("pubkey8")),
    ch("readings", Tray, None),
    ch("tray_events", Again, Some("pubkey")),
    ch("tray_copy_changes", Again, Some("pubkey8")),
    ch("tray_readings", Again, None),
    ch("not_read", Whole, None),
    ch("undone_events", Again, Some("pubkey")),
    ch("ids", Again, Some("pk4")),
    ch("lists", Again, Some("pk4")),
    ch("by_arrival", Again, Some("pk4")),
    // What was seen of the relays.
    ch("relay_urls", Whole, None),
    ch("relay_of_url", Whole, None),
    ch("relay_state_log", Whole, None),
    ch("hosts", Whole, None),
    ch("rounds", Whole, None),
    ch("checks", Month, None),
    ch("check_day", Again, None),
    ch("relay_checks", Month, None),
    ch("relay_facts", Whole, None),
    ch("docs", Whole, None),
    ch("certs", Whole, None),
    ch("ip_info", Whole, None),
    ch("alias_tests", Whole, None),
    ch("relay_latest", Again, None),
    ch("relay_health_day", Again, None),
    // What was done here.
    ch("config_log", Whole, None),
    ch("imports", Whole, None),
    ch("prune_log", Whole, None),
    ch("prune_keys", Again, Some("pubkey")),
    ch("derived_state", Again, None),
    ch("kinds", Again, None),
    // The counts. Nobody can count again what a rule took from the record.
    ch("counted", Whole, None),
    ch("removed_copies", Month, None),
    ch("copies_per_event", Count, None),
    ch("relay_day", Count, None),
    ch("relay_kind_month", Count, None),
    ch("events_in_common", Count, None),
    ch("relay_others_month", Count, None),
    ch("kind_hour", Count, None),
    ch("facet_month", Count, None),
    ch("tag_month", Count, None),
    ch("pubkey_day", Count, Some("pubkey8")),
    ch("pubkey_volume", Count, None),
    ch("pubkey_cohort", Count, None),
    ch("pubkey_life", Count, None),
    ch("pubkeys_30_days", Count, None),
    ch("tag_30_days", Count, None),
    ch("tag_value_30_days", Count, None),
    ch("delay_day", Count, None),
    ch("first_relay_day", Count, None),
    ch("zap_day", Count, Some("service")),
    ch("zap_pubkey_month", Count, Some("pubkey8")),
    ch("cited_day", Count, None),
    ch("relays_for_most", Count, None),
    ch("group_month", Count, None),
    ch("copies_apart", Count, None),
    ch("events_on_lists", Count, None),
    ch("relay_lists", Count, None),
    ch("pubkey_followers", Count, None),
    ch("lost_30_days", Count, None),
    ch("deletion_day", Count, None),
    ch("pubkeys_changed", Again, Some("pubkey8")),
    ch("day_bodies", Again, Some("pubkey")),
    ch("day_faults", Again, None),
    ch("day_events", Again, None),
    ch("day_new", Again, Some("pubkey")),
    ch("touched", Again, None),
    ch("changed", Again, None),
    ch("sampled", Again, Some("pubkey8")),
    ch("author_kind", Again, Some("pubkey")),
    ch("author_counts", Again, Some("pubkey")),
    ch("current", Again, Some("pubkey")),
    ch("deletion", Again, Some("author")),
    ch("list_versions", Again, Some("author")),
    ch("list_span", Again, Some("author")),
    ch("write_relay_span", Again, Some("pubkey")),
    // The ranking: a run says what it found, and the next one makes the keys again.
    ch("rank_runs", Whole, None),
    ch("rank", Again, Some("pubkey")),
    ch("rank_edges", Again, None),
    ch("rank_seeds", Again, Some("pubkey")),
    ch("rank_targets", Again, None),
    ch("rank_follows", Again, Some("author")),
    ch("rank_nodes", Again, Some("pubkey")),
    ch("rank_scores", Again, None),
    // PostgreSQL: what the installation is and knows.
    pg("installation", Whole),
    pg("keep_rule", Whole),
    pg("removal", Whole),
    pg("rules_version", Whole),
    pg("host", Whole),
    pg("relay_url", Whole),
    pg("relay_status", Whole),
    pg("relay_standing", Whole),
    pg("relay_compared", Whole),
    pg("relay_fact", Whole),
    pg("relay_state_log", Whole),
    pg("endpoint", Whole),
    pg("alias_journal", Whole),
    pg("named_url", Whole),
    pg("door", Whole),
    pg("candidate", Whole),
    pg("candidate_day", Whole),
    pg("batch", Whole),
    pg("seen", Whole),
    pg("job", Whole),
    pg("derived", Whole),
    pg("repeats", Whole),
    pg("own_events", Whole),
    pg("own_event_send", Whole),
    pg("migration_announce", Whole),
    pg("alert_state", Whole),
    pg("status_hour", Whole),
    pg("richer_rows", Whole),
    pg("invariant_day", Whole),
    // Of a process that runs.
    pg("restoring", Again),
    pg("open_epoch", Again),
    pg("open_body", Again),
    pg("epoch_journal", Again),
    pg("live_journal", Again),
    pg("collect_start", Again),
    pg("collect_fence", Again),
    pg("collect_stop", Again),
    pg("chain_token", Again),
    pg("governor", Again),
    pg("path_pace", Again),
    pg("role_status", Again),
    pg("role_start", Again),
    pg("statement_wait", Again),
];

/// The tables that are saved so.
pub fn saved(how: Saved) -> impl Iterator<Item = &'static Table> {
    TABLES.iter().filter(move |t| t.saved == how)
}

#[cfg(test)]
mod tests;
