//! `migrate` (docs/spec/cli.md#migrate): the migrations applied; with `--dry-run` each pending one with its type and
//! the size of its rewrite, and what the release changes in the configuration file; the check of the backup; the
//! rewrite of each heavy migration in the ledger; then the schema.

use std::fmt::Write;

use bigbrotr_store::migrations::{BackupCheck, BackupResult, FileState, Kind, Planned, Rewrite};

use super::form::{DASH, DOT, count, size, span, word};
use super::inert::{inert, inert_line};
use super::screen::{WIDTH, words};
use crate::cli::Style;
use crate::config::Changes;
use crate::doc::MigrateDoc;

/// With `--dry-run` the schema of each engine now and after, one line per pending migration, the keys that the release
/// changes, the backup, the rewrites, then what runs at start; else one line per migration applied, the backup, the
/// rewrites, then the result. A pipe or a file gets the same lines, with the words of the symbols and bare counts:
/// `migrate --dry-run > plan.txt` is a plan to read, and `tests/acceptance/upgrade.sh` reads its lines from such a
/// file. `-q` leaves out the lines of the migrations applied.
pub(crate) fn migrate(whole: &MigrateDoc, style: &Style) -> String {
    let doc = &whole.store;
    let mut s = String::new();
    if !style.quiet {
        for a in &doc.applied {
            let _ = writeln!(
                s,
                "{} {} {:04}_{} applied",
                style.ok(),
                a.engine,
                a.version,
                a.name
            );
        }
        if doc.statistics == FileState::Applied {
            let _ = writeln!(s, "{} clickhouse statistics applied", style.ok());
            counted_again(&mut s, &doc.counted_again, style);
        }
        if doc.views == FileState::Applied {
            let _ = writeln!(s, "{} clickhouse views applied", style.ok());
        }
    }
    let (ch, pg) = (doc.schema.clickhouse, doc.schema.postgres);
    if !doc.pending.is_empty() {
        let after = |engine: &str, now: u32| match doc.pending.iter().rfind(|p| p.engine == engine)
        {
            Some(p) => format!("{now:04} → {}", number(p)),
            None => format!("{now:04}"),
        };
        let _ = writeln!(
            s,
            "schema  clickhouse {}{DOT}postgres {}",
            after("clickhouse", ch),
            after("postgres", pg)
        );
    }
    pending(&mut s, doc, style);
    if let Some(changes) = &whole.config {
        config(&mut s, changes, style);
    }
    backup(&mut s, &doc.backup, style);
    for r in &doc.rewrites {
        rewrite(&mut s, r);
    }
    let files = [Some(doc.statistics), Some(doc.views), doc.access];
    if doc.pending.is_empty() && !files.contains(&Some(FileState::Pending)) {
        let result = if doc.applied.is_empty() && !files.contains(&Some(FileState::Applied)) {
            "nothing to apply"
        } else {
            "applied"
        };
        let _ = writeln!(
            s,
            "{} {result}{DOT}schema clickhouse {ch:04}{DOT}postgres {pg:04}",
            style.ok()
        );
    } else {
        at_start(&mut s, &doc.pending);
    }
    s
}

/// `NNNN` of the full name `NNNN_<name>`.
fn number(p: &Planned) -> &str {
    p.name.split_once('_').map_or(&p.name, |(n, _)| n)
}

