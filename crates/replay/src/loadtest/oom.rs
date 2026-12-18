//! The OOM kills of a container in a run (docs/spec/code.md#load-report, `oom_kill`): the larger of the `oom` events
//! on the Docker event stream and a count over the starts of the container, from a sample of its cgroup and its state
//! each second and once more at `ended_ms`. A restart policy starts a new cgroup that reads `oom_kill 0`, so the end
//! of each start that no step of the harness made counts as a kill (#1429).

use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use super::stack::{self, Restart};

/// One sample of a container: the `oom_kill` of its cgroup (`None`: not readable), then its state (`None`: Docker
/// does not answer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    pub oom_kill: Option<u64>,
    pub state: Option<State>,
}

/// The raw `State.StartedAt` and `State.Status` of a container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub started_at: String,
    pub status: String,
}

/// The sample of `ended_ms` and the second cgroup read after its state read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct End {
    pub probe: Probe,
    pub again: Option<u64>,
}

/// The `oom_kill` of `memory.events` of the cgroup `dir`; `None` when the cgroup is gone.
pub fn read_oom_kill(dir: &Path) -> Option<u64> {
    std::fs::read_to_string(dir.join("memory.events"))
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("oom_kill ")?.trim().parse().ok())
}

/// The OOM kills of one container: the larger of `events` (the `oom` events on the stream) and the sum over its
/// starts, in the order the samples name them, of the larger of the largest `oom_kill` read in that start and 1 when
/// no step ended it. `made` holds the `StartedAt` of each start that a step made. A cgroup read counts for the start
/// that the state read after it names. At `end` a failed read whose state names a `running` start that no sample
/// before named was of the gap before that start: the second read decides for it.
pub fn count(probes: &[Probe], end: &End, made: &[&str], events: u64) -> u64 {
    // (StartedAt, the largest oom_kill read in that start)
    let mut starts: Vec<(&str, u64)> = Vec::new();
    for p in probes {
        if let Some(s) = &p.state {
            add(&mut starts, &s.started_at, p.oom_kill);
        }
    }
    let readable = match &end.probe.state {
        Some(s) => {
            let new = !starts.iter().any(|(at, _)| *at == s.started_at);
            let read = if end.probe.oom_kill.is_none() && new && s.status == "running" {
                end.again
            } else {
                end.probe.oom_kill
            };
            add(&mut starts, &s.started_at, read);
            s.status == "running" && read.is_some()
        }
        None => false,
    };
    let mut sum = 0;
    for (i, (_, oom)) in starts.iter().enumerate() {
        let killed = match starts.get(i + 1) {
            Some((next, _)) => !made.contains(next),
            None => !readable,
        };
        sum += (*oom).max(u64::from(killed));
    }
    sum.max(events)
}

/// Adds the read `oom` to the start `at`, a new start after the others when no sample named it before.
fn add<'a>(starts: &mut Vec<(&'a str, u64)>, at: &'a str, oom: Option<u64>) {
    let oom = oom.unwrap_or(0);
    match starts.iter_mut().find(|(a, _)| *a == at) {
        Some((_, max)) => *max = (*max).max(oom),
        None => starts.push((at, oom)),
    }
}

const EVERY: Duration = Duration::from_secs(1);

/// The samples and the event follower of one container from `since_ms` to the end of the run.
pub struct Watch {
    service: &'static str,
    id: String,
    cgroup: PathBuf,
    stop: Arc<AtomicBool>,
    probes: Arc<Mutex<Vec<Probe>>>,
    sampler: Option<JoinHandle<()>>,
    follower: Child,
    /// The `TimeNano` of each `oom` event read from the stream.
    events: Arc<Mutex<Vec<u128>>>,
    reader: Option<JoinHandle<()>>,
}

