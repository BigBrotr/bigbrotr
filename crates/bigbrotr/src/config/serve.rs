//! `[serve]` (docs/spec/config.md#serve): who may read, and through what. The values are `bigbrotr_serve::settings`.

use bigbrotr_core::url::{self, RelayUrl, UrlError};
use bigbrotr_serve::settings::{Access, Block, NotABlock, NotAnOrigin, Origin, Settings, Surface};
use serde_json::{Value, json};
use toml::de::DeValue;

use super::{File, Item};

/// The warning of serve at its start and of `doctor` (docs/spec/cli.md#doctor).
pub(crate) const NO_PROXY: &str = "public mode without a proxy";

/// Nothing that the installation names stands in front of a public serve: no TLS, and no visitor address behind it.
/// `proxied`: the profile `proxy` is on.
pub(crate) fn public_without_proxy(serve: &Settings, proxied: bool) -> bool {
    serve.access == Access::Public && !proxied && serve.trusted_proxies.is_empty()
}

/// The values of a key of `[serve]` as `config check` prints them.
pub(super) fn shown(serve: &Settings) -> [(&'static str, Value); 5] {
    let origins: Vec<&str> = serve.allowed_origins.iter().map(Origin::as_str).collect();
    let proxies: Vec<String> = serve.trusted_proxies.iter().map(Block::to_string).collect();
    let surfaces: Vec<&str> = serve.surfaces.iter().map(|s| s.as_str()).collect();
    [
        ("serve.access", json!(serve.access.as_str())),
        ("serve.allowed_origins", json!(origins)),
        ("serve.trusted_proxies", json!(proxies)),
        ("serve.surfaces", json!(surfaces)),
        ("serve.url", json!(serve.url.as_ref().map(RelayUrl::as_str))),
    ]
}

impl File {
    pub(super) fn access(&mut self, item: &Item<'_>) -> Option<Access> {
        match item.get_ref() {
            DeValue::String(s) if s == "private" => Some(Access::Private),
            DeValue::String(s) if s == "public" => Some(Access::Public),
            _ => {
                let message = format!(
                    "access = {}: write \"private\" (every request needs a token) or \"public\" (the pages, /v1 and the \
                     archive relay answer without one)",
                    self.written(item)
                );
                self.error_at("serve.access", item.span().start, "access", message);
                None
            }
        }
    }

    pub(super) fn allowed_origins(&mut self, item: &Item<'_>) -> Option<Vec<Origin>> {
        self.texts("serve.allowed_origins", item, "[\"https://app.example.org\"]", |text| {
            text.parse().map_err(|why| {
                let why = match why {
                    NotAnOrigin::Wildcard => {
                        "one entry names one origin, and in public mode every origin reads without a token already; \
                         write"
                    }
                    NotAnOrigin::Form => "write the scheme, the host and a port that is not the default, no path:",
                };
                ("origin", format!("{why} \"https://app.example.org\""))
            })
        })
    }

    pub(super) fn trusted_proxies(&mut self, item: &Item<'_>) -> Option<Vec<Block>> {
        self.texts("serve.trusted_proxies", item, "[\"10.0.0.5\"]", |text| {
            text.parse().map_err(|why| {
                let why = match why {
                    NotABlock::Form => {
                        "write an IP address or a CIDR block, as \"10.0.0.5\" or \"172.20.0.0/16\""
                            .to_owned()
                    }
                    NotABlock::Everyone => {
                        "it trusts every address, so each client could name itself another one; \
                                            write the address of the proxy"
                            .to_owned()
                    }
                    NotABlock::HostBits(block) => {
                        format!("the address has bits after its prefix; write \"{block}\"")
                    }
                };
                ("proxy-address", why)
            })
        })
    }

    pub(super) fn surfaces(&mut self, item: &Item<'_>) -> Option<Vec<Surface>> {
        let read: Vec<Surface> = self.texts(
            "serve.surfaces",
            item,
            "[\"web\", \"api\", \"relay\"]",
            |text| {
                let of = Surface::ALL.into_iter().find(|s| s.as_str() == text);
                let why = "unknown surface; the surfaces are \"web\", \"api\" and \"relay\"";
                of.ok_or_else(|| ("surface", why.to_owned()))
            },
        )?;
        if read.is_empty() {
            let message = "surfaces = []: serve opens nothing; write one of \"web\", \"api\" and \"relay\", or remove the line";
            self.error_at(
                "serve.surfaces",
                item.span().start,
                "surface",
                message.into(),
            );
            return None;
        }
        // One order, so that the order of the file changes no file of a role.
        Some(
            Surface::ALL
                .into_iter()
                .filter(|s| read.contains(s))
                .collect(),
        )
    }

    /// The URL of the relay; an empty text is none.
    pub(super) fn serve_url(&mut self, item: &Item<'_>) -> Option<RelayUrl> {
        const KEY: &str = "serve.url";
        let written = self.written_relay(item);
        let fix = "write the URL at which clients reach the relay, as \"wss://observatory.example.org/relay\"";
        let read = match item.get_ref() {
            DeValue::String(text) if text.trim().is_empty() => return None,
            DeValue::String(text) => url::reference(text).map_err(|e| match e {
                UrlError::Userinfo => ("credentials", e.to_string()),
                _ => ("url-rules", e.to_string()),
            }),
            _ => Err(("type", "wrong type".to_owned())),
        };
        match read {
            Ok(url) => Some(url),
            Err((rule, why)) => {
                let message = format!("url = {written}: {why}; {fix}");
                self.error_at(KEY, item.span().start, rule, message);
                None
            }
        }
    }

    /// A public relay whose URL no line names (docs/spec/config.md#serve).
    pub(super) fn relay_without_url(&mut self, serve: &Settings) {
        let is_open = serve.surfaces.contains(&Surface::Relay);
        if self.reads(&["serve.access"])
            && serve.access == Access::Public
            && is_open
            && serve.url.is_none()
        {
            let message = format!(
                "the archive relay is public and has no url: a Nostr client cannot log in with its key, so nobody gets {} \
                 from it, this installation can collect from itself, and its relay list does not name it; write \
                 url = \"wss://…/relay\" in [serve], or leave \"relay\" out of surfaces",
                super::exposed::restricted_events()
            );
            self.warn("serve.access", "relay-url", message);
        }
    }

    /// A list of texts, read by `read`, which gives the rule and the end of the message of one that it refuses. A value
    /// that stands twice counts once. A refused text can be a URL with a token in its path, so it is shown as a relay
    /// is. `None`: an error was reported.
    fn texts<T: PartialEq>(
        &mut self,
        key: &str,
        item: &Item<'_>,
        example: &str,
        read: impl Fn(&str) -> Result<T, (&'static str, String)>,
    ) -> Option<Vec<T>> {
        let short = key.rsplit('.').next().unwrap_or(key);
        let DeValue::Array(list) = item.get_ref() else {
            let message = format!(
                "{short} = {}: wrong type; write a list, {short} = {example}",
                self.written_relay(item)
            );
            self.error_at(key, item.span().start, "type", message);
            return None;
        };
        let mut out: Vec<T> = Vec::new();
        let mut failed = false;
        for (i, entry) in list.iter().enumerate() {
            let value = match entry.get_ref() {
                DeValue::String(text) => read(text),
                _ => Err(("type", format!("wrong type; write {short} = {example}"))),
            };
            match value {
                Ok(value) if out.contains(&value) => {}
                Ok(value) => out.push(value),
                Err((rule, why)) => {
                    let message = format!("{short}[{i}] = {}: {why}", self.written_relay(entry));
                    let entry_key = format!("{key}[{i}]");
                    self.error_at(&entry_key, entry.span().start, rule, message);
                    failed = true;
                }
            }
        }
        (!failed).then_some(out)
    }
}
