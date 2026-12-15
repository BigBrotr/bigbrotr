Title: bigbrotr relay probe writes the probe result of a relay that no collect uses
Type: Task
Milestone: v0.2
Lane: app
Depends on: #1370, store-scheduler-doors

**Goal.** `bigbrotr relay probe <url>` writes `class`, `probed_at`, `page`, `auth_required` and the broad-filters flag into the `relay_status` row of the relay and clears its depth limit when no collect uses the relay at that moment; else it prints the probe and says that it wrote nothing.

**Context.** The write half of the `relay probe` sentence of `docs/spec/collect.md#class`: "it writes the class only when collect is not using that relay at that moment". #584 held it; #1370 prints the probe. collect uses a relay when a collect holds the collect lock (`Store::collect_lock`) and the relay is in its set: the `[collect] relays` list of the configuration file, or every `active` relay with `relays = "discovered"` (v0.3).

**Design.** After the probe of #1370: the door that tells whether a collect holds the lock, and the probe-field write, both of #store-scheduler-doors. Out of scope: the probe itself (#1370); the probes of collect (#collect-scheduler-runs).

**Acceptance**
- [ ] `relay_probe::writes_without_collect`: with no collect, the `relay_status` row holds the printed class and `probed_at`, and `depth_limit` is NULL, by SQL
- [ ] `relay_probe::no_write_while_collect_uses`: while a collect that lists the relay holds the lock, the row does not change and the output says so; a relay outside its list is written
- [ ] `relay_probe::keeps_other_columns`: the write keeps every column but the probe fields and `depth_limit`, by SQL before and after
