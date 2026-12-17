Title: Later: a closed insert day whose invariant fault was repaired keeps its stored value above 0
Type: Task
Labels: later
Milestone: v0.3

`docs/spec/collect.md#prune-pause`, the stated limit: after the same `prune` again removes a late sighting, `invariant_day` of a closed day still holds the old count, so `doctor` stays at exit 3. `doctor --full` counts the day again but writes nothing (`docs/spec/data.md#write-chain`). Plan a way to write the count of a repaired day again.
