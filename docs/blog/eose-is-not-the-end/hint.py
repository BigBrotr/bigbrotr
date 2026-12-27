#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = ["websockets>=13", "httpx"]
# ///
"""How many relays put the hint of NIP-67 in EOSE. usage: uv run hint.py relays.txt hint.jsonl"""
import asyncio, json, sys, time
import websockets
from eose import AGENT
async def one(u, gate, until):
    row = {"relay": u}
    async with gate:
        try:
            async with asyncio.timeout(30), websockets.connect(u, open_timeout=12, close_timeout=2, max_size=8 << 20, user_agent_header=AGENT) as ws:
                await ws.send(json.dumps(["REQ", "h", {"kinds": [1], "since": until - 86400, "until": until, "limit": 5}]))
                while True:
                    m = json.loads(await ws.recv())
                    if m[0] in ("EOSE", "CLOSED"): row["end"] = m; break
        except Exception as e: row["error"] = type(e).__name__
    return row
async def main():
    gate = asyncio.Semaphore(100)
    rows = await asyncio.gather(*[one(l.strip(), gate, int(time.time()) - 600) for l in open(sys.argv[1]) if l.strip()])
    open(sys.argv[2], "w").write("".join(json.dumps(r) + "\n" for r in rows))
    e = [r["end"] for r in rows if r.get("end", [0])[0] == "EOSE"]
    print(len(rows), "asked", len(e), "EOSE", sum(len(x) > 2 for x in e), "with a hint", {json.dumps(x[2]) for x in e if len(x) > 2})
asyncio.run(main())
