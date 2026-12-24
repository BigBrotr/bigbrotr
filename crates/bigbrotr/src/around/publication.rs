//! What the NIP-66 publication of a valid file sends: where, with which key and how often
//! (docs/spec/nip66.md#enable). The numbers and the checks are those of the events that the census builds.

use std::collections::HashMap;

use bigbrotr_census::nip66::{FREQUENCY_S, Limits, Publish, message_length};
use bigbrotr_core::PubKey;
use bigbrotr_core::doc::{Health, RelayState};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_store::Store;

use super::{Urls, ask, nip11_of};
use crate::config::{Checked, Config, Vantage};
use crate::doc::{PublishPlan, PublishRelay};
use crate::key::{KeyFile, file_mode, npub_text};

/// What the engines know of the publication.
struct Facts {
    /// The relays that have a 30166 now: active, `up`, and with a URL that may be published.
    announced: u64,
    /// The limits of the publish relays with a stored NIP-11 document; one that is not here counts as having none.
    limits: HashMap<RelayUrl, Limits>,
    /// `rounds.vantage` of the newest round: empty when its place was not known.
    vantage: Option<String>,
}

/// The plan of a file with the publication on, by the engines at `urls`; `None` with it off. Engines that were not read
/// are a note.
pub(super) fn publication(
    checked: &mut Checked,
    urls: &Urls,
    env: impl Fn(&str) -> Option<String>,
) -> Option<PublishPlan> {
    let (config, _) = checked.valid.as_ref()?;
    let signer = checked.publish_key?;
    let facts = ask(urls, async |store| {
        facts(store, &config.publish.relays).await
    });
    let key_file = config.publish.key_file.as_deref();
    let file = match key_file {
        Some(_) => KeyFile::Publish,
        None => KeyFile::Identity,
    };
    let (facts, unread) = match facts {
        Some(Ok(facts)) => (Some(facts), None),
        Some(Err(why)) => (None, Some(why)),
        None => (None, None),
    };
    let plan = plan(config, signer, file_mode(file, key_file, env), facts);
    if let Some(why) = unread {
        checked.notes.push(format!(
            "the registry and the rounds are not read: {why}; the events of a day, the limits of the relays of \
             [census.publish] and the vantage are not known here"
        ));
    }
    Some(plan)
}

async fn facts(store: &Store, relays: &[RelayUrl]) -> Result<Facts, bigbrotr_store::Error> {
    let registry = store.census_relays().await?.relays;
    let announced = registry
        .iter()
        .filter(|r| (r.state, r.health) == (RelayState::Active, Health::Up))
        .filter(|r| !r.url.secret_path())
        .count();
    let limits = nip11_of(store, relays).await?.into_iter();
    Ok(Facts {
        announced: u64::try_from(announced).unwrap_or(u64::MAX),
        limits: limits
            .map(|(url, facts)| (url, Limits::of(&facts)))
            .collect(),
        vantage: store.newest_vantage().await?,
    })
}

/// The plan of `config`, whose publication is on and whose events `signer` signs.
fn plan(
    config: &Config,
    signer: PubKey,
    key_mode: Option<String>,
    facts: Option<Facts>,
) -> PublishPlan {
    let census = &config.census;
    let publish = Publish {
        // An address database that is named is read: `net` and `geo` are checks of this census.
        asn: census.asn_database.clone(),
        geo: census.geo_database.clone(),
        ..crate::census::publish(config)
    };
    let checks = publish.announcement(0).tags.into_iter();
    let smallest = publish.smallest();
    let relays = publish.relays.iter().map(|(url, _)| {
        let known = facts.as_ref().and_then(|facts| facts.limits.get(url));
        let limits = known.copied().unwrap_or_default();
        PublishRelay {
            url: url.shown(),
            max_event_tags: limits.max_event_tags,
            max_message_length: limits.max_message_length,
            gets_30166: limits.hold(&smallest),
        }
    });
    let announced = facts.as_ref().map(|facts| facts.announced);
    PublishPlan {
        key_file: config.publish.key_file.clone(),
        key_mode,
        key: npub_text(signer),
        served: super::served(config),
        relays: relays.collect(),
        smallest_tags: smallest.tags.len(),
        smallest_bytes: message_length(&smallest),
        report_every_s: FREQUENCY_S,
        relays_up: announced,
        reports_per_day: announced.map(|n| n.saturating_mul(86_400 / FREQUENCY_S.unsigned_abs())),
        checks: checks
            .filter(|tag| tag.first().is_some_and(|name| name == "c"))
            .filter_map(|tag| tag.into_iter().nth(1))
            .collect(),
        extended: publish.extended,
        name: publish.name,
        geohash_precision: census
            .geo_database
            .as_ref()
            .map(|_| census.geohash_precision),
        vantage_auto: config.publish.vantage == Vantage::Auto,
        vantage: match &config.publish.vantage {
            Vantage::Auto => facts.and_then(|facts| facts.vantage),
            Vantage::Cell(cell) => Some(cell.clone()),
            Vantage::Unsaid => None,
        }
        .filter(|cell| !cell.is_empty()),
    }
}
