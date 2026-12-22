Title: status prints the traffic of the month against transfer_per_month and the day the cap is reached
Type: Feature
Milestone: v0.3
Lane: app
Depends on: v03-app-status-first-screen

**Goal.** An operator with a monthly traffic cap sees on the first screen how much of it is used and when it ends.

**Context.** `docs/spec/cli.md#status` (the line `traffic`), `docs/spec/api.md#res-status` (`traffic`: `month_bytes`, `cap_bytes`, `cap_reached_ms`), `docs/spec/flow.md#transfer` (all bytes of a calendar month in UTC count, live included). `transfer_per_month` is a key of `[resources]` (`docs/spec/config.md#resources`), and since #2149 the bytes of the sockets of collect count in the monthly transfer. No line of `status` shows the counter today.

**Design.** `status::build` fills `traffic` from the monthly counter that the governor keeps: the bytes of this UTC month, the cap, and the instant at which the bytes reach the cap at the mean rate of the last 7 days (of the days of the month so far when there are fewer); `cap_reached_ms` is `null` when that instant is after the end of the month. With `transfer_per_month = "0"` the field is `null` and the line is not printed. The line carries `!` when the cap is reached before the month ends. Out of scope: the quota itself, a traffic alert.

**Acceptance**
- [ ] `status::traffic_against_cap` (injected clock, day 10 of a month): 0.4 TB used with a cap of 2 TB and 40 GB a day gives `traffic 0.4 of 2TB this month`, no `!`, and `cap_reached_ms` `null`
- [ ] `status::traffic_cap_reached_early`: 1.6 TB on day 10 at 160 GB a day gives the day the cap is reached, with `!`
- [ ] `status::traffic_null_without_cap`: with no cap, `status --json` has `"traffic": null` and the text has no `traffic` line
- [ ] `render::first_screen_fits` passes with the traffic line of a cap of `"999TB"`
