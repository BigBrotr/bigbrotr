//! The reference screens of `relay`, `event`, `backup`, `restore`, `prune` and `rebuild`, and what their texts do that
//! no single screen shows: the pages of one table, a wider terminal, the row of a pipe. The documents of
//! docs/spec/api.md come from `crates/core/tests/golden/`, which the core tests hold equal to that page.
#![allow(clippy::unwrap_used)]

use std::num::NonZeroU64;

use bigbrotr_core::Method;
use bigbrotr_core::doc::{
    ChecksDoc, EventDoc, EventRelaysDoc, Health, HistoryState, Latest, Missing, MissingWord,
    Network, Presence, PresenceWord, RelayDoc, RelayScope, RelayState, RelaysDoc, RoleState,
    SessionsDoc,
};
use bigbrotr_core::relay_state::{Failing, NotAsked, Words};
use bigbrotr_jobs::io::refetch::{Action, KindPlan, RefetchDoc, RefetchFormat};
use bigbrotr_store::lookup::{Candidates, EventRelayFilter};
use bigbrotr_store::ops::OpsReport;
use bigbrotr_store::ops::backup::list::{ListDoc, Unreadable};
use bigbrotr_store::ops::backup::proof::Trust;
use bigbrotr_store::ops::doctor::{EngineState, Engines};
use bigbrotr_store::ops::page::Page;
use bigbrotr_store::ops::prune::{HeldDoc, ImportDoc, KindDoc, MarkedDoc, PruneDoc, PruneFormat};
use bigbrotr_store::ops::restore::{Damaged, PlanDoc, PlanFormat, Room};
use bigbrotr_store::pg::rows::marked_day::Locator;
use serde_json::{Value, json};

use super::event::event;
use super::examples::{
    backup_list, backups, candidates, checks, event_relays, every_relay, golden, relays, sessions,
    sockets, spec,
};
use super::form::Listing;
use super::prune::prune as prune_text;
use super::refetch::refetch;
use super::relay::relay;
use super::screens::{DETAIL, PIPE, Reference, TTY};
use super::status::{backup_part, relays_part, tests as of_status};
use super::{plan, prune_plan, prune_result};
use crate::cli::Style;
use crate::rebuild::{
    Dropped, Month, RebuildDoc, RebuildFormat, Statistics, Table, first_line, month_line,
    plan_text, rebuilt_text,
};
use crate::relay::RelayShown;

