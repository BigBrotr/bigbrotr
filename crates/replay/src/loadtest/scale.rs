//! The scale test, one step (docs/spec/code.md#load-test, row "Scale"; docs/EXIT.md#v0.3 row 2): collect with the
//! computed `memory` and `connections = "auto"` against 5,000 registered relays at 1 × live. 2,500 replay relays
//! answer; of the 2,500 silent ones half refuse TCP (an address with no listener) and half accept and never answer,
//! like the silent part of a real registry. Each group has loopback addresses of its own, 32 relays to an address,
//! so the address cap of 32 live sockets does not decide the live count.
//!
//! The report: the `scale` measures, row 0 of the step, and the per-address limits checked from the connection log
//! (`limits`): every limit on the addresses of the answering relays, the opens on those of the relays that never
//! answer (the server cannot tell a live dial that got no answer from another socket). An address where nothing
//! listens has no log: its refused dials are checked nowhere.

use std::io;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bigbrotr_core::doc::thousands;
use serde_json::json;

use super::report::Measure;
use super::{
    Args, CORPUS_R, LIVE_BUDGET, LIVE_EVENTS_PER_S, RELAYS_PER_ADDRESS, Relays, Run, Source, Stack,
    address, export, float, limits, now_ms, on_stack, pass, report_doc, round, row0, stack, step,
    write_report,
};
use crate::{Config, Handle, Hostile, Over, Rate, ServedLog, Server};

/// The registered relays and those of them that answer.
const RELAYS: usize = 5000;
const ANSWERING: usize = 2500;
/// `--quick`: 500 relays, 250 answering, synthetic events, one step of 10 minutes.
const QUICK_RELAYS: usize = 500;
const QUICK_ANSWERING: usize = 250;
const QUICK_MINUTES: u64 = 10;
/// The parts of the step whose mean collector memory the report compares: 10 minutes, or half of a shorter step.
const MEMORY_PART_S: u64 = 600;
/// How often the harness reads the socket states of `relay_status`.
const SOCKETS_EVERY: Duration = Duration::from_secs(10);

/// The silent relays: their registry URLs and addresses, the addresses of those that never answer, and their
/// servers.
struct Silent {
    urls: Vec<String>,
    ips: Vec<IpAddr>,
    quiet: Vec<IpAddr>,
    _servers: Vec<Handle>,
}

impl Silent {
    /// `n` silent relays from registry number `first` on and from loopback address `k` on: the first half on
    /// servers that take each connection and never send a byte (`Hostile::LimitConn` with no place), the second
    /// half on addresses where nothing listens. The servers write the connection log `connections`.
    async fn spawn(
        first: usize,
        k: usize,
        n: usize,
        served_log: &Path,
        connections: &Path,
    ) -> io::Result<Silent> {
        let never = n / 2;
        let mut silent = Silent {
            urls: Vec::new(),
            ips: Vec::new(),
            quiet: Vec::new(),
            _servers: Vec::new(),
        };
        let mut k = k;
        for from in (0..never).step_by(RELAYS_PER_ADDRESS) {
            let count = RELAYS_PER_ADDRESS.min(never - from);
            let quiet = Hostile::LimitConn {
                per_address: 0,
                over: Over::Drop,
            };
            let server = Server::spawn_on(
                address(k)?,
                Config {
                    corpus: Vec::new(),
                    relays: 0,
                    rate: Rate::off(),
                    hostile: vec![quiet; count],
                    classes: Vec::new(),
                    served_log: Some(
                        ServedLog::append_to(served_log)?.with_connections(connections)?,
                    ),
                },
            )
            .await?;
            for r in 0..count {
                silent
                    .urls
                    .push(stack::relay_url(first + from + r, server.addr(r).port()));
                silent.ips.push(server.addr(r).ip());
            }
            silent.quiet.push(IpAddr::V4(address(k)?));
            silent._servers.push(server);
            k += 1;
        }
        for (j, i) in (never..n).enumerate() {
            let ip = address(k + j / RELAYS_PER_ADDRESS)?;
            // A port of the address where nothing listens: the dial is refused at once.
            let port = 1000 + u16::try_from(j % RELAYS_PER_ADDRESS).unwrap_or(0);
            silent.urls.push(stack::relay_url(first + i, port));
            silent.ips.push(IpAddr::V4(ip));
        }
        Ok(silent)
    }
}

