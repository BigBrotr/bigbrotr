Title: doctor names a data folder on an HDD, or on a disk as slow as one, as not supported and the usual cause of slowness
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-ops
Depends on: #1978

**Goal.** On an HDD, or a disk as slow as one, `bigbrotr doctor` says that an HDD is not supported and is the usual cause of slowness.

**Context.** The owner, 2026-12-21 (#2025, `DECISIONS.md`): an HDD is not supported, and `machine-hdd` judges that `doctor` and `init` name it (#v03-measure-machine-hdd-named). The probe of #1978 times synced writes in the data folder. The kernel flag `queue/rotational` is no disk fact: Linux sets it on every virtio-blk disk (`virtio_blk.c`), so a KVM VPS on NVMe shows 1; on SCSI it is a default that VPD page B1 clears (`sd.c`). On the development SSD one 4 KiB fsync took p95 2.02 ms, p99.9 19.5 ms (`flow.md`): a tail flaps.

**Design.** A pure function gives the class `hdd`, `ssd` or `unknown`. When the probe ran, the probe decides: `hdd` when the median of its synced writes is above 5 ms (start value: above that p95, below a 7,200 rpm seek), else `ssd`. With no probe, only the disk's own report counts: the rotation rate in bytes 4 and 5 of `device/vpd_pgb1` of the SCSI or SATA disk (a partition reads its disk): 1 is `ssd`, 1,025 to 65,534 `hdd`, else `unknown`. Any other device (virtio-blk, NVMe, dm, ZFS) is `unknown`. It reads `/sys` under a root it is given. `doctor` reads the page with no write; `--probe` adds the measure. For `hdd`, one `warn` finding `disk-hdd`, exit 0: the reason (the rate, or the median), "an HDD is not supported; a disk this slow is the usual cause of slowness", and the fix: the data folder on an SSD (`docs/spec/deploy.md#data-folder`). `bigbrotr.doctor/1` gains `disk.class`. Out of scope: a refusal; `init` (#v03-app-init-disk-class).

**Acceptance**
- [ ] `doctor::names_hdd` (oracle: a `/sys` tree that the test writes and an injected probe): a probe median of 5.1 ms gives one `disk-hdd`, exit 0, and 4.9 ms none; virtio-blk `vda` with `rotational` 1, no `vpd_pgb1` and a probe of 0.8 ms gives `ssd` and no finding, and with no probe `unknown`; with no probe, rate 7,200 on the disk of a partition gives `hdd`, rate 1 `ssd`, rate 0 `unknown`
- [ ] `doctor::disk_class_hostile_sysfs` (hostile, restricted): a `vpd_pgb1` under 6 bytes, an unreadable `/sys` and a dm device give `unknown`, never an error; a symlinked data folder is judged on the device of its target
- [ ] `docs/spec/cli.md#doctor` names the class, the start value and the finding (Spec change line)