/// Each line with its spaces at the ends taken off and each run of spaces inside as one.
fn content(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

/// The reference screens of this file.
pub(super) fn references() -> Vec<Reference> {
    let mut all = relay_references();
    all.extend(event_references());
    all.extend(ops_references());
    all
}

/// What `refetch` plans, starts and stops, and the kinds that it finds nothing of.
fn refetches() -> [(&'static str, &'static str, RefetchDoc); 6] {
    let plan = |kind, from: &[&str], (events, no_holder), content_bytes| KindPlan {
        kind,
        level: "full".to_owned(),
        from: Some(from.iter().map(|l| (*l).to_owned()).collect()),
        events: Some(events),
        no_holder: Some(no_holder),
        content_bytes: Some(content_bytes),
    };
    let long = plan(30_023, &["lean"], (481_220, 2_317), 1_200_000_000);
    let notes = plan(1, &["lean", "meta"], (1, 1), 0);
    let profiles = plan(0, &[], (0, 0), 0);
    let stopped = KindPlan {
        from: None,
        events: None,
        no_holder: None,
        content_bytes: None,
        ..long.clone()
    };
    let doc = |action, kinds| RefetchDoc {
        format: RefetchFormat::V1,
        ok: true,
        action,
        // 2024-01-01
        since: (action != Action::Cancelled).then_some(1_704_067_200),
        kinds,
    };
    [
        (
            "refetch/dry-run",
            "bigbrotr refetch --kinds 30023 --since 2024-01 --dry-run",
            doc(Action::Planned, vec![long.clone()]),
        ),
        (
            "refetch/started",
            "bigbrotr refetch --kinds 30023 --since 2024-01",
            doc(Action::Started, vec![long.clone()]),
        ),
        (
            "refetch/kinds",
            "bigbrotr refetch --kinds 30023,1,0 --since 2024-01",
            doc(Action::Started, vec![long, notes, profiles]),
        ),
        (
            "refetch/none",
            "bigbrotr refetch --kinds 40-49 --since 2024-01",
            doc(Action::Started, Vec::new()),
        ),
        (
            "refetch/cancel",
            "bigbrotr refetch --cancel",
            doc(Action::Cancelled, vec![stopped]),
        ),
        (
            "refetch/cancel-none",
            "bigbrotr refetch --cancel",
            doc(Action::Cancelled, Vec::new()),
        ),
    ]
}

fn relay_references() -> Vec<Reference> {
    let list = "bigbrotr relay list";
    let show = "bigbrotr relay show wss://relay.example.com";
    let primal = "bigbrotr relay show wss://relay.primal.net";
    let far = far_url();
    let words = "a reason of many words ".repeat(12);

    let mut largest_list = relay_page(true);
    (largest_list.matching, largest_list.counts.collected) = (u64::MAX, u64::MAX);
    largest_list.items[0].url.clone_from(&far);
    largest_list.items[0].open_p50_ms = Some(u64::MAX);
    let mut largest = shown(golden("relay"));
    largest.now = Some(of_status::largest_relay_now());
    let largest_doc = &mut largest.relay;
    largest_doc.url.clone_from(&far);
    largest_doc.aliases = vec![far.clone(); 5];
    largest_doc.twin = Some(far.clone());
    (largest_doc.received.last_24h, largest_doc.received.total) = (u64::MAX, u64::MAX);
    let open = largest_doc.latest.open.as_mut().unwrap();
    (open.reason_text, open.reason) = (Some(words.clone()), Some("timeout".to_owned()));
    let asked = largest_doc.asked.as_mut().unwrap();
    (asked.connections, asked.requests, asked.history_bytes) = (u64::MAX, u64::MAX, u64::MAX);
    asked.refusals = ["429", "403", "503", "rate-limited", "notice_rate"]
        .map(|answer| (answer.to_owned(), 1_000_000_000_000))
        .into();
    let mut largest_sessions: SessionsDoc = golden("sessions");
    // A window to the second, and the longest status.
    largest_sessions.items[0].t_from += 1;
    largest_sessions.items[0].t_to += 1;
    (
        largest_sessions.items[0].id,
        largest_sessions.items[0].found,
    ) = (9_999_999_999, 9_999_999_999);
    let mut largest_checks: ChecksDoc = golden("checks");
    largest_checks.items[1].reason_text = Some(words);

    let show_far = format!("bigbrotr relay show {far}");
    vec![
        Reference::new("relay/list", list, &relay_page(true), relays),
        Reference::new(
            "relay/list-detail",
            format!("{list} -v"),
            &relay_page(true),
            relays,
        ),
        Reference::new("relay/list-largest", list, &largest_list, relays),
        Reference::new(
            "relay/list-empty",
            format!("{list} --health unknown"),
            &empty_page(),
            relays,
        ),
        Reference::new("relay/list-imported", list, &imported_page(), relays),
        Reference::new(
            "relay/list-imported-detail",
            format!("{list} -v"),
            &imported_page(),
            relays,
        ),
        Reference::new(
            "relay/list-down",
            format!("{list} --health down"),
            &down_page(),
            sockets,
        ),
        Reference::new(
            "relay/list-refused",
            format!("{list} --socket refused"),
            &refused_page(),
            sockets,
        ),
        Reference::new(
            "relay/list-candidates",
            format!("{list} --candidates --limit 2"),
            &candidates_page(),
            candidates,
        ),
        Reference::new("relay/show", show, &shown(golden("relay")), relay),
        Reference::new(
            "relay/show-detail",
            format!("{show} -v"),
            &shown(golden("relay")),
            relay,
        ),
        Reference::new("relay/show-largest", show_far, &largest, relay),
        Reference::new("relay/show-new", show, &new_relay(), relay),
        Reference::new("relay/show-imported", show, &imported_relay(), relay),
        Reference::new(
            "relay/show-no-collect",
            show,
            &left_relay(RoleState::Stale, 3_600),
            relay,
        ),
        Reference::new(
            "relay/show-late",
            show,
            &left_relay(RoleState::Late, 47),
            relay,
        ),
        Reference::new("relay/show-cdn", show, &cdn_relay(), relay),
        Reference::new("relay/show-unblocked", show, &unblocked_relay(), relay),
        Reference::new("relay/show-down", show, &down_relay(), relay),
        Reference::new(
            "relay/show-spent",
            format!("{show} -v"),
            &spent_relay(),
            relay,
        ),
        Reference::new("relay/show-paused", show, &refused_relay("paused"), relay),
        Reference::new(
            "relay/show-blocked",
            show,
            &refused_relay("bot_protection"),
            relay,
        ),
        Reference::new("relay/show-closed", show, &closed_relay(), relay),
        Reference::new(
            "relay/show-alias",
            "bigbrotr relay show wss://relay.example.com/inbox",
            &alias(),
            relay,
        ),
        Reference::new("relay/show-login", show, &login_relay(false), relay),
        Reference::new("relay/show-login-refused", show, &login_relay(true), relay),
        Reference::new("relay/show-login-clock", show, &unsigned_relay(), relay),
        Reference::new("relay/show-limited", show, &limited_relay(), relay),
        Reference::new(
            "relay/show-dormant",
            "bigbrotr relay show wss://gone.example.com",
            &dormant_relay(),
            relay,
        ),
        Reference::new(
            "relay/sessions",
            format!("{primal} --sessions --limit 2"),
            &golden::<SessionsDoc>("sessions"),
            sessions,
        ),
        Reference::new(
            "relay/sessions-largest",
            format!("{primal} --sessions --limit 2"),
            &largest_sessions,
            sessions,
        ),
        Reference::new(
            "relay/checks",
            format!("{primal} --checks --type open --since 30d --limit 2"),
            &golden::<ChecksDoc>("checks"),
            checks,
        ),
        Reference::new(
            "relay/checks-largest",
            format!("{primal} --checks --type open --since 30d --limit 2"),
            &largest_checks,
            checks,
        ),
    ]
}

/// A URL of 200 characters.
fn far_url() -> String {
    format!("wss://relay.example.org/{}", "a".repeat(176))
}

/// `relay list` with a filter that no relay meets.
fn empty_page() -> RelaysDoc {
    let mut page = relay_page(true);
    (page.matching, page.next) = (0, None);
    page.items.clear();
    page
}

/// A relay that asked for a login each time that it was read, and has a session open; `auth`: collect answers it.
fn login_relay(auth: bool) -> RelayShown {
    let mut relay: Value = golden("relay");
    relay["health"] = "unknown".into();
    relay["refused"]["by"] = json!({ "login": 9, "rate": 0, "payment": 1, "blocked": 0 });
    relay["refused"]["login_ms"] = (READ_AT - 12 * MINUTE).into();
    relay["access"] = json!({ "asks": ["auth"], "stated": [], "seen": ["auth"] });
    relay["received"] = json!({ "last_24h": 0, "total": 0, "rejected": 0,
        "announced": { "last_24h": 0, "total": 0 }, "open_sessions": 1 });
    RelayShown {
        auth,
        ..shown(serde_json::from_value(relay).unwrap())
    }
}

/// `login_relay` while the clock of the host is wrong, so collect signs nothing.
fn unsigned_relay() -> RelayShown {
    let mut relay = login_relay(true);
    if let Some(collect) = &mut relay.collect {
        collect.auth_clock_off_s = Some(95);
    }
    relay
}

/// A relay that refuses this installation, with a failed check, an alert and the answer of its refusal.
fn refused_relay(words: &str) -> RelayShown {
    let mut relay: Value = golden("relay");
    relay["alerts"] =
        json!([{ "name": "CertExpiry", "since_ms": 1_796_400_000_000_i64, "value": "in 9 days" }]);
    relay["latest"]["open"]["status"] = "fail".into();
    relay["latest"]["open"]["reason"] = "timeout".into();
    relay["latest"]["open"]["reason_text"] = "no TCP connect in 10 s".into();
    relay["limited"] = json!({
        "last": "24h", "count": 1, "answer": { "reason": "timeout", "http_status": null, "retry_after": null }
    });
    relay["refused"] = json!({
        "last": "7d", "count": 3, "by": { "login": 0, "rate": 3, "payment": 0, "blocked": 0 }, "login_ms": null,
        "last_ms": READ_AT - 12 * MINUTE, "paused_until_ms": READ_AT + 48 * MINUTE,
        "since_ms": READ_AT - 160 * MINUTE, "words": words,
        "answer": { "blocked": false, "http_status": 429, "retry_after": "600", "server": "nginx", "cf_mitigated": "challenge",
                    "via": "1.1 proxy" }
    });
    relay["live"]["socket"] = "refused".into();
    relay["asked"]["refusals"] = json!({ "429": 2, "notice_slow": 1 });
    shown(serde_json::from_value(relay).unwrap())
}

/// A relay that closes each read of this installation with `blocked:`, for longer than 7 days.
fn closed_relay() -> RelayShown {
    let mut relay = refused_relay("refuses_daily");
    let refused = &mut relay.relay.refused;
    refused.since_ms = Some(READ_AT - 9 * 24 * 60 * MINUTE);
    (refused.by.rate, refused.by.blocked) = (0, 3);
    let answer = json!({ "blocked": true });
    refused.answer = Some(serde_json::from_value(answer).unwrap());
    relay
}

/// `relay` with what collect does with it now.
fn shown(relay: RelayDoc) -> RelayShown {
    let now = relay.live.as_ref().map(|_| of_status::relay_now());
    let collect = relay.live.as_ref().map(|_| of_status::collect_now());
    RelayShown {
        relay,
        now,
        collect,
        auth: false,
    }
}

/// A relay behind a CDN that asks for a login in its answers alone, keeps no test event and serves direct messages.
fn cdn_relay() -> RelayShown {
    let mut relay: Value = golden("relay");
    relay["latest"]["open"]["cdn"] = "cloudflare".into();
    relay["latest"]["net"] = json!({ "at_ms": READ_AT, "status": "ok", "ip": "203.0.113.45", "asn": 13335,
        "as_org": "Cloudflare", "prefix": "203.0.113.0/24", "edge": true });
    relay["latest"]["ssl"] = json!({ "at_ms": READ_AT, "status": "fail", "reason": "tls", "verify": "expired",
        "not_after_ms": 1_796_000_000_000_i64, "issuer": "Let's Encrypt" });
    relay["latest"]["nip11"]["conformance_errors"] = json!(["cors", "type:supported_nips"]);
    relay["latest"]["nip11"]["declared_nips"] = Value::Null;
    relay["latest"]["dns"]["aaaa"] = json!(["2001:db8::45"]);
    relay["access"] =
        json!({ "asks": ["auth", "payment"], "stated": ["payment"], "seen": ["auth"] });
    relay["writes"] =
        json!({ "word": "gone", "age_s": 86_400, "reason": null, "at_ms": READ_AT - 60 * MINUTE });
    relay["dm_without_auth"] = json!({ "last": "30d", "events": 12, "as_of": "2026-12-08" });
    let kept = |kind: u16, days: u64| json!({ "kind": kind, "horizon_s": days * 86_400, "observed_ms": 1_796_771_000_000_i64 });
    relay["keeps"]["kinds"] = json!([kept(1, 7), kept(7, 30)]);
    relay["missing"] = json!({});
    shown(serde_json::from_value(relay).unwrap())
}

/// A relay that a user unblocked, before anything checked it again.
fn unblocked_relay() -> RelayShown {
    let mut relay: Value = golden("relay");
    relay["health"] = "unknown".into();
    relay["state_reason"] = "relay-unblock".into();
    relay["latest"]["net"] = json!({ "at_ms": READ_AT, "status": "ok", "ip": "203.0.113.45", "asn": 64500,
        "as_org": "Example Hosting", "prefix": "203.0.113.0/24", "edge": false });
    relay["latest"]["geo"] = json!({ "at_ms": READ_AT, "status": "ok", "ip": "203.0.113.45", "country": "DE", "cdn": null });
    relay["writes"] = json!({ "word": "refused", "age_s": null, "reason": "blocked", "at_ms": READ_AT - 60 * MINUTE });
    relay["missing"] = json!({});
    shown(serde_json::from_value(relay).unwrap())
}

/// The first hour of a relay: no check, no audit, no session and no row of collect.
fn new_relay() -> RelayShown {
    let mut doc: RelayDoc = golden("relay");
    doc.health = Some(Health::Unknown);
    doc.class = None;
    doc.aliases.clear();
    doc.twin = None;
    let live = doc.live.as_mut().unwrap();
    "probe".clone_into(&mut live.socket);
    (live.sockets.live, live.sockets.history) = (0, 0);
    (live.session, live.since_ms) = (None, None);
    let r = &mut doc.received;
    (r.last_24h, r.total) = (0, 0);
    (r.announced.last_24h, r.announced.total) = (0, 0);
    doc.asked = None;
    let l = &mut doc.latency;
    (l.checks, l.open_p50_ms, l.read_p50_ms) = (0, None, None);
    let o = &mut doc.open_success;
    (o.ok, o.limited, o.refused, o.unknown, o.attempted) = (0, 0, 0, 0, 0);
    doc.collection = None;
    doc.latest = Latest::default();
    (doc.access, doc.writes, doc.keeps) = (None, None, None);
    (doc.declared_by, doc.dm_without_auth, doc.reach) = (None, None, None);
    doc.missing = Missing(
        [
            ("access", MissingWord::NotMeasured),
            ("writes", MissingWord::NotTested),
            ("keeps", MissingWord::NotAudited),
            ("declared_by", MissingWord::NotYet),
        ]
        .map(|(path, word)| (path.to_owned(), word))
        .into(),
    );
    RelayShown {
        relay: doc,
        now: None,
        collect: Some(of_status::collect_now()),
        auth: false,
    }
}

/// A relay that an import brought, on an installation where no collect and no census runs.
fn imported_relay() -> RelayShown {
    let mut of = new_relay();
    let doc = &mut of.relay;
    (doc.state, doc.health) = (RelayState::Dormant, None);
    "import:1".clone_into(&mut doc.state_reason);
    doc.not_asked = Some(NotAsked::Imported);
    "import:1".clone_into(&mut doc.discovered.source);
    (doc.collected, doc.live, doc.page) = (false, None, None);
    doc.missing = Missing(
        ["access", "writes", "keeps", "declared_by"]
            .map(|path| (path.to_owned(), MissingWord::NotCollected))
            .into(),
    );
    of.collect = None;
    of
}

/// The list of a record that only imports: each relay by the events that the record has of it. One is on a network that
/// the installation does not ask.
fn imported_page() -> RelaysDoc {
    let mut page = relay_page(false);
    (page.scope, page.matching, page.next) = (RelayScope::Known, 19_286, None);
    let c = &mut page.counts;
    (c.collected, c.known, c.candidates, c.aliases) = (0, 19_286, 0, 0);
    (c.paused, c.refusing) = (0, 0);
    let a = &mut c.addresses;
    (a.collected, a.collected_cdn) = (Some(0), Some(0));
    (a.known, a.known_cdn) = (None, None);
    page.items.truncate(3);
    for (item, events) in page.items.iter_mut().zip([18_204_118, 16_912_005, 2_204]) {
        item.events = Some(Some(events));
        (item.state, item.health) = (RelayState::Dormant, None);
        "import:1".clone_into(&mut item.state_reason);
        item.not_asked = Some(NotAsked::Imported);
        item.collected = false;
        (item.class, item.open_p50_ms, item.last_check_ms) = (None, None, None);
        let words = ["access", "writes", "keeps", "declared_by"];
        item.missing = Missing(
            words
                .map(|path| (path.to_owned(), MissingWord::NotCollected))
                .into(),
        );
    }
    let last = page.items.last_mut().unwrap();
    last.url = format!("ws://{}.onion", "b4voatfe".repeat(7));
    (last.network, last.not_asked) = (Network::Tor, Some(NotAsked::NetworkOff));
    page
}

/// A relay of a collect that is in `state` and gave its last tick `age_s` ago; `chain` holds a late one.
fn left_relay(state: RoleState, age_s: u64) -> RelayShown {
    let mut doc = shown(golden("relay"));
    let collect = doc.collect.as_mut().unwrap();
    (collect.state, collect.heartbeat_age_s) = (state, age_s);
    collect.held_by = (state == RoleState::Late).then(|| "chain".to_owned());
    let history = doc
        .relay
        .collection
        .as_mut()
        .and_then(|c| c.history.as_mut());
    let reach = &mut history.unwrap().reach;
    let age_ms = i64::try_from(age_s * 1_000).unwrap();
    (reach.state, reach.state_ms) = (Some(HistoryState::Stopped), Some(READ_AT - age_ms));
    doc
}

/// A relay that gives no connection.
fn down_relay() -> RelayShown {
    let mut relay: Value = golden("relay");
    relay["health"] = "down".into();
    relay["down_since_ms"] = (READ_AT - 30 * MINUTE).into();
    relay["seen_up_by"] = 3.into();
    relay["latest"]["open"]["status"] = "fail".into();
    relay["latest"]["open"]["reason"] = "timeout".into();
    relay["latest"]["open"]["reason_text"] = "no TCP connect in 10 s".into();
    relay["latest"]["read"] = Value::Null;
    relay["live"] = json!({
        "socket": "backoff", "sockets": { "live": 0, "history": 0 }, "session": null, "since_ms": null
    });
    let mut doc = shown(serde_json::from_value(relay).unwrap());
    let now = doc.now.as_mut().unwrap();
    (now.attempts, now.live_rate) = (4, None);
    now.next_attempt_ms = Some(READ_AT + 3 * MINUTE);
    now.last_error = Some("timeout: no TCP connect in 10 s".to_owned());
    doc
}

/// A relay whose live socket waits for a new connection: its 12 are used, those of its host are not.
fn spent_relay() -> RelayShown {
    let mut relay: Value = golden("relay");
    relay["live"] = json!({
        "socket": "spent", "sockets": { "live": 0, "history": 0 }, "session": null, "since_ms": null
    });
    let mut doc = shown(serde_json::from_value(relay).unwrap());
    let now = doc.now.as_mut().unwrap();
    (now.attempts, now.live_rate) = (1, None);
    now.next_attempt_ms = Some(READ_AT + 3 * MINUTE);
    (
        now.host.relay_connections_left,
        now.host.host_connections_left,
    ) = (0, Some(41));
    now.host.next_connection_ms = now.next_attempt_ms;
    doc
}

/// Another address of a relay.
fn alias() -> RelayShown {
    let mut doc: RelayDoc = golden("relay");
    doc.url = "wss://relay.example.com/inbox".to_owned();
    (doc.state, doc.alias_of, doc.alias_at_ms) = (
        RelayState::Alias,
        Some("wss://relay.example.com".to_owned()),
        Some(READ_AT - 9 * 1_440 * MINUTE),
    );
    (doc.class, doc.live, doc.pace) = (None, None, None);
    doc.asked = None;
    doc.aliases.clear();
    shown(doc)
}

/// A relay on a host with many, some of whose rounds the host answered with a limit, and that collect reads with no live place.
fn limited_relay() -> RelayShown {
    let mut relay: Value = golden("relay");
    relay["live"] = json!({
        "socket": "revisit", "no_live": "address_cap", "sockets": { "live": 0, "history": 1 },
        "session": null, "since_ms": null
    });
    relay["limited"] = json!({
        "last": "24h", "count": 12, "answer": { "reason": "http", "http_status": 503, "retry_after": "120" }
    });
    relay["failing"] = json!({ "failed": 2, "checks": 3, "since_ms": READ_AT - 90 * MINUTE });
    relay["pace"] = json!({
        "interval_s": 27_000, "base_interval_s": 1800, "stretched": true, "host": "relay.example.com",
        "host_active_relays": 40, "host_ceiling_per_h": 10
    });
    let history = &mut relay["collection"]["history"];
    history["state"] = "done".into();
    (history["t_from"], history["uncovered_s"]) = (0.into(), 0.into());
    let mut doc = shown(serde_json::from_value(relay).unwrap());
    let now = doc.now.as_mut().unwrap();
    // It has no live subscription.
    (now.live_rate, now.live_filter) = (Some(0.0), None);
    doc
}

/// A relay that refused every address for 30 days.
fn dormant_relay() -> RelayShown {
    let mut doc: RelayDoc = golden("relay");
    doc.url = "wss://gone.example.com".to_owned();
    (doc.health, doc.state) = (Some(Health::Down), RelayState::Dormant);
    doc.refused.words = Some(Words::Refuses);
    doc.state_reason = "refused-30d".to_owned();
    doc.refused.since_ms = Some(1_790_899_200_000);
    doc.refused.answer = Some(serde_json::from_value(json!({ "blocked": false })).unwrap());
    doc.live = None;
    if let Some(history) = doc.collection.as_mut().and_then(|c| c.history.as_mut()) {
        (history.reach.state, history.reach.state_ms) = (None, None);
    }
    shown(doc)
}

fn event_references() -> Vec<Reference> {
    let both =
        |(doc, page): &(EventDoc, EventRelaysDoc), style: &Style| event(doc, &page.items, style);
    let attic = "bigbrotr event a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18";
    let of_api = "bigbrotr event 9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b";
    let author = "52f22665a60c12d289185d950ee8813609166f6b113d178d6c0fd3901ff239a1";
    let far = far_url();

    let (mut largest, mut largest_page) = attic_event();
    largest.event.kind = 30_023;
    let tag = |n: usize| vec!["d".to_owned(), format!("{n}{}", "x".repeat(300))];
    largest.event.tags = Some((0..40).map(tag).collect());
    largest.event.content = Some("a reason of many words ".repeat(12));
    largest.verified.sig = false;
    // The counts of a presence and of the write relays add up.
    let n = 1_000_000_000_000_u64;
    let causes = [
        120_000_000_001,
        130_000_000_002,
        140_000_000_003,
        150_000_000_004_u64,
    ];
    let counts = json!({ "relays": 6 * n + 51, "served": 40, "announced": 11, "absent": n, "gone": n,
        "unknown": 5 * n,
        "gone_by_cause": { "retention": n - causes.iter().sum::<u64>(), "superseded": causes[0], "deleted": causes[1],
            "expired": causes[2], "unexplained": causes[3] },
        "unknown_by_reason": { "not_asked": n, "refused": n, "not_provable": n, "restricted_kind": n, "removed": n } });
    let write = json!({ "relay_list": "5c1e88a0…a0b2", "list_created_at": 1_809_252_900_u64, "declared": 120,
        "served": 70, "announced": 30, "absent": 15, "unknown": 5 });
    largest.write_relays = serde_json::from_value(write).unwrap();
    largest.presence.as_mut().unwrap().counts = serde_json::from_value(counts).unwrap();
    largest_page.items[0].relay.clone_from(&far);
    let mut largest_proofs = every_relay(&far);
    largest_proofs["items"][0]["relay"] = json!(far);
    let read = |page: Value| -> EventRelaysDoc { serde_json::from_value(page).unwrap() };

    vec![
        Reference::new("event/event", attic, &attic_event(), both),
        Reference::new("event/deleted", attic, &deleted_event(), both),
        Reference::new("event/imported", attic, &event_of_an_import(0), both),
        Reference::new("event/imported-relays", attic, &event_of_an_import(2), both),
        Reference::new(
            "event/scan",
            format!("{attic} --scan --since 2027-05-14"),
            &scanned_event(),
            both,
        ),
        Reference::new(
            "event/coordinate",
            format!("bigbrotr event 30023:{author}:attic-log"),
            &attic_log(),
            both,
        ),
        Reference::new(
            "event/every-presence",
            of_api,
            &(
                golden::<EventDoc>("event"),
                read(every_relay("wss://www.nos.lol")),
            ),
            both,
        ),
        Reference::new(
            "event/largest",
            format!("bigbrotr event 30023:{author}:0"),
            &(largest, largest_page),
            both,
        ),
        Reference::new(
            "event/relays",
            format!("{of_api} --relays"),
            &read(every_relay("wss://www.nos.lol")),
            event_relays,
        ),
        Reference::new(
            "event/relays-absent",
            format!("{of_api} --relays --presence absent --limit 2"),
            &absent_relays(),
            event_relays,
        ),
        Reference::new(
            "event/relays-largest",
            format!("{of_api} --relays"),
            &read(largest_proofs),
            event_relays,
        ),
    ]
}

/// The first event where an import brought it and collect has read no relay: only the first `named` relays, those that
/// the import names, have a word.
fn event_of_an_import(named: usize) -> (EventDoc, EventRelaysDoc) {
    let (mut doc, mut page) = attic_event();
    let counts: Presence = serde_json::from_value(json!({
        "relays": named, "served": named, "announced": 0, "absent": 0, "gone": 0, "unknown": 0,
        "gone_by_cause": { "retention": 0, "superseded": 0, "deleted": 0, "expired": 0, "unexplained": 0 },
        "unknown_by_reason": { "not_asked": 0, "refused": 0, "not_provable": 0, "restricted_kind": 0, "removed": 0 }
    }))
    .unwrap();
    doc.presence.as_mut().unwrap().counts = counts.clone();
    doc.write_relays = None;
    page.presence = Some(counts);
    page.items.truncate(named);
    for seen in page.items.iter_mut().flat_map(|item| &mut item.sightings) {
        (seen.method, seen.import_id) = (Method::Import, Some(1));
        (seen.delay_ms, seen.session) = (None, None);
    }
    (doc, page)
}

/// The first event as the current of three versions of one coordinate.
fn attic_log() -> (EventDoc, EventRelaysDoc) {
    let (mut doc, page) = attic_event();
    doc.event.kind = 30_023;
    doc.event.tags = Some(vec![vec!["d".into(), "attic-log".into()]]);
    doc.versions = NonZeroU64::new(3);
    (doc, page)
}

/// The absent items of docs/spec/api.md#res-event-relays as a page.
fn absent_relays() -> EventRelaysDoc {
    let mut page: Value = golden("event_relays");
    let items = page["items"].as_array_mut().unwrap();
    items.retain(|i| i["presence"] == "absent");
    assert_eq!(items.len(), 2);
    // The cursor of the last of the two: `{"k": [null, <its URL>], "f": <the hash of the filter>}`
    // (docs/spec/api.md#pagination).
    page["next"] =
        "eyJrIjpbbnVsbCwid3NzOi8vYXRsYXMubm9zdHIubGFuZCJdLCJmIjoiM2YxYzhhNmU1MmQ5MGI0NyJ9".into();
    serde_json::from_value(page).unwrap()
}

fn ops_references() -> Vec<Reference> {
    let list = "bigbrotr backup list";
    let backups_doc: ListDoc = serde_json::from_value(backup_list()).unwrap();
    let mut checked = backups_doc.clone();
    let [newest, older] = &mut checked.items[..] else {
        panic!("{checked:?}");
    };
    (newest.trust, newest.take, newest.proven) = (Trust::NotProven, true, 0);
    newest.damaged.clear();
    (older.trust, older.take, older.proven) = (Trust::Proven, false, older.parts);
    // The first of the two is of a clock that was ahead: the other one was made after it.
    let mut later = checked.clone();
    (later.items[0].id, later.ahead) = ("2028-06-20T0911Z".to_owned(), 1);
    (later.items[0].take, later.items[1].take) = (false, true);
    // On a host whose clock is behind, the times of all are later.
    let mut behind = checked.clone();
    behind.ahead = 2;
    let mut unread = checked.clone();
    unread.items[1].take = true;
    unread.items.remove(0);
    unread.unreadable = [
        ("2027-05-16T0911Z", None),
        ("2027-05-14T0911Z", Some("0.2.0")),
    ]
    .map(|(id, build)| Unreadable {
        id: id.to_owned(),
        bigbrotr: build.map(str::to_owned),
    })
    .to_vec();
    let mut no_backup = backups_doc.clone();
    no_backup.items.clear();
    let prune = |name, typed: &str, question: &'static str, doc: PruneDoc| {
        let doc = OpsReport::Prune(Box::new(doc));
        Reference::dialog(
            name,
            typed,
            prune_plan(&doc, &TTY) + question + &prune_result(&doc, &TTY),
        )
    };
    let kinds = "Type the kinds to confirm: 4,1059\n";
    let marked = "Type the word marked to confirm: marked\n";
    let mut all = vec![
        Reference::new("backup/list", list, &backups_doc, backups),
        Reference::new("backup/list-proven", list, &checked, backups),
        Reference::new("backup/list-later", list, &later, backups),
        Reference::new("backup/list-behind", list, &behind, backups),
        Reference::new("backup/list-unreadable", list, &unread, backups),
        Reference::new("backup/list-empty", list, &no_backup, backups),
        Reference::fixed(
            "restore/dry-run",
            "bigbrotr restore pre-0.5.0 --dry-run",
            |style| plan::restore(&restore_plan(), style),
        ),
        Reference::fixed(
            "restore/dry-run-damaged",
            "bigbrotr restore pre-0.5.0 --dry-run",
            |style| plan::restore(&damaged_plan(), style),
        ),
        prune(
            "prune/kinds-lean",
            "bigbrotr prune --kinds 4,1059 --to lean",
            kinds,
            pruned_kinds("lean"),
        ),
        prune(
            "prune/kinds-meta",
            "bigbrotr prune --kinds 4,1059 --to meta",
            kinds,
            pruned_kinds("meta"),
        ),
        prune(
            "prune/marked-lean",
            "bigbrotr prune --marked --to lean",
            marked,
            pruned_marked("lean"),
        ),
        prune(
            "prune/marked-meta",
            "bigbrotr prune --marked --to meta",
            marked,
            pruned_marked("meta"),
        ),
        Reference::new(
            "prune/marked-confirmed",
            "bigbrotr prune --marked --to lean --confirm=marked",
            &pruned_marked("lean"),
            prune_text,
        ),
        Reference::new(
            "prune/marked-none",
            "bigbrotr prune --marked --to lean --confirm=marked",
            &PruneDoc {
                marked: Some(MarkedDoc::default()),
                months: Vec::new(),
                events: Some(0),
                rows: 0,
                free_bytes: None,
                ..pruned_marked("lean")
            },
            prune_text,
        ),
        prune(
            "prune/import",
            "bigbrotr prune --import 2",
            "Type the import number to confirm: 2\n",
            pruned_import(),
        ),
        Reference::new(
            "prune/kinds-confirmed",
            "bigbrotr prune --kinds 4,1059 --to lean --confirm=4,1059",
            &pruned_kinds("lean"),
            prune_text,
        ),
        Reference::new(
            "prune/import-kept",
            "bigbrotr prune --import 2 --confirm=2",
            &pruned_import_kept(),
            prune_text,
        ),
    ];
    for (name, typed, doc) in refetches() {
        all.push(Reference::new(name, typed, &doc, refetch));
    }
    for (name, doc) in [
        ("rebuild/statistics", rebuilt_statistics()),
        ("rebuild/locator", rebuilt_locator()),
    ] {
        all.push(Reference::fixed(
            name,
            format!("bigbrotr rebuild {}", doc.table),
            move |style| rebuild(&doc, style),
        ));
    }
    for (name, table, plan) in drop_plans() {
        let typed = format!("bigbrotr rebuild {table} --drop-removed --dry-run");
        all.push(Reference::fixed(name, typed, move |style| {
            plan_text(table, &plan, style) + "dry run: nothing was changed\n"
        }));
    }
    all
}