/// One line per pending migration: its engine, name, type and the size of its rewrite, and for a heavy one the free
/// disk it needs. Then the files that are no migration, when they wait too.
fn pending(s: &mut String, doc: &bigbrotr_store::MigrateDoc, style: &Style) {
    let again = match doc.counted_again.len() {
        0 => "no number changes".to_owned(),
        1 => "1 table is counted again".to_owned(),
        n => format!("{n} tables are counted again"),
    };
    let files = [
        ("statistics", Some(doc.statistics), again),
        ("views", Some(doc.views), "no row changes".to_owned()),
        ("access", doc.access, "ClickHouse starts again".to_owned()),
    ];
    let waits = || {
        files
            .iter()
            .filter(|(_, state, _)| *state == Some(FileState::Pending))
    };
    let names = doc.pending.iter().map(|p| p.name.chars().count());
    let width = names
        .chain(waits().map(|(name, ..)| name.len()))
        .max()
        .unwrap_or(0);
    for p in &doc.pending {
        let engine = match p.engine.as_str() {
            "clickhouse" => "ch",
            "postgres" => "pg",
            other => other,
        };
        let kind = word(&p.kind);
        let estimate = if p.estimate_s == 0 {
            "< 1 s".to_owned()
        } else {
            format!("about {}", span(p.estimate_s.saturating_mul(1000)))
        };
        let head = format!("  {engine} {:<width$}  ", p.name);
        if p.kind == Kind::Online {
            let _ = writeln!(s, "{head}{kind:<6}  {estimate}");
            continue;
        }
        let _ = writeln!(s, "{head}{kind:<6}  {estimate}");
        let _ = writeln!(
            s,
            "     {} partitions{DOT}{} rows{DOT}{}",
            count(style, p.partitions),
            count(style, p.rows),
            size(p.bytes)
        );
        let free = p.free_bytes.map_or_else(
            || DASH.to_owned(),
            |f| {
                let mark = if f >= p.needs_free_bytes {
                    style.ok()
                } else {
                    style.attention()
                };
                format!("{} {mark}", size(f))
            },
        );
        let _ = writeln!(
            s,
            "     needs {} free at most, one partition at a time\n     free now {free}",
            size(p.needs_free_bytes)
        );
    }
    for (name, _, changes) in waits() {
        let online = word(&Kind::Online);
        let _ = writeln!(s, "  ch {name:<width$}  {online}  {changes}");
        if *name == "statistics" {
            counted_again(s, &doc.counted_again, style);
        }
    }
}

/// The tables whose numbers maintain counts again, under the line of their file.
fn counted_again(s: &mut String, tables: &[String], style: &Style) {
    if !tables.is_empty() {
        under(s, "     counted again: ", &tables.join(", "), style);
    }
}

/// The keys that the release adds and the keys of the file that this binary does not read, then for each of these the
/// error of `config check`; or why the file was not read. The names come from the file, so they print inert.
fn config(s: &mut String, changes: &Changes, style: &Style) {
    if let Some(why) = &changes.not_read {
        s.push_str("config  not read\n");
        under(s, "  ", why, style);
        return;
    }
    let list = |keys: Vec<&str>| match keys.as_slice() {
        [] => "none".to_owned(),
        keys => keys.join(", "),
    };
    let new = list(changes.new_keys.iter().map(String::as_str).collect());
    let removed = list(changes.removed_keys.iter().map(|r| &*r.key).collect());
    let keys = format!("new keys: {new}{DOT}removed keys: {removed}");
    under(s, "config  ", &keys, style);
    for key in &changes.removed_keys {
        under(s, "  ", &key.message, style);
    }
}

/// `text` after `head`; on a terminal its next lines stand under its first word.
fn under(s: &mut String, head: &str, text: &str, style: &Style) {
    let text = inert(text);
    let indent = head.len();
    let lines = if style.tty {
        words(&text, WIDTH - indent)
    } else {
        vec![text]
    };
    for (i, line) in lines.iter().enumerate() {
        let head = if i == 0 { head } else { "" };
        let _ = writeln!(s, "{head:<indent$}{line}");
    }
}

