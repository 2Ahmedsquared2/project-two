# Running the reference `hl-node` (non-validator) for Project Two

Status: plan, not yet run. No host exists; creating one needs Ahmed's approval
(cost table at the end). Everything below is from the official
[`hyperliquid-dex/node` README](https://github.com/hyperliquid-dex/node) (read
2026-11-19) unless marked INFERENCE.

## Why we need it

1. **Ground truth for the L4 checker.** `book-check` needs per-order states and
   oids; only a node writes them (`PHASE1_FINDINGS.md` §6-7).
2. **The oracle** our own node is diffed against, block by block.
3. **The latency baseline**: how much earlier a local node sees a block than
   the public WebSocket (`docs/LATENCY_PROBE.md`).

## Host

- Non-validator spec (README): 16 vCPU, 128 GB RAM, 500 GB SSD, Ubuntu 24.04
  only. Gossip ports 4001 and 4002 open to the public, otherwise peers
  deprioritise the node. README: "For lowest latency, run the node in Tokyo".
- Our placement rules (aws-project-two skill): AZ ID `apne1-az1`, PHC-capable
  current-gen instance, precision-time placement group, ENA Express off, IMDSv2,
  SSM instead of SSH, only 4001/4002 inbound, info server port 3001 never public.
- Output volume: ~100 GB/day with defaults (README); rotate or archive.

## Install (on the host)

```bash
echo '{"chain": "Mainnet"}' > ~/visor.json
curl https://binaries.hyperliquid.xyz/Mainnet/hl-visor > ~/hl-visor && chmod a+x ~/hl-visor
# verify: import pub_key.asc from the node repo, then
gpg --verify hl-visor.asc hl-visor
```

Mainnet non-validators need at least one seed IP in
`~/override_gossip_config.json`; get current ones from
`{"type":"gossipRootIps"}` on the public info API, plus the community root
peers the README lists (most are in Japan). Shape:

```json
{ "root_node_ips": [{"Ip": "<seed>"}], "try_new_peers": true, "chain": "Mainnet", "reserved_peer_ips": [] }
```

`split_client_blocks: true` in the same file streams uncommitted mempool
transactions to `~/hl/data/mempool_txs/{date}` (only if every peer between us
and the validators also sets it).

## Run

```bash
~/hl-visor run-non-validator \
  --write-order-statuses --write-raw-book-diffs --write-fills \
  --stream-with-block-info --disable-output-file-buffering \
  --serve-info
```

- `--write-order-statuses` / `--write-raw-book-diffs`: per-order data that
  rebuilds L4 and gives oids (the checker's missing ground truth).
- `--write-fills`: fills in the API format (settles fill price, self-trade rule).
- `--stream-with-block-info`: events written as processed, in the
  `{local_time, block_time, block_number, events}` schema; earlier than
  `--batch-by-block`, which waits for the block (README). This schema is what
  `hl-latency` parses.
- `--disable-output-file-buffering`: flush every line; lower latency, more IO.
- `--serve-info`: local `/info` on `localhost:3001` (subset of requests, no
  WebSocket).
- Live once logs show `applied block X`. Crash logs:
  `~/hl/data/visor_child_stderr/{date}/{node_binary_index}`.

## Disk (measured on the Tokyo box, 26 and 30 Nov 2026)

With our flags the node writes about 87 GB an hour and deletes nothing:
`node_order_statuses_by_block` and `replica_cmds` about 34 GB/h each,
`periodic_abci_states` about 11 GB/h (a 2 GB state file every 10,000 blocks),
`node_raw_book_diffs_by_block` about 9 GB/h. On 26 Nov it filled the 1 TB
root disk in under 12 running hours; after that the box booted but could not
run a remote command (cloud-init and the SSM agent both need to write), and
the disk had to be attached to a second instance to delete files.

- `host/prune-node-data.sh` from cron every 5 minutes (`host/p2-prune.cron`,
  installed on the Tokyo box on 30 Nov as `/etc/cron.d/p2-prune`): deletes
  `replica_cmds` and `periodic_abci_states` older than an hour, and the
  oldest hourly output only while free space is under 250 GB. Under that
  pressure `replica_cmds` and `periodic_abci_states` are in the oldest-first
  list too, so they go at 20 minutes (`--hot-min`), not 60. A file younger
  than `--hot-min` is never deleted.
- The job runs as user `hl`, not root: `hl` writes the data dir, and a root
  job reading names `hl` controls let `hl` make root delete files (review of
  PR #90). The script takes NUL-delimited file lists, never follows symlinks,
  and re-checks each path before deleting it (regular file, no symlink in the
  path, under a pruned folder, no `hyperliquid_data` component, still old
  enough); anything else is skipped and shows as `skipped=` in the log line.
  One-time install on the box, as root, from a checkout of the repo (the
  script stays root-owned and not writable by `hl`; the log is owned by `hl`;
  the lock is `/home/hl/.p2-prune.lock`):

  ```bash
  install -o root -g root -m 0755 host/prune-node-data.sh /usr/local/sbin/p2-prune-node-data.sh
  touch /var/log/p2-prune.log && chown hl:hl /var/log/p2-prune.log && chmod 0644 /var/log/p2-prune.log
  install -o root -g root -m 0644 host/p2-prune.cron /etc/cron.d/p2-prune
  ```
- The node's own latest state is `~/hl/hyperliquid_data/abci_state.rmp`; it
  is not touched.
- After a stop of days the node does not replay: it finds its state "too
  far behind", takes a snapshot (1.4 GB) from a peer and applies blocks from
  there. On 30 Nov that took 28 minutes from boot to live, about 13 of them
  trying peers that timed out. A restart with state a few minutes old was live in
  2.5 minutes.
- A reader that needs only book and trades does not need
  `--write-order-statuses` or `--replica-cmds-style actions-and-responses`;
  dropping them would remove about 68 of the 87 GB/h. Not tried.

## First-hour acceptance (INFERENCE: our checklist)

1. `applied block` lines advance; height within a few blocks of the public API.
2. `node_order_statuses`, `node_raw_book_diffs`, `node_fills` hourly files grow.
3. `hl-latency` probe runs for 1 h (see `docs/LATENCY_PROBE.md`).
4. One hour of node output converted into a dataset with `hl-node-convert` and
   checked by `book-check`: take an `l4Snapshots` at the start (`--seed`) and
   one at the end (`--check`); see `docs/dataset-format.md`, "Converting
   hl-node output". This also answers the open schema questions listed there.
5. `ethtool -S` allowance counters captured before and after.