/// One row of `relay list` as an item of `bigbrotr.relays/1`; `seen` is the value of
/// `events_30d` and the share of `seen_on_no_other` (v0.4), `None` before v0.4.
fn relay_item(
    url: &str,
    health: &str,
    class: Option<&str>,
    rtt: Option<u64>,
    seen: Option<(u64, Option<f64>)>,
) -> Value {
    let no_other = seen.and_then(|(_, share)| share).map(|share| {
        json!({ "month": "2026-11", "as_of": "2026-12-09", "events": 0, "share": share,
                "declared": { "yes": 0, "no": 0, "unknown": 0 },
                "relays_covered": 1294, "relays_collected": 1482, "weighted_share": 0.91, "low_coverage": false })
    });
    json!({
        "relay": url, "network": "clearnet", "state": "active", "state_reason": "validated", "health": health,
        "down_since_ms": null, "failing": null, "collected": true, "live": null, "class": class, "software": null, "version": null, "declared_nips": null,
        "tested_nips": [], "open_p50_ms": rtt, "last_check_ms": 1_796_812_800_000_i64, "last_check_reason": null,
        "country": null, "cdn": null, "events_30d": seen.map(|(n, _)| n), "seen_on_no_other": no_other,
        "removals": null, "history": null, "reach": null, "missing": {},
        "links": { "self": "/v1/relays/x" }
    })
}

