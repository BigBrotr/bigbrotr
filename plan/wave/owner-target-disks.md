Title: Owner: the run on the target disks (two mirrored SATA SSDs), as soon as the restore drill has its backup
Type: Task
Labels: needs-owner
Milestone: v1.0
Depends on: run-restore

Replaces: #498

**Goal.** Load test rows 1 to 4, the disk stall test, event by id p95 truly cold, the crash drill, one `OPTIMIZE FINAL` and the restore of the row 9 backup have run on two mirrored SATA SSDs on the owner's host, and their results pass `v1.0-disks.sh` (`docs/EXIT.md#v1.0` row 8).

**Context.** `docs/EXIT.md#v1.0` row 8 is the one statement of its scope and pass values. `docs/spec/code.md#load-test` row "Target disks", `docs/spec/flow.md#load-test` ("Disk class run"), `docs/spec/deploy.md#exit-tests` (the times go into the release notes). The reserved "Id store in front of `events`" triggers at p95 above 200 ms cold (`ROADMAP.md`). This VM has no access to the owner's hosts and gets none; no step uses `/data`. `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): the run counts at v1.0 while no file of its paths (record, roles, stack, load) changed since its commit; else the parts it touches run again. The first plan (#498) ran the code of the v0.10 tag. Lead time: get the two SSDs now.

**Design.** On a host of the owner, with Docker and the two SSDs as one mirror at `/srv/bb-disks` (mdadm RAID 1 or a ZFS mirror), at the commit C of the `Proof:` line of #run-restore or a newer commit of `dev`:

```sh
git clone https://github.com/BigBrotr/bigbrotr && cd bigbrotr && git checkout <C>
rsync -a <dev VM>:/work/archive/bigbrotr-python-2026/ /srv/bb-disks/corpus/      # read-only on the VM
cargo run --release -p bigbrotr-replay -- loadtest \
  --compose compose.yaml --corpus /srv/bb-disks/corpus --steps 1,10,50,100 --rows 1-4
```

A `compose.override.yaml` puts the engine volumes under `/srv/bb-disks/data`. The probes are `tests/acceptance/v1.0-disks-stall.sh` and `tests/acceptance/v1.0-disks-cold.sh`. Copy the reports, the `fio` JSON, the id timings and the time files to this VM under `/work/staging/disks/`.

Out of scope: production, `/data`, any credential on this VM.

**Acceptance**
- [ ] `COMMIT=<C> sh tests/acceptance/v1.0-disks.sh /work/staging/disks` exits 0 (`docs/EXIT.md#v1.0` row 8), and a comment whose first line is `Proof: v1.0 row 8: ok commit=<C>` names the disks (model, mirror type), each measured value with its mark, and whether the trigger of the id store fired