/// The socket states of the registry during the step.
#[derive(Debug, Default)]
struct Sockets {
    /// The fewest and the most relays with a live socket (`connected`) at one reading, and the `revisit` relays at
    /// the reading of the most.
    live_min: Option<u64>,
    live_max: u64,
    revisit: u64,
}

/// What the step measured.
struct Measured {
    step: super::Step,
    sockets: Sockets,
    /// The mean collector memory of the first and of the last part of the step (`MEMORY_PART_S`).
    memory_first: f64,
    memory_last: f64,
    samples_parquet: Vec<u8>,
}

pub(super) async fn run_in(
    args: &Args,
    started_ms: u64,
    folder: &Path,
    work: &Path,
) -> io::Result<u32> {
    let (relays, answering, minutes) = if args.quick {
        (QUICK_RELAYS, QUICK_ANSWERING, QUICK_MINUTES)
    } else {
        (RELAYS, ANSWERING, args.minutes)
    };
    let step_s = minutes * 60;
    let compose = std::fs::canonicalize(&args.compose)?;
    let served_log = work.join("served.log");
    let connections = work.join("connections.log");
    let net = Relays::spawn(answering, &served_log, Some(&connections), LIVE_BUDGET).await?;
    let silent = Silent::spawn(
        answering,
        answering.div_ceil(RELAYS_PER_ADDRESS),
        relays - answering,
        &served_log,
        &connections,
    )
    .await?;
    let mut urls: Vec<String> = (0..answering).map(|i| net.registry_url(i)).collect();
    let mut ips: Vec<IpAddr> = (0..answering).map(|i| net.ip(i)).collect();
    urls.extend(silent.urls.iter().cloned());
    ips.extend(silent.ips.iter().copied());
    let share = CORPUS_R / float(u64::try_from(relays).unwrap_or(1));
    // `memory` is the computed need of this file, which `config check` prints whatever the `memory` it reads.
    let need = Stack::prepare(&compose, work, &urls, &ips, &args.memory, share)?
        .shape()?
        .need_bytes;
    let memory = format!("{}GB", need.div_ceil(1_000_000_000));
    let mut stack = Stack::prepare(&compose, work, &urls, &ips, &memory, share)?;
    let shape = stack.shape()?;

    let needed = format!("{:.0}", float(step_s) * LIVE_EVENTS_PER_S * 1.05)
        .parse::<u64>()
        .unwrap_or(0);
    let (mut source, corpus_line) = match &args.corpus {
        Some(dir) if !args.quick => {
            let (file, line) = export(dir, work, needed, answering)?;
            let max = usize::try_from(shape.max_event_size).unwrap_or(usize::MAX);
            (Source::file(&file, answering, max, 6)?, line)
        }
        _ => (
            Source::synthetic(
                usize::try_from(needed).unwrap_or(usize::MAX),
                started_ms / 1000,
                answering,
            ),
            format!("synthetic ({} generated events)", thousands(needed)),
        ),
    };
    let ran = on_stack(&mut stack, &shape, started_ms, async |stack: &Stack| {
        measure(stack, &net, &mut source, step_s).await
    })
    .await?;
    let m = &ran.value;
    std::fs::write(folder.join("metrics.parquet"), &m.samples_parquet)?;
    let checked = limits::check(&std::fs::read_to_string(&connections)?, &silent.quiet);

    let s = &m.step;
    let mut measures = vec![
        Measure::new(0, Some(1), "missing", json!(s.completeness.missing)),
        Measure::new(0, Some(1), "extra", json!(s.completeness.extra)),
        Measure::new(0, Some(1), "skipped", json!(s.skipped)),
    ];
    let scale = |name: &str, v: serde_json::Value| Measure::of("scale", name, v);
    measures.extend([
        scale("relays", json!(relays)),
        scale("answering_relays", json!(answering)),
        scale("live_sockets", json!(m.sockets.live_max)),
        scale("revisit_relays", json!(m.sockets.revisit)),
        scale("minutes", json!(round(s.seconds / 60.0, 2))),
        scale(
            "collector_memory_first_bytes",
            json!(round(m.memory_first, 0)),
        ),
        scale(
            "collector_memory_last_bytes",
            json!(round(m.memory_last, 0)),
        ),
        scale("address_live_max", json!(checked.live_max)),
        scale("address_other_max", json!(checked.other_max)),
        scale("address_opens_max", json!(checked.opens_max)),
        scale("address_breaches", json!(checked.breaches.len())),
    ]);
    if let Some(v) = m.sockets.live_min {
        measures.push(scale("live_sockets_min", json!(v)));
    }
    for (name, v) in [
        ("collector_cores", s.collector_cores),
        ("clickhouse_cores", s.clickhouse_cores),
    ] {
        if let Some(v) = v {
            measures.push(scale(name, json!(round(v, 3))));
        }
    }
    if m.memory_first > 0.0 {
        measures.push(scale(
            "collector_memory_last_first",
            json!(round(m.memory_last / m.memory_first, 3)),
        ));
    }
    let row0 = pass::judge(&pass::ROWS[0], &measures, None);
    let passed = u32::from(row0 == pass::Verdict::Pass) + u32::from(checked.breaches.is_empty());

    let mut md = format!(
        "scale · replay {} · corpus {corpus_line}\n\
         stack  memory = \"{memory}\" (the computed need) · connections = \"auto\": {} live + {} history\n\
         relays {} registered · {} answering · {} silent (half refuse TCP, half never answer)\n\
         step   1 x live for {:.1} min · {} events/s · {} copies/s fed\n\
         live   sockets {} (fewest {}) · revisit {}\n\
         memory collector first {:.2} GB · last {:.2} GB · cores collector {} · clickhouse {}\n\
         row 0  {}\n\
         limits per address: live {} of {} · other {} of {} · opens {} of {} a second\n",
        env!("CARGO_PKG_VERSION"),
        thousands(shape.live),
        thousands(shape.sockets.saturating_sub(shape.live)),
        thousands(u64::try_from(relays).unwrap_or(0)),
        thousands(u64::try_from(answering).unwrap_or(0)),
        thousands(u64::try_from(relays - answering).unwrap_or(0)),
        s.seconds / 60.0,
        round(s.events_per_s, 1),
        round(s.served_per_s, 1),
        thousands(m.sockets.live_max),
        m.sockets.live_min.map_or("—".to_owned(), thousands),
        thousands(m.sockets.revisit),
        m.memory_first / 1e9,
        m.memory_last / 1e9,
        s.collector_cores
            .map_or("—".to_owned(), |v| format!("{v:.2}")),
        s.clickhouse_cores
            .map_or("—".to_owned(), |v| format!("{v:.2}")),
        row0::summary(&[s.completeness]),
        checked.live_max,
        limits::LIVE_SOCKETS,
        checked.other_max,
        limits::OTHER_SOCKETS,
        checked.opens_max,
        limits::OPENS_PER_SECOND,
    );
    for b in &checked.breaches {
        md.push_str(&format!("breach {b}\n"));
    }
    md.push_str(&format!(
        "oom_kill collect {} · clickhouse {}\nreport {} · metrics.parquet\n",
        ran.oom.0,
        ran.oom.1,
        folder.join("report.md").display()
    ));
    let setup = json!({
        "memory": memory,
        "relays": relays,
        "live_sockets": shape.live,
        "connections": shape.sockets,
        "bandwidth_bytes_s": 20_000_000,
    });
    write_report(
        folder,
        &report_doc(started_ms, &ran, setup, &measures),
        &md,
        passed,
    )
}