/// What a person who chooses a relay asks of it, on the first relays of a page: every fact there, a relay that asks for a
/// login and refuses, one that sells its writes and keeps by kind; the others were not measured.
fn facts(items: &mut [Value]) {
    let asks = |asks: Value| json!({ "asks": asks, "stated": asks, "seen": asks });
    let written = |word: &str, age: Option<u64>| json!({ "word": word, "age_s": age, "reason": null, "at_ms": 1_796_770_800_000_i64 });
    let declared = |authors: u64, share: Option<f64>| json!({ "authors": authors, "events_share": share, "as_of": "2026-12-08" });
    let kept = |kind: u16, days: u64| json!({ "kind": kind, "horizon_s": days * 86_400, "observed_ms": 1_796_771_000_000_i64 });
    let known = [
        json!({ "access": asks(json!([])), "writes": written("kept", Some(86_412)),
                "keeps": { "audited_ms": 1_796_771_000_000_i64, "horizon_s": 7_776_000, "observed_ms": null,
                           "kinds": [kept(7, 30)], "declared": [{ "time": 31_536_000 }] },
                "declared_by": declared(41_207, Some(0.64)) }),
        json!({ "access": asks(json!(["auth"])), "writes": written("refused", None),
                "keeps": { "audited_ms": 1_796_771_000_000_i64, "horizon_s": null, "observed_ms": null,
                           "kinds": [kept(1, 7), kept(7, 30)], "declared": null },
                "declared_by": declared(1, None),
                "dm_without_auth": { "last": "30d", "events": 1_204, "as_of": "2026-12-08" } }),
        json!({ "access": asks(json!(["payment"])), "writes": written("readable_late", None),
                "keeps": { "audited_ms": null, "horizon_s": null, "observed_ms": null, "kinds": [],
                           "declared": [{ "kinds": [1, 7], "time": 7_776_000 }] },
                "declared_by": declared(0, None) }),
    ];
    let unknown = json!({ "keeps": { "audited_ms": null, "horizon_s": null, "observed_ms": null, "kinds": [], "declared": null },
                          "missing": { "access": "not_measured", "writes": "not_tested", "keeps.audited_ms": "not_audited" } });
    let all = known.into_iter().chain(std::iter::repeat(unknown));
    for (item, facts) in items.iter_mut().zip(all) {
        let item = item.as_object_mut().unwrap();
        item.extend(facts.as_object().unwrap().clone());
    }
}

/// A page of six relays of 1,482, with the `counts` and the `next` of the `--json` line of docs/spec/cli.md#relay;
/// `v04` false gives the v0.3 page, whose statistics columns are `null`.
fn relay_page(v04: bool) -> RelaysDoc {
    let text = spec("cli.md");
    let line = text
        .lines()
        .find(|l| l.starts_with("{\"format\":\"bigbrotr.relays/1\""))
        .unwrap();
    let excerpt: Value = serde_json::from_str(line).unwrap();
    let seen = |n: u64, share: Option<f64>| v04.then_some((n, share));
    let mut failing = relay_item(
        "wss://relay.nostr.bg",
        "up",
        Some("paged"),
        Some(402),
        seen(2_901_330, Some(0.008)),
    );
    failing["failing"] = json!({ "failed": 2, "checks": 3, "since_ms": 1_796_807_100_000_i64 });
    let items = vec![
        relay_item(
            "wss://relay.damus.io",
            "up",
            Some("nip77"),
            Some(121),
            seen(18_204_118, Some(0.031)),
        ),
        relay_item(
            "wss://nos.lol",
            "up",
            Some("nip77"),
            Some(143),
            seen(16_912_005, Some(0.019)),
        ),
        relay_item(
            "wss://relay.primal.net",
            "up",
            Some("paged"),
            Some(188),
            seen(14_880_417, Some(0.044)),
        ),
        failing,
        relay_item(
            "wss://relay.noswhere.com",
            "up",
            Some("live"),
            Some(347),
            seen(611_020, Some(0.002)),
        ),
        relay_item("wss://relay.example.net", "down", None, None, seen(0, None)),
    ];
    let mut items = items;
    if v04 {
        facts(&mut items);
    }
    serde_json::from_value(json!({
        "format": "bigbrotr.relays/1", "scope": "collected", "matching": 1482, "counts": excerpt["counts"], "items": items,
        "next": excerpt["next"], "plan": "relays", "cost": { "rows": 1_204, "ms": 18 }, "as_of_ms": 1_796_812_937_104_i64,
        "links": { "self": null }
    }))
    .unwrap()
}

/// schema::labels_in_one_place. Property: a head of `relay list` is the title of its field in the schema, in capitals;
/// that of the last column has its month too. Source of truth: the schema of `bigbrotr.relays/1`.
#[test]
fn labels_in_one_place() {
    let schema = bigbrotr_core::doc::schema_of::<RelaysDoc>().to_value();
    let title = |field: &str| {
        let title = &schema["$defs"]["RelayItem"]["properties"][field]["title"];
        title.as_str().unwrap().to_uppercase()
    };
    let fields = [
        "relay",
        "state",
        "health",
        "class",
        "open_p50_ms",
        "events_30d",
        "seen_on_no_other",
        "reach",
    ];
    let width = 200;
    let text = relays(&relay_page(true), &Style { width, ..TTY });
    let heads = text.lines().next().unwrap().split("  ");
    let heads: Vec<&str> = heads.map(str::trim).filter(|t| !t.is_empty()).collect();
    let mut want = fields.map(title);
    want[6].push_str(" 2026-11");
    assert_eq!(heads, want);
}

/// render::wider_terminal_adds_columns. Property: `relay list` prints 5, 6, 7 and 8 columns on a terminal of 80, 100,
/// 120 and 140, with the sentence of each column that it adds, and no line is longer than the width, also with a URL of 200
/// characters, which is cut where the line would pass the width and whole where it fits. Source of truth:
/// docs/spec/cli.md#relay and #first-screen, rule 1.
#[test]
fn wider_terminal_adds_columns() {
    let mut page = relay_page(true);
    page.items[1].url = format!("wss://relay.example.org/{}", "a".repeat(176));
    let titles = [
        "RELAY",
        "STATE",
        "HEALTH",
        "CLASS",
        "OPEN P50",
        "SEEN 30D",
        "ON NO OTHER 2026-11",
        "REACH",
    ];
    let widths = [
        (80, 5),
        (95, 5),
        (100, 6),
        (119, 6),
        (120, 7),
        (139, 7),
        (140, 8),
        (400, 8),
    ];
    for (width, columns) in widths {
        let text = relays(&page, &Style { width, ..TTY });
        let lines: Vec<&str> = text.lines().collect();
        let header: Vec<&str> = lines[0]
            .split("  ")
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .collect();
        assert_eq!(header, titles[..columns], "{width}");
        assert!(
            lines.iter().all(|l| l.chars().count() <= width),
            "{width}: {text}"
        );
        let whole = lines[2].starts_with(&format!("{}  ", page.items[1].url));
        assert_eq!(whole, width == 400, "{width}: {text}");
        assert_eq!(lines[2].contains("aaa… "), !whole, "{width}: {text}");
        // The cut takes no more than it must: a terminal can draw each of the two marks of a row in two places.
        assert!(
            whole || lines.iter().any(|l| l.chars().count() + 2 >= width),
            "{width}: {text}"
        );
        assert_eq!(text.contains("seen 30d: "), columns > 5, "{text}");
        assert_eq!(
            text.contains("on no other: events of 2026-11"),
            columns > 6,
            "{text}"
        );
        assert!(lines[1].contains("18,204,118") == (columns > 5), "{text}");
        assert!(
            lines[1].contains("3.1 % (of 1,294 covering)") == (columns > 6),
            "{text}"
        );
    }
}

/// A page of `relay list --socket`: the relays of its rows with their `health`, their socket and
/// how long before `READ_AT` they went down.
fn socket_page(matching: u64, rows: &[(&str, &str, Option<i64>, Value)]) -> RelaysDoc {
    let items: Vec<Value> = rows
        .iter()
        .map(|(url, health, down, socket)| {
            let mut item = relay_item(url, health, None, None, None);
            item["down_since_ms"] = json!(down.map(|ms| READ_AT - ms));
            item["live"] = socket.clone();
            item
        })
        .collect();
    serde_json::from_value(json!({
        "format": "bigbrotr.relays/1", "scope": "collected", "matching": matching,
        "counts": { "collected": 1812, "known": 21604, "paused": 5, "refusing": 3, "candidates": 1184, "aliases": 27,
                    "addresses": { "collected": 1186, "collected_cdn": 64, "known": 11870, "known_cdn": 476 } },
        "items": items, "next": null, "plan": "relays", "cost": { "rows": 1_204, "ms": 18 }, "as_of_ms": 0,
        "links": { "self": null }
    }))
    .unwrap()
}

/// 2026-12-09 10:42:17.104 UTC.
const READ_AT: i64 = 1_796_812_937_104;
const MINUTE: i64 = 60_000;

fn socket(state: &str, attempts: u32, next: i64, refused: Option<i64>, error: &str) -> Value {
    json!({ "socket": state, "attempts": attempts, "next_attempt_ms": READ_AT + next, "last_error": error,
            "refused_since_ms": refused.map(|ms| READ_AT - ms) })
}

fn down_page() -> RelaysDoc {
    let day = 24 * 60 * MINUTE;
    socket_page(
        68,
        &[
            (
                "wss://relay.example.net",
                "down",
                Some(6 * day + 23 * 60 * MINUTE),
                socket("backoff", 58, 240 * MINUTE, None, "tls"),
            ),
            (
                "wss://nostr.example.com",
                "down",
                Some(125 * MINUTE),
                socket("backoff", 14, 55 * MINUTE, None, "dns"),
            ),
            (
                "wss://r.example.io",
                "down",
                Some(21 * MINUTE),
                socket("backoff", 10, 11 * MINUTE, None, "http"),
            ),
        ],
    )
}

fn refused_page() -> RelaysDoc {
    socket_page(
        5,
        &[
            (
                "wss://paid.example.org",
                "up",
                None,
                socket("refused", 1, 8 * MINUTE, Some(16 * MINUTE), "http"),
            ),
            (
                "wss://busy.example.com",
                "up",
                None,
                socket(
                    "refused",
                    5,
                    52 * MINUTE,
                    Some(160 * MINUTE),
                    "rate-limited",
                ),
            ),
        ],
    )
}

/// Property: a pipe has the facts of the socket columns as fields of the row, with the instants. A relay that collect has
/// no status of has `—`, and one that is connected again does not show its old error. Source of truth: the sentences
/// under the table of docs/spec/collect.md#backoff.
#[test]
fn relay_sockets_in_a_pipe_and_with_no_status() {
    let row = sockets(&refused_page(), &PIPE);
    assert_eq!(
        row.lines().next().unwrap(),
        "wss://paid.example.org\tactive\tup\trefused\t1\t2026-12-09T10:50:17Z\t—\t2026-12-09T10:26:17Z\thttp"
    );
    let rest = socket_page(
        2,
        &[
            ("wss://a.example", "unknown", None, Value::Null),
            (
                "wss://b.example",
                "up",
                None,
                json!({ "socket": "connected", "attempts": 0, "next_attempt_ms": null, "last_error": "timeout",
                        "refused_since_ms": null }),
            ),
        ],
    );
    let shown = sockets(&rest, &TTY);
    assert_eq!(
        shown.lines().take(4).collect::<Vec<_>>(),
        [
            "RELAY            STATE     HEALTH   SOCKET     ATTEMPTS  NEXT UTC",
            "wss://a.example  ◌ active  unknown  —                 —  —",
            "wss://b.example  ● active  up       connected         0  —",
            "2 matching",
        ]
    );
}

/// Property: the removals of a relay by a request have the word of the installation that does not know the requests, and
/// never 0; the other causes keep their numbers. Source of truth: docs/spec/statistics.md#not-known.
#[test]
fn removals_with_no_known_request() {
    let said = |deleted: Value| {
        let mut doc: Value = golden("relay");
        if deleted.is_null() {
            doc["missing"]["collection.removals.deleted"] = "not_collected".into();
        }
        doc["collection"]["removals"]["deleted"] = deleted;
        let text = relay(&shown(serde_json::from_value(doc).unwrap()), &TTY);
        let (_, line) = text.split_once("\nremovals ").unwrap();
        line.split(" · ").nth(1).unwrap().trim_end().to_owned()
    };
    assert_eq!(said(json!(0)), "deleted 0");
    assert_eq!(said(Value::Null), "deleted not collected");
}

