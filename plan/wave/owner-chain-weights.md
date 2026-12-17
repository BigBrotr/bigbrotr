Title: Owner: WEIGHTS of tools/gate holds the chain_1 to chain_4 test binaries before the split of the chain tests merges
Type: Task
Labels: needs-owner
Milestone: v0.2

**Goal.** When the split of `crates/store/tests/chain.rs` merges, the shares of `tools/gate tests` already know a weight for each new binary.

**Context.** The issue "The chain tests of the store keep each property ..." splits `--test chain` into `chain_1` to `chain_4` (fixed names). It depends on this issue: it starts only when this one is closed. `tools/gate` is a core file (`PROTECTED` in `tools/profile`). A binary not in `WEIGHTS` weighs 1: all new binaries go to the lightest share together, about 1005 of 2592 weight in one share at N = 4, over the 600 s of EXIT v0.1 row 5 on a slow runner (review of PR #1567). The split into shares reads a weight only for a unit that `cargo metadata` names: a name in `WEIGHTS` with no binary is ignored, and a stale weight costs balance, never coverage. So the lines can land before the binaries exist.

**Design.** Add these lines to `WEIGHTS` of `tools/gate` (in PR #1550, which adds `WEIGHTS`, or after it merges), and keep `--test chain 659`:

```
--test chain_1 165
--test chain_2 165
--test chain_3 165
--test chain_4 165
```

165 = 659 / 4: the split makes binaries of similar weight. Then close this issue. Optional, at a later change of `WEIGHTS`: the PR body of the split gives the measured seconds of each `chain_I`; put them in these lines and remove `--test chain 659`.

**Acceptance**
- [ ] `WEIGHTS` of `tools/gate` on `dev` holds the four lines above
