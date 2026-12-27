#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = ["websockets>=13", "httpx"]
# ///
"""Does EOSE mean that you have everything? Ask each relay for one day, then ask what is older than its answer.

usage: uv run eose.py relays.txt out.jsonl     (relays.txt: one wss:// address a line)

For each relay, on one connection, one request after the other, with a fixed `until` (10 minutes ago):
  all      REQ {since, until}               no `limit`
  older    REQ {since, until: oldest second of `all`, limit: 500}
  big      REQ {since, until, limit: 5000}
           ids that `all` did not have, in `older` or in `big`, prove a cut (one or two can be old events that came late)
  notes    REQ {since, until, kinds: [1], limit: 20}   only when `all` was refused or gave nothing
Signatures are not checked: the script counts ids, it does not store events."""
import asyncio, json, sys, time
import httpx, websockets

DAY, IDLE, AT_ONCE, AGENT = 86400, 15, 60, "eose-test/1"

async def req(ws, name, flt):
    """One REQ to its end: ids, their oldest second, how it ended, seconds."""
    await ws.send(json.dumps(["REQ", name, flt]))
    ids, oldest, outside, start, end, hint = set(), None, 0, time.time(), "silent", None
    while time.time() - start < 90:
        try:
            m = json.loads(await asyncio.wait_for(ws.recv(), IDLE))
        except asyncio.TimeoutError:
            break
        except websockets.ConnectionClosed:
            end = "connection closed"; break
        except ValueError:
            continue
        if not isinstance(m, list) or not m: continue
        if m[0] == "EVENT" and len(m) > 2 and m[1] == name and isinstance(m[2], dict):
            at = m[2].get("created_at")
            if isinstance(at, int) and flt["since"] <= at <= flt["until"]:
                ids.add(m[2].get("id")); oldest = at if oldest is None else min(oldest, at)
            else: outside += 1
        elif m[0] == "EOSE" and m[1] == name:
            end, hint = "EOSE", m[2] if len(m) > 2 else None; break
        elif m[0] == "CLOSED" and m[1] == name:
            end = "CLOSED " + str(m[2] if len(m) > 2 else "")[:120]; break
    if end in ("EOSE", "silent"):
        try: await ws.send(json.dumps(["CLOSE", name]))
        except websockets.ConnectionClosed: pass
    return ids, {"n": len(ids), "oldest": oldest, "outside": outside, "end": end, "hint": hint, "s": round(time.time() - start, 2)}

async def one(url, until, gate, http):
    row, since = {"relay": url, "since": until - DAY, "until": until}, until - DAY
    async with gate:
        try:
            r = await http.get(url.replace("wss://", "https://").replace("ws://", "http://"), headers={"Accept": "application/nostr+json"})
            d = r.json(); lim = d.get("limitation") or {}
            row["nip11"] = {"software": str(d.get("software"))[:90], "version": str(d.get("version"))[:30],
                            "max_limit": lim.get("max_limit"), "default_limit": lim.get("default_limit"), "auth": lim.get("auth_required")}
        except Exception: row["nip11"] = None
        try:
            async with websockets.connect(url, open_timeout=15, close_timeout=3, max_size=8 << 20, user_agent_header=AGENT) as ws:
                ids, row["all"] = await req(ws, "all", {"since": since, "until": until})
                if ids:
                    await asyncio.sleep(1)
                    more, row["older"] = await req(ws, "older", {"since": since, "until": row["all"]["oldest"], "limit": 500})
                    row["older"]["new"] = len(more - ids)
                else:
                    await asyncio.sleep(1)
                    _, row["notes"] = await req(ws, "notes", {"since": since, "until": until, "kinds": [1], "limit": 20})
                await asyncio.sleep(1)
                big, row["big"] = await req(ws, "big", {"since": since, "until": until, "limit": 5000})
                row["big"]["new"] = len(big - ids)
        except Exception as e: row["error"] = type(e).__name__
    return row

async def main():
    urls = [l.strip() for l in open(sys.argv[1]) if l.strip()]
    until, gate = int(time.time()) - 600, asyncio.Semaphore(AT_ONCE)
    async with httpx.AsyncClient(timeout=10, follow_redirects=True, headers={"User-Agent": AGENT}) as http:
        with open(sys.argv[2], "w") as out:
            for f in asyncio.as_completed([one(u, until, gate, http) for u in urls]):
                out.write(json.dumps(await f) + "\n"); out.flush()
if __name__ == "__main__":
    asyncio.run(main())