/// Property: a row says that its relay asks for a login while collect is kept out by one, for each word of such a
/// refusal, and not once the socket is open again: a relay that gives events is behind no wall. Source of truth: the
/// refusals that end a session `refused_auth` (docs/spec/collect.md#backoff), and docs/spec/census.md#sentence.
#[test]
fn login_of_a_row_ends_with_the_next_connection() {
    let asks = "it asks for a login (NIP-42)";
    for (state, error, wall) in [
        ("backoff", "auth-required", true),
        ("backoff", "restricted", true),
        ("backoff", "timeout", false),
        ("connected", "auth-required", false),
        ("connected", "restricted", false),
    ] {
        let live = socket(state, 1, MINUTE, None, error);
        let mut page = socket_page(1, &[("wss://a.example", "up", None, live)]);
        page.items[0].failing = serde_json::from_value(
            json!({ "failed": 1, "checks": 2, "since_ms": READ_AT - 60 * MINUTE }),
        )
        .unwrap();
        for text in [relays(&page, &TTY), sockets(&page, &TTY)] {
            let text = content(&text).join(" ");
            assert_eq!(text.contains(asks), wall, "{state} {error}: {text}");
            let fails = "it answers, but 1 of 2 checks failed";
            assert_eq!(text.contains(fails), !wall, "{state} {error}: {text}");
        }
    }
}

fn candidate(
    url: &str,
    source: &str,
    attempts: u16,
    next: Option<i64>,
    reason: Option<&str>,
) -> Value {
    json!({ "url": url, "network": "clearnet", "source": source, "discovered_ms": 1, "last_mentioned_ms": 1,
            "status": if next.is_some() { "waiting" } else { "expired" }, "attempts": attempts,
            "next_attempt_ms": next, "last_reason": reason })
}

fn candidates_of(matching: u64, items: &[Value], next: Option<&str>) -> Candidates {
    serde_json::from_value(json!({
        "format": "bigbrotr.candidates/1", "ok": true, "matching": matching, "items": items, "next": next
    }))
    .unwrap()
}

/// One that waits for its first attempt, and one that expired after its last.
fn candidates_page() -> Candidates {
    // 2026-12-09 14:10 UTC.
    let waits = candidate(
        "wss://new.example.com",
        "event",
        0,
        Some(1_796_825_400_000),
        None,
    );
    let expired = candidate("wss://old.example.org", "nip66", 8, None, Some("dns"));
    let next = "eyJrIjpbIm9sZC5leGFtcGxlLm9yZyJdLCJmIjoiM2YxYzhhNmU1MmQ5MGI0NyJ9";
    candidates_of(1_184, &[waits, expired], Some(next))
}

/// Property: in a pipe `relay list --candidates` prints one row per URL with the reason of its last attempt; a relay text
/// has no control character; an empty queue is a sentence, and nothing in a pipe and with `-q`. Source of truth:
/// docs/spec/cli.md#relay and docs/spec/cli.md#output.
#[test]
fn candidates_in_a_pipe_and_empty() {
    let doc = candidates_page();
    let pipe = PIPE;
    assert_eq!(
        candidates(&doc, &pipe),
        "wss://new.example.com\tclearnet\tevent\twaiting\t0\t2026-12-09 14:10\t—\n\
         wss://old.example.org\tclearnet\tnip66\texpired\t8\t—\tdns\n"
    );
    let quiet = Style { quiet: true, ..TTY };
    assert_eq!(
        candidates(&doc, &quiet),
        "wss://new.example.com\nwss://old.example.org\n"
    );
    let empty = candidates_of(0, &[], None);
    assert_eq!(candidates(&empty, &TTY), "no candidates\n");
    // The page after the last one of a queue that shrank: the queue is not empty.
    let mut past = empty.clone();
    past.matching = 412;
    assert_eq!(candidates(&past, &TTY), "412 candidates\n");
    assert_eq!(candidates(&empty, &pipe), "");
    assert_eq!(candidates(&empty, &quiet), "");
    let hostile = candidates_of(
        1,
        &[candidate(
            "wss://x.example/\u{1b}[2J",
            "a\nb",
            1,
            None,
            Some("\u{202e}dns"),
        )],
        None,
    );
    let shown = candidates(&hostile, &TTY);
    assert_eq!(shown.lines().count(), 4, "{shown}");
    assert!(!shown.contains(['\u{1b}', '\u{202e}']), "{shown}");
}

/// render::a_pipe_is_never_cut. Property: an error text of 300 characters is whole in a pipe on each line that has one:
/// the last reason of a candidate, the last error of a socket, the reason of a pause and of a backoff, the detail of a
/// failed proof and the reason of a check; a terminal has at most 200 of them in a row. Source of truth:
/// docs/spec/cli.md#first-screen, rule 1.
#[test]
fn a_pipe_is_never_cut() {
    let long = "x".repeat(300);
    let pipe = PIPE;
    let with = |doc: Value, at: &str| -> Value {
        let mut doc = doc;
        *doc.pointer_mut(at).unwrap_or_else(|| panic!("{at}")) = long.clone().into();
        doc
    };
    fn read<T: serde::de::DeserializeOwned>(doc: Value) -> T {
        serde_json::from_value(doc).unwrap()
    }
    let candidate = json!({
        "format": "bigbrotr.candidates/1", "ok": true, "matching": 1, "next": null,
        "items": [{ "url": "wss://x.example", "network": "clearnet", "source": "event", "discovered_ms": 1,
                    "last_mentioned_ms": 1, "status": "expired", "attempts": 8, "next_attempt_ms": null,
                    "last_reason": "" }]
    });
    let candidate: Candidates = read(with(candidate, "/items/0/last_reason"));
    let error = socket("backoff", 3, 1, None, &long);
    let page = socket_page(1, &[("wss://x.example", "down", None, error)]);
    let part = serde_json::to_value(of_status::out_of_live()).unwrap();
    let (paused, backoff): (Value, Value) = (
        with(part.clone(), "/paused/0/reasons/0"),
        with(part, "/backoff/0/reason"),
    );
    let mut backup = serde_json::to_value(of_status::failed_backup()).unwrap();
    backup["failures"] = 1.into();
    backup["failed"] = json!([{ "table": "events", "partition": "202705", "backup": "2027-05-11T0140Z", "at_ms": 1,
                                "detail": long }]);
    let checked: ChecksDoc = read(with(golden("checks"), "/items/1/reason_text"));
    type Render = Box<dyn Fn(&Style) -> String>;
    let renders: [(&str, Render); 6] = [
        ("candidates", Box::new(move |st| candidates(&candidate, st))),
        ("sockets", Box::new(move |st| sockets(&page, st))),
        ("paused", {
            let doc = read(paused);
            Box::new(move |st| relays_part(&doc, st))
        }),
        ("backoff", {
            let doc = read(backoff);
            Box::new(move |st| relays_part(&doc, st))
        }),
        ("backup", {
            let doc = read(backup);
            Box::new(move |st| backup_part(&doc, st))
        }),
        ("checks", Box::new(move |st| checks(&checked, st))),
    ];
    for (name, render) in renders {
        let text = render(&pipe);
        assert!(text.contains(&long), "{name}: {text}");
        let text = render(&TTY);
        assert!(
            text.contains("xxx") && !text.contains(&"x".repeat(201)),
            "{name}: {text}"
        );
    }
}

/// render::relay_list_pipe_has_every_field. Property: in a pipe `relay list` prints every field of each row, separated
/// by tabs, uncut and with no mark, at any width; the last four are what the relay asks, does with an event, keeps, and
/// how many authors name it, each in its word where it was not measured. Source of truth: docs/spec/cli.md#output, the
/// row "Pipe or file", and the values of the page.
#[test]
fn relay_list_pipe_has_every_field() {
    let mut page = relay_page(true);
    let long = format!("wss://relay.example.org/{}", "a".repeat(176));
    page.items[1].url.clone_from(&long);
    page.items.truncate(2);
    let mut bare = relay_page(true).items.pop().unwrap();
    bare.events_30d = None;
    page.items.push(bare);
    let want = format!(
        "wss://relay.damus.io\tactive\tup\tnip77\t121\t18204118\t0.031\t—\topen\tstored, kept 24 h\t90 d measured, kind 7: 30 d, 365 d declared\t41207\n\
         {long}\tactive\tup\tnip77\t143\t16912005\t0.019\t—\tauth\trefused\tno limit seen, 2 kinds sooner\t1\n\
         wss://relay.example.net\tactive\tdown\t—\t—\t—\t—\t—\tnot measured by this installation\tnot tested\tnot audited\t—\n"
    );
    for width in [80, 200] {
        let pipe = Style {
            tty: false,
            width,
            ..TTY
        };
        assert_eq!(relays(&page, &pipe), want);
    }
}

/// Property: the state line of `relay show` has the mark of the relay and the sentence of what it is here: a relay with
/// a failed check answers, a `down` one says since when it does not and who else sees it up, one that refuses this
/// installation is no `down` one, and a dormant one says its reason. Source of truth: the sentences of
/// docs/spec/census.md#sentence and #seen-by.
#[test]
fn state_line_of_a_relay() {
    let mut shown = shown(golden("relay"));
    let state = |shown: &RelayShown| {
        let text = relay(shown, &TTY);
        let from = text.find("state ").unwrap();
        let end = text.find("\ndiscovered").unwrap();
        text[from..end].to_owned()
    };
    shown.relay.failing = Some(Failing {
        failed: 2,
        checks: 3,
        since_ms: 1_796_807_100_000,
    });
    assert_eq!(
        state(&shown),
        "state       ◐ active    it answers, but 2 of 3 checks failed since 2026-12-09\n                        \
         09:05 UTC"
    );
    shown.relay.failing = None;
    shown.relay.health = Some(Health::Down);
    shown.relay.down_since_ms = Some(1_796_807_100_000);
    for (monitors, says) in [
        (0, "seen up by 0 other monitors in 24 h"),
        (1, "seen up by 1 other monitor in 24 h"),
        (3, "seen up by 3 other monitors in 24 h"),
    ] {
        shown.relay.seen_up_by = Some(monitors);
        assert_eq!(
            state(&shown),
            format!(
                "state       ○ active    it does not answer since 2026-12-09 09:05 UTC\n{:24}{says}",
                ""
            )
        );
    }
    shown.relay.seen_up_by = None;
    shown.relay.refused.words = Some(Words::Refuses);
    shown.relay.refused.since_ms = Some(1_790_899_200_000);
    shown.relay.refused.answer =
        Some(serde_json::from_value(json!({ "blocked": false, "http_status": 403 })).unwrap());
    assert_eq!(
        state(&shown),
        "state       ◌ active    it refuses this installation since 2026-10-02 00:00 UTC\n                        \
         (HTTP 403)"
    );
    assert_eq!(
        state(&dormant_relay()),
        "state       ○ dormant   it refuses this installation since 2026-10-02 00:00 UTC\n\
         \x20                       (a rate-limited answer) · refused-30d · re-checked daily"
    );
    // nothing asks it: no word of its answers, no daily check that does not come, and no way to a census that would not help
    let mut brought = dormant_relay();
    brought.relay.refused = shown.relay.refused.clone();
    brought.relay.state_reason = "import:1".to_owned();
    brought.relay.health = None;
    brought.relay.not_asked = Some(NotAsked::Imported);
    assert_eq!(
        state(&brought),
        "state       ○ dormant   not asked by this installation"
    );
    let text = relay(&brought, &TTY);
    assert!(
        text.starts_with("This relay was brought by an import, and nothing has checked it.\n"),
        "{text}"
    );
    shown.relay.health = None;
    shown.relay.not_asked = Some(NotAsked::NetworkOff);
    let text = relay(&shown, &TTY).replace("\n                        ", " ");
    let off =
        "its network is off: this installation does not ask it; [collect] networks turns it on";
    assert!(text.contains(&format!("active    {off}\n")), "{text}");
}

/// Property: `relay show` says of a relay that refuses what live asks that the next probe asks it again, in the socket
/// state that its row has at first (`probe`) and in that of each later tick (`revisit`), and never that it is read each
/// hour or each day: a `paged` relay with broad filters refused gets no walk. Source of truth:
/// docs/spec/collect.md#no-live and #class.
#[test]
fn a_relay_that_refuses_live_waits_for_its_probe() {
    for (word, what) in [
        ("blocked", "blocked the last live question"),
        ("broad_filters_refused", "refuses a question for all events"),
    ] {
        for socket in ["probe", "revisit"] {
            let mut shown = limited_relay();
            let live = shown.relay.live.as_mut().unwrap();
            socket.clone_into(&mut live.socket);
            live.no_live = Some(word.to_owned());
            let text = relay(&shown, &TTY);
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let answer = "This relay is up, but not always: it refuses what live asks, and the next probe asks it again.";
            assert!(text.starts_with(answer), "{word} {socket}: {text}");
            let line = format!("socket {socket} (the relay {what})");
            assert!(text.contains(&line), "{word} {socket}: {text}");
        }
    }
}

