Title: Later: status --stages prints the Idle part of its bottleneck line
Labels: later
Milestone: v0.3

The `Idle:` part ("24 cores, 81% of disk write", `docs/spec/flow.md#status`) has no source: no row holds the idle cores or the disk write. Source: plan restructure of #555; trigger: the first plan run of v0.3, or a load test report that needs what stays idle.
