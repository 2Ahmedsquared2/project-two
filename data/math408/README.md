# MATH408 - Is a Hyperliquid node worth it?

Audience: engineers who already know what a non-validator node is. Question: does running our own `hl-node` (Tokyo, one pinned peer) show us finished blocks/trades earlier than the public API websocket?

## What we measured
For each block the node writes, we join its trades/fills by `tid` to the first arrival of the same trade on `wss://api.hyperliquid.xyz/ws` (same host, same clock, chrony offset a few microseconds). `lead_ms` = WS first arrival - node arrival; **positive = node first**. We time **finished blocks / trades (fills)**.

Files (all in this folder): `runs/` raw data (incl. `runs/ox/` failed 0xArchive attempt), `scripts/analyze.py` (reproduces everything: `python3 scripts/analyze.py`), `per_minute_lead.csv`, `apply_series.csv`, `apply_lead_correlation.csv`, `summary.csv`, `summary.md` (pooled + per run), `summary_by_run.csv`. n (blocks with a matching WS trade) is in every row; no run was selected or dropped.

## Result in one paragraph
Streaming output (`--stream-with-block-info --disable-output-file-buffering`): p50 lead about -20 to -35 ms (node *behind* the public WS) in 7 of 9 runs, node first in ~20-34% of matched blocks (one run, run17_C, +3.2 ms p50 / 53.5%). Batched output (`--batch-by-block`): p50 about -155 to -267 ms by file-arrival, node first only 2-11%. So **in our setup the node did not beat the public websocket on trades**; it was a bit behind. Pooled: streaming m8i p50 -27.9 ms (n=27,975), batched m8i p50 -196.5 ms (n=26,139); m8a runs and CPU affinity on/off (one run each) are in `summary.md` and do not change the picture (single runs, not conclusive).

## Streaming vs batched
Batched mode writes one file per block, so file buffering adds delay. `lead_ms_vs_recv` (file-arrival based) therefore shows ~-200 ms, which is mostly buffering, not network. Using the node's own write stamp (`lead_ms_vs_node_local_time`, column `all_p50_vs_node_write` in the per-run table) batched lead is about -15 to -33 ms (run16_B 0.6), i.e. about the same as streaming. Use streaming for latency.

## Flags / caveats
- Instance type was only stamped in notes from run19 on; runs 01-18 are labelled `m8i.4xlarge (assumed, not stamped)` (the Tokyo box used for those). Affinity likewise unstamped before run19 (treated as off).
- BTC-only cut: exact (coin-level lead) from run12_B on. For runs 01-11 the coins file has no lead columns, so BTC lead is **approximate**: block lead joined on height for blocks containing BTC (`btc_method` column flags it).
- BTC n is small per minute; per-minute percentiles on ~40-100 blocks are noisy.
- Failed runs are in the tables as failures: run02_E, run10_E (pin3 never live), run04_D, run05_A (default peers not live), run21_G/22_G/23_G (no candidate peer went live). The 1-min `smoke` run is excluded (plumbing test).
- Apply rate: chain produces ~14.0 blocks/s (run09_B chain itself 14.02/s median), so read node apply rate against `chain_blocks_per_s_2m`, not against 14. Per-run per-minute correlations of lead p50 with apply rate are mixed in sign (-0.7 to +0.8, 9-10 points each): no consistent relationship; not significant evidence either way.
- The earlier 30 Nov "+44 ms / 99.3%" result (book diffs vs l2Book/trades, two pinned peers) is a **different measurement, not comparable and unverified**.
- We time trades/fills vs public WS trades. A paid-peer user (Naman) times book updates (~70 ms median). Not comparable; we did not pick runs to match his number.

## Cost
- 0xArchive peering: $200 per node IP per month (vendor price). **Attempt failed**: all 6 candidate peers answered 'Peer full' (`runs/ox/ox_peer_rotation.tsv`, `orchx.log`); nothing purchased.
- Tokyo box m8i.4xlarge $1.09368/h plus about $96/month for 1 TB disk (AWS helper price read).
- Paid peer vendor-reported ~300-340 ms median lead (0xArchive tweets 28 Oct / 16 Nov). **Not measured by us**, and not directly comparable (they time pending orders, we time finished blocks/trades).

## Verdict (for this measurement only)
A self-run node on a public/pinned peer gave no latency win over the public WS on finished trades; any win would have to come from a better peer or from earlier-stage data (pending orders), which we did not obtain.

## Raw data note
The large per-block raw CSVs (`runs/run*.csv`, `run*_coins.csv`, ~65 MB) exceed the publish size limit and are **not in git**; they stay on the capture machine (shared home, `~/handoff/math408-92c6e6e0/data`). Notes, meta, apply series, peer tables and all derived outputs are committed. `analyze.py` needs the raw CSVs in `runs/` to re-run.
