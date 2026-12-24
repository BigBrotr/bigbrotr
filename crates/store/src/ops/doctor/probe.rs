//! The result of the probe of the host (docs/spec/deploy.md#host-probe), one part for `bigbrotr.doctor/1` and
//! `bigbrotr.init/1`. The app measures it and says what it means; `doctor` holds it beside its own checks.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{DoctorDoc, Finding};

/// The speed of this host against the need of the configured relays. A part that is `null` was not measured.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HostProbe {
    pub disk: Option<DiskSpeed>,
    pub processor: ProcessorSpeed,
    pub memory: Option<MemoryRoom>,
    /// What the probe did not measure, each with its reason.
    pub not_measured: Vec<String>,
}

/// The synced writes of 4 KiB, one after the other, that the disk of the data folder took.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DiskSpeed {
    pub synced_writes_per_s: u64,
    /// The least that BigBrotr runs on. An HDD gives less.
    pub needed_per_s: u64,
    pub state: DiskState,
    /// The same in the best half second of the probe.
    pub best_per_s: u64,
    /// The longest write.
    pub longest_ms: u64,
    /// The operations a second of other programs on the same disk meanwhile; `null`: Linux does not count them for this
    /// file system.
    pub others_per_s: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiskState {
    Ok,
    /// Under the need while other programs use the disk: this says nothing about the disk itself.
    Busy,
    /// Under the need, as an HDD is: not supported.
    TooSlow,
}

/// The signature checks that a core of this host does in a second.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProcessorSpeed {
    pub signatures_per_core_per_s: u64,
    /// The same with the cores that collect may use; `null` with no valid configuration file, as the need.
    pub collect_per_s: Option<u64>,
    /// The new events a second of the configured relays, live and from history at `bandwidth`: each has one check.
    pub needed_per_s: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryRoom {
    pub total_bytes: u64,
    /// `MemAvailable` of the host.
    pub available_bytes: u64,
    /// The computed need of the configured relays with the text index; `null` with no valid configuration file.
    pub needed_bytes: Option<u64>,
}

impl DoctorDoc {
    /// Adds the probe: `findings` are the parts that do not carry the relays or were not measured, each a warning. A
    /// part that was measured and has none is a check that passed.
    pub fn probed(&mut self, probe: HostProbe, findings: Vec<Finding>, strict: bool) {
        let measured = [
            ("probe.disk", probe.disk.is_some()),
            ("probe.processor", true),
            ("probe.memory", probe.memory.is_some()),
        ];
        for (key, measured) in measured {
            if measured && !findings.iter().any(|f| f.key == key) {
                self.summary.ok += 1;
            }
        }
        self.probe = Some(probe);
        for finding in findings {
            self.warn(finding);
        }
        self.ok &= !strict || self.summary.warn == 0;
    }
}