/// Property: `relay show` says why a relay whose socket is open has no live session: its probe has not run, or found no
/// event. A relay with no event is no fault: its state is that of any relay that is up, and a relay whose probe got an
/// event has none of the two texts. Source of truth: docs/spec/collect.md#live-proof.
#[test]
fn a_relay_with_no_event_waits_for_its_proof() {
    let mut shown = limited_relay();
    let live = shown.relay.live.as_mut().unwrap();
    "connected".clone_into(&mut live.socket);
    (live.no_live, live.session, live.since_ms) = (None, None, None);
    let text = |shown: &RelayShown| {
        let text = relay(shown, &TTY);
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let empty = "no live session: its probe found no event, so it is not known to answer";
    let before = "no live session: its probe has not run yet";
    for (class, refuses, says) in [
        (None, None, Some(before)),
        (Some(bigbrotr_core::Class::Paged), None, Some(empty)),
        (Some(bigbrotr_core::Class::Paged), Some(false), None),
    ] {
        shown.relay.class = class;
        shown.now.as_mut().unwrap().broad_filters_refused = refuses;
        let text = text(&shown);
        for words in [before, empty] {
            assert_eq!(
                text.contains(words),
                says == Some(words),
                "{class:?}: {text}"
            );
        }
        assert!(text.contains("no live session"), "{text}");
    }
    // docs/spec/collect.md#set-proof
    let sets = "read by its sets, never shown whole: it refuses broad filters";
    for (class, refuses, says) in [
        (bigbrotr_core::Class::Nip77, true, true),
        (bigbrotr_core::Class::Nip77, false, false),
        (bigbrotr_core::Class::Paged, true, false),
    ] {
        shown.relay.class = Some(class);
        shown.now.as_mut().unwrap().broad_filters_refused = Some(refuses);
        let text = relay(&shown, &DETAIL);
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(text.contains(sets), says, "{class:?} {refuses}: {text}");
    }
}

// render::relay_asked_line. Property: `relay show` says what the installation asked of the relay today on one line
// after `rounds`: the refusals with their answers, the most frequent first, and one of each in the singular; a document
// whose `asked` is null has no such line and is else the same. Hostile: an answer with a control character is printed
// inert. Source of truth: docs/spec/cli.md#relay (the row `asked` of the table of lines), the lines written here by
// hand.
#[test]
fn relay_asked_line() {
    let mut shown = shown(golden("relay"));
    let text = |shown: &RelayShown| relay(shown, &TTY);
    let line = |shown: &RelayShown| -> String {
        let text = text(shown);
        let mut lines = text.lines().skip_while(|l| !l.starts_with("rounds"));
        lines.nth(1).unwrap().to_owned()
    };
    assert_eq!(
        line(&shown),
        "asked       today: 31 connections · 412 requests · 17 MB of history · 0 refusals"
    );
    let with = text(&shown);
    let asked = shown.relay.asked.as_mut().unwrap();
    (asked.connections, asked.requests, asked.history_bytes) = (1, 1, 0);
    asked.refusals = [("429", 2), ("a\u{1b}[31m", 1), ("notice_slow", 1)]
        .map(|(answer, n)| (answer.to_owned(), n))
        .into();
    let said = text(&shown);
    assert!(
        said.contains("asked       today: 1 connection · 1 request · 0 B of history"),
        "{said}"
    );
    assert!(said.contains("4 refusals (429 × 2, a"), "{said}");
    assert!(said.contains("notice_slow × 1)"), "{said}");
    assert!(!said.contains('\u{1b}'), "{said:?}");
    shown.relay.asked = None;
    let without: String = with
        .lines()
        .filter(|l| !l.starts_with("asked"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert_eq!(text(&shown), without);
}

/// Property (`meta::provenance_off_not_recorded`): an event of a period without provenance has its text without one
/// count of relays, and says that they were not recorded. Source of truth: docs/spec/api.md#res-event ("Provenance
/// `off`"), docs/spec/web.md#states.
#[test]
fn provenance_off_not_recorded() {
    let (mut doc, page) = attic_event();
    doc.provenance = bigbrotr_core::doc::Provenance::Off;
    (doc.sightings, doc.presence, doc.write_relays) = (None, None, None);
    let text = event(&doc, &page.items, &TTY);
    let (_, after) = text.split_once("client nostrudel").unwrap();
    let (marks, after) = after.split_once("\n\n").unwrap();
    assert!(
        marks.contains("no stored request of its author to delete it"),
        "{marks}"
    );
    assert_eq!(after.trim(), "provenance not recorded in this period");
}

/// That note as a scan finds it.
fn scanned_event() -> (EventDoc, EventRelaysDoc) {
    let (mut event, mut page) = attic_event();
    (event.sightings, event.presence, event.write_relays) = (None, None, None);
    let parts = ["sightings", "presence", "write_relays"];
    event.missing = Missing(
        parts
            .map(|f| (f.to_owned(), MissingWord::NotScanned))
            .into(),
    );
    page.items.clear();
    (event, page)
}

/// Property: the text of a scan says that nobody read where the event was seen, never that this was not recorded: the
/// scan finds the body only. Source of truth: docs/spec/api.md#res-event ("event --scan").
#[test]
fn a_scan_says_what_it_did_not_read() {
    let (doc, page) = scanned_event();
    let text = event(&doc, &page.items, &TTY);
    assert!(
        text.ends_with("\n\nprovenance not read: a scan gives the event only\n"),
        "{text}"
    );
    assert!(!text.contains("not recorded"), "{text}");
}

/// That note after its author asked for its deletion, and every relay to forget its events.
fn deleted_event() -> (EventDoc, EventRelaysDoc) {
    let (mut event, page) = attic_event();
    event.marks.deletion_requested = Some(true);
    event.marks.vanish_requested = Some(true);
    let request = |id: &str, created_at: u64| {
        serde_json::from_value(json!({ "id": id.repeat(32), "created_at": created_at })).unwrap()
    };
    event.deletion_request = Some(request("5e", 1_810_285_199));
    event.vanish_request = Some(request("62", 1_810_286_400));
    (event, page)
}

/// The documents behind the first `event` text of docs/spec/cli.md#event, built from its lines: the event, its
/// presence at 2027-05-14 09:41:12 UTC over 100 collected relays, the author's write relays, and the page of the
/// five relays that served or announced it. `references` is `null`, as before v0.4.
fn attic_event() -> (EventDoc, EventRelaysDoc) {
    let at_ms = 1_810_287_672_000_i64;
    let presence = json!({ "relays": 100, "served": 4, "announced": 1, "absent": 61, "gone": 1, "unknown": 34,
        "gone_by_cause": { "retention": 0, "superseded": 0, "deleted": 0, "expired": 0, "unexplained": 1 },
        "unknown_by_reason": { "not_asked": 29, "refused": 3, "not_provable": 2, "restricted_kind": 0, "removed": 0 } });
    let mut event_presence = presence.clone();
    event_presence["at_ms"] = json!(at_ms);
    let id = "a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18";
    let event = json!({
        "format": "bigbrotr.event/1",
        "event": { "id": id, "pubkey": "52f22665a60c12d289185d950ee8813609166f6b113d178d6c0fd3901ff239a1",
                   "created_at": 1_810_285_101_u64, "kind": 1,
                   "tags": [["t", "attic"], ["client", "nostrudel"]],
                   "content": "first light from the relay in the attic. bigbrotr on an old laptop, 100 relays, 6GB",
                   "sig": "00".repeat(64) },
        "level": "full", "verified": { "id": true, "sig": true, "at": "admission" }, "insert_day": "2027-05-14",
        "provenance": "all",
        "sightings": { "rows": 5, "first_seen_ms": 1_810_285_102_104_i64, "first_live_ms": 1_810_285_102_104_i64,
                       "by_method": { "live": 4, "req": 0, "neg": 1, "import": 0 } },
        "presence": event_presence,
        "write_relays": { "relay_list": "5c1e88a0…a0b2", "list_created_at": 1_809_252_900_u64, "declared": 4,
                          "served": 3, "announced": 0, "absent": 1, "unknown": 0 },
        "marks": { "deletion_requested": null, "expired": null, "vanish_requested": null, "replaced": false },
        "references": null, "missing": {},
        "links": { "self": "/v1/events/a095f20f…5f18", "relays": "/v1/events/a095f20f…5f18/relays" }
    });
    let seen = |relay: &str, presence: &str, method: &str, first: i64, delay: Option<i64>| {
        let sighting = json!({ "method": method, "access": "anon", "import_id": null, "first_seen_ms": first,
                               "delay_ms": delay, "session": 1 });
        json!({ "relay": relay, "presence": presence, "reason": null, "absent_as_of_ms": null,
                "first_seen_ms": first, "sightings": [sighting], "transitions": [], "proof": null })
    };
    let page = json!({
        "format": "bigbrotr.event_relays/1", "at_ms": at_ms,
        "items": [
            seen("wss://relay.damus.io", "served", "live", 1_810_285_102_104, Some(1104)),
            seen("wss://nos.lol", "served", "live", 1_810_285_102_231, Some(1231)),
            seen("wss://relay.primal.net", "served", "live", 1_810_285_102_617, Some(1617)),
            seen("wss://nostr.mom", "served", "live", 1_810_285_105_080, Some(4080)),
            seen("wss://relay.snort.social", "announced", "neg", 1_810_287_067_112, None),
        ],
        "provenance": "all", "presence": presence, "missing": {}, "next": null, "plan": "id_index",
        "cost": { "rows": 1_204, "ms": 18 },
        "as_of_ms": at_ms, "links": { "self": null }
    });
    (
        serde_json::from_value(event).unwrap(),
        serde_json::from_value(page).unwrap(),
    )
}

/// Property: the address of a coordinate names the current version with the number of the stored ones; with no other
/// version it names no older one, and a replaced version says so. Source of truth: docs/spec/cli.md#event.
#[test]
fn versions_of_a_coordinate() {
    let (mut doc, page) = attic_log();
    let mut address = |versions: u64, replaced: bool| {
        doc.versions = NonZeroU64::new(versions);
        doc.marks.replaced = replaced;
        let text = event(&doc, &page.items, &TTY);
        let (_, rest) = text.split_once("address  ").unwrap();
        rest.split_once("verified ").unwrap().0.to_owned()
    };
    assert!(address(1, false).ends_with("         current version, the only one stored\n"));
    assert!(address(3, true).ends_with("         replaced by a newer version\n"));
}

/// Property: the line `absent` of the text says how many of the relays served the event once and hold it no more, with
/// the causes that hold a relay in their order, and "gone 0" with none; `deleted` with its word stands there where the
/// requests are not known. Source of truth: docs/spec/cli.md#event, and the order of
/// docs/spec/statistics.md#removal-causes.
#[test]
fn event_gone() {
    let (doc, page) = attic_event();
    let text = |causes: [u64; 5], style: &Style| {
        let names = [
            "retention",
            "superseded",
            "deleted",
            "expired",
            "unexplained",
        ];
        let mut doc = serde_json::to_value(&doc).unwrap();
        doc["presence"]["gone"] = json!(causes.iter().sum::<u64>());
        for (name, n) in names.iter().zip(causes) {
            doc["presence"]["gone_by_cause"][name] = json!(n);
        }
        event(&serde_json::from_value(doc).unwrap(), &page.items, style)
    };
    let one = "○ absent    61 · at the last check · gone 1: unexplained 1";
    let spec = include_str!("../../../../docs/spec/cli.md");
    assert!(spec.contains(one));
    for (causes, words) in [
        ([0, 0, 0, 0, 1], "gone 1: unexplained 1"),
        ([2, 0, 0, 0, 1], "gone 3: retention 2, unexplained 1"),
        (
            [1, 2, 3, 4, 5],
            "gone 15: retention 1, superseded 2, deleted 3, expired 4, unexplained 5",
        ),
        ([0; 5], "gone 0"),
    ] {
        // A line that is too long for the screen ends before a dot, which goes.
        let screen = content(&text(causes, &TTY)).join(" ").replace(" · ", " ");
        let line = format!(" ○ absent 61 at the last check {words} ◌ unknown ");
        assert!(screen.contains(&line), "{screen}");
        let piped = text(causes, &PIPE);
        let line = format!("absent\t61\tat the last check\t{words}\n");
        assert!(piped.contains(&line), "{piped}");
    }

    // a request that did not come here can be the cause
    let mut doc = serde_json::to_value(&doc).unwrap();
    doc["presence"]["gone_by_cause"]["deleted"] = Value::Null;
    doc["missing"]["presence.gone_by_cause.deleted"] = json!("not_collected");
    let piped = event(&serde_json::from_value(doc).unwrap(), &page.items, &PIPE);
    let words = "gone 1: deleted not collected, unexplained 1\n";
    assert!(piped.contains(words), "{piped}");
}

/// Property: where no relay was read and no import names one, `event` and `event --relays` say so and why, with no 0 that reads as an answer.
/// Source of truth: docs/spec/api.md#conventions (a number that is not known is no 0), the words by hand.
#[test]
fn no_relay_was_collected() {
    let (doc, page) = event_of_an_import(0);
    let says = "not collected: this installation had read no relay at 2027-05-14 09:41:12 UTC, and no import names one \
                that had it";
    let asked = EventRelayFilter::Words(vec![PresenceWord::Served, PresenceWord::Announced]);
    let none = super::event::no_relay(&page, &asked, &TTY);
    assert_eq!(none, format!("no relay to list: {says}"));
    let piped = event(&doc, &page.items, &PIPE);
    assert!(
        piped.ends_with(&format!("which relays had it: {says}\n")),
        "{piped}"
    );
    let screen = content(&event(&doc, &page.items, &TTY)).join(" ");
    assert!(screen.contains(says), "{screen}");
    for text in [none, piped, screen] {
        assert!(!text.contains("served") && !text.contains(" 0 "), "{text}");
    }
}

/// Property: `event --relays --presence absent` prints for each absent relay its instant and its proof, in the words of
/// the specification: a removal that an audit found, a session that covered the time without the event, and a horizon
/// over a relay that served the event and, of its kind alone, over one that never did. Source of truth: the items of
/// docs/spec/api.md#res-event-relays, and the texts of docs/spec/cli.md#event.
#[test]
fn absence_proofs() {
    let page: Value = every_relay("wss://www.nos.lol");
    let mut absent = page.clone();
    let items = absent["items"].as_array_mut().unwrap();
    items.retain(|item| item["presence"] == "absent");
    absent["next"] = Value::Null;
    let text = event_relays(&serde_json::from_value(absent).unwrap(), &TTY);
    let expected = [
        "served 24, announced 2, absent 1,204, unknown 252 (not asked 230, refused 14, not provable 8);",
        "--presence served,announced,unknown for the others",
        "RELAY                     PRESENCE  AS OF (UTC)",
        "wss://relay.snort.social  ○ absent  2026-12-02 15:10",
        "  served live 2026-11-28 14:03:11.902, gone in session 81630044 (unexplained)",
        "wss://atlas.nostr.land    ○ absent  2026-12-03 13:00",
        "  session 81388120 neg anon over 2026-11-28 → 2026-11-29, ok",
        "wss://relay.example.org   ○ absent  2026-12-05 14:20",
        "  served req 2026-11-28 17:05:02.118, below the horizon 2026-11-29 00:00:00 of session 81711502 (retention)",
        "wss://relay.example.net   ○ absent  2026-12-05 14:20",
        "  below the kind 1 horizon 2026-11-29 00:00:00 of session 81711502 (retention)",
    ];
    let expected = content(&expected.join("\n")).join(" ");
    assert_eq!(content(&text).join(" "), expected, "{text}");
}

/// `event --relays` in a pipe has one row for each relay, with what proves its word as the last field: each sighting of a
/// relay that has the event (its method, an import by its number, a login, the alias URL), the reason of an `unknown`,
/// and a retention horizon with and without a sighting before it, as docs/spec/cli.md#event writes them.
#[test]
fn relays_of_every_word() {
    let page = serde_json::from_value(every_relay("wss://www.nos.lol")).unwrap();
    let text = event_relays(&page, &PIPE);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 7, "{text}");
    let screen = content(&event_relays(&page, &TTY)).join(" ");
    for (mark, row) in [
        ("◌", "wss://bitcoiner.social\tunknown\t—\tnot asked"),
        (
            "●",
            "wss://nos.lol\tserved\t—\timported (import 3) 2026-11-28 17:05:02.118, req auth 2026-11-28 17:05:02.118 by \
         wss://www.nos.lol",
        ),
        (
            "◐",
            "wss://relay.nostr.bg\tannounced\t—\tneg 2026-11-28 17:05:02.118",
        ),
        (
            "○",
            "wss://relay.example.org\tabsent\t2026-12-05 14:20\tserved req 2026-11-28 17:05:02.118, below the horizon \
         2026-11-29 00:00:00 of session 81711502 (retention)",
        ),
        (
            "○",
            "wss://relay.example.net\tabsent\t2026-12-05 14:20\tbelow the kind 1 horizon 2026-11-29 00:00:00 of session 81711502 \
         (retention)",
        ),
    ] {
        assert!(lines.contains(&row), "{row}: {text}");
        let (relay, rest) = row.split_once('\t').unwrap();
        let shown = format!("{relay} {mark} {}", rest.replace('\t', " "));
        assert!(screen.contains(&shown), "{shown}: {screen}");
    }
}

/// Property: `backup list` in a pipe has its row with the values as they are, `-q` the ids, and an empty target nothing.
/// Source of truth: the document of docs/spec/cli.md#backup, and docs/spec/cli.md#output.
#[test]
fn backup_list_in_a_pipe() {
    let doc: ListDoc = serde_json::from_value(backup_list()).unwrap();
    assert_eq!(
        backups(&doc, &PIPE),
        "2027-05-16T0911Z\t—\t612004118\t31\t4\tdamaged\t71\t126\ttake\tevents March 2026: checksum: part 202603_1_9_2: Checksum doesn't match\n\
         2027-05-15T0911Z\tpre-0.5.0\t604113802\t31\t28\tin_part\t12\t126\t—\t—\n"
    );
    let quiet = Style { quiet: true, ..TTY };
    assert_eq!(
        backups(&doc, &quiet),
        "2027-05-16T0911Z\n2027-05-15T0911Z\n"
    );
    // A backup that does not read has its row, in its place, and `-q` gives no id that a restore refuses.
    let lost = ListDoc {
        items: doc.items[..1].to_vec(),
        unreadable: vec![Unreadable {
            id: "2027-05-17T0911Z".to_owned(),
            bigbrotr: Some("0.2.0".to_owned()),
        }],
        ..doc.clone()
    };
    let rows = backups(&lost, &PIPE);
    let first =
        "2027-05-17T0911Z\t—\t—\t—\t—\tunreadable\t—\t—\t—\tbigbrotr 0.2.0\n2027-05-16T0911Z\t";
    assert!(rows.starts_with(first), "{rows}");
    assert_eq!(backups(&lost, &quiet), "2027-05-16T0911Z\n");
    let empty = ListDoc {
        items: Vec::new(),
        ..doc
    };
    assert_eq!(backups(&empty, &PIPE), "");
}

/// Property: with `--all` the pages of a list are one table on a terminal: the header once, before the first page, a
/// column never narrower than on the page before, the footer after the last page, and no line that names the rest. A
/// page asked for alone names the next one. Source of truth: docs/spec/cli.md#output, `--all`.
#[test]
fn pages_of_one_table() {
    let mut pages: Vec<SessionsDoc> = Vec::new();
    for id in [7, 123_456_789, 8] {
        let mut page: SessionsDoc = golden("sessions");
        page.items.truncate(1);
        page.items[0].id = id;
        pages.push(page);
    }
    let every = Page {
        all: true,
        ..Page::default()
    };
    let mut listing = Listing::new(&every);
    let text: Vec<String> = pages
        .iter()
        .map(|p| super::relay::sessions(p, &TTY, &mut listing))
        .collect();
    let rows: Vec<&str> = text.iter().flat_map(|t| t.lines()).collect();
    assert_eq!(rows.len(), 4, "{text:?}");
    assert!(rows[0].starts_with("STARTED (UTC)"), "{text:?}");
    let place = |row: &str| row.find("  neg");
    assert!(place(rows[1]).is_some(), "{text:?}");
    assert!(place(rows[2]) > place(rows[1]), "{text:?}");
    assert_eq!(place(rows[3]), place(rows[2]), "{text:?}");

    let (list, mut listing) = (relay_page(false), Listing::new(&every));
    listing.more = true;
    let first = super::relay::relays(&list, &TTY, &mut listing);
    // A relay whose state needs a sentence has a second line.
    let of_relays = list.items.len() + list.items.iter().filter(|r| r.failing.is_some()).count();
    assert_eq!(first.lines().count(), 1 + of_relays, "{first}");
    listing.more = false;
    let last = super::relay::relays(&list, &TTY, &mut listing);
    // The footer has four lines, and the one of its command.
    assert_eq!(last.lines().count(), of_relays + 5, "{last}");
    assert!(
        last.contains("1,482 matching") && !last.contains(" more"),
        "{last}"
    );
    assert!(relays(&list, &TTY).contains(" more\n"));
}

/// The document of `bigbrotr rebuild <table>` with these months.
fn rebuilt(
    table: Table,
    statistics: Option<Statistics>,
    months: Vec<(String, f64)>,
    elapsed_s: f64,
) -> RebuildDoc {
    RebuildDoc {
        format: RebuildFormat::V1,
        ok: true,
        dry_run: false,
        stop: crate::rebuild::stop(table),
        table: table.name().to_owned(),
        statistics,
        drop: None,
        months: months
            .into_iter()
            .map(|(month, took_s)| Month { month, took_s })
            .collect(),
        elapsed_s,
    }
}

/// `n` months from January 2023, the first in 1.2 s and the last in `last`.
fn months_of(n: usize, last: f64) -> Vec<(String, f64)> {
    (0..n)
        .map(|i| {
            let took = if i + 1 == n { last } else { 1.2 };
            (format!("{}-{:02}", 2023 + i / 12, i % 12 + 1), took)
        })
        .collect()
}

/// A statistics table over 41 months from 2023-01 to 2027-05: the record has none of 2023-02 to 2024-01.
fn rebuilt_statistics() -> RebuildDoc {
    let day = Statistics {
        epoch: 4,
        insert_day: "2027-05-11".to_owned(),
        rows: 19_812_334,
        not_counted: Vec::new(),
    };
    let mut months = months_of(53, 9.8);
    months.drain(1..13);
    rebuilt(Table::Statistics("relay_day"), Some(day), months, 389.0)
}

/// A locator with both overflow partitions.
fn rebuilt_locator() -> RebuildDoc {
    let mut months = months_of(41, 1.2);
    months.insert(0, ("before 2020".to_owned(), 0.4));
    months.push(("from 2040".to_owned(), 0.1));
    rebuilt(Table::Locator(Locator::IdIndex), None, months, 131.0)
}

/// What a run of `rebuild` prints: its first line, how it stops, a line per month and the result.
fn rebuild(doc: &RebuildDoc, style: &Style) -> String {
    let day = doc.statistics.as_ref();
    let day = day.map(|s| (s.epoch, s.insert_day.as_str(), Some(doc.months.len())));
    let months = doc.months.iter().map(|m| {
        let ms = std::time::Duration::from_secs_f64(m.took_s).as_millis();
        month_line(&m.month, u64::try_from(ms).unwrap(), style)
    });
    first_line(&doc.table, day)
        + &plan::stop(&doc.stop, style)
        + &months.collect::<String>()
        + &rebuilt_text(doc, style)
}

/// Property: in a pipe the result of `rebuild` is one row, with the same first columns for both kinds of table. Source
/// of truth: docs/spec/cli.md#rebuild.
#[test]
fn rebuild_result_in_a_pipe() {
    for (doc, row) in [
        (
            rebuilt_statistics(),
            "relay_day\trebuilt\t41\t389\t4\t2027-05-11\t19812334\n",
        ),
        (rebuilt_locator(), "id_index\trebuilt\t43\t131\n"),
    ] {
        assert_eq!(rebuilt_text(&doc, &PIPE), row);
    }
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|&n| n.to_owned()).collect()
}

fn dropped(months: &[&str], rows: u64) -> Dropped {
    Dropped {
        months: names(months),
        rows,
        tables: Vec::new(),
        not_counted: Vec::new(),
        made_from: Vec::new(),
        depends_on: None,
    }
}

const GONE: [&str; 2] = ["2024-11", "2024-12"];

/// The plans of `rebuild --drop-removed`: of a table that loses its months for good, of one that takes other tables with
/// it, of one whose rows need a row of another month, and of one with no removed month.
fn drop_plans() -> [(&'static str, &'static str, Dropped); 4] {
    let source = Dropped {
        tables: names(&["active_authors", "relay_list_stats", "author_cohort"]),
        ..dropped(&GONE, 1_204_118)
    };
    let no_month = Dropped {
        not_counted: names(&GONE),
        ..dropped(&[], 0)
    };
    let others = Dropped {
        depends_on: Some("the other events of its burst".to_owned()),
        ..dropped(&GONE, 12_004)
    };
    [
        ("rebuild/drop-removed-others", "delay_first", others),
        ("rebuild/drop-removed", "relay_day", dropped(&GONE, 184_201)),
        ("rebuild/drop-removed-source", "author_day", source),
        ("rebuild/drop-removed-none", "author_kind", no_month),
    ]
}

/// Property: the plan of `rebuild --drop-removed` is one row with every month in a pipe; months in a row are one run,
/// over the end of a year and at both overflow partitions, and a gap is shown. A table that loses its months with
/// another one, or that counts them again, says so. Only a table with months and none removed says that nothing is to
/// drop. Source of truth: docs/spec/cli.md#rebuild, and the calendar by hand.
#[test]
fn drop_plan_names_its_months() {
    let drop = dropped;
    let gone = GONE;
    let two = drop(&gone, 184_201);
    let pipe = PIPE;
    let for_good =
        "these numbers cannot be computed again: the record rows of these months are gone\n";
    assert_eq!(
        plan_text("relay_day", &two, &pipe),
        format!("plan\tdrop\trelay_day\t2024-11,2024-12\t184201\n{for_good}")
    );
    for (months, runs) in [
        (&["2024-11"][..], "drop 1 month of t · 1 row · 2024-11"),
        (
            &["before 2020", "2020-01", "2024-12", "2025-01", "2025-03"],
            "drop 5 months of t · 1 row · before 2020 → 2020-01, 2024-12 → 2025-01, 2025-03",
        ),
        (
            &["2039-12", "from 2040"],
            "drop 2 months of t · 1 row · 2039-12 → from 2040",
        ),
    ] {
        let shown = plan_text("t", &drop(months, 1), &TTY);
        assert!(shown.lines().all(|l| l.chars().count() <= 80), "{shown}");
        assert_eq!(
            content(&shown.replace('\n', " ")),
            [format!("plan {runs} {}", for_good.trim_end())]
        );
    }
    let of = |from: &[&str], months: &[&str]| Dropped {
        made_from: names(from),
        ..drop(months, 1)
    };
    let last = |plan: &Dropped| {
        let shown = plan_text("t", plan, &pipe);
        shown.lines().last().unwrap().to_owned()
    };
    assert_eq!(
        last(&of(&["a"], &gone)),
        "these months are still in a: a later run of t counts them again"
    );
    assert_eq!(
        last(&of(&["a"], &[])),
        "t has no month in its rows: it counts what a holds now"
    );
    assert_eq!(
        last(&of(&["a", "b"], &[])),
        "t has no month in its rows: it counts what a and b hold now"
    );
    assert_eq!(
        last(&drop(&[], 0)),
        "no removed month in t: nothing to drop"
    );
}

/// Property: on a terminal each column of a table starts at the same place in every row and its header; a sentence under
/// a row, which starts after two spaces, is in no column. Source of truth: the header of each table, whose words start
/// the columns.
#[test]
fn table_columns() {
    let cases = [
        relays(&relay_page(true), &TTY),
        checks(&golden("checks"), &TTY),
        sessions(&golden("sessions"), &TTY),
    ];
    for text in cases {
        let lines: Vec<&str> = text.lines().collect();
        let header = lines[0];
        // A column starts after two spaces; the first word of each header cell marks it.
        let starts: Vec<usize> = header
            .char_indices()
            .filter(|(i, c)| *c != ' ' && header[..*i].ends_with("  "))
            .map(|(i, _)| header[..i].chars().count())
            .collect();
        let row = |l: &&&str| l.contains("  ") && !l.starts_with("  ");
        for row in lines[1..].iter().filter(row) {
            let chars: Vec<char> = row.chars().collect();
            for at in &starts {
                if *at < chars.len() {
                    assert_eq!(chars[at - 1], ' ', "column at {at}: {row}\n{text}");
                }
            }
        }
    }
}

/// The document of `prune --kinds 4,1059 --to <level>`.
fn pruned_kinds(to: &str) -> PruneDoc {
    // The months of 61 partitions from 2021-11 to 2027-05, and the 24 newest of them.
    let months: Vec<u32> = (2021..=2027)
        .flat_map(|y| (1..=12).map(move |m| y * 100 + m))
        .filter(|m| (202_111..=202_705).contains(m) && !(202_201..=202_206).contains(m))
        .collect();
    assert_eq!(months.len(), 61);
    let of = |kind: u16, events: u64, bytes: u64, months: &[u32], id: u64| KindDoc {
        kind,
        stores: to.to_owned(),
        from: vec!["full".to_owned()],
        months: months.to_vec(),
        events,
        rows: events,
        bytes,
        id: Some(id),
    };
    PruneDoc {
        format: PruneFormat::V1,
        ok: true,
        what: "level".to_owned(),
        before: None,
        since: None,
        kinds: vec![
            of(4, 12_804_117, 9_800_000_000, &months, 7),
            of(1059, 3_120_904, 2_500_000_000, &months[37..], 8),
        ],
        to: Some(to.to_owned()),
        marked: None,
        import: None,
        author: None,
        removed_at_ms: None,
        event: None,
        dry_run: false,
        samples_months: Vec::new(),
        events: Some(15_925_021),
        rows: 15_925_021,
        bytes: 12_300_000_000,
        held: None,
        not_counted_by: Vec::new(),
        id: None,
        finished: Vec::new(),
        rebuilds: Vec::new(),
        free_bytes: Some(400_000_000_000),
        months,
    }
}

/// The document of `prune --marked`: the counts of docs/spec/cli.md#prune, in the months of `pruned_kinds`; at `lean` with
/// a backup, at `meta` with none.
fn pruned_marked(to: &str) -> PruneDoc {
    let marked = MarkedDoc {
        until: Some("2027-05-17".to_owned()),
        deleted: 1_020_518,
        expired: 181_240,
        vanished: 3_014,
        compaction_bytes: 1_900_000_000_000,
    };
    PruneDoc {
        marked: Some(marked),
        held: (to == "lean").then(|| HeldDoc {
            id: "2027-05-16T0911Z".to_owned(),
            // 2027-06-20 09:11 UTC, 35 days after its start.
            kept_days: 35,
            until_ms: 1_813_482_660_000,
            partitions: 126,
            unproven: 114,
            damaged: 0,
        }),
        kinds: Vec::new(),
        events: Some(1_204_772),
        rows: 1_204_772,
        id: Some(7),
        ..pruned_kinds(to)
    }
}

/// The document of `prune --import 2`, which counts all statistics again.
fn pruned_import() -> PruneDoc {
    let locators = ["id_index", "tags", "by_time", "by_author"].map(str::to_owned);
    let statistics = (1..=27).map(|n| format!("statistics_{n}"));
    let tables = locators.into_iter().chain(statistics);
    PruneDoc {
        format: PruneFormat::V1,
        ok: true,
        what: "import".to_owned(),
        before: None,
        since: None,
        kinds: Vec::new(),
        to: None,
        marked: None,
        import: Some(ImportDoc {
            import_id: 2,
            source: Some("jsonl:archive-2024".to_owned()),
            day: Some("2027-05-20".to_owned()),
            sightings: 9_879_959,
            events_kept: 0,
            start_over: Vec::new(),
        }),
        author: None,
        removed_at_ms: None,
        event: None,
        dry_run: false,
        months: [202_311, 202_312]
            .into_iter()
            .chain(202_401..=202_412)
            .collect(),
        samples_months: Vec::new(),
        events: Some(3_103_208),
        held: None,
        not_counted_by: Vec::new(),
        rows: 12_983_167,
        bytes: 2_100_000_000,
        id: Some(9),
        finished: Vec::new(),
        rebuilds: tables.map(|table| format!("rebuild:{table}")).collect(),
        free_bytes: Some(2_300_000_000_000),
    }
}

/// The same import, of a time in which provenance was off, while another import waits.
fn pruned_import_kept() -> PruneDoc {
    let mut doc = pruned_import();
    if let Some(import) = &mut doc.import {
        import.events_kept = 41_204;
        import.start_over = vec![3];
    }
    doc
}

/// The document of `restore pre-0.5.0 --dry-run`.
fn restore_plan() -> PlanDoc {
    let engine = |version: &str| EngineState {
        reachable: true,
        version: version.to_owned(),
    };
    PlanDoc {
        format: PlanFormat::V1,
        ok: true,
        stop: bigbrotr_store::ops::restore::stop(),
        id: "2027-05-16T0911Z".to_owned(),
        tag: Some("pre-0.5.0".to_owned()),
        schema_clickhouse: 12,
        schema_postgres: 8,
        partitions: 112,
        bytes: 2_100_000_000_000,
        room: Room {
            free_bytes: 3_560_000_000_000,
            rebuilt_bytes: 610_000_000_000,
            history_guard_bytes: 240_000_000_000,
            missing_bytes: 0,
        },
        postgres_tables: 14,
        damaged: Vec::new(),
        engines: Engines {
            clickhouse: engine("26.8.59.11"),
            postgres: engine("18.1"),
        },
    }
}

/// The same plan of a target that lost files of two months.
fn damaged_plan() -> PlanDoc {
    let damaged = |table: &str, instead: Option<&str>| Damaged {
        table: table.to_owned(),
        partition: "202603".to_owned(),
        name: "March 2026".to_owned(),
        detail: format!(
            "pieces/{table}/202603/2027-04-01T0910Z at the target lacks 2 of its 31 files"
        ),
        instead: instead.map(str::to_owned),
    };
    PlanDoc {
        ok: false,
        room: Room {
            free_bytes: 2_400_000_000_000,
            missing_bytes: 550_000_000_000,
            ..restore_plan().room
        },
        damaged: vec![
            damaged("sightings", None),
            damaged("events", Some("2027-05-15T0911Z")),
        ],
        ..restore_plan()
    }
}

/// Property: the plan of each command that runs long ends with its `stop` line, with the sentence that its document has
/// in `stop.detail`: `restore --dry-run`, `backup verify --all`, `scrub`,
/// `rebuild id_index` and `doctor --full`. No line is longer than 80 columns; a pipe has the state of the document and
/// the sentence in one row. Source of truth: docs/spec/cli.md#output, the sentences written here.
#[test]
fn stop_line_of_each_long_command() {
    use bigbrotr_store::ops::Plan;
    use bigbrotr_store::ops::backup::verify::{self, Scope};
    use bigbrotr_store::ops::stop::Stop;

    let writes_nothing = "it writes nothing";
    for (plan, state, word, sentence) in [
        (
            Plan::Restore(Box::new(restore_plan())),
            "not_safe",
            "do not stop",
            "a restore starts again at zero: run it in tmux",
        ),
        (
            Plan::Stop(verify::stop(Scope::All)),
            "safe",
            "safe",
            "the proofs of the partitions done stay; run again, it proves the others first",
        ),
        (
            Plan::Stop(verify::stop(Scope::Next)),
            "safe",
            "safe",
            "it proves the partitions whose turn it is today, then those with no passed proof on a \
             backup of the last 30 days, for up to 1 h; the \
             proofs done stay, and the next run goes on with the others",
        ),
        (
            Plan::Stop(Stop::read_only()),
            "safe",
            "safe",
            writes_nothing,
        ),
        (
            Plan::Stop(crate::rebuild::stop(Table::Locator(Locator::IdIndex))),
            "safe",
            "safe",
            "the same command, or maintain, starts the table again; until it ends, a read can miss a stored event",
        ),
    ] {
        let text = plan::begin(&plan, &TTY);
        let (_, stop) = text.rsplit_once("stop     ").unwrap();
        assert_eq!(
            content(&stop.replace('\n', " ")),
            [format!("{word}: {sentence}")]
        );
        for line in text.lines() {
            assert!(line.chars().count() <= 80, "{line}");
        }
        let pipe = plan::begin(&plan, &PIPE);
        assert_eq!(
            pipe.lines().last().unwrap(),
            format!("stop\t{state}\t{sentence}")
        );
    }
}
