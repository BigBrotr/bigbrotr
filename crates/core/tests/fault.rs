//! What is a fault of an installation, and what of it a person hears: tables worked by hand
//! (docs/spec/flow.md#alerts).

#![allow(clippy::unwrap_used)]

use bigbrotr_core::doc::IndexStep;
use bigbrotr_core::fault::{
    Backup, Busy, Counted, Disk, FAULTS, Faults, Life, Live, NamedRelay, News, Read, Reading, Role,
    Severity, Unsynced,
};
use bigbrotr_core::service::Service;

const S: i64 = 1_000;
const MIN: i64 = 60 * S;
const H: i64 = 60 * MIN;
const GB: u64 = 1_000_000_000;
const T: i64 = 1_798_761_600_000;

/// All was read, and all is well.
fn well() -> Reading {
    Reading {
        disk: Read::Is(Disk {
            free: 500 * GB,
            low_at: 60 * GB,
            reading_back_stops_at: 50 * GB,
            collecting_stops_at: 40 * GB,
        }),
        growth_a_day: Read::Is(GB),
        stopped_by_disk: Read::Is(false),
        clickhouse_silent_ms: Read::Is(0),
        clickhouse_starts: Read::Is(0),
        postgres_starts: Read::Is(0),
        refused_inserts: Read::Is(0),
        busy: Read::Absent,
        removal_still_ms: Read::Absent,
        behind_ms: Read::Is(900),
        unsynced: Read::Is(Unsynced {
            oldest_ms: 2 * S,
            bytes: 1_000,
        }),
        live: Read::Is(Live {
            relays: 600,
            asked: 700,
        }),
        roles: Read::Is(roles([Life::Well; 3])),
        broken_parts: Read::Is(0),
        clock_offset_s: Read::Is(1),
        counted: Read::Is(Counted::default()),
        backup: Read::Is(backup(H)),
        search_stopped_at: Read::Absent,
        named_down: Read::Is(Vec::new()),
    }
}

fn roles(lives: [Life; 3]) -> Vec<Role> {
    let services = [Service::Collect, Service::Maintain, Service::Serve];
    let roles = services.into_iter().zip(lives);
    roles
        .map(|(service, life)| Role { service, life })
        .collect()
}

fn backup(age_ms: i64) -> Backup {
    Backup {
        age_ms,
        is_there: true,
    }
}

fn free(r: &mut Reading, gb: u64) {
    if let Read::Is(disk) = &mut r.disk {
        disk.free = gb * GB;
    }
}

fn live(relays: u64, asked: u64) -> Read<Live> {
    Read::Is(Live { relays, asked })
}

fn busy(ms: i64) -> Read<Busy> {
    Read::Is(Busy {
        waits: vec![(Service::Collect, ms), (Service::Census, MIN)],
        runs: Some((
            40,
            vec![("default".to_owned(), 35), ("census".to_owned(), 5)],
        )),
    })
}

fn unsynced(oldest_ms: i64) -> Read<Unsynced> {
    Read::Is(Unsynced {
        oldest_ms,
        bytes: 40_000_000,
    })
}

fn killed(times: u32) -> Read<Counted> {
    Read::Is(Counted {
        killed: Some(("overlap".to_owned(), times)),
        ..Counted::default()
    })
}

fn not_whole(tables: &[(&str, i64)]) -> Read<Counted> {
    let tables = tables.iter().map(|(table, ms)| ((*table).to_owned(), *ms));
    Read::Is(Counted {
        not_whole: tables.collect(),
        ..Counted::default()
    })
}

fn named(relays: &[u32]) -> Read<Vec<NamedRelay>> {
    let of = |relay: &u32| NamedRelay {
        relay: *relay,
        host: format!("r{relay}.example.com"),
    };
    Read::Is(relays.iter().map(of).collect())
}

/// `(fault, severity, how long it has to last, still well, a fault, its words, what to type)`
type Case = (
    &'static str,
    Severity,
    i64,
    fn(&mut Reading),
    fn(&mut Reading),
    &'static str,
    &'static [&'static str],
);