/// The step at 1 × live with its row 0, and the socket states read each `SOCKETS_EVERY` while it feeds.
async fn measure(
    stack: &Stack,
    net: &Relays,
    source: &mut Source,
    step_s: u64,
) -> io::Result<Measured> {
    let mut run = Run::start(stack, net, None)?;
    let stop = Arc::new(AtomicBool::new(false));
    let reader = {
        let (ch, stop) = (run.ch.clone(), Arc::clone(&stop));
        std::thread::spawn(move || {
            let mut out: Vec<(u64, u64)> = Vec::new();
            let sql = format!(
                "SELECT countIf(socket = 'connected'), countIf(socket = 'revisit') FROM {}",
                stack::RELAY_STATUS
            );
            while !stop.load(Ordering::Relaxed) {
                if let Ok(text) = ch.query(&sql) {
                    let mut v = text
                        .split_whitespace()
                        .map(|v| v.parse::<u64>().unwrap_or(0));
                    out.push((v.next().unwrap_or(0), v.next().unwrap_or(0)));
                }
                std::thread::sleep(SOCKETS_EVERY);
            }
            out
        })
    };
    let t0 = now_ms();
    let fed = step(&mut run, source, 1, step_s).await;
    stop.store(true, Ordering::Relaxed);
    let readings = reader
        .join()
        .map_err(|_| io::Error::other("the reader of relay_status panicked"))?;
    let step = fed?;
    let t1 = t0 + super::whole(step.seconds * 1000.0);
    // The first readings come before collect has dialled every relay: the fewest is of the second half.
    let late = &readings[readings.len() / 2..];
    let sockets = Sockets {
        live_min: late.iter().map(|r| r.0).min(),
        live_max: readings.iter().map(|r| r.0).max().unwrap_or(0),
        revisit: readings.iter().max_by_key(|r| r.0).map_or(0, |r| r.1),
    };
    let part = MEMORY_PART_S.min(step_s / 2) * 1000;
    let mean = |from: u64, to: u64| {
        let v = run.sampler.series("collect_memory", from, to);
        if v.is_empty() {
            0.0
        } else {
            v.iter().map(|s| s.1).sum::<f64>() / float(u64::try_from(v.len()).unwrap_or(1))
        }
    };
    let (memory_first, memory_last) = (mean(t0, t0 + part), mean(t1.saturating_sub(part), t1));
    let samples_parquet = run.finish(Vec::new())?;
    Ok(Measured {
        step,
        sockets,
        memory_first,
        memory_last,
        samples_parquet,
    })
}

