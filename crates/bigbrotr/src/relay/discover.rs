//! `relay discover [--dry-run] [--since D]` (docs/spec/cli.md#census, docs/spec/census.md#sources): one discovery pass
//! over the stored events in this process, the pass of the census (`bigbrotr_census::discover::pass`), and what it
//! found. `--dry-run` writes nothing and takes no lock.

use bigbrotr_census::discover::{self, MARKS, Rejection, Report};
use bigbrotr_core::clock;
use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::time::Axis;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_store::Store;
use bigbrotr_store::discover::{EVENT_URLS, Events};
use bigbrotr_store::ops::doctor::Day;
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{Failure, Global, Out, RelayDiscoverArgs, Style};
use crate::date::Date;
use crate::login::User;
use crate::render::form::{count, counted, word};
use crate::render::inert::inert;
use crate::render::screen::{Screen, WIDTH, words};

/// The hosts over their cap in the document, those with the most URLs first.
const HOSTS: usize = 100;
/// The hosts over their cap in the text.
const HOSTS_SHOWN: usize = 5;

/// `bigbrotr.relay.discover/1`: what one discovery pass over the stored events found.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct DiscoverDoc {
    pub(crate) format: DiscoverFormat,
    /// The candidates and the positions are written; false with `--dry-run`.
    pub(crate) written: bool,
    /// The first and the last insert day read, UTC; null when no day was left to read.
    pub(crate) days: Option<Days>,
    /// What each source gave.
    pub(crate) sources: Vec<SourceRead>,
    /// The different URLs that the URL rules accept.
    pub(crate) accepted: u64,
    /// The different URL texts that they reject, by reason, the most frequent first.
    pub(crate) rejected: Vec<Rejected>,
    /// The events of which only the first 100 URLs were read.
    pub(crate) capped_events: u64,
    /// The URLs dropped over the 50 new candidates of a host in a UTC day.
    pub(crate) capped_urls: u64,
    /// The hosts of these URLs, the most first, at most 100; of a pass that met more than 10,000 of them, among the first
    /// 10,000.
    pub(crate) capped_hosts: Vec<CappedHost>,
    /// The URLs that are a relay or a candidate already.
    pub(crate) known: u64,
    /// The new candidates per network.
    pub(crate) new: Vec<NewUrls>,
    /// The pass met more different URLs or hosts than the 450,000 of each that it remembers. A URL that came back later
    /// counts again, so the numbers of URLs are upper bounds, and a host can have met its cap some URLs early.
    pub(crate) upper_bounds: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum DiscoverFormat {
    #[serde(rename = "bigbrotr.relay.discover/1")]
    V1,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct Days {
    /// `YYYY-MM-DD`.
    pub(crate) first: String,
    /// The last day that was read, `YYYY-MM-DD`.
    pub(crate) last: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct SourceRead {
    /// `nip65`: the `r` tags of kind 10002; `contacts`: the relay map of kind 3; `nip66`: the `d` tags of kind 30166;
    /// `links`: the tag values of every kind but 10002 and 30166.
    pub(crate) source: SourceName,
    /// The events of the source that were read.
    pub(crate) events: u64,
    /// The URL texts in them.
    pub(crate) urls: u64,
    /// The different URL texts, before the URL rules.
    pub(crate) distinct: u64,
}

/// Where the URLs came from. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SourceName {
    Nip65,
    Contacts,
    Nip66,
    Links,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct Rejected {
    pub(crate) reason: Rejection,
    /// The URL texts with this reason.
    pub(crate) urls: u64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct CappedHost {
    /// The name of the host.
    pub(crate) host: String,
    /// The dropped URLs of the host.
    pub(crate) urls: u64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct NewUrls {
    /// `clearnet`, `tor`, `i2p` or `loki`.
    pub(crate) network: String,
    /// The new candidates of the network.
    pub(crate) urls: u64,
}

/// The command: exit 0 after a pass, written or dry; 1 while another pass writes.
pub(crate) fn command(args: &RelayDiscoverArgs, global: &Global, out: &Out) -> u8 {
    let own = match crate::config::alone(&global.config) {
        Ok(config) => config.serve.url,
        Err(errors) => {
            return crate::file_error(global, &errors, "no candidate is written").print(out);
        }
    };
    crate::with_store(User::Reader, out, async |store| {
        let at_ms = clock::now_ms();
        let since = args
            .since
            .map(|t| Day::try_from(t.resolve(Axis::Clock, at_ms) / 86_400_000).unwrap_or(Day::MAX));
        let report = run(&store, args.dry_run, own.as_ref(), since, at_ms).await?;
        let doc = document(report, !args.dry_run);
        Ok(out.document(&doc, |style| text(&doc, style)))
    })
    .unwrap_or_else(|code| code)
}

async fn run(
    store: &Store,
    dry_run: bool,
    own: Option<&RelayUrl>,
    since: Option<Day>,
    at_ms: i64,
) -> Result<Report, Failure> {
    let failed = |e: bigbrotr_census::Error| match e {
        bigbrotr_census::Error::Store(e) => Failure::store(&e),
        e => Failure::internal("the discovery pass did not end".into(), e.to_string()),
    };
    if dry_run {
        return discover::pass(store, None, own, since, at_ms)
            .await
            .map_err(failed);
    }
    let queue = store.discovery().await.map_err(|e| Failure::store(&e))?;
    let Some(mut queue) = queue else {
        return Err(Failure::unavailable(
            ProblemType::Busy,
            "another discovery pass runs now".into(),
            "the census makes one an hour, and only one pass writes at a time".into(),
            vec!["bigbrotr relay discover --dry-run".into()],
        ));
    };
    let report = discover::pass(store, Some(&mut queue), own, since, at_ms)
        .await
        .map_err(failed)?;
    queue.close().await.map_err(|e| Failure::store(&e))?;
    Ok(report)
}

pub(crate) fn document(report: Report, written: bool) -> DiscoverDoc {
    let day = |d: Day| Date::from_days(i64::from(d)).to_string();
    let mut rejected: Vec<Rejected> = report
        .rejected
        .into_iter()
        .map(|(reason, urls)| Rejected { reason, urls })
        .collect();
    rejected.sort_by_key(|r| std::cmp::Reverse(r.urls));
    let mut hosts: Vec<CappedHost> = report
        .dropped
        .into_iter()
        .map(|(host, urls)| CappedHost { host, urls })
        .collect();
    hosts.sort_by_key(|h| std::cmp::Reverse(h.urls));
    hosts.truncate(HOSTS);
    DiscoverDoc {
        format: DiscoverFormat::V1,
        written,
        days: report.days.map(|(first, last)| Days {
            first: day(first),
            last: day(last),
        }),
        sources: report
            .read
            .iter()
            .map(|r| SourceRead {
                source: match r.source {
                    Events::RelayLists => SourceName::Nip65,
                    Events::Contacts => SourceName::Contacts,
                    Events::Monitors => SourceName::Nip66,
                    Events::Links => SourceName::Links,
                },
                events: r.events,
                urls: r.urls,
                distinct: r.distinct,
            })
            .collect(),
        accepted: report.accepted,
        rejected,
        capped_events: report.capped,
        capped_urls: report.over,
        capped_hosts: hosts,
        known: report.known,
        new: [Network::Clearnet, Network::Tor, Network::I2p, Network::Loki]
            .into_iter()
            .map(|n| NewUrls {
                network: n.as_str().to_owned(),
                urls: report.new.get(&n).copied().unwrap_or(0),
            })
            .collect(),
        upper_bounds: report.upper_bounds,
    }
}

/// The table of docs/spec/census.md#sources.
pub(crate) fn text(doc: &DiscoverDoc, style: &Style) -> String {
    let n = |n: u64| count(style, n);
    let new = doc.new.iter().map(|u| u.urls).sum();
    let urls = match new {
        0 => "No new relay URL".to_owned(),
        k => counted(style, k, "new relay URL", "new relay URLs"),
    };
    let next = match (doc.written, new) {
        (false, _) => "Nothing was written: dry run.",
        (true, 0) => "",
        (true, _) => "The census checks each one next.",
    };
    let mut answer = Screen::new(style, 0);
    let said = match &doc.days {
        Some(days) => format!(
            "{urls} in the events that arrived {} → {} UTC. {next}",
            days.first, days.last
        ),
        None => format!("No event arrived since the last pass. {next}"),
    };
    answer.answer::<&str>(said.trim_end(), &[]);
    let mut s = answer.end();
    if style.quiet {
        return s;
    }
    let row = |label: &str, cells: [&str; 3]| {
        format!(
            "  {label:<20}{:>11}{:>13}{:>11}",
            cells[0], cells[1], cells[2]
        )
        .trim_end()
        .to_owned()
            + "\n"
    };
    s += &row("source", ["events read", "urls found", "distinct"]);
    for r in &doc.sources {
        let label = match r.source {
            SourceName::Nip65 => "nip65 (10002)",
            SourceName::Contacts => "kind 3 content",
            SourceName::Nip66 => "nip66 (30166)",
            SourceName::Links => "links in tags",
        };
        s += &row(label, [&n(r.events), &n(r.urls), &n(r.distinct)]);
    }
    s += &row("after URL rules v1", ["", "", &n(doc.accepted)]);
    let rejected = doc.rejected.iter().map(|r| r.urls).sum();
    s += &row("rejected", ["", "", &n(rejected)]);
    for line in doc.rejected.chunks(3) {
        let reasons: Vec<String> = line
            .iter()
            .map(|r| format!("{} {}", word(&r.reason).replace('-', " "), n(r.urls)))
            .collect();
        s += &format!("    {}\n", reasons.join(" · "));
    }
    let events = match doc.capped_events {
        0 => "none".to_owned(),
        1 => format!("1 event (kept the first {EVENT_URLS} URLs)"),
        k => format!("{} events (kept the first {EVENT_URLS} URLs)", n(k)),
    };
    s += &format!("  {:<24}{events}\n", "capped per event");
    let dropped = match (doc.capped_urls, doc.capped_hosts.len()) {
        (0, _) => "none".to_owned(),
        (urls, 1) => format!("1 host, {} URLs dropped", n(urls)),
        (urls, HOSTS) => format!("{HOSTS} hosts or more, {} URLs dropped", n(urls)),
        (urls, hosts) => format!("{hosts} hosts, {} URLs dropped", n(urls)),
    };
    s += &format!("  {:<24}{dropped}\n", "capped per host");
    if !doc.capped_hosts.is_empty() {
        let hosts: Vec<String> = doc
            .capped_hosts
            .iter()
            .take(HOSTS_SHOWN)
            .map(|h| format!("{} {}", inert(&h.host), n(h.urls)))
            .collect();
        let hosts = hosts.join(" · ");
        let lines = match style.tty {
            true => words(&hosts, WIDTH - 4),
            false => vec![hosts],
        };
        s += &format!("    {}\n", lines.join("\n    "));
    }
    s += &row("already known", ["", "", &n(doc.known)]);
    s += &row("new candidates", ["", "", &n(new)]);
    let networks: Vec<String> = doc
        .new
        .iter()
        .map(|u| format!("{} {}", u.network, n(u.urls)))
        .collect();
    s += &format!("    {}\n", networks.join(" · "));
    if doc.upper_bounds {
        s += &format!(
            "  {:<24}over {} URLs or hosts: some counted twice\n",
            "upper bounds",
            n(u64::try_from(MARKS).unwrap_or(u64::MAX))
        );
    }
    s
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::render::screens::Reference;

    /// The dry run of a day of docs/spec/census.md#sources, and a pass with the largest numbers.
    pub(crate) fn references() -> Vec<Reference> {
        let doc = |written, times: u64| {
            let of = |source, events: u64, urls: u64, distinct: u64| SourceRead {
                source,
                events: events * times,
                urls: urls * times,
                distinct: distinct * times,
            };
            let rejected = [
                (Rejection::PrivateOrReservedAddress, 612),
                (Rejection::BadHost, 401),
                (Rejection::BadScheme, 203),
                (Rejection::Userinfo, 97),
                (Rejection::InvalidOverlayName, 75),
            ];
            let hosts = [
                ("bots.example.com", 1_020),
                ("relay.example.net", 88),
                ("many.example.org", 32),
            ];
            let new = [("clearnet", 503), ("tor", 19), ("i2p", 3), ("loki", 0)];
            DiscoverDoc {
                format: DiscoverFormat::V1,
                written,
                days: Some(Days {
                    first: "2026-12-08".into(),
                    last: "2026-12-09".into(),
                }),
                sources: vec![
                    of(SourceName::Nip65, 41_207, 388_912, 9_114),
                    of(SourceName::Contacts, 2_016, 21_544, 1_903),
                    of(SourceName::Nip66, 34_880, 34_880, 1_977),
                    of(SourceName::Links, 611_402, 73_018, 3_446),
                ],
                accepted: 12_742 * times,
                rejected: rejected
                    .map(|(reason, urls)| Rejected {
                        reason,
                        urls: urls * times,
                    })
                    .into(),
                capped_events: 2 * times,
                capped_urls: 1_140 * times,
                capped_hosts: hosts
                    .map(|(host, urls)| CappedHost {
                        host: host.into(),
                        urls: urls * times,
                    })
                    .into(),
                known: 11_077 * times,
                new: new
                    .map(|(network, urls)| NewUrls {
                        network: network.into(),
                        urls: urls * times,
                    })
                    .into(),
                upper_bounds: times > 1,
            }
        };
        let typed = "bigbrotr relay discover";
        let dry = format!("{typed} --dry-run --since 24h");
        vec![
            Reference::fixed("relay/discover", dry, {
                let doc = doc(false, 1);
                move |style| text(&doc, style)
            }),
            Reference::fixed("relay/discover-largest", typed.to_owned(), {
                let doc = doc(true, 1_000);
                move |style| text(&doc, style)
            }),
        ]
    }
}
