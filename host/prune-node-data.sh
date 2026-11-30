#!/usr/bin/env bash
# Keeps hl-node's output from filling the disk. The node writes about 87 GB an
# hour with our flags (measured 26 Nov 2026 on the Tokyo box: order statuses
# and replica_cmds ~34 GB/h each, periodic_abci_states ~11 GB/h, raw book diffs
# ~9 GB/h) and never deletes anything; on 26 Nov it filled the 1 TB root disk
# in under 12 running hours, after which the box could not even run a remote
# command. Run this from cron every 5 minutes (host/p2-prune.cron).
#
# What it does, in order:
#   1. Always: deletes replica_cmds and periodic_abci_states files older than
#      --state-keep-min minutes. Nothing of ours reads them live, and the node
#      keeps its own latest state under hl/hyperliquid_data.
#   2. Only while free space is below --min-free-gb: deletes the oldest files
#      under the node's hourly output directories (order statuses, raw book
#      diffs, fills, trades, twap statuses, in every mode: plain, _by_block,
#      _streaming), oldest first, until free space is back above the mark. Files modified in the last --hot-min minutes are
#      never deleted (the node may still be writing them).
#
# Usage: host/prune-node-data.sh [--data DIR] [--min-free-gb N]
#          [--state-keep-min N] [--hot-min N] [--dry-run]
# Test seam (crates/p2-node/tests/host_prune.rs): P2_PRUNE_ASSUME_FREE_KB
# replaces the df reading; each deleted file's size is added to it.
set -euo pipefail
data=/home/hl/hl/data
min_free_gb=250
state_keep_min=60
hot_min=20
dry=0
while [ $# -gt 0 ]; do
  case "$1" in
    --data) data="$2"; shift 2;;
    --min-free-gb) min_free_gb="$2"; shift 2;;
    --state-keep-min) state_keep_min="$2"; shift 2;;
    --hot-min) hot_min="$2"; shift 2;;
    --dry-run) dry=1; shift;;
    *) echo "unknown arg $1" >&2; exit 2;;
  esac
done
[ -d "$data" ] || { echo "prune: no data dir $data" >&2; exit 1; }

assumed="${P2_PRUNE_ASSUME_FREE_KB:-}"
free_kb() {
  if [ -n "$assumed" ]; then echo "$assumed"; else df -Pk "$data" | awk 'NR==2 {print $4}'; fi
}
deleted=0
freed_kb=0
remove() { # $1 = size in KiB, $2 = path
  if [ "$dry" = 1 ]; then echo "would delete $2"; else rm -f -- "$2"; fi
  deleted=$((deleted + 1))
  freed_kb=$((freed_kb + $1))
  if [ -n "$assumed" ]; then assumed=$((assumed + $1)); fi
}

# 1. State and block files nobody reads live.
for d in replica_cmds periodic_abci_states; do
  [ -d "$data/$d" ] || continue
  while IFS=$'\t' read -r kb path; do
    remove "$kb" "$path"
  done < <(find "$data/$d" -type f -mmin "+$state_keep_min" -printf '%k\t%p\n')
  if [ "$dry" = 0 ]; then find "$data/$d" -mindepth 1 -type d -empty -mmin "+$state_keep_min" -delete; fi
done

# 2. Oldest output first, only while below the free-space mark.
min_free_kb=$((min_free_gb * 1024 * 1024))
if [ "$(free_kb)" -lt "$min_free_kb" ]; then
  dirs=()
  for d in "$data"/node_order_statuses* "$data"/node_raw_book_diffs* "$data"/node_fills* \
    "$data"/node_trades* "$data"/node_twap_statuses* "$data"/replica_cmds "$data"/periodic_abci_states; do
    if [ -d "$d" ]; then dirs+=("$d"); fi
  done
  if [ "${#dirs[@]}" -gt 0 ]; then
    while IFS=$'\t' read -r _ kb path; do
      if [ "$dry" = 0 ] && [ -z "$assumed" ] && [ "$(free_kb)" -ge "$min_free_kb" ]; then break; fi
      if [ -n "$assumed" ] && [ "$assumed" -ge "$min_free_kb" ]; then break; fi
      if [ "$dry" = 1 ] && [ -z "$assumed" ] && [ $(($(free_kb) + freed_kb)) -ge "$min_free_kb" ]; then break; fi
      remove "$kb" "$path"
    done < <(find "${dirs[@]}" -type f -mmin "+$hot_min" -printf '%T@\t%k\t%p\n' | sort -n)
  fi
fi

left=$(free_kb)
echo "prune: $(date -u +%FT%TZ) deleted=$deleted freed_gb=$((freed_kb / 1024 / 1024)) free_gb=$((left / 1024 / 1024)) min_free_gb=$min_free_gb dry_run=$dry"
if [ "$left" -lt "$min_free_kb" ]; then
  echo "prune: still below the mark; nothing older than $hot_min minutes is left to delete" >&2
  exit 3
fi