/// The check of the backup before the migrations; none when nothing was pending.
fn backup(s: &mut String, b: &BackupCheck, style: &Style) {
    let tag = &b.tag;
    let text = match b.result {
        BackupResult::NotNeeded => return,
        // The id is a folder name at the backup target, which this binary did not write.
        BackupResult::Found => format!(
            "{tag} of {} {}",
            b.id.as_deref().map_or_else(|| DASH.to_owned(), inert_line),
            style.ok()
        ),
        BackupResult::Restored => format!(
            "{tag} not needed: restored from backup {}, nothing written since",
            b.id.as_deref().map_or_else(|| DASH.to_owned(), inert_line)
        ),
        BackupResult::Missing => format!(
            "{} {tag} missing: migrate refuses without it\n  bigbrotr backup run --tag {tag}",
            style.fail()
        ),
        BackupResult::Skipped => format!(
            "{} {tag} skipped: with --no-backup a rollback is impossible",
            style.attention()
        ),
        BackupResult::NoTarget => format!("{tag} not checked: no backup target is set"),
        BackupResult::NoRecordRows => format!("{tag} not needed: the record holds no row"),
    };
    let _ = writeln!(s, "backup  {text}");
}

/// The rewrite of one heavy migration in the ledger, with its state and the command that goes on from it.
fn rewrite(s: &mut String, r: &Rewrite) {
    let next = match r.state.as_str() {
        "waiting" => format!("\n  bigbrotr migrate --confirm={}", r.name),
        "queued" => {
            format!("{DOT}maintain rewrites it in the background\n  progress: bigbrotr status")
        }
        "running" => "\n  progress: bigbrotr status".to_owned(),
        _ => String::new(),
    };
    let _ = writeln!(s, "rewrite {} {}{next}", r.name, r.state);
}

/// What a run without `--dry-run` does: the online migrations, and the schema part of each heavy one, at once; the
/// rewrite of each heavy one waits for its `--confirm`.
fn at_start(s: &mut String, pending: &[Planned]) {
    s.push_str("at start: online migrations\n");
    for p in pending.iter().filter(|p| p.kind == Kind::Heavy) {
        let _ = writeln!(
            s,
            "the rewrite of {} waits while collection runs on the new schema:\n  bigbrotr migrate --confirm={}",
            number(p),
            p.name
        );
    }
}

#[cfg(test)]
pub(super) mod tests {
    use bigbrotr_store::migrations::{
        Applied, BackupCheck, BackupResult, FileState, Kind, MigrateFormat, Planned, Rewrite,
        SchemaAfter,
    };

    use super::migrate;
    use crate::cli::Style;
    use crate::config::{Changes, RemovedKey};
    use crate::doc::MigrateDoc;
    use crate::render::screens::{PIPE, Reference, TTY as TERMINAL};

    fn quiet(style: Style) -> Style {
        Style {
            quiet: true,
            ..style
        }
    }

    fn online(engine: &str, name: &str) -> Planned {
        Planned {
            engine: engine.to_owned(),
            name: name.to_owned(),
            kind: Kind::Online,
            tables: Vec::new(),
            partitions: 0,
            rows: 0,
            bytes: 0,
            needs_free_bytes: 0,
            free_bytes: None,
            estimate_s: 0,
        }
    }

    /// A heavy migration: 88 partitions, 310 GB on disk, the largest
    /// 4.29 GB, 2.3 TB free, an estimate of 3,100 s (310 GB at 100 MB/s). It needs 22.67 GB: the history guard at the
    /// floor of `disk_free_min`, 5/3 × 10 GB, and 1.4 × the largest partition.
    fn heavy() -> Planned {
        Planned {
            kind: Kind::Heavy,
            tables: vec!["tags".to_owned()],
            partitions: 88,
            rows: 1_412_000_000,
            bytes: 310_000_000_000,
            needs_free_bytes: 22_672_666_666,
            free_bytes: Some(2_300_000_000_000),
            estimate_s: 3_100,
            ..online("clickhouse", "0014_tags_codec")
        }
    }