/// One sample: the cgroup first, then the state (docs/spec/code.md#load-report: a read of 0 after a kill comes with
/// the state of the next start).
fn probe(service: &'static str, id: &str, cgroup: &Path) -> Probe {
    let oom_kill = read_oom_kill(cgroup);
    let state = stack::inspect(service, id).ok().map(|c| State {
        started_at: c.started_at,
        status: c.status,
    });
    Probe { oom_kill, state }
}

impl Watch {
    /// Follows the `oom` events of the container `id` from `since_ms` and samples it each second.
    pub fn start(service: &'static str, id: &str, since_ms: u64) -> io::Result<Watch> {
        let id = id.trim().to_owned();
        let cgroup = stack::cgroup_of(&id);
        let since = format!("{}.{:03}", since_ms / 1000, since_ms % 1000);
        let mut follower = Command::new("docker")
            .args(["events", "--since", &since, "--filter"])
            .arg(format!("container={id}"))
            .args(["--filter", "event=oom", "--format", "{{.TimeNano}}"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let out = follower
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("docker events: no standard output"))?;
        let events = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&events);
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Ok(t) = line.trim().parse() {
                    crate::lock(&seen).push(t);
                }
            }
        });
        let stop = Arc::new(AtomicBool::new(false));
        // The first sample before the watch returns: a start that the caller makes at once is then a start after it.
        let probes = Arc::new(Mutex::new(vec![probe(service, &id, &cgroup)]));
        let (s, p, dir, who) = (
            Arc::clone(&stop),
            Arc::clone(&probes),
            cgroup.clone(),
            id.clone(),
        );
        let sampler = std::thread::spawn(move || {
            loop {
                std::thread::sleep(EVERY);
                if s.load(Ordering::Relaxed) {
                    break;
                }
                let one = probe(service, &who, &dir);
                crate::lock(&p).push(one);
            }
        });
        Ok(Watch {
            service,
            id,
            cgroup,
            stop,
            probes,
            sampler: Some(sampler),
            follower,
            events,
            reader: Some(reader),
        })
    }

    /// The OOM kills from the start of the watch to `ended_ms`, now: the sample of `ended_ms`, the second cgroup
    /// read, and the count with the starts of `made` of this service. A follower that has ended is an error.
    pub fn end(mut self, ended_ms: u64, made: &[Restart]) -> io::Result<u64> {
        // The sample of `ended_ms` comes after every other: a sample taken while it runs can name the start that its
        // failed cgroup read was the gap before, and that start would count as killed a second time (#1635).
        self.stop_sampler();
        let first = probe(self.service, &self.id, &self.cgroup);
        let again = read_oom_kill(&self.cgroup);
        let end = End {
            probe: first,
            again,
        };
        if let Some(status) = self.follower.try_wait()? {
            let mut err = String::new();
            if let Some(mut e) = self.follower.stderr.take() {
                let _ = e.read_to_string(&mut err);
            }
            return Err(io::Error::other(format!(
                "docker events of {} ended before the end of the run: {status}: {}",
                self.service,
                err.trim()
            )));
        }
        self.halt();
        let limit = u128::from(ended_ms) * 1_000_000;
        let events = crate::lock(&self.events)
            .iter()
            .filter(|t| **t <= limit)
            .count();
        let made: Vec<&str> = made
            .iter()
            .filter(|m| m.service == self.service)
            .map(|m| m.started_at.as_str())
            .collect();
        let probes = std::mem::take(&mut *crate::lock(&self.probes));
        Ok(count(
            &probes,
            &end,
            &made,
            u64::try_from(events).unwrap_or(u64::MAX),
        ))
    }

    /// Stops the sampler and waits for its last sample.
    fn stop_sampler(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.sampler.take() {
            let _ = t.join();
        }
    }

    /// Stops the sampler and the follower.
    fn halt(&mut self) {
        self.stop_sampler();
        let _ = self.follower.kill();
        let _ = self.follower.wait();
        if let Some(t) = self.reader.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.halt();
    }
}
