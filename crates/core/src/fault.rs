//! What can be wrong with an installation that a person has to put right (docs/spec/flow.md#alerts): each fault with its
//! causes, and of each cause what it looks at, how long it has to last and what to do. What was read goes in, what is
//! wrong comes out: nothing here reads, writes or sends. A fault is one message when it starts, when it gets better or
//! worse, and when it ends.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::doc::IndexStep;
use crate::num::disk_size;
use crate::service::Service;
use crate::sign::may_sign;
use crate::time::age;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// Room for fewer days than this, at the growth of the last 7.
const DAYS_LEFT: u64 = 14;
/// ClickHouse that starts again as it should answers before this.
const SILENT_MS: i64 = MINUTE_MS;
/// A role that waits this long for ClickHouse to take a statement, before it is late itself.
const BUSY_MS: i64 = MINUTE_MS;
/// Longer than one statement of a removal takes on a disk that keeps up.
const REMOVAL_STANDS_MS: i64 = HOUR_MS;
const BEHIND_MS: i64 = 30 * MINUTE_MS;
/// A sync of a disk that is only busy took 37 s at most.
const UNSYNCED_MS: i64 = 5 * MINUTE_MS;
const BACKUP_MS: i64 = 26 * HOUR_MS;
/// Each run goes on from the last table that ended, so one kill, as by a restart of the host, holds nothing back.
const KILLS: u32 = 2;
/// A value that nothing could read for so long is a fact of its own.
const UNREAD_MS: i64 = HOUR_MS;
/// So many names stand in a value, and then how many more there are.
const NAMED: usize = 3;
/// What stands in `Cause::fix` for the services or the relay that it is about.
const IT: &str = "<it>";

/// What was read of one part of an installation.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Read<T> {
    /// Nothing answered: that starts no fault and ends none.
    #[default]
    Unread,
    /// This installation has no such part, or a person stopped it.
    Absent,
    Is(T),
}

impl<T> Read<T> {
    fn look(&self, wrong: impl FnOnce(&T) -> Option<Wrong>) -> Seen {
        match self {
            Read::Unread => Seen::Unread,
            Read::Absent => Seen::Well,
            Read::Is(value) => wrong(value).map_or(Seen::Well, Seen::Wrong),
        }
    }
}

/// What was read of an installation at one time. The default is that of a tick at which nothing answered.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    pub disk: Read<Disk>,
    /// By the last 7 days, bytes a day.
    pub growth_a_day: Read<u64>,
    /// Collect has closed its live connections for want of room.
    pub stopped_by_disk: Read<bool>,
    /// For how long ClickHouse has not answered; 0 when it does.
    pub clickhouse_silent_ms: Read<i64>,
    /// How often each started in the last 10 min.
    pub clickhouse_starts: Read<u32>,
    pub postgres_starts: Read<u32>,
    /// What ClickHouse refused to store in the last 10 min.
    pub refused_inserts: Read<u64>,
    pub busy: Read<Busy>,
    /// For how long a removal for which collect waits has done nothing.
    pub removal_still_ms: Read<i64>,
    /// How long the newest events wait to be stored.
    pub behind_ms: Read<i64>,
    pub unsynced: Read<Unsynced>,
    pub live: Read<Live>,
    pub roles: Read<Vec<Role>>,
    /// The parts of the record that ClickHouse set aside as damaged.
    pub broken_parts: Read<u64>,
    /// How far the clock of this host is ahead, seconds.
    pub clock_offset_s: Read<i64>,
    pub counted: Read<Counted>,
    pub backup: Read<Backup>,
    /// The step at which the memory was not enough for the text index, so that it was stopped.
    pub search_stopped_at: Read<IndexStep>,
    /// Of the relays that a person named in the settings, those that do not answer.
    pub named_down: Read<Vec<NamedRelay>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Disk {
    pub free: u64,
    /// Below each of these: a person hears of it, older events are not read, nothing is read.
    pub low_at: u64,
    pub reading_back_stops_at: u64,
    pub collecting_stops_at: u64,
}

/// ClickHouse runs as many statements as it takes, and some wait.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Busy {
    /// Who waits, and for how long, the longest first.
    pub waits: Vec<(Service, i64)>,
    /// The most that it runs at one time, and those that run now, by user.
    pub runs: Option<(u64, Vec<(String, u64)>)>,
}

