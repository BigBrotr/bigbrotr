Title: init names a data folder on an HDD, or on a disk as slow as one, as not supported and the usual cause of slowness
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #1979, v03-ops-disk-class

**Goal.** `bigbrotr init` shows the disk class of the data folder in its machine facts and, on an HDD or a disk as slow as one, warns that an HDD is not supported and is the usual cause of slowness, before the user collects on it.

**Context.** The owner, 2026-12-21 (#2025; the `DECISIONS.md` row "The smallest supported machine stays"): an HDD is not supported, and the `tools/longrun` job `machine-hdd` judges that `doctor` and `init` name it (#v03-measure-machine-hdd-named). The class and its start value: #v03-ops-disk-class. `init` runs the probe of #1978 on the data folder (#1979) and prints the device and type of the data folder (`docs/spec/cli.md#init`: `./data on /dev/sda2 (ext4, SSD)`); machine facts are shown, never used to decide.

**Design.** `init` takes the class from the function of #v03-ops-disk-class with its probe numbers, so the measure decides, never the kernel flag `queue/rotational` (Linux sets it on every virtio-blk disk, also on NVMe under a KVM VPS). The data folder line prints it (`(ext4, HDD)`, `(ext4, SSD)`, or no class for `unknown`). For `hdd` one warning follows the machine facts and the summary repeats it: "an HDD is not supported; a disk this slow is the usual cause of slowness; elsewhere: --data <dir>". The warning changes no answer, never stops `init` and never changes the exit code. `init --json` holds `machine.disk_class` and the warning in `bigbrotr.init/1` (keys only). Out of scope: the class rule, `doctor`.

**Acceptance**
- [ ] `init::names_hdd` (oracle: a `/sys` tree that the test writes and an injected probe, as in #v03-ops-disk-class): on an HDD-class folder `init --yes --json` holds `machine.disk_class` `hdd` and the warning, and writes files byte-identical to those on an SSD-class folder (the warning changes no answer); on `ssd` and `unknown` no warning, and a virtio-blk `vda` with `rotational` 1 and a probe of 1,000 synced writes a second gives `ssd`
- [ ] `init::golden_files` and `init::refuses_below_smallest_memory` pass with the class in the fixed machine facts
- [ ] `docs/spec/cli.md#init` shows the class in the examples and the warning (Spec change line)