    fn doc(pending: Vec<Planned>, backup: BackupCheck, schema: (u32, u32)) -> MigrateDoc {
        let store = bigbrotr_store::MigrateDoc {
            format: MigrateFormat::V1,
            ok: true,
            applied: Vec::new(),
            pending,
            statistics: FileState::Current,
            counted_again: Vec::new(),
            views: FileState::Current,
            access: Some(FileState::Current),
            backup,
            rewrites: Vec::new(),
            schema: SchemaAfter {
                clickhouse: schema.0,
                postgres: schema.1,
            },
        };
        MigrateDoc {
            store,
            config: None,
        }
    }

    fn changes(new: &[&str], removed: &[(&str, &str)]) -> Changes {
        Changes {
            not_read: None,
            new_keys: new.iter().map(|k| (*k).to_owned()).collect(),
            removed_keys: removed
                .iter()
                .map(|(key, message)| RemovedKey {
                    key: (*key).to_owned(),
                    message: (*message).to_owned(),
                })
                .collect(),
        }
    }

    fn check(result: BackupResult, id: Option<&str>) -> BackupCheck {
        BackupCheck {
            result,
            tag: "pre-0.5.0".to_owned(),
            id: id.map(str::to_owned),
        }
    }

    /// A `--dry-run`: two pending ClickHouse migrations, one online and one heavy, one pending
    /// PostgreSQL migration, the backup `pre-0.5.0` found, and a release that adds the table `[identity]`.
    fn example_plan() -> MigrateDoc {
        let plan = doc(
            vec![
                online("clickhouse", "0013_checks_profile"),
                heavy(),
                online("postgres", "0009_own_events"),
            ],
            check(BackupResult::Found, Some("2027-05-18T0911Z")),
            (12, 8),
        );
        MigrateDoc {
            config: Some(changes(&["[identity]"], &[])),
            ..plan
        }
    }

    pub(in crate::render) fn references() -> Vec<Reference> {
        let mut confirmed = doc(Vec::new(), check(BackupResult::NotNeeded, None), (14, 9));
        confirmed.store.rewrites = vec![Rewrite {
            name: "0014_tags_codec".to_owned(),
            state: "queued".to_owned(),
        }];
        let nothing = doc(Vec::new(), check(BackupResult::NotNeeded, None), (14, 9));
        let mut views = doc(Vec::new(), check(BackupResult::NotNeeded, None), (14, 9));
        views.store.views = FileState::Pending;
        views.store.access = Some(FileState::Pending);
        views.config = Some(changes(&[], &[]));
        let mut statistics = MigrateDoc {
            config: views.config.clone(),
            store: views.store.clone(),
        };
        statistics.store.statistics = FileState::Pending;
        statistics.store.counted_again = [
            "author_cohort",
            "author_day",
            "active_authors",
            "relay_list_stats",
        ]
        .map(str::to_owned)
        .into();
        statistics.store.counted_again.sort();
        let mut refused = example_plan();
        refused.store.backup = check(BackupResult::Missing, None);
        let mut removed = example_plan();
        removed.config = Some(changes(
            &["[identity]", "[collect] keep"],
            &[(
                "[collect] history",
                "[collect] history is removed: write since, the first day of history",
            )],
        ));
        let mut not_read = example_plan();
        not_read.config = Some(Changes {
            not_read: Some("no configuration file at /etc/bigbrotr/bigbrotr.toml".to_owned()),
            ..changes(&[], &[])
        });
        let dry_run = "bigbrotr migrate --dry-run";
        let confirm = "bigbrotr migrate --confirm=0014_tags_codec";
        [
            ("migrate/dry-run", dry_run, example_plan()),
            ("migrate/dry-run-no-backup", dry_run, refused),
            ("migrate/dry-run-removed-key", dry_run, removed),
            ("migrate/dry-run-no-file", dry_run, not_read),
            ("migrate/dry-run-views", dry_run, views),
            ("migrate/dry-run-statistics", dry_run, statistics),
            ("migrate/confirm", confirm, confirmed),
            ("migrate/nothing", "bigbrotr migrate", nothing),
            ("migrate/applied", "bigbrotr migrate", applied()),
        ]
        .map(|(name, typed, doc)| Reference::new(name, typed, &doc, migrate))
        .into()
    }

