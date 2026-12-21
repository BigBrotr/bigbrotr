Title: doctor names a data folder on an HDD, or on a disk as slow as one, as not supported and the usual cause of slowness
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-ops
Depends on: #1978

**Goal.** On a data folder on an HDD, or on a disk as slow as one, `bigbrotr doctor` says that an HDD is not supported and is the usual cause of slowness.

**Context.** The owner, 2026-12-21 (#2025; `DECISIONS.md`, "The smallest supported machine stays"): an HDD is not supported; the `tools/longrun` job `machine-hdd` judges row 0 at 1 × live and that `doctor` and `init` name the HDD (#v03-measure-machine-hdd-named). The probe of #1978 measures fsync p99 in the data folder. The simulated HDD of `tests/load/machine.yaml` (150 IOPS each way) sits on a disk that the kernel calls not rotational (`rotational` 0 on this host), so the measure decides as well as the flag.

**Design.** A pure function gives the disk class of the data folder: `hdd` when the flag `queue/rotational` of its block device is 1 (a partition reads its whole disk; a device-mapper or md device is `hdd` when one of its slaves is), or when the probe's fsync p99 is above 10 ms (start value, written before the first run on the HDD profile); `ssd` when neither; `unknown` when `/sys` gives no device (ZFS, no `/sys`) and no probe ran. It reads `/sys` under a root the caller gives. `doctor` reads the flag at each run, with no write, and adds the measure with `--probe`. For `hdd` it gives one `warn` finding `disk-hdd`, exit 0: the reason (flag or p99), "an HDD is not supported; it is the usual cause of slowness", and the fix: move the data folder to an SSD (`docs/spec/deploy.md#data-folder`). `bigbrotr.doctor/1` gains `disk.class` (`crates/store/schemas/doctor-1.json` gains keys only). Out of scope: a refusal; `init` (#v03-app-init-disk-class).

**Acceptance**
- [ ] `doctor::names_hdd` (oracle: a `/sys` tree that the test writes and an injected probe): rotational 1 on the disk of a partition, on a slave of a device-mapper device, and a probe at 10.1 ms each give exactly one `disk-hdd` finding, exit 0; rotational 0 with 9.9 ms, and no device with no probe (`unknown`) give none
- [ ] `doctor::disk_class_hostile_sysfs` (hostile and restricted): a `rotational` value that is not 0 or 1, a slave chain deeper than 8 or with a cycle, and an unreadable `/sys` give `unknown`, never an error or an endless walk; a data folder that is a symlink is judged on the device of its target
- [ ] `docs/spec/cli.md#doctor` names the class, the start value and the finding (Spec change line)
