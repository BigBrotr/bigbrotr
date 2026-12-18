//! The row `idle` of the report (docs/spec/code.md#load-report, docs/spec/flow.md#idle-pools): after the last row
//! the harness stops every replay relay, waits for idle, and reads the bytes of each pool of collect and the
//! container and start time of collect; it reads the same container and start time after `up`. It compares nothing:
//! the held-out script requires them equal.

use std::io;
use std::time::Duration;

use super::stack::{self, Stack};

/// The pools of `bb_core_permits_bytes`, in the order of the report.
pub const POOLS: [&str; 3] = ["live", "history", "message"];
/// The family of the pool bytes.
const PERMITS: &str = "bb_core_permits_bytes";
/// The gauge of the cold rows that still hold their permits (docs/spec/flow.md#cold-quota).
const COLD: &str = "bb_store_cold_bytes";
/// Idle: the cold bytes are 0 for this long.
const QUIET: Duration = Duration::from_secs(60);
/// The longest wait for idle; then the harness fails with the gauge.
const IDLE_LIMIT: Duration = Duration::from_secs(600);
const EVERY: Duration = Duration::from_secs(1);

/// The container of a service at one reading: its `Id` and its `State.StartedAt` in Unix ms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    pub container: String,
    pub started_ms: u64,
}

/// The idle reading: the bytes of each pool of `POOLS`, then the container of collect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Idle {
    pub pools: [u64; 3],
    pub collect: Reading,
}

/// The `Id` and start time of the container of `service` now; no container is an error, never a reading.
pub fn reading(stack: &Stack, service: &'static str) -> io::Result<Reading> {
    let id = stack.run(&["ps", "-a", "-q", "--no-trunc", service])?;
    let c = stack::inspect(service, id.trim())?;
    Ok(Reading {
        started_ms: unix_ms(&c.started_at)?,
        container: c.id,
    })
}

/// The bytes of each pool of `POOLS` in a `/metrics` text; a text without the family or without one pool is an
/// error, never 0.
pub fn pools_from_scrape(text: &str) -> io::Result<[u64; 3]> {
    let mut found = [None; 3];
    let mut family = false;
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let Some(rest) = line.strip_prefix(PERMITS) else {
            continue;
        };
        let Some((labels, value)) = rest.strip_prefix('{').and_then(|r| r.split_once("} ")) else {
            continue;
        };
        family = true;
        let pool = labels
            .split(',')
            .find_map(|l| l.strip_prefix("pool=\"")?.strip_suffix('"'));
        if let Some(i) = POOLS.iter().position(|p| Some(*p) == pool) {
            let v = value
                .trim()
                .parse::<f64>()
                .map_err(|e| io::Error::other(format!("{PERMITS}{{{labels}}}: {e}")))?;
            found[i] = Some(v);
        }
    }
    if !family {
        return Err(io::Error::other(format!(
            "the /metrics of collect has no {PERMITS}"
        )));
    }
    let mut out = [0; 3];
    for (i, pool) in POOLS.iter().enumerate() {
        let v = found[i].ok_or_else(|| {
            io::Error::other(format!(
                "the /metrics of collect has no {PERMITS}{{pool=\"{pool}\"}}"
            ))
        })?;
        if !(v >= 0.0 && v.fract() == 0.0) {
            return Err(io::Error::other(format!(
                "{PERMITS}{{pool=\"{pool}\"}} is {v}, not a byte count"
            )));
        }
        out[i] = format!("{v:.0}").parse().map_err(io::Error::other)?;
    }
    Ok(out)
}

/// Waits for idle once no relay can send (docs/spec/flow.md#idle-pools): `bb_store_cold_bytes` 0 at every scrape
/// for `QUIET`. Then it scrapes `/metrics` once and reads the container of collect, in that order: a start between
/// the two reads then pairs the bytes of the old process with the new start time, which the held-out script
/// fails; the other order would pair the old start time with the empty pools of a fresh process.
pub async fn read(stack: &Stack) -> io::Result<Idle> {
    let addr = stack.metrics_addr();
    let deadline = tokio::time::Instant::now() + IDLE_LIMIT;
    let mut zero_since = None;
    loop {
        let now = tokio::time::Instant::now();
        let last = stack::scrape(&addr).map(|t| stack::metric(&t, COLD));
        match last {
            Some(Some(v)) if v == 0.0 => {
                let since = *zero_since.get_or_insert(now);
                if now - since >= QUIET {
                    break;
                }
            }
            _ => zero_since = None,
        }
        if now >= deadline {
            let seen = match last {
                Some(Some(v)) => format!("{v}"),
                Some(None) => "no sample".to_owned(),
                None => "no answer of /metrics".to_owned(),
            };
            return Err(io::Error::other(format!(
                "idle: {COLD} not 0 for {} s within {} s of the end of the last row (last: {seen})",
                QUIET.as_secs(),
                IDLE_LIMIT.as_secs()
            )));
        }
        tokio::time::sleep(EVERY).await;
    }
    let text = stack::scrape(&addr)
        .ok_or_else(|| io::Error::other(format!("idle: no answer of /metrics at {addr}")))?;
    let pools = pools_from_scrape(&text)?;
    let collect = reading(stack, "collect")?;
    Ok(Idle { pools, collect })
}

/// A raw `State.StartedAt` of Docker (`2026-12-18T10:11:12.123456789Z`, UTC) in Unix ms.
pub fn unix_ms(at: &str) -> io::Result<u64> {
    let bad = || io::Error::other(format!("State.StartedAt '{at}' is no UTC time"));
    let (date, time) = at
        .strip_suffix('Z')
        .and_then(|t| t.split_once('T'))
        .ok_or_else(bad)?;
    let num = |s: &str| s.parse::<i64>().map_err(|_| bad());
    let d: Vec<&str> = date.split('-').collect();
    let (whole, frac) = time.split_once('.').unwrap_or((time, ""));
    let t: Vec<&str> = whole.split(':').collect();
    let ([y, mo, da], [h, mi, s]) = (d.as_slice(), t.as_slice()) else {
        return Err(bad());
    };
    let (y, mo, da) = (num(y)?, num(mo)?, num(da)?);
    if !(1..=12).contains(&mo)
        || !(1..=31).contains(&da)
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    // Days since 1970-01-01 from the civil date (H. Hinnant's algorithm, the inverse of `utc_name`).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let ms = format!("{frac:0<3}")[..3]
        .parse::<i64>()
        .map_err(|_| bad())?;
    let total = ((days * 24 + num(h)?) * 60 + num(mi)?) * 60 + num(s)?;
    u64::try_from(total * 1000 + ms).map_err(|_| bad())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a raw StartedAt is read as Unix ms, its fraction cut to ms; a text that is no UTC time is an error.
    // Source of truth: `date -u -d 2026-12-18T10:11:12Z +%s` = 1797588672, and 1970-01-01 = 0.
    #[test]
    fn started_at_in_unix_ms() {
        assert_eq!(
            unix_ms("2026-12-18T10:11:12.123456789Z").unwrap(),
            1_797_588_672_123
        );
        assert_eq!(unix_ms("1970-01-01T00:00:00Z").unwrap(), 0);
        assert_eq!(
            unix_ms("2024-02-29T00:00:00.5Z").unwrap(),
            1_709_164_800_500
        );
        for bad in [
            "",
            "0001-01-01T00:00:00",
            "2026-13-01T00:00:00Z",
            "2026-12-18 10:11:12Z",
            "x",
        ] {
            assert!(unix_ms(bad).is_err(), "{bad}");
        }
    }
}