    /// Migrations applied, with a rewrite in each of its states.
    fn applied() -> MigrateDoc {
        let found = check(BackupResult::Found, Some("2027-05-18T0911Z"));
        let mut run = doc(Vec::new(), found, (14, 9));
        run.store.applied = vec![Applied {
            engine: "clickhouse".to_owned(),
            version: 14,
            name: "tags_codec".to_owned(),
        }];
        run.store.views = FileState::Applied;
        run.store.rewrites = ["waiting", "running", "done", "failed"]
            .map(|state| Rewrite {
                name: "0014_tags_codec".to_owned(),
                state: state.to_owned(),
            })
            .to_vec();
        run
    }

    // Property: a `--dry-run` with two pending migrations and no backup at the target names each migration and says the
    // backup is missing, on a terminal and in a pipe (the same lines, the symbols as words, the counts bare), and never
    // says "nothing to apply"; `-q` keeps them. Source of truth: docs/spec/cli.md#migrate ("`--dry-run` prints what is
    // pending, its type, rows, disk needed and an estimate"; the refusal without the `pre-<version>` backup), the
    // symbols and counts of docs/spec/cli.md#output, and the lines that `tests/acceptance/upgrade.sh`
    // reads from a file: `^ +(ch|pg) +NNNN_<name> ` with the word `online`.
    #[test]
    fn plan_names_each_pending_migration() {
        let plan = doc(
            vec![online("clickhouse", "0013_checks_profile"), heavy()],
            check(BackupResult::Missing, None),
            (12, 8),
        );
        let terminal = migrate(&plan, &TERMINAL);
        assert_eq!(
            terminal,
            "schema  clickhouse 0012 → 0014 · postgres 0008\n\
             \x20 ch 0013_checks_profile  online  < 1 s\n\
             \x20 ch 0014_tags_codec      heavy   about 51 min 40 s\n\
             \x20    88 partitions · 1,412,000,000 rows · 310.00 GB\n\
             \x20    needs 22.67 GB free at most, one partition at a time\n\
             \x20    free now 2.30 TB ✓\n\
             backup  ✗ pre-0.5.0 missing: migrate refuses without it\n\
             \x20 bigbrotr backup run --tag pre-0.5.0\n\
             at start: online migrations\n\
             the rewrite of 0014 waits while collection runs on the new schema:\n\
             \x20 bigbrotr migrate --confirm=0014_tags_codec\n"
        );
        assert_eq!(migrate(&plan, &quiet(TERMINAL)), terminal);
        let pipe = migrate(&plan, &PIPE);
        assert_eq!(
            pipe,
            "schema  clickhouse 0012 → 0014 · postgres 0008\n\
             \x20 ch 0013_checks_profile  online  < 1 s\n\
             \x20 ch 0014_tags_codec      heavy   about 51 min 40 s\n\
             \x20    88 partitions · 1412000000 rows · 310.00 GB\n\
             \x20    needs 22.67 GB free at most, one partition at a time\n\
             \x20    free now 2.30 TB ok\n\
             backup  error: pre-0.5.0 missing: migrate refuses without it\n\
             \x20 bigbrotr backup run --tag pre-0.5.0\n\
             at start: online migrations\n\
             the rewrite of 0014 waits while collection runs on the new schema:\n\
             \x20 bigbrotr migrate --confirm=0014_tags_codec\n"
        );
        assert_eq!(migrate(&plan, &quiet(PIPE)), pipe);
        for text in [&terminal, &pipe] {
            assert!(!text.contains("nothing to apply"), "{text}");
        }
    }

