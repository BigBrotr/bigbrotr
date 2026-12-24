//! The numbers of the probe of the host in words, the same in `init` and `doctor` (docs/spec/deploy.md#host-probe).

use bigbrotr_store::ops::doctor::{DiskSpeed, DiskState, HostProbe, MemoryRoom, ProcessorSpeed};

use super::form::{gb1, span, thousands};
use crate::machine::probe::STALL_MS;

pub(crate) fn disk(d: &DiskSpeed) -> String {
    let state = match d.state {
        DiskState::Ok => "",
        DiskState::Busy => ", busy",
        DiskState::TooSlow => ", slow",
    };
    let stall = if d.longest_ms >= STALL_MS {
        format!(", one took {}", span(d.longest_ms))
    } else {
        String::new()
    };
    format!(
        "disk {} synced writes a second ({} needed){state}{stall}",
        thousands(d.synced_writes_per_s),
        thousands(d.needed_per_s)
    )
}

/// For collect against the need; with no relays yet, for each core.
pub(crate) fn processor(p: &ProcessorSpeed) -> String {
    match (p.collect_per_s, p.needed_per_s) {
        (Some(collect), Some(needed)) => format!(
            "processor {} signature checks a second ({} needed)",
            thousands(collect),
            thousands(needed)
        ),
        _ => format!(
            "processor {} signature checks a second for each core",
            thousands(p.signatures_per_core_per_s)
        ),
    }
}

pub(crate) fn memory(m: &MemoryRoom) -> String {
    let total = gb1(m.total_bytes);
    match m.needed_bytes {
        Some(need) => format!("memory {total} GB ({} GB needed)", gb1(need)),
        None => format!("memory {total} GB"),
    }
}

/// How fast the disk and the processor are; what was not measured says so.
pub(crate) fn speeds(probe: &HostProbe) -> Vec<String> {
    vec![
        probe
            .disk
            .as_ref()
            .map_or_else(|| "disk not measured".to_owned(), disk),
        processor(&probe.processor),
    ]
}
