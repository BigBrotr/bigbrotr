//! What a person who chooses a relay asks of it (docs/spec/api.md#relay-facts): the facts of the checks and those of the
//! statistics as one, for the relay document and for each item of the relay list.

use bigbrotr_core::doc::{
    DeclaredBy, DmWithoutAuth, MissingWord, Reach, RelayAccess, RelayKeeps, RelayState, RelayWrites,
};

use super::LookupError;
use super::collection::Collections;
use super::evidence::{self, Facts, Stated};
use super::registry::Registered;

/// The facts of one relay, none of an alias, which has no measurements.
#[derive(Default)]
pub(super) struct Choice {
    /// Its latest NIP-11 document.
    pub(super) stated: Option<Stated>,
    pub(super) access: Option<RelayAccess>,
    pub(super) writes: Option<RelayWrites>,
    pub(super) keeps: Option<RelayKeeps>,
    pub(super) declared_by: Option<DeclaredBy>,
    pub(super) dm_without_auth: Option<DmWithoutAuth>,
    pub(super) reach: Option<Reach>,
    /// The words of the fields above that are missing, but for `reach`, in their order.
    pub(super) missing: Vec<(String, MissingWord)>,
    pub(super) no_reach: Option<MissingWord>,
}

impl Choice {
    /// Those of the relay `r`, with the `facts` of its checks. Without `collections` nothing says what the statistics have.
    pub(super) fn of(
        r: &Registered,
        facts: Option<&Facts>,
        is_collected: bool,
        collections: Option<&Collections>,
    ) -> Result<Choice, LookupError> {
        if r.state == RelayState::Alias {
            return Ok(Choice {
                no_reach: collections.map(|_| MissingWord::NotMeasured),
                ..Choice::default()
            });
        }
        let stated = facts.map(Facts::stated).transpose()?.flatten();
        let writes = facts.map(Facts::writes).transpose()?.flatten();
        let mut out = Choice {
            access: evidence::access(facts, stated.as_ref(), r.auth_required),
            writes,
            ..Choice::default()
        };
        let mut missing: Vec<(&str, MissingWord)> = Vec::new();
        if out.access.is_none() {
            missing.push(("access", MissingWord::NotMeasured));
        }
        if out.writes.is_none() {
            missing.push(("writes", MissingWord::NotTested));
        }
        let mut keeps = RelayKeeps::default();
        if let Some(all) = collections {
            keeps = all.keeps.get(&r.id).cloned().unwrap_or_default();
            if keeps.audited_ms.is_none() {
                missing.push(("keeps.audited_ms", MissingWord::NotAudited));
            }
            match &all.declared_by {
                Ok(of) => out.declared_by = of.get(&r.id).or(all.no_author.as_ref()).cloned(),
                Err(why) => missing.push(("declared_by", *why)),
            }
            match &all.dm_without_auth {
                _ if !is_collected => {
                    missing.push(("dm_without_auth", MissingWord::NotCollected));
                }
                Ok(of) => out.dm_without_auth = of.get(&r.id).cloned(),
                Err(why) => missing.push(("dm_without_auth", *why)),
            }
            let reach = all.reach.as_ref().map(|of| of.get(&r.id).cloned());
            let reach = reach.map_err(|why| *why);
            match reach.and_then(|of| of.ok_or(MissingWord::NotMeasured)) {
                Ok(reach) => out.reach = Some(reach),
                Err(why) => out.no_reach = Some(why),
            }
        }
        keeps.declared = stated.as_ref().and_then(|s| s.retention.clone());
        out.keeps = Some(keeps);
        out.missing = missing
            .into_iter()
            .map(|(field, word)| (field.to_owned(), word))
            .collect();
        out.stated = stated;
        Ok(out)
    }
}
