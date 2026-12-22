Title: health with no role, bb_verdict, bb_alert_firing and the time of the last good backup give the verdict to a script and to Prometheus
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #558, v03-app-metric-names

**Goal.** One call of cron answers "is the installation alive", and a Prometheus with no rules file shows what `status` shows.

**Context.** `docs/spec/cli.md#command-tree` and `#short-commands` (`health [<role>]`: with no role, exit 0 while the verdict is not `fail`), `docs/spec/code.md#metrics` (`bb_verdict{state}`, `bb_alert_firing{alert, severity}`, `bb_backup_last_success_timestamp_seconds`), `docs/spec/deploy.md#monitoring` (the override for a Prometheus outside Compose). Today `status` exits 0 with any verdict, `doctor` judges the data and not the roles, `health` needs a role, and no metric holds the verdict: a Prometheus user must load the generated rules file to see an alert. #558 writes `alert_state` and derives the verdict.

**Design.** `health` with no role reads what `status` reads (PostgreSQL only), builds the verdict by the one function of #558 and exits 0 for `ok` and `warn`, 1 for `fail` with the reason on stderr: the rule of the heartbeat. PostgreSQL that does not answer is exit 1. maintain sets three families at each tick from the same evaluation: `bb_verdict{state}` with 1 for the state of now and 0 for the two others, `bb_alert_firing{alert, severity}` with one series per rule that fires, and `bb_backup_last_success_timestamp_seconds` from the newest `done` backup job (no series before the first). No label holds a relay. Out of scope: an exit code of `status` itself, a Grafana dashboard.

**Acceptance**
- [ ] `health::installation_follows_the_verdict` (real engines, injected clock): verdict `ok` and `warn` exit 0 with no output; a collect row 31 s old exits 1 with `RoleDown` on stderr; PostgreSQL stopped exits 1
- [ ] `metrics::verdict_and_alerts`: with a firing `BackupLate`, `/metrics` of maintain has `bb_verdict{state="warn"} 1`, `bb_verdict{state="ok"} 0` and `bb_alert_firing{alert="BackupLate",severity="warn"} 1`; after it resolves the series of the alert is gone
- [ ] `metrics::last_backup_time`: after a backup job that ended at T, `bb_backup_last_success_timestamp_seconds` is T in Unix seconds
- [ ] The three families are rows of `bigbrotr schema metrics` and of `docs/spec/flow.md#metrics`
