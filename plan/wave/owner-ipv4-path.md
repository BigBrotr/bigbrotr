Title: Owner: the IPv4 path of the development host takes 20 new connections a second
Labels: needs-owner
Milestone: v0.2

**Goal.** The development host opens 20 new IPv4 TCP connections a second for 30 s with no refused connect, so that staging on real relays and the probes of live relays do not read the limit of the host as relays that are down.

**Context.** Measured 2026-12-13 for the study #952 (PR #1034), while other probes of live relays ran on the host: what was left for one session, not the limit of the path. At 20 new IPv4 TCP connections a second, about 320 passed, then every connect got ICMP unreachable (`EHOSTUNREACH`) from second 16, also to `1.1.1.1:443`, then about 1.25 a second passed. At 5 a second: about 150, the break at second 30, then about 2.1 a second. IPv6 passed 800 of 800 at 20 a second. The cause is the carrier-grade NAT (CGN) of the ISP: the public IPv4 of the host is an address of its CGN pool. The owner checked the host: no firewall at any level, a plain L2 bridge, conntrack not in the path. A probe with 256 sockets at once had 3,381 of 4,197 relays failed at TCP (cause not recorded) and took the IPv4 path from every other session on the host. `DECISIONS.md` ("A probe of live relays") holds the rule until this is done. The staging stack of v0.2 dials 200 relays.

**Design.** Only the owner can change the IPv4 path. In this order:

1. Ask the ISP for a public IPv4.
2. If the ISP refuses: the IPv4 traffic of the host leaves through a tunnel to a rented server.
3. Run the check below, while no probe and no staging stack runs.

```
python3 -c '
import asyncio
async def one():
    try:
        r, w = await asyncio.wait_for(asyncio.open_connection("1.1.1.1", 443), 8); w.close(); return 1
    except (OSError, asyncio.TimeoutError):
        return 0
async def main():
    tasks = []
    for _ in range(600):
        tasks.append(asyncio.create_task(one())); await asyncio.sleep(0.05)
    print("passed", sum(await asyncio.gather(*tasks)), "of 600")
asyncio.run(main())'
```

Out of scope: any change to the product or to the pace of the product's dials; a production credential on this host.

**Acceptance**
- [ ] The check above prints `passed 600 of 600`
- [ ] A comment says which path was taken (a public IPv4 from the ISP, or a tunnel through a rented server), or that the limit stays; then a plan PR replaces the row of `DECISIONS.md`
