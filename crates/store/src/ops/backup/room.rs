//! What the target of a backup holds, and about what it will hold in 30 days (docs/spec/deploy.md#target-room).

use std::collections::{BTreeMap, BTreeSet};

use super::manifest::{self, Manifest, Name};
use super::piece::Pieces;
use super::target::Target;
use crate::pg::rows::job::TargetRoom;
use crate::{Error, Store, ch_error};

const DAY_MS: i64 = 86_400_000;

/// How far ahead the room of the target is shown.
const ROOM_DAYS: u32 = 30;

/// The room of the target after the backups `all`, newest last. `kept_days`: `Run::keep_days`; `proven`: the last proven
/// backup of each part.
pub(super) async fn of(
    store: &Store,
    target: &Target,
    all: &[Manifest],
    kept_days: Option<u32>,
    proven: &BTreeMap<Name, String>,
) -> Result<TargetRoom, Error> {
    let pieces = Pieces::read(target).await?;
    let folders = target.files("backups").await?;
    let free: Option<u64> = match target {
        Target::S3(_) => None,
        Target::File { .. } => store
            .clickhouse()
            .query("SELECT unreserved_space FROM system.disks WHERE name = 'backups'")
            .fetch_optional()
            .await
            .map_err(ch_error("read the room of the backup disk"))?,
    };
    Ok(TargetRoom {
        used_bytes: pieces.bytes() + folders.values().sum::<u64>(),
        free_bytes: free,
        in_30_days_bytes: daily(all).map(|daily| {
            // Of the backups of now, those that stay with one more on each of these days.
            let left = kept_days.map(|days| days.saturating_sub(ROOM_DAYS));
            let kept = manifest::kept(all, left, proven);
            stay(all, &kept, &pieces, &folders) + daily * u64::from(ROOM_DAYS)
        }),
        kept_days,
    })
}

/// The bytes of the backups `kept`, their pieces and their folders.
fn stay(
    all: &[Manifest],
    kept: &BTreeSet<String>,
    pieces: &Pieces,
    folders: &BTreeMap<String, u64>,
) -> u64 {
    let needed = manifest::needed(all.iter().filter(|m| kept.contains(&m.id)));
    let of_kept = |path: &str| path.split('/').nth(1).is_some_and(|id| kept.contains(id));
    let folders = folders.iter().filter(|(path, _)| of_kept(path));
    pieces.bytes_of(&needed) + folders.map(|(_, bytes)| bytes).sum::<u64>()
}

/// The bytes that a day writes, by the backups after the oldest one: the first of an installation copies everything, so
/// it says nothing of a day. `None` before the backups span a day. One that is later than the newest one is of a clock that
/// was ahead: its time says nothing of a day either.
fn daily(all: &[Manifest]) -> Option<u64> {
    let last = all.last()?;
    let all: Vec<&Manifest> = all.iter().filter(|m| m.id <= last.id).collect();
    let (oldest, newest) = (all.first()?, all.last()?);
    let span = u64::try_from(newest.started_ms()? - oldest.started_ms()?).ok()?;
    let day = DAY_MS.unsigned_abs();
    if span < day {
        return None;
    }
    let written: u128 = all[1..].iter().map(|m| u128::from(m.bytes_written)).sum();
    u64::try_from(written * u128::from(day) / u128::from(span)).ok()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::super::manifest::tests::manifest;
    use super::super::manifest::{Manifest, TableEntry, piece_path};
    use super::super::piece::Pieces;
    use super::{daily, stay};

    fn of(id: &str, written: u64, pieces: &[&str]) -> Manifest {
        let entry = |by: &&str| TableEntry {
            table: "events".to_owned(),
            partition: "202603".to_owned(),
            rows: 1,
            bytes: 1,
            content: String::new(),
            compacted_ms: None,
            piece: piece_path("events", "202603", by),
            chain: Vec::new(),
        };
        let mut m = manifest(id, None, pieces.iter().map(entry).collect());
        m.bytes_written = written;
        m
    }

    // Property (docs/spec/deploy.md#target-room): a day writes the mean of the backups after the first one, over the
    // time from the first to the newest; one backup, and backups of less than a day, say nothing, and so does one of a clock
    // that was ahead. Source of truth: the bytes and the times written here: 300 + 100 over two days.
    #[test]
    fn a_day_writes_the_mean() {
        let (a, b, c) = (
            of("2027-01-01T0300Z", 9_000, &[]),
            of("2027-01-02T0300Z", 300, &[]),
            of("2027-01-03T0300Z", 100, &[]),
        );
        assert_eq!(daily(&[]), None);
        assert_eq!(daily(std::slice::from_ref(&a)), None);
        assert_eq!(daily(&[a.clone(), of("2027-01-02T0259Z", 5, &[])]), None);
        assert_eq!(daily(&[a.clone(), b.clone()]), Some(300));
        assert_eq!(daily(&[a.clone(), b.clone(), c.clone()]), Some(200));
        let ahead = of("2028-01-01T0300Z", 7_000, &[]);
        assert_eq!(daily(&[ahead, a, b, c]), Some(200));
    }

    // Property (docs/spec/deploy.md#target-room): what stays is the pieces and the folder of each backup that expiry
    // keeps, a shared piece once. Source of truth: the sizes written here.
    #[test]
    fn what_stays_of_the_target() {
        let (old, new) = ("2027-01-01T0300Z", "2027-01-02T0300Z");
        let all = [of(old, 1, &[old]), of(new, 1, &[old, new])];
        let files = |of: &[(String, u64)]| of.iter().cloned().collect::<BTreeMap<_, _>>();
        let piece = |id: &str| format!("{}/.backup", piece_path("events", "202603", id));
        let pieces = Pieces::of(&files(&[
            (piece(old), 100),
            (piece(new), 20),
            (piece("x"), 7),
        ]));
        let folders = files(&[
            (format!("backups/{old}/BACKUP.json"), 3),
            (format!("backups/{new}/BACKUP.json"), 5),
        ]);
        let kept =
            |ids: &[&str]| -> BTreeSet<String> { ids.iter().map(|id| (*id).to_owned()).collect() };
        assert_eq!(stay(&all, &kept(&[new]), &pieces, &folders), 125);
        assert_eq!(stay(&all, &kept(&[old, new]), &pieces, &folders), 128);
        assert_eq!(stay(&all, &kept(&[old]), &pieces, &folders), 103);
    }
}