#[cfg(test)]
mod tests {
    // clippy.toml allows unwrap and panic in #[test] functions only.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::io::ErrorKind;
    use std::net::{SocketAddr, TcpStream};

    use super::*;

    // Property: of the silent relays the first half accept a TCP connection on their address and the second half
    // refuse it at once; each group has its own addresses, 32 relays to one, after the address it starts from; and
    // each URL is the registry name of its number. Source of truth: a TCP dial to each, made here.
    #[tokio::test(flavor = "multi_thread")]
    async fn silent_relays_accept_or_refuse() {
        let dir = std::env::temp_dir().join(format!("silent-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("connections.log");
        let silent = Silent::spawn(10, 200, 68, &dir.join("served.log"), &log)
            .await
            .unwrap();
        let quiet: Vec<IpAddr> = (200..202)
            .map(|k| IpAddr::V4(address(k).unwrap()))
            .collect();
        assert_eq!(silent.quiet, quiet);
        assert_eq!((silent.urls.len(), silent.ips.len()), (68, 68));
        for (j, (url, ip)) in silent.urls.iter().zip(&silent.ips).enumerate() {
            assert!(
                url.starts_with(&format!("ws://r{}.replay.test:", 10 + j)),
                "{url}"
            );
            let port: u16 = url.rsplit(':').next().unwrap().parse().unwrap();
            let k = if j < 34 {
                200 + j / 32
            } else {
                202 + (j - 34) / 32
            };
            assert_eq!(*ip, IpAddr::V4(address(k).unwrap()), "relay {j}");
            let dial = tokio::task::spawn_blocking({
                let addr = SocketAddr::new(*ip, port);
                move || TcpStream::connect(addr)
            })
            .await
            .unwrap();
            match dial {
                Ok(_) => assert!(j < 34, "relay {j} accepts"),
                Err(e) => {
                    assert!(j >= 34, "relay {j}: {e}");
                    assert_eq!(e.kind(), ErrorKind::ConnectionRefused);
                }
            }
        }
        // The never-answering servers log their connections; the check counts their opens alone: 32 opens at once
        // on the first address is a breach, 32 sockets there are not.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let text = loop {
            let text = std::fs::read_to_string(&log).unwrap();
            if text.matches("\topen\t").count() == 34 {
                break text;
            }
            assert!(std::time::Instant::now() < deadline, "{text}");
            tokio::task::yield_now().await;
        };
        std::fs::remove_dir_all(&dir).unwrap();
        let checked = limits::check(&text, &silent.quiet);
        assert_eq!(checked.breaches.len(), 1, "{:?}", checked.breaches);
        assert!(
            checked.breaches[0].starts_with(&format!("{}: 32 opens", quiet[0])),
            "{:?}",
            checked.breaches
        );
        assert_eq!((checked.live_max, checked.other_max), (0, 0));
    }
}