    // Property: "nothing to apply" only when nothing was applied and nothing is pending; a run that applied says
    // "applied", with the backup it found and each rewrite with its state, a waiting one with the command of its
    // consent; free disk below the need is marked `!`; the id of a backup is inert. Source of truth:
    // docs/spec/cli.md#migrate and docs/spec/deploy.md#upgrade (the rewrite waits for `--confirm=<migration>`), the
    // symbols of docs/spec/cli.md#output, and docs/spec/security.md#output.
    #[test]
    fn result_backup_and_rewrites() {
        let none = doc(Vec::new(), check(BackupResult::NotNeeded, None), (14, 9));
        assert_eq!(
            migrate(&none, &TERMINAL),
            "✓ nothing to apply · schema clickhouse 0014 · postgres 0009\n"
        );
        assert_eq!(
            migrate(&none, &PIPE),
            "ok nothing to apply · schema clickhouse 0014 · postgres 0009\n"
        );

        let mut run = applied();
        run.store.backup.id = Some("2027-05-18T0911Z\u{202e}\u{1b}[2J".to_owned());
        let terminal = migrate(&run, &TERMINAL);
        assert_eq!(
            terminal,
            "✓ clickhouse 0014_tags_codec applied\n\
             ✓ clickhouse views applied\n\
             backup  pre-0.5.0 of 2027-05-18T0911Z\\u{202e}\\u{001b}[2J ✓\n\
             rewrite 0014_tags_codec waiting\n\
             \x20 bigbrotr migrate --confirm=0014_tags_codec\n\
             rewrite 0014_tags_codec running\n\
             \x20 progress: bigbrotr status\n\
             rewrite 0014_tags_codec done\n\
             rewrite 0014_tags_codec failed\n\
             ✓ applied · schema clickhouse 0014 · postgres 0009\n"
        );
        assert_eq!(
            migrate(&run, &PIPE),
            "ok clickhouse 0014_tags_codec applied\n\
             ok clickhouse views applied\n\
             backup  pre-0.5.0 of 2027-05-18T0911Z\\u{202e}\\u{001b}[2J ok\n\
             rewrite 0014_tags_codec waiting\n\
             \x20 bigbrotr migrate --confirm=0014_tags_codec\n\
             rewrite 0014_tags_codec running\n\
             \x20 progress: bigbrotr status\n\
             rewrite 0014_tags_codec done\n\
             rewrite 0014_tags_codec failed\n\
             ok applied · schema clickhouse 0014 · postgres 0009\n"
        );
        // `-q` leaves out the lines of what was applied.
        assert_eq!(
            migrate(&run, &quiet(TERMINAL)),
            terminal.split_once("views applied\n").unwrap().1
        );

        for (result, line) in [
            (
                BackupResult::Skipped,
                "backup  ! pre-0.5.0 skipped: with --no-backup a rollback is impossible",
            ),
            (
                BackupResult::NoTarget,
                "backup  pre-0.5.0 not checked: no backup target is set",
            ),
            (
                BackupResult::NoRecordRows,
                "backup  pre-0.5.0 not needed: the record holds no row",
            ),
        ] {
            let text = migrate(
                &doc(
                    vec![online("postgres", "0009_own_events")],
                    check(result, None),
                    (14, 8),
                ),
                &TERMINAL,
            );
            assert!(text.lines().any(|l| l == line), "{text}");
            assert!(text.ends_with("at start: online migrations\n"), "{text}");
        }

        let mut low = heavy();
        low.free_bytes = Some(5_000_000_000);
        let text = migrate(
            &doc(vec![low], check(BackupResult::NoRecordRows, None), (13, 9)),
            &TERMINAL,
        );
        assert!(text.contains("free now 5.00 GB !\n"), "{text}");
        let mut unread = heavy();
        unread.free_bytes = None;
        let text = migrate(
            &doc(
                vec![unread],
                check(BackupResult::NoRecordRows, None),
                (13, 9),
            ),
            &TERMINAL,
        );
        assert!(text.contains("free now —\n"), "{text}");
    }
}
