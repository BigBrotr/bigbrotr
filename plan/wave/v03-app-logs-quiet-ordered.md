Title: A log line starts with ts, level and msg, and a role is quiet by default: one line a minute for what the relays did
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, collect, net, store

**Goal.** `docker compose logs collect` reads as a list of what the role did, and a warning is something that a person may act on.

**Context.** `docs/spec/code.md#logs` (the key order, "Quiet by default", the two tests). Measured on staging, 2026-12-22: collect with 200 relays wrote 44,243 lines in 22 hours; of the last 400, 42% were the `governor` line of each 10 s at `info`, 30% `history session starts` at `info`, 24% `live session interrupted` at `warn`. The keys of a JSON line are in alphabetical order (`crates/bigbrotr/src/logs.rs`, `JsonLines`), so `ts`, `level` and `msg` stand in the middle. The release Compose bounds the log files at 5 × 50 MB.

**Design.** `JsonLines` writes `ts`, `level`, `msg`, `target`, then the fields in the order of the event. The events of one relay move to `debug`: a session that starts, ends or is interrupted (`crates/bigbrotr/src/collect/history.rs`, `crates/net/src/actor/`), a socket that closes. A counter per outcome feeds one `info` line a minute from collect: sessions started, ended `ok`, ended by each other status, live interruptions by cause. The `governor` line of `crates/store/src/governor` is `info` when a decision of it changed since the last line (`live`, `neg`, `bulk`, `disk`, or the credit by 10 points) and `debug` else. A relay is its number under the key `relay_id`, never a URL (`relay` is always a URL). Out of scope: an event name beside `msg`, a log level key in the configuration.

**Acceptance**
- [ ] `logs::line_starts_with_ts_level_msg`: every JSON line of a role and of a command starts with the three keys in order, and `level` is lower case
- [ ] `logs::relay_events_are_debug` (replay relays): 50 closed sockets and 50 history sessions give no line at `info` but the line of each minute, whose counts equal the events; with `-v` each event has its line
- [ ] `logs::governor_line_on_change`: 60 ticks with one change of `bulk` give two `governor` lines at `info`
- [ ] `logs_hold_no_relay_bytes` passes at `info` and at `debug`
