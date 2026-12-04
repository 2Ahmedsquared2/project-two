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
#      --state-keep-min minutes (60 by default; raised to --hot-min if given
#      lower, so a file the node may still be writing is never deleted).
#      Nothing of ours reads them live, and the node keeps its own latest
#      state under hl/hyperliquid_data.
#   2. Only while free space is below --min-free-gb: deletes the oldest files
#      under the node's hourly output directories (order statuses, raw book
#      diffs, fills, trades, twap statuses, in every mode: plain, _by_block,
#      _streaming) and also replica_cmds and periodic_abci_states, oldest first,
#      until free space is back above the mark. Files modified in the last
#      --hot-min minutes are never deleted (the node may still be writing
#      them). So under disk pressure replica_cmds and periodic_abci_states go
#      at --hot-min (20 min), not at --state-keep-min (60 min): freeing the
#      disk wins over keeping an hour of them.
#
# Safety: this runs unattended and the data directory is written by the node's
# user, so every name under it is untrusted. File lists are NUL-delimited
# (a name may hold newlines and tabs); the walk never follows symlinks; and
# just before each delete the path is re-checked: a regular file, not a
# symlink, no symlink anywhere in its path, under one of the folders above, no
# hyperliquid_data component, and still older than the limit. Anything else
# is skipped and counted as skipped= in the summary line. Run it as the node's
# user (host/p2-prune.cron), never as root.
#
# Usage: host/prune-node-data.sh [--data ABSOLUTE_DIR] [--min-free-gb N]
#          [--state-keep-min N] [--hot-min N] [--dry-run]
# Numbers are whole numbers; a bad argument exits 2. Exit 1: no data dir.
# Exit 3: still below the mark with nothing older than --hot-min left.
# Test seam (crates/p2-node/tests/host_prune.rs): P2_PRUNE_ASSUME_FREE_KB
# replaces the df reading; each deleted file's size is added to it.
set -euo pipefail
export LC_ALL=C
data=/home/hl/hl/data
min_free_gb=250
state_keep_min=60
hot_min=20
dry=0
usage() { echo "prune: $1" >&2; exit 2; }
while [ $# -gt 0 ]; do
  case "$1" in
    --data|--min-free-gb|--state-keep-min|--hot-min)
      [ $# -ge 2 ] || usage "$1 needs a value"
      case "$1" in
        --data) data="$2";;
        --min-free-gb) min_free_gb="$2";;
        --state-keep-min) state_keep_min="$2";;
        --hot-min) hot_min="$2";;
      esac
      shift 2;;
    --dry-run) dry=1; shift;;
    *) usage "unknown arg $1";;
  esac
done
for n in "$min_free_gb" "$state_keep_min" "$hot_min"; do
  case "$n" in
    ''|*[!0-9]*) usage "not a whole number: '$n'";;
  esac
