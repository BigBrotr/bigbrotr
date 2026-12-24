//! `[rank]` and `[rank.publish]` (docs/spec/config.md#rank): the keys whose point of view the ranking takes, and the
//! NIP-85 publication of what it finds (docs/spec/nip85.md#enable).

use bigbrotr_core::nip19::{Input, decode};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Level, PubKey, sign};
use bigbrotr_serve::settings::Surface;
use toml::de::DeValue;

use super::{Config, File, Item, kinds};
use crate::key::{KeyFile, Need};

const ENABLED: &str = "rank.publish.enabled";
const RELAYS: &str = "rank.publish.relays";

#[derive(Clone, Debug, Default)]
pub(crate) struct Rank {
    /// In byte order, none twice, as `rank_runs.seeds`: the order of the file means nothing. Empty: no ranking.
    pub(crate) seeds: Vec<PubKey>,
    pub(crate) publish: RankPublish,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RankPublish {
    pub(crate) enabled: bool,
    /// Empty: served only, by the relay interface.
    pub(crate) relays: Vec<RelayUrl>,
}

impl Rank {
    /// The hash that names the view of the seeds (docs/spec/nip85.md#service-key); `None` with no ranking.
    pub(crate) fn view(&self) -> Option<[u8; 32]> {
        (!self.seeds.is_empty()).then(|| sign::seeds_hash(&self.seeds))
    }
}

impl File {
    pub(super) fn seeds(&mut self, item: &Item<'_>) -> Option<Vec<PubKey>> {
        let DeValue::Array(list) = item.get_ref() else {
            let message = format!(
                "seeds = {}: wrong type; write a list of keys, seeds = [\"npub1…\"]",
                self.written(item)
            );
            self.error_at("rank.seeds", item.span().start, "type", message);
            return None;
        };
        let mut seeds = Vec::new();
        for (i, entry) in list.iter().enumerate() {
            let key = match entry.get_ref() {
                DeValue::String(text) => key(text),
                _ => None,
            };
            if key.is_none() {
                let message = format!(
                    "seeds[{i}] = {} is not a public key; write npub1… or its 64 hex characters, in quotes",
                    self.written(entry)
                );
                let name = format!("rank.seeds[{i}]");
                self.error_at(&name, entry.span().start, "rank-seeds", message);
            }
            seeds.push(key);
        }
        let mut seeds: Vec<PubKey> = seeds.into_iter().collect::<Option<_>>()?;
        seeds.sort_unstable();
        seeds.dedup();
        Some(seeds)
    }

    /// The checks across `[rank]`, `[rank.publish]` and the levels (docs/spec/config.md#errors), and the secret that
    /// the publication needs.
    pub(super) fn ranking(&mut self, config: &Config) {
        let publish = &config.rank.publish;
        let is_served = config.serve.surfaces.contains(&Surface::Relay);
        if self.reads(&["serve.surfaces"])
            && publish.enabled
            && publish.relays.is_empty()
            && !is_served
        {
            let message = "enabled = true with no relays, and surfaces of [serve] has no \"relay\", so no NIP-85 event \
                           reaches a reader; write relays = [\"wss://…\"] in [rank.publish], add \"relay\" to \
                           surfaces, or write enabled = false";
            let f = self.finding(ENABLED, self.at(ENABLED), "publish-relays", message.into());
            self.errors.push(f);
        }
        if !publish.enabled && !publish.relays.is_empty() {
            let message = "[rank.publish] relays are listed and enabled = false: nothing is signed and nothing goes to \
                           them";
            self.warn(RELAYS, "publish-relays", message.into());
        }
        // The census reads the relays and no seed: the secret and the view are those of maintain.
        if self.reads(&["rank.seeds", ENABLED]) {
            self.needs.view = config.rank.view();
            if publish.enabled {
                if config.rank.seeds.is_empty() {
                    let message = "enabled = true in [rank.publish] with no seeds, so there is no ranking to publish; \
                                   write seeds = [\"npub1…\"] in [rank], for example your own key, or enabled = false";
                    let f = self.finding(ENABLED, self.at(ENABLED), "rank-seeds", message.into());
                    self.errors.push(f);
                }
                let value = "enabled = true in [rank.publish]".into();
                let error = self.finding(ENABLED, self.at(ENABLED), "key-file", value);
                self.needs.all.push(Need {
                    file: KeyFile::Nip85,
                    role: "maintain",
                    purpose: "NIP-85",
                    error,
                });
            }
        }
        if self.reads(&["collect.kinds"]) {
            // With no tag kept, a note counts as no post and no reply, and a reaction and a report name nobody.
            let bare: Vec<u16> = [1, 7, 1984]
                .into_iter()
                .filter(|kind| config.kinds.level(*kind) == Level::Meta)
                .collect();
            if !bare.is_empty() {
                let (kind, be) = if bare.len() == 1 {
                    ("kind", "is")
                } else {
                    ("kinds", "are")
                };
                self.notes.push(format!(
                    "{kind} {} {be} stored without tags, so the posts, replies, reactions and reports of an author leave \
                     them out; to count them: lean in [collect.kinds]",
                    kinds::runs(bare.iter().copied())
                ));
            }
        }
    }
}

/// Whether a checked file has a ranking. One that did not pass its check has no gap: its errors come first.
pub(crate) fn ranks(checked: &super::Checked) -> bool {
    let config = checked.valid.as_ref().map(|(config, _)| config);
    config.is_none_or(|config| !config.rank.seeds.is_empty())
}

/// A key as `seeds` takes it: `npub1…` or 64 hex characters.
fn key(text: &str) -> Option<PubKey> {
    let key = match decode(text) {
        Ok(Input::Author(key)) if text.starts_with("npub1") => key,
        Ok(Input::Hex(id)) => PubKey(id.0),
        _ => return None,
    };
    key.is_key().then_some(key)
}