const CASES: &[Case] = {
    use Severity::{Critical, Warn};
    &[
        (
            "Disk",
            Critical,
            0,
            // Warned already: the case of the next row but one.
            |_| {},
            |r| free(r, 39),
            "collecting has stopped: 39 GB free, it needs 40 GB",
            &["bigbrotr installation --disk", "bigbrotr apply"],
        ),
        (
            "Disk",
            Critical,
            0,
            |r| r.stopped_by_disk = Read::Absent,
            |r| r.stopped_by_disk = Read::Is(true),
            "collecting has stopped for want of room",
            &["bigbrotr installation --disk", "bigbrotr apply"],
        ),
        (
            "Disk",
            Warn,
            0,
            |r| {
                free(r, 64);
            },
            |r| free(r, 63),
            "older events are read for 13 days more, at 1.0 GB a day",
            &["bigbrotr installation --disk", "bigbrotr apply"],
        ),
        (
            "Disk",
            Warn,
            10 * MIN,
            |r| {
                free(r, 60);
                r.growth_a_day = Read::Is(0);
            },
            |r| {
                free(r, 59);
                r.growth_a_day = Read::Is(0);
            },
            "59 GB free, below 50 GB no older events are read",
            &["bigbrotr installation --disk", "bigbrotr apply"],
        ),
        (
            "EngineDown",
            Critical,
            0,
            |r| r.clickhouse_silent_ms = Read::Is(MIN),
            |r| r.clickhouse_silent_ms = Read::Is(MIN + S),
            "no answer for 1 min",
            &[
                "docker compose up -d --no-recreate clickhouse",
                "docker compose logs clickhouse --tail 50",
            ],
        ),
        (
            "EngineRestarts",
            Critical,
            0,
            |r| r.postgres_starts = Read::Is(1),
            |r| r.postgres_starts = Read::Is(2),
            "postgres started 2 times in 10 min",
            &["docker compose logs postgres --tail 50", "bigbrotr apply"],
        ),
        (
            "EngineRestarts",
            Critical,
            0,
            |r| r.clickhouse_starts = Read::Is(1),
            |r| r.clickhouse_starts = Read::Is(3),
            "clickhouse started 3 times in 10 min",
            &["docker compose logs clickhouse --tail 50", "bigbrotr apply"],
        ),
        (
            "LiveStopped",
            Critical,
            0,
            |r| r.refused_inserts = Read::Is(0),
            |r| r.refused_inserts = Read::Is(1),
            "clickhouse refused 1 write",
            &[
                "bigbrotr installation --disk",
                "docker compose logs collect --tail 50",
            ],
        ),
        (
            "LiveStopped",
            Critical,
            0,
            |r| r.busy = busy(MIN),
            |r| r.busy = busy(6 * MIN),
            "collect waits for 6 min, census waits for 1 min: clickhouse runs 40 of 40 statements (default 35, census 5)",
            &["docker compose restart --no-deps clickhouse"],
        ),
        (
            "LiveStopped",
            Critical,
            0,
            |r| r.removal_still_ms = Read::Is(H),
            |r| r.removal_still_ms = Read::Is(H + MIN),
            "a removal has done nothing for 1 h 1 min",
            &["docker compose restart maintain"],
        ),
        (
            "LiveStopped",
            Critical,
            5 * MIN,
            |r| r.behind_ms = Read::Is(30 * MIN),
            |r| r.behind_ms = Read::Is(31 * MIN),
            "the newest events wait for 31 min",
            &["docker compose logs collect --tail 50"],
        ),
        (
            "LiveStopped",
            Warn,
            2 * MIN,
            |r| r.unsynced = unsynced(5 * MIN),
            |r| r.unsynced = unsynced(6 * MIN),
            "the disk has confirmed nothing for 6 min: postgres keeps 40 MB of live events until then",
            &[
                "sudo dmesg --level err,warn",
                "docker compose logs collect --tail 50",
            ],
        ),
        (
            "NothingLive",
            Critical,
            10 * MIN,
            |r| r.live = live(1, 700),
            |r| r.live = live(0, 700),
            "0 of 700 relays are live",
            &["bigbrotr relays"],
        ),
        (
            "NothingLive",
            Warn,
            10 * MIN,
            |r| r.live = live(0, 0),
            |r| r.live = live(0, 1),
            "the only relay is not live",
            &["bigbrotr relays"],
        ),
        (
            "RoleDown",
            Critical,
            0,
            |_| {},
            |r| r.roles = Read::Is(roles([Life::StartsAgain(4), Life::Well, Life::Well])),
            "collect started 4 times in 10 min",
            &["docker compose logs collect --tail 50"],
        ),
        (
            "RoleDown",
            Critical,
            0,
            |_| {},
            |r| r.roles = Read::Is(roles([Life::Gone(MIN), Life::Well, Life::Gone(H)])),
            "collect gone for 1 min, serve gone for 1 h",
            &[
                "docker compose up -d --no-recreate collect serve",
                "docker compose logs collect serve --tail 50",
            ],
        ),
        (
            "RoleDown",
            Critical,
            0,
            |_| {},
            |r| r.roles = Read::Is(roles([Life::Well, Life::Hangs(11 * MIN), Life::Well])),
            "maintain hangs for 11 min",
            &[
                "docker compose restart maintain",
                "docker compose logs maintain --tail 50",
            ],
        ),
        (
            "RecordPartBroken",
            Critical,
            0,
            |_| {},
            |r| r.broken_parts = Read::Is(2),
            "clickhouse set 2 parts of the record aside",
            &["bigbrotr installation --json"],
        ),
        (
            "ClockOffset",
            Warn,
            0,
            |r| r.clock_offset_s = Read::Is(-60),
            |r| r.clock_offset_s = Read::Is(-61),
            "the clock is 61 s behind",
            &["timedatectl status"],
        ),
        (
            "DerivedLag",
            Warn,
            0,
            |r| r.counted = killed(1),
            |r| r.counted = killed(2),
            "maintain was killed 2 times in a row in overlap, most often for want of memory",
            &["bigbrotr apply"],
        ),
        (
            "DerivedLag",
            Warn,
            H,
            |r| {
                r.counted = Read::Is(Counted {
                    behind_ms: 24 * H,
                    ..Counted::default()
                });
            },
            |r| {
                r.counted = Read::Is(Counted {
                    behind_ms: 25 * H,
                    ..Counted::default()
                });
            },
            "the statistics are 25 h behind",
            &["docker compose logs maintain --tail 50"],
        ),
        (
            "DerivedLag",
            Warn,
            H,
            |r| r.counted = not_whole(&[("tags", 24 * H)]),
            |r| {
                let days = |n: i64| n * 24 * H;
                r.counted = not_whole(&[
                    ("tags", days(5)),
                    ("ids", days(4)),
                    ("spans", days(3)),
                    ("links", days(2)),
                    ("new", H),
                ]);
            },
            "tags, ids, spans and 1 more: not whole for 5 d",
            &["docker compose logs maintain --tail 50"],
        ),
        (
            "BackupLate",
            Warn,
            0,
            |r| r.backup = Read::Is(backup(26 * H)),
            |r| r.backup = Read::Is(backup(27 * H)),
            "the last backup is 27 h old",
            &["bigbrotr backup now"],
        ),
        (
            "BackupLate",
            Warn,
            0,
            |r| r.backup = Read::Absent,
            |r| {
                r.backup = Read::Is(Backup {
                    is_there: false,
                    ..backup(27 * H)
                });
            },
            "no backup yet: the target was set 27 h ago",
            &["bigbrotr backup now"],
        ),
        (
            "BackupLate",
            Warn,
            0,
            |r| r.backup = Read::Is(backup(-H)),
            |r| r.backup = Read::Is(backup(-2 * H)),
            "the last backup is of a time 2 h ahead of this clock",
            &["timedatectl status", "bigbrotr backup now --all"],
        ),
        (
            "TextIndexStopped",
            Warn,
            0,
            |_| {},
            |r| r.search_stopped_at = Read::Is(IndexStep::Merge),
            "the text index was stopped: a merge found too little memory",
            &["bigbrotr apply"],
        ),
        (
            "ListedRelayDown",
            Warn,
            5 * MIN,
            |r| r.named_down = Read::Absent,
            |r| r.named_down = named(&[45, 46, 47, 48, 49]),
            "no answer: r45.example.com (relay 45), r46.example.com (relay 46), r47.example.com (relay 47) and 2 more",
            &["bigbrotr relay 45"],
        ),
    ]
};

