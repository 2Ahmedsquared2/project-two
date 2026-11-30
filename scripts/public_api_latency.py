#!/usr/bin/env python3
"""Public Hyperliquid API latency, read only: how old is market data when it
reaches this host?

    scripts/public_api_latency.py [--testnet] [--coins BTC,ETH] [--duration-s 120]
                                  [--rest-calls 30] [--out obs.jsonl]

WebSocket arm: one connection, `l2Book`, `trades` and `bbo` per coin. Each
frame is stamped (`time.time_ns()`) when `recv` returns, before JSON decode.
Lag = stamp - the frame's block time (`data.time`; for `trades` the newest
trade's `time`). The first `l2Book`/`trades` frame of each subscription is a
snapshot and is dropped.

REST arm: `POST /info {"type":"l2Book"}` `--rest-calls` times on one
keep-alive connection: round trip, and the age of the book in the answer when
it arrives (arrival - `time`).

`--out` writes one line per WebSocket frame in the `hl-latency` observation
format (`{"source":"public_ws","block_time_ms":..,"recv_ns":..}`), so a run on
the node host can be paired with `hl-capture node` output by `hl-latency`.

Lag compares this host's clock with block time: it is only as good as this
host's clock sync, and it includes the network path from the API to here.
Sends nothing but subscriptions and `info` reads. No keys.
"""
import argparse
import asyncio
import json
import sys
import time
import urllib.request

import websockets


def pct(sorted_vals, q):
    """Nearest-rank percentile, q in 0..1000."""
    if not sorted_vals:
        return None
    rank = max(1, min(len(sorted_vals), -(-q * len(sorted_vals) // 1000)))
    return sorted_vals[rank - 1]


def summary(vals):
    s = sorted(vals)
    return {
        "n": len(s),
        "min": pct(s, 0),
        "p50": pct(s, 500),
        "p90": pct(s, 900),
        "p99": pct(s, 990),
        "max": s[-1] if s else None,
    }


def frame_time_ms(msg):
    """(channel, coin, block_time_ms) of a data frame, else None."""
    channel, data = msg.get("channel"), msg.get("data")
    if channel in ("l2Book", "bbo") and isinstance(data, dict):
        return channel, data.get("coin"), data.get("time")
    if channel == "trades" and isinstance(data, list) and data:
        times = [t["time"] for t in data if isinstance(t, dict) and "time" in t]
        if not times:
            return None
        return channel, data[0].get("coin"), max(times)
    return None


async def ws_arm(url, coins, duration_s, out):
    lags = {"l2Book": [], "trades": [], "bbo": []}
    first_seen, frames, dropped = set(), 0, 0
    async with websockets.connect(url, ping_interval=None, max_size=None) as ws:
        for coin in coins:
            for kind in ("l2Book", "trades", "bbo"):
                sub = {"type": kind, "coin": coin}
                await ws.send(json.dumps({"method": "subscribe", "subscription": sub}))
        end = time.monotonic() + duration_s
        last_ping = time.monotonic()
        while (left := end - time.monotonic()) > 0:
            try:
                raw = await asyncio.wait_for(ws.recv(), min(left, 5))
            except asyncio.TimeoutError:
                continue
            recv_ns = time.time_ns()
            frames += 1
            if time.monotonic() - last_ping > 30:
                await ws.send('{"method":"ping"}')
                last_ping = time.monotonic()
            found = frame_time_ms(json.loads(raw))
            if not found or found[2] is None:
                continue
            channel, coin, t_ms = found
            if channel != "bbo" and (channel, coin) not in first_seen:
                first_seen.add((channel, coin))
                dropped += 1
                continue
            lags[channel].append(recv_ns / 1e6 - t_ms)
            if out:
                out.write(
                    json.dumps({"source": "public_ws", "block_time_ms": t_ms, "recv_ns": recv_ns})
                    + "\n"
                )
    return {
        "frames": frames,
        "snapshots_dropped": dropped,
        "lag_ms": {k: summary(v) for k, v in lags.items()},
    }


def rest_arm(url, coin, calls):
    round_trip, age = [], []
    body = json.dumps({"type": "l2Book", "coin": coin}).encode()
    for _ in range(calls):
        req = urllib.request.Request(url, body, {"content-type": "application/json"})
        start = time.monotonic()
        with urllib.request.urlopen(req, timeout=10) as resp:
            data = json.loads(resp.read())
        recv_ns = time.time_ns()
        round_trip.append((time.monotonic() - start) * 1e3)
        age.append(recv_ns / 1e6 - data["time"])
        time.sleep(0.2)
    return {"calls": calls, "round_trip_ms": summary(round_trip), "book_age_ms": summary(age)}


def main():
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    p.add_argument("--testnet", action="store_true")
    p.add_argument("--coins", default="BTC,ETH,SOL,HYPE")
    p.add_argument("--duration-s", type=float, default=120)
    p.add_argument("--rest-calls", type=int, default=30)
    p.add_argument("--out")
    a = p.parse_args()
    host = "api.hyperliquid-testnet.xyz" if a.testnet else "api.hyperliquid.xyz"
    coins = [c for c in a.coins.split(",") if c]
    out = open(a.out, "w", encoding="utf-8") if a.out else None
    try:
        ws = asyncio.run(ws_arm(f"wss://{host}/ws", coins, a.duration_s, out))
    finally:
        if out:
            out.close()
    rest = rest_arm(f"https://{host}/info", coins[0], a.rest_calls) if a.rest_calls else None
    round_ms = lambda d: {k: (round(v, 1) if isinstance(v, float) else v) for k, v in d.items()}
    for k, v in ws["lag_ms"].items():
        ws["lag_ms"][k] = round_ms(v)
    if rest:
        rest["round_trip_ms"] = round_ms(rest["round_trip_ms"])
        rest["book_age_ms"] = round_ms(rest["book_age_ms"])
    json.dump({"host": host, "coins": coins, "duration_s": a.duration_s, "ws": ws, "rest": rest}, sys.stdout)
    print()


if __name__ == "__main__":
    main()
