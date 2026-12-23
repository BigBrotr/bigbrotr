//! `[serve]` (docs/spec/config.md#serve): who may read, and through what. The values are `bigbrotr_serve::settings`.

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
pub(super) fn shown(serve: &Settings) -> [(&'static str, Value); 4] {
    let origins: Vec<&str> = serve.allowed_origins.iter().map(Origin::as_str).collect();
    let proxies: Vec<String> = serve.trusted_proxies.iter().map(Block::to_string).collect();
    let surfaces: Vec<&str> = serve.surfaces.iter().map(|s| s.as_str()).collect();
    [
        ("serve.access", json!(serve.access.as_str())),
        ("serve.allowed_origins", json!(origins)),
        ("serve.trusted_proxies", json!(proxies)),
        ("serve.surfaces", json!(surfaces)),
    ]
}

impl File {
    pub(super) fn access(&mut self, item: &Item<'_>) -> Option<Access> {
        match item.get_ref() {
            DeValue::String(s) if s == "private" => Some(Access::Private),
            DeValue::String(s) if s == "public" => Some(Access::Public),
            _ => {
                let message = format!(
                    "access = {}: write \"private\" (every request needs a token) or \"public\" (the pages and /v1 \
                     answer without one)",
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
            "[\"web\", \"api\"]",
            |text| match text {
                "web" => Ok(Surface::Web),
                "api" => Ok(Surface::Api),
                "relay" => Err((
                    "later-release",
                    "the relay interface comes with v0.9; write \"web\", \"api\" or both"
                        .to_owned(),
                )),
                _ => Err((
                    "surface",
                    "unknown surface; the surfaces are \"web\" and \"api\"".to_owned(),
                )),
            },
        )?;
        if read.is_empty() {
            let message = "surfaces = []: serve opens nothing; write \"web\", \"api\" or both, or remove the line";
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