/// Each cause of each fault: what is still well, and what is a fault once it has lasted, with its words and what to type.
#[test]
fn each_cause_has_its_bound_its_words_and_its_repair() {
    for (name, severity, hold_ms, still_well, wrong, value, commands) in CASES {
        let mut r = well();
        still_well(&mut r);
        let (faults, news) = Faults::default().after(&r, T);
        let (faults, later) = faults.after(&r, T + 24 * H);
        assert!(news.is_empty() && later.is_empty(), "{value}: {news:?}");
        assert!(faults.standing().is_empty(), "{value}");

        let mut r = well();
        wrong(&mut r);
        let (mut faults, mut news) = Faults::default().after(&r, T);
        if *hold_ms > 0 {
            let (before, none) = faults.after(&r, T + hold_ms - 1);
            assert!(news.is_empty() && none.is_empty(), "{value}: {none:?}");
            (faults, news) = before.after(&r, T + hold_ms);
        }
        let [change] = news.as_slice() else {
            panic!("{value}: {news:?}");
        };
        assert_eq!(change.news, News::Started);
        let stands = faults.standing();
        let [fault] = stands.as_slice() else {
            panic!("{value}: {stands:?}");
        };
        assert_eq!((fault.fault.name, fault.severity), (*name, *severity));
        assert_eq!(
            (fault.value.as_str(), fault.since_ms),
            (*value, T + hold_ms)
        );
        assert_eq!(fault.commands(), *commands, "{value}");

        let (faults, news) = faults.after(&well(), T + 2 * hold_ms + S);
        assert!(faults.standing().is_empty(), "{value}");
        assert!(matches!(news.as_slice(), [c] if c.news == News::Ended && c.fault.value == *value));
    }
    let causes: usize = FAULTS.iter().map(|fault| fault.causes.len()).sum();
    // The full disk and the late backup have two rows each.
    assert_eq!(CASES.len(), causes + 2);
}

