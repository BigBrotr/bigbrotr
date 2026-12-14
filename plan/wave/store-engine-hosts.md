Title: The store names the hosts of the two engine URLs, so collect can give them to the dial guard
Type: Task
Labels: critical
Milestone: v0.1
Lane: store

**Goal.** One public function of the store gives the hosts of a ClickHouse URL and a PostgreSQL URL, parsed as `Store::connect` parses them, so that no other crate parses a libpq URL.

**Context.** The finding of #1151 on #611. Step 8 of the dial guard refuses the address of an engine on every port (`docs/spec/collect.md#dial-guard`, `net::dial::Guard::with_engines`), and collect must give the guard those addresses. `Store::connect` (`crates/store/src/lib.rs`) parses the two URLs (`ClickHouseUrl::parse`, `tokio_postgres::Config`) and gives out nothing of them. `crates/bigbrotr` has no engine client (`docs/spec/code.md#dependency-rules`, rule 7), so a second parser of the libpq URL there would be a second path, and it would not know the forms that `tokio-postgres` takes (several hosts, `hostaddr`, a socket folder). #collect-engine-addresses waits for it.

**Design.** `bigbrotr_store::engine_hosts(clickhouse_url: &str, postgres_url: &str) -> Result<Vec<String>, Error>`, a function with no I/O: the host of the ClickHouse origin, then each TCP host and each `hostaddr` of the PostgreSQL configuration, in the order of the URLs, each once, an IPv6 literal without brackets. A Unix socket folder is no host and is left out. It opens no connection and makes no lookup: the caller resolves a name. An error is the `Error::Url` that `Store::connect` gives for the same text. `connect` and `engine_hosts` share the two parse steps. Out of scope: the lookup and the guard (#collect-engine-addresses); the reader URLs of later stages.

**Acceptance**
- [ ] `engine_hosts_case_table`: the URLs of the gate (`127.0.0.1` twice) give `["127.0.0.1"]`; the Compose names `clickhouse` and `postgres` give both names; `[::1]` gives `::1`; a libpq URL with two hosts gives both; one with `hostaddr` gives the address too; a socket folder gives no host for that engine
- [ ] `engine_hosts_refuses_what_connect_refuses`: a ClickHouse URL with no host and a text that is no libpq URL each give the `Error::Url` that `Store::connect` gives for the same text, with the same engine
- [ ] `rg -c 'parse::<tokio_postgres::Config>' crates/store/src` and `rg -c 'ClickHouseUrl::parse\(' crates/store/src/lib.rs` each count one call outside tests
