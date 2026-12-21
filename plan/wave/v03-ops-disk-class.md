Title: doctor names a data folder on an HDD, or on a disk as slow as one, as not supported and the usual cause of slowness
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-ops
Depends on: #1978

**Goal.** `bigbrotr doctor` names an HDD under the data folder, or a disk as slow as one, as not supported.

**Context.** The owner, 2026-12-21 (#2025, `DECISIONS.md`): an HDD is not supported, and `machine-hdd` judges that `doctor` and `init` name it (#v03-measure-machine-hdd-named). Linux sets `queue/rotational` on every virtio-blk disk, also on NVMe, so it is no disk fact. On the simulated HDD 6 synced writes in 7 run at host speed and 1 waits about 95 ms (measured, `flow.md#load-test`): a median or a p75 says `ssd`.

**Design.** A pure function gives the class `hdd`, `ssd` or `unknown`. The probe of #1978 decides: `hdd` under 200 synced 4 KiB writes a second, their count over the sum of their times (start value: 7,200 rpm is 120 turns a second, the HDD profile 150 operations), else `ssd`. With no probe (plain `doctor` writes nothing), only the disk's own report counts: the rotation rate in bytes 4 and 5 of `device/vpd_pgb1` of the SCSI or SATA disk (a partition reads its disk): 1 is `ssd`, 1,025 to 65,534 `hdd`; else, and on any other device, `unknown`. It reads `/sys` under a given root. For `hdd`, one `warn` finding `disk-hdd`, exit 0: the reason (the rotation rate, or the writes a second), "an HDD is not supported; a disk this slow is the usual cause of slowness", and the fix: the data folder on an SSD (`docs/spec/deploy.md#data-folder`). `bigbrotr.doctor/1` gains `disk.class`. Out of scope: a refusal; `init` (#v03-app-init-disk-class).

**Acceptance**
- [ ] `doctor::names_hdd` (oracle: a `/sys` tree that the test writes and an injected probe): 199 synced writes a second give one `disk-hdd`, exit 0, and 201 none; the throttle's pattern (6 writes of 0.4 ms, then 1 of 95 ms, repeated: median 0.4 ms) gives `hdd`; 999 writes of 1 ms and 1 of 20 ms give `ssd`; virtio-blk `vda` with `rotational` 1 gives `ssd` at 1,000 a second and `unknown` with no probe; with no probe, the page `00b1003c1c20` (7,200) on the disk of a partition gives `hdd`, `00b1003c0001` (the development disk) `ssd`, rate 0 `unknown`
- [ ] `doctor::disk_class_hostile_sysfs` (hostile, restricted): a `vpd_pgb1` under 6 bytes, an unreadable `/sys`, a dm device and a probe with no finished write give `unknown`, never an error; a symlinked data folder is judged on the device of its target
- [ ] `docs/spec/cli.md#doctor` names the class, the start value and the finding (Spec change line)