/// What was not read starts nothing and ends nothing, and after an hour it is said that nobody could look. What is not
/// there, or what a person stopped, ends.
#[test]
fn what_was_not_read_changes_nothing() {
    let nothing = Reading::default();
    let (faults, news) = Faults::default().after(&nothing, T);
    assert!(news.is_empty() && faults.unread(T + H - 1).is_empty());
    let (faults, _) = faults.after(&nothing, T + H);
    let unread: Vec<&str> = faults.unread(T + H).iter().map(|(f, _)| f.name).collect();
    let all: Vec<&str> = FAULTS.iter().map(|f| f.name).collect();
    assert_eq!(unread, all);
    let (faults, _) = faults.after(&well(), T + H);
    assert!(faults.unread(T + 9 * H).is_empty());

    for (.., hold_ms, _, wrong, value, _) in CASES {
        let mut r = well();
        wrong(&mut r);
        let (faults, _) = Faults::default().after(&r, T);
        let (before, _) = faults.after(&r, T + hold_ms);
        let (faults, news) = before.after(&nothing, T + hold_ms + 9 * H);
        assert!(news.is_empty(), "{value}: {news:?}");
        assert_eq!(faults.standing()[0].value, *value);
    }

    // The bound of the days left was fine before the growth could not be read; the rest of the disk is.
    let mut r = well();
    free(&mut r, 63);
    let (faults, _) = Faults::default().after(&r, T);
    r.growth_a_day = Read::Unread;
    free(&mut r, 500);
    let (faults, news) = faults.after(&r, T + MIN);
    assert!(news.is_empty() && faults.standing().len() == 1);

    let mut r = well();
    r.live = live(0, 700);
    let (faults, _) = Faults::default().after(&r, T);
    let (faults, _) = faults.after(&r, T + 10 * MIN);
    r.live = Read::Absent;
    let (_, news) = faults.after(&r, T + 11 * MIN);
    assert_eq!(news[0].news, News::Ended);
}

