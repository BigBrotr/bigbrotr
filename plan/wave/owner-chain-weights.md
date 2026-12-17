Title: Owner: WEIGHTS of tools/gate holds the chain_1 to chain_4 test binaries before the split of the chain tests merges
Type: Task
Labels: needs-owner
Milestone: v0.2

**Goal.** When the split of `crates/store/tests/chain.rs` merges, the shares of `tools/gate tests` already know the weight of each new binary.

**Context.** The issue "The chain tests of the store keep each property ..." splits `--test chain` into `chain_1` to `chain_4` (fixed names). `tools/gate` is a core file (`PROTECTED` in `tools/profile`). A binary not in `WEIGHTS` weighs 1: all new binaries go to the lightest share together, about 1005 of 2592 weight in one share at N = 4, over the 600 s of EXIT v0.1 row 5 on a slow runner (review of PR #1567). A name in `WEIGHTS` with no binary is ignored, so the lines can land first.

**Design.** Once that PR body gives the seconds (each binary with `taskset -c <4 free cores> cargo test -p bigbrotr-store --test chain_I`, as `WEIGHTS` counts), add these lines to `WEIGHTS` in `tools/gate`, one per binary it builds, with its seconds, and keep `--test chain 659` until the split merges:

```
--test chain_1 <seconds>
--test chain_2 <seconds>
--test chain_3 <seconds>
--test chain_4 <seconds>
```

Then remove the label `needs-owner` from that PR.

**Acceptance**
- [ ] `WEIGHTS` of `tools/gate` on `dev` holds one line `--test chain_I <seconds>` per binary of the split, with the seconds of its PR body