done
# Force base 10: a leading zero must not read as octal.
min_free_gb=$((10#$min_free_gb)); state_keep_min=$((10#$state_keep_min)); hot_min=$((10#$hot_min))
# Step 1 must never delete what step 2 protects.
if [ "$state_keep_min" -lt "$hot_min" ]; then state_keep_min=$hot_min; fi
case "$data" in
  /*) ;;
  *) usage "--data must be an absolute path";;
esac
[ -d "$data" ] || { echo "prune: no data dir $data" >&2; exit 1; }
# Canonical path, so a path is safe only when it is its own canonical form.
# (The trailing x keeps a final newline through the command substitution.)
out=$(realpath -e -- "$data"; printf x) || true
data=${out%$'\n'x}
case "$data" in
  /*) ;;
  *) echo "prune: cannot resolve data dir" >&2; exit 1;;
esac
data=${data%/}

assumed="${P2_PRUNE_ASSUME_FREE_KB:-}"
free_kb() {
  if [ -n "$assumed" ]; then echo "$assumed"; else df -Pk "$data" | awk 'NR==2 {print $4}'; fi
}
deleted=0
skipped=0
freed_kb=0

# True when $1 may be deleted: still safe, and still older than $2 minutes.
safe_to_delete() {
  local p="$1" age="$2" rel top out real
  case "$p" in "$data"/*) ;; *) return 1;; esac
  rel=${p#"$data"/}
  top=${rel%%/*}
  case "$top" in
    replica_cmds|periodic_abci_states|node_order_statuses*|node_raw_book_diffs*|node_fills*|node_trades*|node_twap_statuses*) ;;
    *) return 1;;
  esac
  [ "$top" != "$rel" ] || return 1 # a file, not a folder, named like one
  case "/$rel/" in */hyperliquid_data/*) return 1;; esac
  [ ! -L "$data/$top" ] && [ -d "$data/$top" ] || return 1
  [ ! -L "$p" ] && [ -f "$p" ] || return 1
  out=$(realpath -e -- "$p"; printf x) || true
  real=${out%$'\n'x}
  [ "$real" = "$p" ] || return 1 # a symlink somewhere in the path
  [ -n "$(find -P "$p" -maxdepth 0 -type f -mmin "+$age" -printf x 2>/dev/null)" ] || return 1
}

remove() { # $1 = size in KiB, $2 = path, $3 = age limit in minutes
  if ! safe_to_delete "$2" "$3"; then
    skipped=$((skipped + 1))
    return 0
  fi
  if [ "$dry" = 1 ]; then
    echo "would delete $2"
  elif ! rm -f -- "$2"; then
    skipped=$((skipped + 1))
    return 0
  fi
  deleted=$((deleted + 1))
  freed_kb=$((freed_kb + $1))
  if [ -n "$assumed" ]; then assumed=$((assumed + $1)); fi
}

# 1. State and block files nobody reads live.
for d in replica_cmds periodic_abci_states; do
  [ -d "$data/$d" ] && [ ! -L "$data/$d" ] || continue
  # Records end in NUL: size, then path last. A name may hold anything but NUL.
  while IFS= read -r -d '' rec; do
    kb=${rec%%$'\t'*}
    path=${rec#*$'\t'}
    remove "$kb" "$path" "$state_keep_min"
  done < <(find -P "$data/$d" -type f -mmin "+$state_keep_min" -printf '%k\t%p\0')
  if [ "$dry" = 0 ]; then find -P "$data/$d" -mindepth 1 -type d -empty -mmin "+$state_keep_min" -delete; fi
done

# 2. Oldest output first, only while below the free-space mark.
min_free_kb=$((min_free_gb * 1024 * 1024))
if [ "$(free_kb)" -lt "$min_free_kb" ]; then
  dirs=()
  shopt -s nullglob
  for d in "$data"/node_order_statuses* "$data"/node_raw_book_diffs* "$data"/node_fills* \
    "$data"/node_trades* "$data"/node_twap_statuses* "$data"/replica_cmds "$data"/periodic_abci_states; do
    if [ -d "$d" ] && [ ! -L "$d" ]; then dirs+=("$d"); fi
  done
  shopt -u nullglob
  if [ "${#dirs[@]}" -gt 0 ]; then
    # Records end in NUL: mtime, size, then path last; sorted oldest first.
    while IFS= read -r -d '' rec; do
      rest=${rec#*$'\t'}
      kb=${rest%%$'\t'*}
      path=${rest#*$'\t'}
      if [ "$dry" = 0 ] && [ -z "$assumed" ] && [ "$(free_kb)" -ge "$min_free_kb" ]; then break; fi
      if [ -n "$assumed" ] && [ "$assumed" -ge "$min_free_kb" ]; then break; fi
      if [ "$dry" = 1 ] && [ -z "$assumed" ] && [ $(($(free_kb) + freed_kb)) -ge "$min_free_kb" ]; then break; fi
      remove "$kb" "$path" "$hot_min"
    done < <(find -P "${dirs[@]}" -type f -mmin "+$hot_min" -printf '%T@\t%k\t%p\0' | sort -z -n)
  fi
fi

left=$(free_kb)
echo "prune: $(date -u +%FT%TZ) deleted=$deleted skipped=$skipped freed_gb=$((freed_kb / 1024 / 1024)) free_gb=$((left / 1024 / 1024)) min_free_gb=$min_free_gb dry_run=$dry"
if [ "$left" -lt "$min_free_kb" ]; then
  echo "prune: still below the mark; nothing older than $hot_min minutes is left to delete" >&2
  exit 3
fi