/// The live events that PostgreSQL keeps until the disk of ClickHouse has them for sure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unsynced {
    pub oldest_ms: i64,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Live {
    pub relays: u64,
    pub asked: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Role {
    pub service: Service,
    pub life: Life,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Life {
    /// It ticks, or it is slow and nothing says that it hangs.
    Well,
    /// Its process lives and does nothing, for so long.
    Hangs(i64),
    /// It has no process, and its last sign is so old.
    Gone(i64),
    /// So many times in 10 min.
    StartsAgain(u32),
}

/// How far what is counted from the record is behind it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counted {
    /// Since the end of the oldest day that is not counted; 0 with none.
    pub behind_ms: i64,
    /// The tables that are not whole, and for how long, the longest first.
    pub not_whole: Vec<(String, i64)>,
    /// The job in which maintain was killed, and how often in a row.
    pub killed: Option<(String, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backup {
    /// Since the last night that was saved, or since the target was set when none was; below 0 when that night is not here
    /// yet.
    pub age_ms: i64,
    pub is_there: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedRelay {
    pub relay: u32,
    /// Never the whole address, which can hold a secret.
    pub host: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// All works, and a person must act soon.
    Warn,
    /// What is stored, or what comes now, is at risk.
    Critical,
}

/// What a cause found.
enum Seen {
    Unread,
    Well,
    Wrong(Wrong),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Wrong {
    /// What was measured, in words.
    value: String,
    /// What stands for `IT` in the repair.
    it: String,
}

fn wrong(value: String) -> Wrong {
    let it = String::new();
    Wrong { value, it }
}

/// One way in which a fault comes.
#[derive(Debug)]
pub struct Cause {
    /// For the Guide.
    pub when: &'static str,
    pub severity: Severity,
    /// It has to last so long.
    pub hold_ms: i64,
    /// What to do. A command stands between back quotes, and nothing else does.
    pub fix: &'static str,
    look: fn(&Reading) -> Seen,
}

#[derive(Debug)]
pub struct Fault {
    pub name: &'static str,
    /// What it means for the person who reads it.
    pub says: &'static str,
    /// It does not start while one of these is critical: one thing that breaks is one message, that of its cause.
    pub because: &'static [&'static str],
    /// The worst first.
    pub causes: &'static [Cause],
}

/// Each fault, after those that can bring it about.
pub const FAULTS: &[Fault] = &[
    Fault {
        name: "Disk",
        says: "without room nothing is read from the relays, and when an event came cannot be known later",
        because: &[],
        causes: &[
            Cause {
                when: "the free room is below the bound at which collecting stops, or collect has stopped for it",
                severity: Severity::Critical,
                hold_ms: 0,
                fix: FREE_ROOM,
                look: |r| match (&r.disk, &r.stopped_by_disk) {
                    (_, Read::Absent) => Seen::Well,
                    (Read::Is(d), _) if d.free < d.collecting_stops_at => {
                        let [free, bound] = [d.free, d.collecting_stops_at].map(disk_size);
                        Seen::Wrong(wrong(format!(
                            "collecting has stopped: {free} free, it needs {bound}"
                        )))
                    }
                    (_, Read::Is(true)) => {
                        Seen::Wrong(wrong("collecting has stopped for want of room".to_owned()))
                    }
                    // Room alone does not end it: collect has to go on.
                    (Read::Is(_), Read::Is(false)) => Seen::Well,
                    _ => Seen::Unread,
                },
            },
            Cause {
                when: "at the growth of the last 7 days older events are not read any more in less than 14 days",
                severity: Severity::Warn,
                hold_ms: 0,
                fix: FREE_ROOM,
                look: |r| match (&r.disk, &r.growth_a_day) {
                    (Read::Is(d), Read::Is(growth)) => {
                        let left = d.free.saturating_sub(d.reading_back_stops_at);
                        if left >= growth.saturating_mul(DAYS_LEFT) {
                            return Seen::Well;
                        }
                        Seen::Wrong(wrong(format!(
                            "older events are read for {} days more, at {} a day",
                            left / growth,
                            disk_size(*growth)
                        )))
                    }
                    (Read::Is(_), Read::Absent) => Seen::Well,
                    _ => Seen::Unread,
                },
            },
            Cause {
                when: "the free room is below twice what the settings keep free, for 10 min",
                severity: Severity::Warn,
                hold_ms: 10 * MINUTE_MS,
                fix: FREE_ROOM,
                look: |r| {
                    r.disk.look(|d| {
                        let [free, bound] = [d.free, d.reading_back_stops_at].map(disk_size);
                        (d.free < d.low_at).then(|| {
                            wrong(format!(
                                "{free} free, below {bound} no older events are read"
                            ))
                        })
                    })
                },
            },
        ],
    },
    Fault {
        name: "EngineDown",
        says: "the database of the events does not answer in time; while it does not, nothing new is stored",
        because: &["Disk"],
        causes: &[Cause {
            when: "ClickHouse has given no answer in time for 60 s",
            severity: Severity::Critical,
            hold_ms: 0,
            fix: "`docker compose up -d --no-recreate clickhouse`; `docker compose logs clickhouse --tail 50` says why",
            look: |r| {
                r.clickhouse_silent_ms.look(|ms| {
                    (*ms > SILENT_MS).then(|| wrong(format!("no answer for {}", lasted(*ms))))
                })
            },
        }],
    },
    Fault {
        name: "EngineRestarts",
        says: "a database ends and starts again and again, most often because it has too little memory",
        because: &["Disk"],
        causes: &[
            Cause {
                when: "PostgreSQL started more than once in 10 min",
                severity: Severity::Critical,
                hold_ms: 0,
                fix: "`docker compose logs postgres --tail 50` (signal 9: it had no memory left); more memory in \
                      [machine] of bigbrotr.toml, then `bigbrotr apply`",
                look: |r| r.postgres_starts.look(|n| starts("postgres", *n)),
            },
            Cause {
                when: "ClickHouse started more than once in 10 min",
                severity: Severity::Critical,
                hold_ms: 0,
                fix: "`docker compose logs clickhouse --tail 50`; more memory in [machine] of bigbrotr.toml, then \
                      `bigbrotr apply`",
                look: |r| r.clickhouse_starts.look(|n| starts("clickhouse", *n)),
            },
        ],
    },
    Fault {
        name: "LiveStopped",
        says: "what the relays send now is not stored, or not for sure; nothing that was stored is lost",
        because: &["Disk", "EngineDown", "EngineRestarts"],
        causes: &[
            Cause {
                when: "ClickHouse refused to store something in the last 10 min",
                severity: Severity::Critical,
                hold_ms: 0,
                fix: "`bigbrotr installation --disk`; `docker compose logs collect --tail 50` has the refusal",
                look: |r| {
                    r.refused_inserts.look(|n| {
                        (*n > 0).then(|| {
                            wrong(format!(
                                "clickhouse refused {}",
                                many(*n, "write", "writes")
                            ))
                        })
                    })
                },
            },
            Cause {
                when: "a role has waited for 60 s, as ClickHouse runs as many statements as it takes",
                severity: Severity::Critical,
                hold_ms: 0,
                fix: "stop the program whose user the value names; `docker compose restart --no-deps clickhouse` ends \
                      every statement, and what is stored stays",
                look: |r| r.busy.look(busy),
            },
            Cause {
                when: "a removal for which collect waits has done nothing for 1 h",
                severity: Severity::Critical,
                hold_ms: 0,
                fix: "`docker compose restart maintain` goes on with it from its last step",
                look: |r| {
                    r.removal_still_ms.look(|ms| {
                        let value = || format!("a removal has done nothing for {}", lasted(*ms));
                        (*ms > REMOVAL_STANDS_MS).then(|| wrong(value()))
                    })
                },
            },
            Cause {
                // After an outage as long, what waited is stored in some minutes.
                when: "the newest events have waited for 30 min to be stored, for 5 min",
                severity: Severity::Critical,
                hold_ms: 5 * MINUTE_MS,
                fix: "`docker compose logs collect --tail 50` has the error of the write that is tried again",
                look: |r| {
                    r.behind_ms.look(|ms| {
                        let value = || format!("the newest events wait for {}", lasted(*ms));
                        (*ms > BEHIND_MS).then(|| wrong(value()))
                    })
                },
            },
            Cause {
                // After a stop of collect its old events are sent again and are safe before that.
                when: "the disk has not confirmed for 5 min what was written to it, for 2 min",
                severity: Severity::Warn,
                hold_ms: 2 * MINUTE_MS,
                fix: "`sudo dmesg --level err,warn` names an error of the disk; `docker compose logs collect --tail 50`",
                look: |r| {
                    r.unsynced.look(|u| {
                        (u.oldest_ms > UNSYNCED_MS).then(|| {
                            let (waits, size) = (lasted(u.oldest_ms), disk_size(u.bytes));
                            wrong(format!(
                                "the disk has confirmed nothing for {waits}: postgres keeps {size} of live events until \
                                 then"
                            ))
                        })
                    })
                },
            },
        ],
    },
    Fault {
        name: "NothingLive",
        says: "no relay sends its new events here, and when they came cannot be known later",
        because: &["Disk"],
        causes: &[
            Cause {
                when: "several relays are asked and none is live, for 10 min",
                severity: Severity::Critical,
                hold_ms: 10 * MINUTE_MS,
                fix: "`bigbrotr relays` has the reason of each; when no connection works, look at the network and the DNS \
                      of this host first",
                look: |r| {
                    r.live.look(|l| {
                        (l.relays == 0 && l.asked > 1)
                            .then(|| wrong(format!("0 of {} relays are live", l.asked)))
                    })
                },
            },
            Cause {
                // That is no fault of the installation.
                when: "the only relay that is asked is not live, for 10 min",
                severity: Severity::Warn,
                hold_ms: 10 * MINUTE_MS,
                fix: "`bigbrotr relays` has the reason",
                look: |r| {
                    r.live.look(|l| {
                        (l.relays == 0 && l.asked == 1)
                            .then(|| wrong("the only relay is not live".to_owned()))
                    })
                },
            },
        ],
    },
    Fault {
        name: "RoleDown",
        says: "a part of the program does not run",
        because: &["Disk", "EngineDown", "EngineRestarts"],
        causes: &[
            Cause {
                when: "a role ended and started again more than 3 times in 10 min",
                severity: Severity::Critical,
                hold_ms: 0,
                fix: "`docker compose logs <it> --tail 50` has the reason",
                look: |r| {
                    roles(r, |life| match life {
                        Life::StartsAgain(n) => Some(format!("started {n} times in 10 min")),
                        _ => None,
                    })
                },
            },
            Cause {
                when: "a role that nobody stopped has no process, and gave no sign for 30 s",
                severity: Severity::Critical,
                hold_ms: 0,
                fix: "`docker compose up -d --no-recreate <it>`; `docker compose logs <it> --tail 50`",
                look: |r| {
                    roles(r, |life| match life {
                        Life::Gone(ms) => Some(format!("gone for {}", lasted(ms))),
                        _ => None,
                    })
                },
            },
            Cause {
                when: "the process of a role lives, and has done nothing for 10 min",
                severity: Severity::Critical,
                hold_ms: 0,
                fix: "`docker compose restart <it>`; `docker compose logs <it> --tail 50`",
                look: |r| {
                    roles(r, |life| match life {
                        Life::Hangs(ms) => Some(format!("hangs for {}", lasted(ms))),
                        _ => None,
                    })
                },
            },
        ],
    },
    Fault {
        name: "RecordPartBroken",
        says: "stored events are damaged on this disk. maintain brings them back from the backup; what no copy has is only \
               in these files, and they stay",
        because: &[],
        causes: &[Cause {
            when: "ClickHouse has set a part of the record aside as damaged",
            severity: Severity::Critical,
            hold_ms: 0,
            fix: "delete nothing; `bigbrotr installation --json` goes into an issue",
            look: |r| {
                r.broken_parts.look(|n| {
                    (*n > 0).then(|| {
                        let parts = many(*n, "part", "parts");
                        wrong(format!("clickhouse set {parts} of the record aside"))
                    })
                })
            },
        }],
    },
    Fault {
        name: "ClockOffset",
        says: "the clock of this host is wrong: nothing is signed, and the time at which each event came is wrong too",
        because: &[],
        causes: &[Cause {
            when: "the clock is more than 60 s from that of the hosts that answer",
            severity: Severity::Warn,
            hold_ms: 0,
            fix: "`timedatectl status` says whether this host keeps its time",
            look: |r| {
                r.clock_offset_s.look(|s| {
                    let way = if *s < 0 { "behind" } else { "ahead" };
                    let value = || format!("the clock is {} s {way}", s.unsigned_abs());
                    (!may_sign(Some(*s))).then(|| wrong(value()))
                })
            },
        }],
    },
    Fault {
        name: "DerivedLag",
        says: "the statistics, or a search by id or tag, do not have the newest events",
        because: &["Disk", "EngineDown", "EngineRestarts"],
        causes: &[
            Cause {
                when: "maintain was killed twice in a row in the same job",
                severity: Severity::Warn,
                hold_ms: 0,
                fix: "more memory in [machine] of bigbrotr.toml, then `bigbrotr apply`",
                look: |r| {
                    r.counted.look(|c| {
                        let (job, kills) = c.killed.as_ref().filter(|(_, n)| *n >= KILLS)?;
                        Some(wrong(format!(
                            "maintain was killed {kills} times in a row in {job}, most often for want of memory"
                        )))
                    })
                },
            },
            Cause {
                // After a pause of this host its days close at once, and are counted in that time.
                when: "a day that ended 24 h ago is not counted, for 1 h",
                severity: Severity::Warn,
                hold_ms: HOUR_MS,
                fix: "`docker compose logs maintain --tail 50` has the error of a job that fails each time",
                look: |r| {
                    r.counted.look(|c| {
                        let value = || format!("the statistics are {} behind", lasted(c.behind_ms));
                        (c.behind_ms > DAY_MS).then(|| wrong(value()))
                    })
                },
            },
            Cause {
                when: "a table that is counted from the record is not whole for 24 h, for 1 h",
                severity: Severity::Warn,
                hold_ms: HOUR_MS,
                fix: "`docker compose logs maintain --tail 50` has the error of a job that fails each time",
                look: |r| {
                    r.counted.look(|c| {
                        let late = c.not_whole.iter().filter(|(_, ms)| *ms > DAY_MS);
                        let late: Vec<&(String, i64)> = late.collect();
                        let (_, longest) = late.first()?;
                        let tables = named(late.iter().map(|(table, _)| table.clone()));
                        let waits = lasted(*longest);
                        Some(wrong(format!("{tables}: not whole for {waits}")))
                    })
                },
            },
        ],
    },
    Fault {
        name: "BackupLate",
        says: "a fault of this disk now would cost more than a day of events",
        because: &[],
        causes: &[
            Cause {
                when: "the last night that was saved is 26 h old",
                severity: Severity::Warn,
                hold_ms: 0,
                fix: "`bigbrotr backup now` saves what is new, or shows why it cannot",
                look: |r| {
                    r.backup.look(|b| {
                        let ago = lasted(b.age_ms);
                        (b.age_ms > BACKUP_MS).then(|| {
                            wrong(if b.is_there {
                                format!("the last backup is {ago} old")
                            } else {
                                format!("no backup yet: the target was set {ago} ago")
                            })
                        })
                    })
                },
            },
            Cause {
                when: "the last backup is of a time more than 1 h ahead of the clock of this host, so none is made",
                severity: Severity::Warn,
                hold_ms: 0,
                fix: "`timedatectl status` says whether this host keeps its time; when it does, `bigbrotr backup now --all`",
                look: |r| {
                    r.backup.look(|b| {
                        let ahead = || lasted(b.age_ms.saturating_neg());
                        let value = || {
                            format!(
                                "the last backup is of a time {} ahead of this clock",
                                ahead()
                            )
                        };
                        (b.age_ms < -HOUR_MS).then(|| wrong(value()))
                    })
                },
            },
        ],
    },
    Fault {
        name: "TextIndexStopped",
        says: "a search for words gives nothing; all else goes on",
        because: &["Disk"],
        causes: &[Cause {
            when: "the memory was not enough for the text index, and the search is still on in the settings",
            severity: Severity::Warn,
            hold_ms: 0,
            fix: "more memory in [machine] of bigbrotr.toml, or the search off, then `bigbrotr apply`",
            look: |r| {
                r.search_stopped_at.look(|step| {
                    let step = match step {
                        IndexStep::Insert => "a write",
                        IndexStep::Merge => "a merge",
                        IndexStep::Build => "the build",
                    };
                    Some(wrong(format!(
                        "the text index was stopped: {step} found too little memory"
                    )))
                })
            },
        }],
    },
    Fault {
        name: "ListedRelayDown",
        says: "a relay that you named in the settings does not answer",
        because: &[],
        causes: &[Cause {
            when: "a relay of the settings gives no answer, for 5 min",
            severity: Severity::Warn,
            hold_ms: 5 * MINUTE_MS,
            fix: "`bigbrotr relay <it>` has the reason",
            look: |r| {
                r.named_down.look(|down| {
                    let it = down.first()?.relay.to_string();
                    let of = |r: &NamedRelay| format!("{} (relay {})", r.host, r.relay);
                    let value = format!("no answer: {}", named(down.iter().map(of)));
                    Some(Wrong { value, it })
                })
            },
        }],
    },
];

const FREE_ROOM: &str = "`bigbrotr installation --disk` says what takes the room; add room, or keep less in [keep] of \
                         bigbrotr.toml, then `bigbrotr apply`";

/// How long something lasted.
fn lasted(ms: i64) -> String {
    age(u64::try_from(ms).unwrap_or(0))
}

fn many(n: u64, one: &str, more: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { more })
}

/// The first `NAMED` of `names`, and how many more there are.
fn named(names: impl ExactSizeIterator<Item = String>) -> String {
    let more = names.len().saturating_sub(NAMED);
    let first: Vec<String> = names.take(NAMED).collect();
    let more = (more > 0).then(|| format!(" and {more} more"));
    first.join(", ") + &more.unwrap_or_default()
}

/// One start is that of an upgrade or of a changed setting.
fn starts(engine: &str, n: u32) -> Option<Wrong> {
    (n > 1).then(|| wrong(format!("{engine} started {n} times in 10 min")))
}

fn busy(busy: &Busy) -> Option<Wrong> {
    busy.waits.first().filter(|(_, ms)| *ms > BUSY_MS)?;
    let waits = busy.waits.iter();
    let waits = waits.map(|(role, ms)| format!("{} waits for {}", role.name(), lasted(*ms)));
    let runs = busy.runs.as_ref().map(|(most, users)| {
        let now: u64 = users.iter().map(|(_, n)| n).sum();
        let users = named(users.iter().map(|(user, n)| format!("{user} {n}")));
        format!(": clickhouse runs {now} of {most} statements ({users})")
    });
    Some(wrong(named(waits) + &runs.unwrap_or_default()))
}

/// The roles of which `says` has something to say.
fn roles(r: &Reading, says: fn(Life) -> Option<String>) -> Seen {
    r.roles.look(|roles| {
        let found = roles.iter().filter_map(|role| {
            let name = role.service.name();
            Some((name, format!("{name} {}", says(role.life)?)))
        });
        let (names, values): (Vec<&str>, Vec<String>) = found.unzip();
        let (value, it) = (values.join(", "), names.join(" "));
        (!value.is_empty()).then_some(Wrong { value, it })
    })
}

/// How each fault stands, from one tick to the next.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Faults(BTreeMap<String, Standing>);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Standing {
    /// When it started; `None`: it does not stand.
    since_ms: Option<i64>,
    /// One for each of `Fault::causes`.
    causes: Vec<Held>,
}

/// How a cause stands.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Held {
    /// Since when it is there; `None`: it is not.
    since_ms: Option<i64>,
    /// It has lasted long enough.
    fires: bool,
    wrong: Wrong,
    /// Since when nothing answers what it looks at.
    unread_ms: Option<i64>,
}

impl Held {
    fn step(&mut self, seen: Seen, hold_ms: i64, now_ms: i64) {
        match seen {
            Seen::Unread => {
                self.unread_ms.get_or_insert(now_ms);
            }
            Seen::Well => *self = Held::default(),
            Seen::Wrong(wrong) => {
                let since_ms = *self.since_ms.get_or_insert(now_ms);
                self.fires |= now_ms.saturating_sub(since_ms) >= hold_ms;
                (self.wrong, self.unread_ms) = (wrong, None);
            }
        }
    }
}

/// A fault that stands.
#[derive(Clone, Debug)]
pub struct Stands {
    pub fault: &'static Fault,
    pub severity: Severity,
    pub since_ms: i64,
    /// What was measured, the worst first: one text for each thing to do, so of a full disk not that it is low too.
    pub value: String,
    pub fix: String,
}

impl Stands {
    fn of(fault: &'static Fault, standing: &Standing) -> Option<Stands> {
        let causes = fault.causes.iter().zip(&standing.causes);
        let causes: Vec<(&Cause, &Held)> = causes.filter(|(_, held)| held.fires).collect();
        let (mut values, mut fixes) = (Vec::new(), Vec::new());
        for (cause, held) in &causes {
            let fix = cause.fix.replace(IT, &held.wrong.it);
            if !fixes.contains(&fix) {
                values.push(held.wrong.value.as_str());
                fixes.push(fix);
            }
        }
        Some(Stands {
            fault,
            severity: causes.iter().map(|(cause, _)| cause.severity).max()?,
            since_ms: standing.since_ms?,
            value: values.join("; "),
            fix: fixes.join(". "),
        })
    }

    /// What to type, in order.
    pub fn commands(&self) -> Vec<String> {
        let quoted = self.fix.split('`').skip(1).step_by(2);
        quoted.map(str::to_owned).collect()
    }
}

/// What a person hears of a fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum News {
    Started,
    Worse,
    Better,
    /// `Change::fault` is how it stood last.
    Ended,
}

