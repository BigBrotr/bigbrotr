//! The one way the tool writes a file, and the UTC dates of its headers.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Writes `path` whole or not at all: the text goes to a new file beside it, which is synced and then renamed over
/// `path`. A run that stops before the rename (an error, a signal, a crash) leaves the old file as it was; the new
/// file of an error is removed.
pub fn replace(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("the output path names no file"))?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let result = (|| {
        let mut f = File::create(&tmp)?;
        write(&mut f)?;
        f.flush()?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        // The rename is durable only once the directory is synced.
        File::open(&dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// `replace` with a text.
pub fn replace_text(path: &Path, text: &str) -> Result<(), String> {
    replace(path, |f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("write {}: {e}", path.display()))
}

/// Seconds since the Unix epoch, now.
pub fn now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Year, month and day of a day number (days since 1970-01-01), by the civil calendar algorithm of H. Hinnant.
pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        y,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

/// The day number of a civil date: the inverse of `civil`.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `YYYY-MM-DD` of a Unix time.
pub fn date(unix_s: u64) -> String {
    let (y, m, d) = civil(i64::try_from(unix_s / 86_400).unwrap_or(0));
    format!("{y:04}-{m:02}-{d:02}")
}

/// `YYYY-MM-DDTHH:MMZ` of a Unix time: the form of the window line.
pub fn minute(unix_s: u64) -> String {
    let s = unix_s % 86_400;
    format!("{}T{:02}:{:02}Z", date(unix_s), s / 3600, s % 3600 / 60)
}

/// Parses `YYYY-MM-DD` or `YYYY-MM-DDTHH:MMZ` (UTC) to a Unix time.
pub fn parse_time(text: &str) -> Option<u64> {
    let (day, time) = match text.split_once('T') {
        Some((d, t)) => (d, Some(t.strip_suffix('Z')?)),
        None => (text, None),
    };
    let mut p = day.split('-');
    let (y, m, d) = (p.next()?, p.next()?, p.next()?);
    if p.next().is_some() || y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return None;
    }
    let (y, m, d): (i64, u32, u32) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
    let days = days_from_civil(y, m, d);
    // A day that the calendar does not have (2027-02-30) comes back as another date.
    if civil(days) != (y, m, d) || y < 1970 {
        return None;
    }
    let mut s = u64::try_from(days).ok()? * 86_400;
    if let Some(t) = time {
        let (h, mi) = t.split_once(':')?;
        if h.len() != 2 || mi.len() != 2 {
            return None;
        }
        let (h, mi): (u64, u64) = (h.parse().ok()?, mi.parse().ok()?);
        if h > 23 || mi > 59 {
            return None;
        }
        s += h * 3600 + mi * 60;
    }
    Some(s)
}

/// A folder of its own for one self-test, under `$BB_SCRATCH` (default `/work/scratch`), never `/tmp` (RAM).
pub fn scratch(name: &str) -> Result<PathBuf, String> {
    let root = std::env::var_os("BB_SCRATCH")
        .map_or_else(|| PathBuf::from("/work/scratch"), PathBuf::from);
    let dir = root
        .join("gates/seeds")
        .join(format!("{name}-{}-{}", std::process::id(), now_s()));
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// The self-test of this module: dates against known values, and an interrupted write that keeps the old file.
pub fn self_test() -> Result<(), String> {
    let check = |ok: bool, what: &str| {
        if ok {
            Ok(())
        } else {
            Err(format!("file self-test: {what}"))
        }
    };
    // 1800000000 is 2027-01-15T08:00Z (date -u -d @1800000000).
    check(date(1_800_000_000) == "2027-01-15", "date of 1800000000")?;
    check(
        minute(1_800_000_000) == "2027-01-15T08:00Z",
        "minute of 1800000000",
    )?;
    check(
        parse_time("2027-01-15T08:00Z") == Some(1_800_000_000),
        "parse a minute",
    )?;
    check(
        parse_time("2024-02-29") == Some(1_709_164_800),
        "parse a leap day",
    )?;
    for bad in [
        "2027-02-30",
        "2027-1-15",
        "2027-01-15T24:00Z",
        "2027-01-15T08:00",
        "x",
        "1969-12-31",
    ] {
        check(parse_time(bad).is_none(), &format!("refuse {bad}"))?;
    }

    let dir = scratch("file")?;
    let path = dir.join("out.txt");
    replace_text(&path, "old\n")?;
    // A write that stops half way: the old file stays whole and no new file is left.
    let stopped = replace(&path, |f| {
        f.write_all(b"half of the new")?;
        Err(io::Error::other("stopped"))
    });
    check(stopped.is_err(), "the stopped write is an error")?;
    let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    check(
        text == "old\n",
        "the old file is whole after a stopped write",
    )?;
    let left = fs::read_dir(&dir).map_err(|e| e.to_string())?.count();
    check(left == 1, "no new file is left beside the old one")?;
    replace_text(&path, "new\n")?;
    let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    check(text == "new\n", "a whole write replaces the file")?;
    fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(())
}
