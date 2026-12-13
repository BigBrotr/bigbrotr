Title: Owner: the IPv4 path of the development host takes 20 new connections a second
Labels: needs-owner
Milestone: v0.2

**Goal.** The development host opens 20 new IPv4 TCP connections a second for 30 s with no refused connect, so that staging on real relays and the probes of live relays do not read the limit of the host as relays that are down.

**Context.** Measured on 2026-12-13 for the study #952 (PR #1034): after about 300 new IPv4 TCP connections the path answers every connect with ICMP unreachable (`EHOSTUNREACH`), also to `1.1.1.1:443`, and then takes about 2 a second. At 20 connects a second 350 of 800 passed; at 5 a second, 299 of 500. IPv6 passed 800 of 800 at 20 a second, so the limit is on the IPv4 side (NAT): the router at 192.168.1.1, the hypervisor or the provider. A probe that opened 256 sockets at once lost 3,381 of 4,197 relays to it, and every other session on the host lost its IPv4 connects for those minutes. `DECISIONS.md` ("A probe of live relays") holds the rule that the probes follow until this is done. The staging stack of v0.2 dials 200 relays, the one of v0.3 every relay of the registry.

**Design.** Only the owner can reach the devices. In this order:

1. Find the device: run the check below while `ping 1.1.1.1` runs in a second terminal, and read which address answers "Destination Host Unreachable".
2. Lift its limit on new sessions per host (a flood or scan protection, a NAT session limit), or give the host another IPv4 path.
3. Run the check again, while no probe and no staging stack runs.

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

Out of scope: any change to the product or to the pace of the product's dials; credentials on this host.

**Acceptance**
- [ ] The check above prints `passed 600 of 600`
- [ ] A comment names the device and the setting that was changed, or says that the limit stays; then the row of `DECISIONS.md` is replaced by a plan PR