#[derive(Clone, Debug)]
pub struct Change {
    pub news: News,
    pub fault: Stands,
}

impl Faults {
    /// The faults after what was read at `now_ms`, and what of them is news.
    pub fn after(&self, r: &Reading, now_ms: i64) -> (Faults, Vec<Change>) {
        let (mut next, mut changes) = (Faults::default(), Vec::new());
        for fault in FAULTS {
            let before = self.0.get(fault.name).cloned().unwrap_or_default();
            let is_explained = before.since_ms.is_none()
                && (next.standing()).iter().any(|cause| {
                    cause.severity == Severity::Critical
                        && fault.because.contains(&cause.fault.name)
                });
            let mut now = before.clone();
            now.causes.resize_with(fault.causes.len(), Held::default);
            for (held, cause) in now.causes.iter_mut().zip(fault.causes) {
                let seen = if is_explained {
                    Seen::Well
                } else {
                    (cause.look)(r)
                };
                held.step(seen, cause.hold_ms, now_ms);
            }
            let fires = now.causes.iter().any(|held| held.fires);
            now.since_ms = fires.then(|| before.since_ms.unwrap_or(now_ms));
            let stands = (Stands::of(fault, &before), Stands::of(fault, &now));
            changes.extend(
                match stands {
                    (None, Some(fault)) => Some((News::Started, fault)),
                    (Some(was), Some(fault)) if was.severity < fault.severity => {
                        Some((News::Worse, fault))
                    }
                    (Some(was), Some(fault)) if was.severity > fault.severity => {
                        Some((News::Better, fault))
                    }
                    (Some(fault), None) => Some((News::Ended, fault)),
                    _ => None,
                }
                .map(|(news, fault)| Change { news, fault }),
            );
            next.0.insert(fault.name.to_owned(), now);
        }
        (next, changes)
    }

    /// Those that stand, in the order of `FAULTS`.
    pub fn standing(&self) -> Vec<Stands> {
        let all = FAULTS.iter();
        all.filter_map(|fault| Stands::of(fault, self.0.get(fault.name)?))
            .collect()
    }

    /// The faults that nothing could look for since a time over an hour ago: one that is there would not be seen.
    pub fn unread(&self, now_ms: i64) -> Vec<(&'static Fault, i64)> {
        let of = |fault: &'static Fault| {
            let causes = self.0.get(fault.name)?.causes.iter();
            let since_ms = causes.filter_map(|held| held.unread_ms).min()?;
            (now_ms.saturating_sub(since_ms) >= UNREAD_MS).then_some((fault, since_ms))
        };
        FAULTS.iter().filter_map(of).collect()
    }
}
