use bigbrotr_replay::{Config, Handle, Hostile, Rate, Refusal};

use crate::world::*;

/// `relays` normal replay relays, then one for each mode of `hostile`, with no stored event.
pub(crate) fn replay(relays: usize, hostile: Vec<Hostile>) -> Config {
    Config {
        corpus: Vec::new(),
        relays,
        rate: Rate::off(),
        hostile,
        classes: Vec::new(),
        served_log: None,
    }
}

/// An upgrade answered with HTTP `status` and no header.
pub(crate) fn http(status: u16) -> Hostile {
    http_after(status, None)
}

/// As `http`, with `Retry-After: <retry_after_s>`.
pub(crate) fn http_after(status: u16, retry_after_s: Option<u32>) -> Hostile {
    Hostile::Refuse(Refusal::Upgrade {
        status,
        retry_after_s,
        headers: Vec::new(),
    })
}

/// The URL of relay `i` of `net` under the host name `host`.
pub(crate) fn url(net: &Handle, i: usize, host: &str) -> String {
    format!("ws://{host}:{}", net.addr(i).port())
}

/// `(round, canary, status)` of each stored round.
pub(crate) async fn rounds(w: &World) -> Vec<(u32, String, String)> {
    w.db.clickhouse()
        .query("SELECT round, toString(canary), toString(status) FROM rounds ORDER BY round")
        .fetch_all()
        .await
        .unwrap()
}
