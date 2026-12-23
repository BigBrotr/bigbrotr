//! What the REQ and NEG-OPEN filters ask relays for (docs/spec/config.md#filters): the listed-kinds form when
//! `default = "skip"` keeps at most 64 kinds; else live asks for the known kinds (docs/spec/collect.md#live-filter) and
//! history for all, with the skipped ones dropped at admission. Ephemeral kinds that a rule stores are asked live only:
//! relays do not keep them, so history never asks for them.

use bigbrotr_core::Level;
use bigbrotr_core::policy::{EPHEMERAL, LiveLists};

use super::kinds::Kinds;

/// The most kinds a filter lists (start value; the 7-day run of v1.0 measures what relays accept).
pub(crate) const MAX_LISTED: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Filters {
    /// The kinds that live asks for; `None`: the known kinds with `known`, else all.
    pub(crate) live: Option<Vec<u16>>,
    /// Live lists the known kinds: those of the registry and of the record.
    pub(crate) known: bool,
    /// The kinds that history asks for; `None`: all kinds; empty: history sends no request, because a filter with
    /// an empty kind list can read as all kinds to a relay.
    pub(crate) history: Option<Vec<u16>>,
    /// Ephemeral kinds stored live only, never asked by history.
    pub(crate) live_only: Vec<u16>,
}

impl Filters {
    pub(crate) fn of(kinds: &Kinds) -> Filters {
        let live_only: Vec<u16> = EPHEMERAL
            .filter(|&k| kinds.level(k) != Level::Skip)
            .collect();
        let listed = (kinds.default.level == Level::Skip)
            .then(|| kinds.kept().take(MAX_LISTED + 1).collect::<Vec<u16>>())
            .filter(|kept| kept.len() <= MAX_LISTED);
        let history = listed.as_ref().map(|l| {
            l.iter()
                .copied()
                .filter(|k| !live_only.contains(k))
                .collect()
        });
        Filters {
            known: listed.is_none() && LiveLists::of(kinds.policy(), []).is_some(),
            live: listed,
            history,
            live_only,
        }
    }

    /// The field `filters.live` of `config check --json`: the REQ filter, then what it means.
    pub(crate) fn live_text(&self) -> String {
        match &self.live {
            Some(kinds) => format!(
                "{{\"kinds\":{},\"limit\":0}}: only the {} kept kinds",
                json_list(kinds),
                kinds.len()
            ),
            None if self.known => {
                "the kinds that a NIP names and those of the record; all kinds on a relay that \
                                   takes no list"
                    .into()
            }
            None => "{\"limit\":0}: all kinds; skipped kinds dropped at admission".into(),
        }
    }

    /// Its field `filters.history`.
    pub(crate) fn history_text(&self) -> String {
        let mut s = match &self.history {
            Some(kinds) if kinds.is_empty() => "no request: every kept kind is ephemeral".into(),
            Some(kinds) => format!("kinds {}", json_list(kinds)),
            None => "all kinds".into(),
        };
        if !self.live_only.is_empty() {
            let kinds = super::kinds::runs(self.live_only.iter().copied());
            let verb = if self.live_only.len() == 1 {
                "is"
            } else {
                "are"
            };
            s.push_str(&format!(
                "; {kinds} {verb} not asked (ephemeral: coverage unknown)"
            ));
        }
        s
    }
}

fn json_list(kinds: &[u16]) -> String {
    let items: Vec<String> = kinds.iter().map(u16::to_string).collect();
    format!("[{}]", items.join(","))
}
