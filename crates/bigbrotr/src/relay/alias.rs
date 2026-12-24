//! `relay alias` (docs/spec/cli.md#relay): the user makes an address an alias of a relay, or a relay of its own again.
//! It writes the registry alone; the next day pass writes the version of the relay map that holds the decision
//! (docs/spec/data.md#canonical, trigger 4).

use bigbrotr_core::doc::RelayState;
use bigbrotr_core::shell_word;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_store::Store;
use bigbrotr_store::canon::{self, Decision, Refusal};
use bigbrotr_store::chain::Wall;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::lookup::{self, LookupError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{collect, refused};
use crate::cli::{Action, Confirm, Failure, Out, RelayAliasArgs, Style, relay_url};
use crate::config::Config;
use crate::login::User;
use crate::render::form::{thousands, word};
use crate::render::inert::{inert, inert_line};
use crate::render::screen::{Screen, WIDTH, words};

/// `bigbrotr.relay.alias/1`: the address after the decision, and the version of the relay map that holds it.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub(crate) struct AliasDoc {
    pub(crate) format: AliasFormat,
    pub(crate) ok: bool,
    pub(crate) url: String,
    /// The number of the relay.
    pub(crate) relay: u32,
    /// `alias` after `--of`, `active` after `--none`.
    pub(crate) state: RelayState,
    /// The state before the decision.
    pub(crate) was: RelayState,
    /// The relay that the address is an alias of; null after `--none`.
    pub(crate) alias_of: Option<String>,
    /// The version of the relay map that holds the decision.
    pub(crate) map_version: u32,
    /// False while no read applies that version: the next day pass writes it and loads it.
    pub(crate) map_loaded: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub(crate) enum AliasFormat {
    #[serde(rename = "bigbrotr.relay.alias/1")]
    V1,
}

/// The decision that the command writes.
struct Wanted {
    url: RelayUrl,
    /// `None`: a relay of its own again.
    target: Option<RelayUrl>,
}

/// `relay alias <url> --of <url>|--none`: after the address is typed on a terminal, or given by `--confirm`, the
/// decision is written; without the confirmation nothing is (exit 2). What the two URLs alone refuse is refused before
/// that, and on a terminal what the states of the two relays refuse is too.
pub(crate) fn command(args: &RelayAliasArgs, out: &Out) -> u8 {
    match run(args, out) {
        Ok(doc) => out.document(&doc, |style| text(&doc, style)),
        Err(code) => code,
    }
}

fn run(args: &RelayAliasArgs, out: &Out) -> Result<AliasDoc, u8> {
    let stop = |failure: Failure| failure.print(out);
    let wanted = Wanted {
        url: relay_url(&args.url).map_err(stop)?,
        target: (args.of.as_deref().map(relay_url).transpose()).map_err(stop)?,
    };
    if let Some(refusal) = (wanted.target.as_ref()).and_then(|to| canon::scope(&wanted.url, to)) {
        return Err(wanted.unchanged(refusal).print(out));
    }
    let command = wanted.command();
    let action = Action {
        title: "relay alias",
        effect: "changes what the counts say",
        command: &command,
        name: wanted.url.as_str(),
        also: Some(wanted.url.host()),
        asks: "the address",
    };
    if action.confirm(args.confirm.as_deref()).map_err(stop)? == Confirm::Ask {
        let question = crate::with_store(User::Reader, out, async |store| {
            wanted.question(&store).await
        })?;
        action.ask(out, |_| question).map_err(stop)?;
    }
    let (_, pg) = crate::engines(User::Reader, out)?;
    crate::with_store(User::Reader, out, async |store| {
        wanted.decide(&store, &pg).await
    })
}

impl Wanted {
    fn command(&self) -> String {
        let url = shell_word(self.url.as_str());
        match &self.target {
            Some(to) => format!(
                "bigbrotr relay alias {url} --of {}",
                shell_word(to.as_str())
            ),
            None => format!("bigbrotr relay alias {url} --none"),
        }
    }

    /// The lines above the prompt; the copies are the ones that `relay show` prints.
    async fn question(&self, store: &Store) -> Result<String, Failure> {
        let relay = async |url: &RelayUrl| {
            // Which relays collect reads says nothing of a state, so the file is not needed.
            let collect = collect(&Config::default());
            lookup::relay(store, url, &collect, crate::date::now_ms())
                .await
                .map_err(|e| refused(&e, Some(url)))
        };
        let address = relay(&self.url).await?;
        let to = match &self.target {
            Some(to) => Some(relay(to).await?),
            None => None,
        };
        if let Some(refusal) = canon::state(address.state, to.as_ref().map(|to| to.state)) {
            return Err(self.unchanged(refusal));
        }
        let (url, id) = (inert_line(self.url.as_str()), address.relay_id);
        let question = match to {
            Some(to) => {
                let of = inert_line(&to.url);
                format!(
                    "Make {url} (relay {id}, {}) an alias of {of} (relay {})?\nIts {} copies in all sessions stay in the \
                     record and count under {of} from the next relay map.\n",
                    word(&address.state),
                    to.relay_id,
                    thousands(address.received.total)
                )
            }
            None => format!(
                "Make {url} (relay {id}, alias of {}) a relay of its own again?\nIts copies stay in the record and count \
                 under {url} from the next relay map.\n",
                inert_line(address.alias_of.as_deref().unwrap_or_default())
            ),
        };
        let lines = question.lines().flat_map(|line| words(line, WIDTH));
        Ok(lines.map(|line| line + "\n").collect())
    }

    async fn decide(&self, store: &Store, pg: &str) -> Result<AliasDoc, Failure> {
        let failed = |e| Failure::store(&e);
        // Read before the decision: a ClickHouse that does not answer stops the command with nothing written.
        let loaded = canon::loaded(store).await.map_err(failed)?;
        let (newest, _) = canon::version(store).await.map_err(failed)?;
        let registry = Coordination::connect(pg).await.map_err(failed)?;
        let decision = match &self.target {
            Some(to) => canon::alias(&registry, &self.url, to, &Wall).await,
            None => canon::unalias(&registry, &self.url, &Wall).await,
        };
        let (relay, was) = match decision.map_err(failed)? {
            Decision::Written { relay, was } => (relay, was),
            Decision::Refused(refusal) => return Err(self.unchanged(refusal)),
            Decision::NoRelay(url) => return Err(refused(&LookupError::NoRelay, Some(&url))),
        };
        // A decision that takes back one that no version holds yet leaves the loaded map as it is.
        let map = canon::compute(&canon::registry(store).await.map_err(failed)?);
        let waits = !canon::diff(&loaded, &map).is_empty();
        Ok(AliasDoc {
            format: AliasFormat::V1,
            ok: true,
            url: self.url.as_str().to_owned(),
            relay: relay.0,
            state: match self.target {
                Some(_) => RelayState::Alias,
                None => RelayState::Active,
            },
            was,
            alias_of: self.target.as_ref().map(|to| to.as_str().to_owned()),
            map_version: newest.saturating_add(u32::from(waits)),
            map_loaded: !waits,
        })
    }

    /// Why nothing was changed, and what goes on.
    fn unchanged(&self, refusal: Refusal) -> Failure {
        let url = inert_line(self.url.as_str());
        let to = self.target.as_ref().map_or("", RelayUrl::as_str);
        let of = |command: &str, url: &str| format!("bigbrotr relay {command} {}", shell_word(url));
        let (title, detail, fix) = match refusal {
            Refusal::Same => (
                "an address is no alias of itself".to_owned(),
                "nothing was changed; name the relay that it is a copy of".to_owned(),
                of("show", self.url.as_str()),
            ),
            Refusal::Scope => (
                "an alias and its target are on one scheme, host and port".to_owned(),
                format!(
                    "{url} and {} are not, and not the ws and the wss address of one host; nothing was changed",
                    inert_line(to)
                ),
                of("show", self.url.as_str()),
            ),
            Refusal::Reversed => {
                let command = format!("{} --of {}", of("alias", to), shell_word(self.url.as_str()));
                (
                    format!("in a scheme pair the target is the wss address: {command}"),
                    "nothing was changed".to_owned(),
                    command,
                )
            }
            Refusal::TargetAlias => (
                "the target is an alias itself".to_owned(),
                format!(
                    "nothing was changed; the relay that {} is an alias of can be the target",
                    inert_line(to)
                ),
                of("show", to),
            ),
            Refusal::State(state) => {
                let (title, fix) = match (state, &self.target) {
                    (_, None) => ("the address is no alias", of("show", self.url.as_str())),
                    (RelayState::Alias, _) => (
                        "the address is an alias already",
                        format!("{} --none", of("alias", self.url.as_str())),
                    ),
                    _ => (
                        "only an active or a dormant relay becomes an alias",
                        of("unblock", self.url.as_str()),
                    ),
                };
                (
                    title.to_owned(),
                    format!("{url} is {}; nothing was changed", word(&state)),
                    fix,
                )
            }
        };
        Failure::usage(title, detail, vec![fix])
    }
}

fn text(doc: &AliasDoc, style: &Style) -> String {
    let mut s = Screen::new(style, 10);
    let url = inert_line(&doc.url);
    s.done(
        doc.ok,
        &match &doc.alias_of {
            Some(to) => format!("{url} is an alias of {} now", inert_line(to)),
            None => format!("{url} is a relay of its own again"),
        },
    );
    s.row("relay", &[vec![doc.relay.to_string(), word(&doc.state)]]);
    let map = if doc.map_loaded {
        "the counts say it already".to_owned()
    } else {
        "the counts say it from the next day pass".to_owned()
    };
    s.row(
        "counts",
        &[vec![map, format!("relay map version {}", doc.map_version)]],
    );
    if doc.alias_of.is_some() {
        s.whole(
            "undo",
            &inert(&format!(
                "bigbrotr relay alias {} --none",
                shell_word(&doc.url)
            )),
        );
    }
    s.end()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::render::screens::{PIPE, Reference};

    pub(crate) fn references() -> Vec<Reference> {
        let url = "wss://relay.example.com/inbox";
        let alias = AliasDoc {
            format: AliasFormat::V1,
            ok: true,
            url: url.into(),
            relay: 4_118,
            state: RelayState::Alias,
            was: RelayState::Active,
            alias_of: Some("wss://relay.example.com".into()),
            map_version: 12,
            map_loaded: false,
        };
        let largest = AliasDoc {
            url: format!("wss://{}.example.com/{}", "a".repeat(63), "b".repeat(180)),
            relay: u32::MAX,
            alias_of: Some(format!("wss://{}.example.com", "a".repeat(63))),
            map_version: u32::MAX,
            ..serde_json::from_value(serde_json::json!(&alias)).unwrap()
        };
        let own = AliasDoc {
            state: RelayState::Active,
            was: RelayState::Alias,
            alias_of: None,
            map_loaded: true,
            ..serde_json::from_value(serde_json::json!(&alias)).unwrap()
        };
        let typed = "bigbrotr relay alias wss://relay.example.com/inbox";
        let of = format!("{typed} --of wss://relay.example.com");
        vec![
            Reference::new("relay/alias", of, &alias, text),
            Reference::new(
                "relay/alias-largest",
                "bigbrotr relay alias",
                &largest,
                text,
            ),
            Reference::new("relay/alias-none", format!("{typed} --none"), &own, text),
        ]
    }

    // Property: the command that undoes an alias names the address whole, also the longest one. Source of truth:
    // docs/spec/cli.md#first-screen, rule 4.
    #[test]
    fn undo_names_the_whole_address() {
        let url = format!("wss://relay.example.com/{}", "b".repeat(2_000));
        let doc = AliasDoc {
            format: AliasFormat::V1,
            ok: true,
            url: url.clone(),
            relay: 4_118,
            state: RelayState::Alias,
            was: RelayState::Active,
            alias_of: Some("wss://relay.example.com".into()),
            map_version: 12,
            map_loaded: false,
        };
        let undo = format!("undo\tbigbrotr relay alias {url} --none\n");
        assert!(text(&doc, &PIPE).ends_with(&undo));
    }
}
