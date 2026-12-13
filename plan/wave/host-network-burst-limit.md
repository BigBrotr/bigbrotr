Title: A burst of new connections does not cut the IPv4 network of the development host
Type: Task
Labels: needs-owner
Milestone: v1.0

**Goal.** Some hundred new outbound connections in a few seconds do not make the network of the development host refuse every new IPv4 TCP connection, or the limit is a number that `AGENTS.md` states.

**Context.** Measured 2026-12-13 in the study of #953 (`gates/probe-kind/run`, PR #1051):

- 300 TLS connections to relays at 40 at once: 154 opened, 146 failed with `EHOSTUNREACH`. The same burst a few seconds later: 30 opened, 270 failed.
- While it lasted, every new IPv4 TCP connection of the host failed in 12 to 27 ms, to any address: `curl -4 https://api.github.com` and `curl -4 https://example.com`. `curl -6` and `ping -4 1.1.1.1` went on. IPv4 came back about 30 s after the last burst.
- One TCP connection to `1.1.1.1:443` every 10 s from 16:35 to 17:53 CET failed 42 times of 469. In that time the probes of #952 and #957 ran, and the probe of #953 was idle or opened 2 connections a second. Log: `/work/scratch/studies/probe-kind/ipv4-egress.log`.
- The first run of #953 lost 800 of 900 writes to this error. A probe that reads it as a relay's answer measures the host.
- The host has one IPv4 route, through a NAT router (`ip route`). `api.github.com` has no IPv6 address, so the gate, the train and `gh` stop with it. The firewall rules of the host were not read: the hook refuses that command to an agent.

**Design.** The owner finds where the limit is (the session table or the flood protection of the router, the firewall of the hypervisor) and raises it for this host, or measures it. A limit that stays goes into `AGENTS.md`, "Facts an agent cannot read from the code", as new connections per second for the whole host: live studies run in parallel, and staging shares the address. Out of scope: the study probes. `gates/probe-kind/run` opens 2 connections a second and dials again after this error.

**Acceptance**
- [ ] After `for i in $(seq 400); do (timeout 5 bash -c '</dev/tcp/1.1.1.1/443' &); done; sleep 20`, the command `curl -4 -sS -m 6 -o /dev/null -w '%{http_code}\n' https://api.github.com` prints `200`; or `AGENTS.md` states the limit of the host