/// One thing that breaks is one message, that of its cause. What is still there when the cause has ended is told then. A
/// cause that only warns hides nothing, and a fault that stood before its cause goes on.
#[test]
fn one_thing_that_breaks_is_one_message() {
    let names = |faults: &Faults| -> Vec<&str> {
        let all = faults.standing();
        all.iter().map(|f| f.fault.name).collect()
    };
    let mut r = well();
    free(&mut r, 39);
    r.clickhouse_silent_ms = Read::Is(H);
    r.behind_ms = Read::Is(H);
    r.roles = Read::Is(roles([Life::Gone(H); 3]));
    r.broken_parts = Read::Is(1);
    let (faults, news) = Faults::default().after(&r, T);
    assert_eq!(names(&faults), ["Disk", "RecordPartBroken"]);
    assert_eq!(news.len(), 2);

    free(&mut r, 500);
    let (faults, _) = faults.after(&r, T + MIN);
    assert_eq!(names(&faults), ["EngineDown", "RecordPartBroken"]);

    r.clickhouse_silent_ms = Read::Is(0);
    let (faults, _) = faults.after(&r, T + 2 * MIN);
    assert_eq!(names(&faults), ["RoleDown", "RecordPartBroken"]);

    r.clickhouse_silent_ms = Read::Is(H);
    let (faults, _) = faults.after(&r, T + 3 * MIN);
    let both = ["EngineDown", "RoleDown", "RecordPartBroken"];
    assert_eq!(names(&faults), both);

    let mut r = well();
    free(&mut r, 59);
    r.roles = Read::Is(roles([Life::Gone(H); 3]));
    let (faults, _) = Faults::default().after(&r, T);
    assert_eq!(names(&faults), ["Disk", "RoleDown"]);

    for (at, fault) in FAULTS.iter().enumerate() {
        for cause in fault.because {
            let before = FAULTS[..at].iter().any(|f| f.name == *cause);
            assert!(before, "{}: {cause} comes after it", fault.name);
        }
    }
}

/// It is news when a fault gets worse or better, and it stands since it began. It says one thing for each repair: two causes
/// with one repair are the worse one, and two that want another are both there.
#[test]
fn a_fault_that_gets_worse_is_news() {
    let mut r = well();
    free(&mut r, 59);
    let (faults, news) = Faults::default().after(&r, T);
    assert_eq!(news[0].fault.severity, Severity::Warn);
    free(&mut r, 39);
    let (faults, news) = faults.after(&r, T + 10 * MIN);
    let [worse] = news.as_slice() else {
        panic!("{news:?}");
    };
    assert_eq!((worse.news, worse.fault.since_ms), (News::Worse, T));
    let full = "collecting has stopped: 39 GB free, it needs 40 GB";
    assert_eq!(worse.fault.value, full);
    assert_eq!(worse.fault.commands().len(), 2);

    let (faults, news) = faults.after(&r, T + 11 * MIN);
    assert!(news.is_empty());
    free(&mut r, 59);
    let (faults, news) = faults.after(&r, T + 12 * MIN);
    assert_eq!(news[0].news, News::Better);
    let (_, news) = faults.after(&well(), T + 13 * MIN);
    assert_eq!((news[0].news, news[0].fault.since_ms), (News::Ended, T));

    let mut r = well();
    r.refused_inserts = Read::Is(7);
    r.removal_still_ms = Read::Is(2 * H);
    let (faults, _) = Faults::default().after(&r, T);
    let both = &faults.standing()[0];
    let want = "clickhouse refused 7 writes; a removal has done nothing for 2 h";
    assert_eq!(both.value, want);
    assert_eq!(both.commands()[2], "docker compose restart maintain");
}

/// A start of maintain goes on from what it kept: nothing is told twice, and what has lasted goes on lasting.
#[test]
fn a_restart_tells_nothing_twice() {
    let mut r = well();
    r.clock_offset_s = Read::Is(90);
    r.live = live(0, 700);
    let (faults, news) = Faults::default().after(&r, T);
    assert_eq!(news.len(), 1);
    let kept = serde_json::to_string(&faults).unwrap();
    let back: Faults = serde_json::from_str(&kept).unwrap();
    assert_eq!(back, faults);
    let (back, news) = back.after(&r, T + 10 * MIN);
    assert_eq!(news.len(), 1);
    assert_eq!(news[0].fault.fault.name, "NothingLive");
    assert_eq!(back.standing()[1].since_ms, T);
}
