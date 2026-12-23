//! What this build does with the file (docs/spec/config.md#config-check): the keys that it reads but does not apply
//! yet, each with the open issue that applies it. The file is read with the keys of `RELEASE`, while the roles apply
//! them one issue at a time; the issue that a mark names removes it.

/// Why this build does not apply a value of `key` that is not its default; `None` when it does what the row of
/// `config check` says.
pub(super) fn not_applied(key: &str) -> Option<&'static str> {
    match key {
        "collect.networks" => Some("collect and census open clearnet relays only (#756, #753)"),
        "collect.auth" => Some("collect answers no AUTH challenge (#756)"),
        "identity.nip05" => Some("the census of this build publishes nothing (#751)"),
        "census.geohash_precision"
        | "census.publish.enabled"
        | "census.publish.relays"
        | "census.publish.key_file"
        | "census.publish.extended" => Some("the census of this build publishes nothing (#751)"),
        "census.publish.vantage" => {
            Some("each round stores it, but the census of this build publishes nothing (#751)")
        }
        "collect.keep" => {
            Some("history of this build still fetches the months that keep removes (#2140)")
        }
        "rank.seeds" => Some("maintain of this build computes no ranking (#883)"),
        "rank.publish.enabled" => Some("maintain of this build signs no NIP-85 event (#882)"),
        "rank.publish.relays" => Some("the census of this build pushes no NIP-85 event (#895)"),
        "serve.access" => Some("serve of this build asks no reader for a token (#791)"),
        "serve.allowed_origins" => {
            Some("serve of this build answers no page of another origin (#791)")
        }
        "serve.trusted_proxies" => Some("serve of this build has no limit per address (#797)"),
        "identity.licence" => Some("the export of this build names no licence (#2397)"),
        _ => None,
    }
}
