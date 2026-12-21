Title: Later: the own archive relay URL that census and collect exclude from v0.9 has no key that gives it
Type: Task
Labels: later
Milestone: v0.9

`docs/spec/census.md#sources` and `docs/spec/collect.md` take "the instance's own archive relay URL (from `[serve]`)" out of the registry, but no key of `[serve]` holds a URL (`docs/spec/config.md#serve`). The plan of v0.9 names the source; a key gets a Restart row naming collect and census (`docs/spec/config.md#reload`).
