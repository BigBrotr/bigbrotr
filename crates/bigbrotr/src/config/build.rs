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
        "census.directories" => Some("the census of this build reads no directory (#749)"),
        "census.write_probe" => Some("the census of this build writes no probe (#738)"),
        "census.geo_database" | "census.asn_database" => {
            Some("the census of this build checks no country and no network (#729)")
        }
        "census.geohash_precision"
        | "census.publish.enabled"
        | "census.publish.relays"
        | "census.publish.key_file"
        | "census.publish.extended"
        | "census.publish.vantage" => Some("the census of this build publishes nothing (#751)"),
        "collect.keep" => {
            Some("history of this build still fetches the months that keep removes (#2140)")
        }
        "serve.access" => Some("serve of this build asks no reader for a token (#791)"),
        "serve.allowed_origins" => {
            Some("serve of this build answers no page of another origin (#791)")
        }
        "serve.trusted_proxies" => Some("serve of this build has no limit per address (#797)"),
        "identity.licence" => Some("the export of this build names no licence (#2397)"),
        _ => None,
    }
}
