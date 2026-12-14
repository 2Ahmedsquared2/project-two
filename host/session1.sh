#!/usr/bin/env bash
# Host session 1: record the native node at the tip, as a list of commands with
# no decisions left. Page: docs/bench/SESSION1.md. Method: docs/bench/METHOD.md B1.
#
# Usage: host/session1.sh --dry-run               print every step, command and budget; change nothing
#        host/session1.sh --i-have-ahmeds-yes     the real run, on the Tokyo host, after Ahmed said yes
#        add --only N to run one step again (1..7) after a stop or a crash
#
# This script runs no AWS command. Starting and stopping the machine, the
# security group ports and the copy to the bucket are printed as MANUAL steps
# for the `aws` agent. Names are placeholders: <INSTANCE>, <BUCKET>, <PROFILE>.
#
# Writes only under $SESSION1_DIR (default $HOME/session1). A stop condition
# stops native, packs what was captured (step 7) and exits 3.
# Written for hl-node-convert as in PR 111 (strict about gaps by default,
# --allow-gaps relaxes it). On a build without --allow-gaps (this base) it
# passes --no-gaps instead, which asks for the same thing.
set -euo pipefail

# ---- limits (the plan's section 4; changing one is a commit with a reason) ----
SYNC_WARN_MIN=90        # budget for step 2
SYNC_STOP_MIN=120       # stop condition: not at the tip after this long
TOTAL_STOP_MIN=360      # stop condition: whole session
MIN_FREE_GB=100         # stop condition: disk free
MIN_AVAIL_MB=4096       # stop condition: MemAvailable
MAJFLT_PER_CHECK=1000   # native major faults between two 60 s checks that count as "rising"
MAJFLT_STREAK_STOP=3    # this many such checks in a row stop the session
TIP_LAG_S=10            # at the tip: begin_block_wall_time - block_time under this, 3 polls in a row
CAPTURE_A_MIN=120
TEST_B_WINDOW_MIN=10
TEST_A_RECORD_MIN=30

B1=20 B2=90 B3=10 B4=120 B5=45 B6=30 B7=20
TOTAL_BUDGET=$((B1 + B2 + B3 + B4 + B5 + B6 + B7))

# Flag sets for the native node. B1 of the method needs --batch-by-block.
# Whether native accepts --batch-by-block with --stream-with-block-info is
# UNCONFIRMED (the README is silent), so neither set uses the second flag.
FLAGS_A=(--write-order-statuses --write-raw-book-diffs --write-fills --write-misc-events
  --batch-by-block --replica-cmds-style actions-and-responses --serve-info)
FLAGS_B=(--write-raw-book-diffs --write-fills
  --batch-by-block --replica-cmds-style actions-and-responses --serve-info)

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "$here/.." && pwd)"
BIN="$REPO_DIR/target/release"
SESSION_DIR="${SESSION1_DIR:-$HOME/session1}"
HL_HOME="${SESSION1_HL_HOME:-$HOME/hl}"
VISOR="${SESSION1_VISOR:-$HOME/hl-visor}"
CHAIN=Mainnet
INFO_URL="http://localhost:3001/info"

DRY=0
REAL=0
ONLY=""
WRAPUP=0
CURRENT_STEP=0
LAST_MAJFLT=""
MAJ_STREAK=0

usage() {
  cat <<'EOF'
usage: host/session1.sh --dry-run
       host/session1.sh --i-have-ahmeds-yes [--only N]
--dry-run prints every step, its commands and budget and changes nothing.
The real run starts native and needs Ahmed's yes for the paid session.
EOF
}

while (($# > 0)); do
  case "$1" in
    --dry-run) DRY=1; shift ;;
    --i-have-ahmeds-yes) REAL=1; shift ;;
    --only)
      if (($# < 2)); then usage >&2; exit 2; fi
      ONLY="$2"; shift 2 ;;
    -h | --help) usage; exit 0 ;;
    *) echo "session1.sh: unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done
if ((DRY == 1 && REAL == 1)); then
  echo "session1.sh: --dry-run and --i-have-ahmeds-yes together make no sense" >&2; exit 2
fi
if ((DRY == 0 && REAL == 0)); then
  echo "session1.sh: refused. Nothing runs without --dry-run or the explicit flag --i-have-ahmeds-yes." >&2
  usage >&2
  exit 2
fi
case "$ONLY" in "" | [1-7]) ;; *) echo "session1.sh: --only takes 1 to 7" >&2; exit 2 ;; esac
if ((REAL == 1)) && [ "$(uname -s)" != Linux ]; then
  echo "session1.sh: a real run is for the Linux host only (this is $(uname -s))" >&2; exit 2
fi

# ---- output helpers: one place prints, and runs only when not a dry run ----
say() { printf '%s\n' "$*"; }
cmd() { # print a command; run it unless dry
  printf '    $ %s\n' "$*"
  if ((DRY == 0)); then "$@"; fi
}
cmd_bg() { # cmd_bg LOGNAME CMD... : start in the background, pid in $SESSION_DIR/visor.pid
  local log="$SESSION_DIR/$1.log"; shift
  printf '    $ nohup %s > %s 2>&1 &\n' "$*" "$log"
  if ((DRY == 0)); then
    nohup "$@" > "$log" 2>&1 &
    echo $! > "$SESSION_DIR/visor.pid"
  fi
}
plan() { printf '    $ %s\n' "$*"; } # display only: run by a later function
cmd_soft() { # like cmd, but a failure is printed and the step goes on
  printf '    $ %s\n' "$*"
  if ((DRY == 0)); then "$@" || echo "    (exit $? ignored)"; fi
}
note() { printf '    NOTE: %s\n' "$*"; }
check() { # check TEXT FUNCTION [ARGS] : print the check; run it unless dry
  local text="$1"; shift
  printf '    CHECK: %s\n' "$text"
  if ((DRY == 0)); then "$@"; fi
}
manual() { printf '    MANUAL (aws agent): %s\n' "$*"; }
unconfirmed() { printf '    UNCONFIRMED: %s\n' "$*"; }
put() { # put FILE TEXT : write a record under the session directory
  printf '    -> record %s: %s\n' "$1" "$2"
  if ((DRY == 0)); then printf '%s\n' "$2" >> "$SESSION_DIR/$1"; fi
}
step_begin() { # step_begin N TITLE BUDGET
  CURRENT_STEP="$1"
  printf '\n=== STEP %s: %s [budget %s min]\n' "$1" "$2" "$3"
  if ((DRY == 0)); then put steps.log "step $1 start $(date -u +%FT%TZ)" > /dev/null; fi
}

# ---- stop conditions, checked in code ----
elapsed_min() {
  local now start
  now="$(date +%s)"
  start="$(cat "$SESSION_DIR/start_epoch")"
  echo $(((now - start) / 60))
}
free_gb() { df -BG --output=avail "$HL_HOME" | tail -n1 | tr -dc '0-9'; }
avail_mb() { awk '/^MemAvailable:/ {print int($2/1024)}' /proc/meminfo; }
native_pid() { pgrep -x hl-node | head -n1 || true; }
native_majflt() { # major faults of the native process, or empty
  local pid
  pid="$(native_pid)"
  if [ -n "$pid" ] && [ -r "/proc/$pid/stat" ]; then
    sed 's/^.*) //' "/proc/$pid/stat" | awk '{print $10}'
  fi
}
hash_now() {
  local pid
  pid="$(native_pid)"
  if [ -n "$pid" ]; then sha256sum "/proc/$pid/exe" | cut -d' ' -f1; fi
}

halt() { # halt REASON : stop native, pack what exists, exit 3
  local reason="$1"
  say ""
  say "STOP CONDITION: $reason"
  if [ -d "$SESSION_DIR" ]; then
    printf '%s %s\n' "$(date -u +%FT%TZ)" "$reason" >> "$SESSION_DIR/STOPPED.txt"
  fi
  if ((WRAPUP == 1)); then
    say "stopped inside the wrap-up; see $SESSION_DIR/STOPPED.txt"
    exit 3
  fi
  say "stopping native and packing what was captured (step 7), then exit 3"
  step7
  exit 3
}

check_stops() {
  if ((WRAPUP == 1)); then return 0; fi
  local mins free avail mf pid
  mins="$(elapsed_min)"
  if ((mins > TOTAL_STOP_MIN)); then halt "total time ${mins} min is over ${TOTAL_STOP_MIN} min"; fi
  free="$(free_gb)"
  if ((free < MIN_FREE_GB)); then halt "disk free ${free} GB is under ${MIN_FREE_GB} GB"; fi
  avail="$(avail_mb)"
  if ((avail < MIN_AVAIL_MB)); then halt "memory pressure: MemAvailable ${avail} MB is under ${MIN_AVAIL_MB} MB"; fi
  if [ -s "$SESSION_DIR/binary-hash.txt" ]; then
    pid="$(native_pid)"
    if [ -n "$pid" ]; then
      if [ "$(hash_now)" != "$(head -n1 "$SESSION_DIR/binary-hash.txt" | cut -d' ' -f1)" ]; then
        halt "the hl-node binary hash changed since the start (a run on two builds is void)"
      fi
    fi
  fi
  mf="$(native_majflt)"
  if [ -n "$mf" ]; then
    if [ -n "$LAST_MAJFLT" ] && ((mf - LAST_MAJFLT > MAJFLT_PER_CHECK)); then
      MAJ_STREAK=$((MAJ_STREAK + 1))
    else
      MAJ_STREAK=0
    fi
    LAST_MAJFLT="$mf"
    if ((MAJ_STREAK >= MAJFLT_STREAK_STOP)); then halt "memory pressure: native major faults rising by over ${MAJFLT_PER_CHECK} per check, ${MAJ_STREAK} checks running"; fi
  fi
}

wait_min() { # wait_min MINUTES LABEL : sleep in 60 s steps, stop conditions each time
  local i
  for ((i = 0; i < $1; i++)); do
    sleep 60
    check_stops
  done
  say "    waited $1 min: $2"
}

# ---- native data helpers ----
newest_file() { { find "$1" -type f -printf '%T@ %p\n' 2>/dev/null | sort -n | tail -n1 | cut -d' ' -f2-; } || true; }
files_since() { # files_since DIR MARKER : files changed after MARKER, oldest hour first
  { find "$1" -type f -newer "$2" -print0 2>/dev/null | sort -zV | tr '\0' '\n'; } || true
}
last_height() {
  local f
  f="$(newest_file "$HL_HOME/data/node_fast_block_times")"
  if [ -n "$f" ]; then tail -n1 "$f" | sed -n 's/.*"height":\([0-9]*\).*/\1/p'; fi
}
tip_lag_s() { # seconds between block_time and begin_block_wall_time of the newest line, or "none"
  local f line bt wt
  f="$(newest_file "$HL_HOME/data/node_fast_block_times")"
  if [ -z "$f" ]; then echo none; return 0; fi
  line="$(tail -n1 "$f")"
  bt="$(sed -n 's/.*"block_time":"\([^"]*\)".*/\1/p' <<< "$line")"
  wt="$(sed -n 's/.*"begin_block_wall_time":"\([^"]*\)".*/\1/p' <<< "$line")"
  if [ -z "$bt" ] || [ -z "$wt" ]; then echo none; return 0; fi
  echo $(($(date -u -d "$wt" +%s) - $(date -u -d "$bt" +%s)))
}
sum_apply() { # sum_apply H0 H1 : "n seconds" for heights H0 < h <= H1 over this session's files
  files_since "$HL_HOME/data/node_fast_block_times" "$SESSION_DIR/start_marker" | xargs -r cat |
    awk -v h0="$1" -v h1="$2" '{
      if (match($0, /"height":[0-9]+/)) {
        h = substr($0, RSTART + 9, RLENGTH - 9) + 0
        if (h > h0 && h <= h1 && match($0, /"apply_duration":[0-9.eE+-]+/)) {
          s += substr($0, RSTART + 17, RLENGTH - 17); n++ } } }
      END { printf "%d %.6f\n", n, s }'
}

wait_for_tip() { # wait_for_tip LIMIT_MIN LABEL : returns 0 at the tip, 1 on the limit
  local waited=0 good=0 lag
  while ((waited < $1)); do
    lag="$(tip_lag_s)"
    if [ "$lag" != none ] && ((lag >= 0 && lag < TIP_LAG_S)); then good=$((good + 1)); else good=0; fi
    if ((good >= 3)); then say "    at the tip after $((waited / 2)) min ($2), lag ${lag} s"; return 0; fi
    sleep 30
    waited=$((waited + 1)) # one unit is 30 s
    if [ "$2" = sync ] && ((waited == SYNC_WARN_MIN * 2)); then say "    WARNING: ${SYNC_WARN_MIN} min and not at the tip; the stop is at ${SYNC_STOP_MIN} min"; fi
    check_stops
  done
  return 1
}

record_hash() { # record_hash LABEL
  local pid exe sum
  pid="$(native_pid)"
  if [ -z "$pid" ]; then halt "no hl-node process: its hash cannot be recorded"; fi
  exe="$(readlink "/proc/$pid/exe")"
  sum="$(sha256sum "/proc/$pid/exe" | cut -d' ' -f1)"
  printf '%s  %s  %s  %s\n' "$sum" "$exe" "$1" "$(date -u +%FT%TZ)" >> "$SESSION_DIR/binary-hash.txt"
  printf '%s\n' "$exe" > "$SESSION_DIR/hl-node.path"
  { echo "== $1 $(date -u +%FT%TZ)"; "$exe" --version 2>&1 | head -n3; } >> "$SESSION_DIR/binary-version.txt" || true
}

stop_native() {
  local pid i
  if [ -s "$SESSION_DIR/visor.pid" ]; then
    pid="$(cat "$SESSION_DIR/visor.pid")"
    if kill -0 "$pid" 2> /dev/null; then kill -TERM "$pid"; fi
  fi
  for ((i = 0; i < 36; i++)); do
    if [ -z "$(native_pid)" ]; then say "    native stopped"; return 0; fi
    if ((i == 12)); then kill -TERM "$(native_pid)" 2> /dev/null || true; fi
    sleep 5
  done
  say "    native still running after 180 s: stop it by hand, then run --only 7"
  return 1
}

link_new_states() { # keep every periodic_abci_states file seen since the start (hard link: no copy, no loss)
  local f
  mkdir -p "$SESSION_DIR/abci"
  while IFS= read -r f; do
    if [ -n "$f" ] && [ ! -e "$SESSION_DIR/abci/$(basename "$f")" ]; then
      ln "$f" "$SESSION_DIR/abci/$(basename "$f")" 2> /dev/null || cp "$f" "$SESSION_DIR/abci/$(basename "$f")"
    fi
  done < <(files_since "$HL_HOME/data/periodic_abci_states" "$SESSION_DIR/start_marker")
}

have_flag() { # have_flag BINARY FLAG : does the built tool's usage text mention the flag
  local out
  out="$("$1" 2>&1 < /dev/null || true; "$1" --help 2>&1 < /dev/null || true)"
  grep -q -- "$2" <<< "$out"
}

# ================= the seven steps =================

step1() {
  step_begin 1 "Start, disk and memory, tools, host record" "$B1"
  manual "start the machine <INSTANCE> with profile <PROFILE> in <REGION>; re-read the list price first (the plan quotes it from 2026-11-19)"
  manual "open inbound 4001 and 4002 in the security group <SG> for the session only; nothing else, 3001 never"
  manual "read the auto-shutdown timer (set at launch to 4 hours after each start) and set it to 6 hours"
  manual "before this script: Ahmed's sign-in works and the Mac has 10 GB free for the results"
  if ((DRY == 0)); then
    mkdir -p "$SESSION_DIR"
    if [ ! -s "$SESSION_DIR/start_epoch" ]; then date +%s > "$SESSION_DIR/start_epoch"; fi
    if [ ! -e "$SESSION_DIR/start_marker" ]; then : > "$SESSION_DIR/start_marker"; fi
    put steps.log "session start $(date -u +%FT%TZ) on $(uname -srm)" > /dev/null
  else
    put start_epoch "<epoch seconds now>"
  fi
  check "visor, its config and the gossip peers exist (install steps: docs/NODE_SETUP.md); else stop with the missing file named" \
    require_node_files
  check "disk free is at least ${MIN_FREE_GB} GB on the data volume" check_stops
  check "MemAvailable is at least ${MIN_AVAIL_MB} MB" check_stops
  cmd free -m
  cmd df -h "$HL_HOME"
  cmd nproc
  cmd cargo build --release -j 4 --manifest-path "$REPO_DIR/Cargo.toml" -p hl-block -p hl-node-convert -p book-check -p p2-node
  cmd "$here/capture-host.sh" "$SESSION_DIR/host-before"
  cmd sudo "$here/tune.sh" --hugepages 0
  note "--hugepages 0: our side runs nothing timed in this session, so no memory is taken from native (risk 5)"
  put steps.log "step 1 end"
}

require_node_files() {
  local f
  for f in "$VISOR" "$HOME/visor.json" "$HOME/override_gossip_config.json"; do
    if [ ! -e "$f" ]; then halt "missing $f: see the Install section of docs/NODE_SETUP.md"; fi
  done
  if ! command -v cargo > /dev/null; then halt "cargo is not installed on the host"; fi
  mkdir -p "$SESSION_DIR"
}

step2() {
  step_begin 2 "Start native (flag set A), record binary hash and version, wait for the tip" "$B2"
  cmd_bg visor-A "$VISOR" run-non-validator "${FLAGS_A[@]}"
  put flags-A.txt "${FLAGS_A[*]}"
  if ((DRY == 0)); then
    say "    waiting up to 60 s for the hl-node child"
    local i
    for ((i = 0; i < 12; i++)); do
      if [ -n "$(native_pid)" ]; then break; fi
      sleep 5
    done
  fi
  unconfirmed "the child process is called hl-node (pgrep -x hl-node); check: run 'ps -e | grep hl-' in the first minute"
  check "record sha256 and version of the running binary" record_hash start
  unconfirmed "hl-node --version prints a version; check: read binary-version.txt. If empty, record the output of 'hl-node --help' by hand"
  check "wait for the tip: lag under ${TIP_LAG_S} s on 3 polls in a row; warn at ${SYNC_WARN_MIN} min, STOP at ${SYNC_STOP_MIN} min" wait_sync
  put steps.log "step 2 end"
}

wait_sync() {
  local t0 t1 mins
  t0="$(date +%s)"
  if wait_for_tip "$((SYNC_STOP_MIN * 2))" sync; then
    t1="$(date +%s)"
    mins=$(((t1 - t0) / 60))
    put sync-time.txt "reached the tip after ${mins} min"
  else
    halt "sync did not reach the tip within ${SYNC_STOP_MIN} min"
  fi
}

step3() {
  step_begin 3 "Acceptance: heights, files growing, memory headroom, major faults" "$B3"
  check "newest node_fast_block_times line is within the tip lag, height printed" accept_height
  manual_height_check
  check "every hourly file grows over 60 s: node_order_statuses node_raw_book_diffs node_fills misc_events node_fast_block_times" accept_growth
  unconfirmed "node_fast_block_times is written under flag set A and lives in ${HL_HOME}/data/node_fast_block_times/hourly/{date}/{hour}; check: 'ls ${HL_HOME}/data' in the first 10 minutes. The earlier node that produced the first 2000 blocks ran with --stream-with-block-info and --disable-output-file-buffering and wrote it; if it is absent here the session stops (nothing to compare with)"
  unconfirmed "the local info server answers meta and spotMeta; check: the next command. If not, the public info API is used and the file says so"
  check "write meta.json from the local info server (fallback: public API)" write_meta
  check "memory headroom and native major faults written to memory-start.txt" write_memory_start
  put steps.log "step 3 end"
}

manual_height_check() {
  note "by hand, once: compare the printed height with the public API's latest block height; they must be within a few blocks"
  unconfirmed "which public request gives the latest height; check: try the explorer 'blockDetails' request used in docs/LATENCY_PROBE.md, or compare with 'hl-latency'. The in-code lag test is the stop rule"
}

accept_height() {
  local h lag
  h="$(last_height)"
  lag="$(tip_lag_s)"
  put accept.txt "height $h lag_s $lag $(date -u +%FT%TZ)" > /dev/null
  say "    height $h lag ${lag} s"
  if [ -z "$h" ] || [ "$lag" = none ]; then halt "node_fast_block_times has no readable line after sync: no apply_duration source"; fi
}

accept_growth() {
  local d f s0 s1 missing=0
  for d in node_order_statuses node_raw_book_diffs node_fills misc_events node_fast_block_times; do
    f="$(newest_file "$HL_HOME/data/$d")"
    if [ -z "$f" ]; then put accept.txt "MISSING $d" > /dev/null; say "    MISSING $d"; missing=1; fi
  done
  s0="$(find "$HL_HOME/data" -type f -newer "$SESSION_DIR/start_marker" -printf '%s\n' | awk '{t+=$1} END {print t+0}')"
  sleep 60
  s1="$(find "$HL_HOME/data" -type f -newer "$SESSION_DIR/start_marker" -printf '%s\n' | awk '{t+=$1} END {print t+0}')"
  put accept.txt "bytes written since start: $s0 then $s1 after 60 s" > /dev/null
  if ((s1 <= s0)); then halt "no output file grew in 60 s"; fi
  if [ -z "$(newest_file "$HL_HOME/data/node_fast_block_times")" ]; then halt "node_fast_block_times is missing"; fi
  if ((missing == 1)); then say "    some datasets missing: listed in accept.txt, session goes on"; fi
  check_stops
}

write_meta() {
  local m s src=local
  m="$(curl -s -m 60 -X POST "$INFO_URL" -H 'content-type: application/json' -d '{"type":"meta"}')" || m=""
  s="$(curl -s -m 60 -X POST "$INFO_URL" -H 'content-type: application/json' -d '{"type":"spotMeta"}')" || s=""
  if [ -z "$m" ] || [ -z "$s" ]; then
    src=public
    m="$(curl -s -m 60 -X POST https://api.hyperliquid.xyz/info -H 'content-type: application/json' -d '{"type":"meta"}')"
    s="$(curl -s -m 60 -X POST https://api.hyperliquid.xyz/info -H 'content-type: application/json' -d '{"type":"spotMeta"}')"
  fi
  printf '{"meta":%s,"spotMeta":%s}\n' "$m" "$s" > "$SESSION_DIR/meta.json"
  put meta-source.txt "meta.json from the $src info API at $(date -u +%FT%TZ)" > /dev/null
}

write_memory_start() {
  {
    echo "== $(date -u +%FT%TZ)"
    grep -E 'MemTotal|MemAvailable|SwapTotal|SwapFree' /proc/meminfo
    grep -E 'pgmajfault|pswpin|pswpout' /proc/vmstat
    echo "native_majflt $(native_majflt)"
  } >> "$SESSION_DIR/memory-start.txt"
}

step4() {
  step_begin 4 "Capture A: flag set A, ${CAPTURE_A_MIN} min at the tip" "$B4"
  put capture-A.txt "start $(date -u +%FT%TZ) height $( ((DRY == 0)) && last_height || echo '<height>')"
  cmd touch "$SESSION_DIR/capture-A.start"
  note "expected files: see the capture table in docs/bench/SESSION1.md; periodic_abci_states files are hard-linked into ${SESSION_DIR}/abci as they appear (the node may prune them)"
  check "wait ${CAPTURE_A_MIN} min; every minute the stop conditions; every 5 minutes new state files are linked" capture_wait
  cmd touch "$SESSION_DIR/capture-A.end"
  put capture-A.txt "end $(date -u +%FT%TZ) height $( ((DRY == 0)) && last_height || echo '<height>')"
  check "list expected paths with sizes in capture-A-files.txt (missing ones are findings, not stops)" list_expected
  check "the hash is still the start hash" hash_unchanged
  put steps.log "step 4 end"
}

capture_wait() {
  local i
  for ((i = 0; i < CAPTURE_A_MIN; i++)); do
    sleep 60
    check_stops
    if ((i % 5 == 0)); then link_new_states; fi
  done
  link_new_states
}

list_expected() {
  local d
  {
    echo "== $(date -u +%FT%TZ)"
    for d in replica_cmds node_raw_book_diffs node_order_statuses node_fills misc_events node_fast_block_times periodic_abci_states; do
      echo "-- $d: $(files_since "$HL_HOME/data/$d" "$SESSION_DIR/capture-A.start" | wc -l) files changed in the window"
      files_since "$HL_HOME/data/$d" "$SESSION_DIR/start_marker" | xargs -r ls -l
    done
    echo "-- linked states"; ls -l "$SESSION_DIR/abci" 2>&1
  } >> "$SESSION_DIR/capture-A-files.txt"
}

hash_unchanged() {
  if [ "$(hash_now)" != "$(head -n1 "$SESSION_DIR/binary-hash.txt" | cut -d' ' -f1)" ]; then
    halt "the hl-node binary hash changed during capture A"
  fi
}

step5() {
  step_begin 5 "Three cheap tests of what apply_duration covers" "$B5"
  note "(a) restart with only the flags our input needs (flag set B) and record ${TEST_A_RECORD_MIN} min; compare apply_duration per load bin with capture A"
  note "(c) the restart makes native catch up; its catch-up apply_duration is kept for the fifth row"
  note "(b) over one ${TEST_B_WINDOW_MIN} min stretch: sum of apply_duration against the process CPU time and against wall time"
  cmd touch "$SESSION_DIR/test-restart.marker"
  check "stop native (visor then child), at most 180 s" stop_native
  cmd_bg visor-B "$VISOR" run-non-validator "${FLAGS_B[@]}"
  put flags-B.txt "${FLAGS_B[*]}"
  check "record hash and version after the restart (visor may upgrade the binary)" restart_hash
  check "wait for the tip again, at most 15 min; record the catch-up time and the heights it covered (test c)" catchup_wait
  check "test (b) window of ${TEST_B_WINDOW_MIN} min inside the ${TEST_A_RECORD_MIN} min record" test_b
  check "record the rest of the ${TEST_A_RECORD_MIN} min (test a)" test_a_rest
  put steps.log "step 5 end"
}

restart_hash() {
  local deadline=0
  while [ -z "$(native_pid)" ] && ((deadline < 24)); do sleep 5; deadline=$((deadline + 1)); done
  record_hash restart
  # A changed hash after a restart is a stop condition from here on: the new
  # binary becomes the reference only if the start hash equals it.
  if [ "$(hash_now)" != "$(head -n1 "$SESSION_DIR/binary-hash.txt" | cut -d' ' -f1)" ]; then
    halt "the hl-node binary changed on restart (the visor upgraded it): the run is void"
  fi
}

catchup_wait() {
  local t0 h0 h1
  t0="$(date +%s)"
  h0="$(last_height)"
  put test-c-catchup.txt "restart-tip search started $(date -u +%FT%TZ) from height ${h0:-unknown}" > /dev/null
  if wait_for_tip 30 catch-up; then
    h1="$(last_height)"
    put test-c-catchup.txt "tip reached after $(($(date +%s) - t0)) s at height $h1; apply_duration of heights $h0 to $h1 is the catch-up row" > /dev/null
  else
    put test-c-catchup.txt "tip NOT reached within 15 min" > /dev/null
    say "    tip not reached in 15 min after the restart: recorded, session goes on"
  fi
}

test_b() {
  local pid c0 c1 w0 w1 h0 h1 tck r
  pid="$(native_pid)"
  tck="$(getconf CLK_TCK)"
  c0="$(sed 's/^.*) //' "/proc/$pid/stat" | awk '{print $12 + $13}')"
  w0="$(date +%s)"
  h0="$(last_height)"
  wait_min "$TEST_B_WINDOW_MIN" "test b window"
  c1="$(sed 's/^.*) //' "/proc/$pid/stat" | awk '{print $12 + $13}')"
  w1="$(date +%s)"
  h1="$(last_height)"
  r="$(sum_apply "$h0" "$h1")"
  put test-b.txt "heights $h0 to $h1; apply_duration n and sum seconds: $r; native cpu seconds: $(((c1 - c0) / tck)); wall seconds: $((w1 - w0)); pid $pid" > /dev/null
}

test_a_rest() {
  wait_min "$((TEST_A_RECORD_MIN - TEST_B_WINDOW_MIN))" "test a record"
  put test-a.txt "flag set B recorded until $(date -u +%FT%TZ), height $(last_height); files since test-restart.marker are the B data" > /dev/null
}

step6() {
  step_begin 6 "Native stopped: census, convert with seed and check, book-check, one replay" "$B6"
  check "stop native" stop_native
  local l4="$SESSION_DIR/l4" input="$SESSION_DIR/input"
  note "first and last linked state files are the seed height H0 and the end height H1; their names are the heights"
  cmd mkdir -p "$l4" "$input"
  check "pick first and last .rmp in $SESSION_DIR/abci by height (numeric order)" pick_states
  plan "<hl-node path from hl-node.path>" --chain "$CHAIN" translate-abci-state "<first.rmp>" "$l4/state-H0.json"
  plan "<hl-node path from hl-node.path>" --chain "$CHAIN" translate-abci-state "<last.rmp>" "$l4/state-H1.json"
  plan "<hl-node path from hl-node.path>" --chain "$CHAIN" compute-l4-snapshots "<first.rmp>" "$l4/seed-H0.json"
  plan "<hl-node path from hl-node.path>" --chain "$CHAIN" compute-l4-snapshots "<last.rmp>" "$l4/check-H1.json"
  unconfirmed "compute-l4-snapshots writes the JSON that hl-node-convert --seed reads; check: the convert command below fails with a parse error if not. Translation is done for the first and last state only"
  plan "$BIN/hl-block" census --json "$HL_HOME/data/replica_cmds"
  note "replica_cmds files are named by height and hold many blocks (UNCONFIRMED: check ls -l in the first minutes); the window file is the files changed since capture-A.start, joined oldest first, cut to start at H0+1"
  check "build the window files in $input (blocks.jsonl, diffs.jsonl); a misaligned start is caught by the replay's block-time check" build_input
  note "hl-node-convert strict about gaps: PR 111 form has no flag and --allow-gaps relaxes it; on this base --no-gaps asks for the same. The script probes the built tool's usage and picks"
  plan "$BIN/hl-node-convert" --meta "$SESSION_DIR/meta.json" --diffs "<each hourly node_raw_book_diffs file in the window, oldest first>" \
    --statuses "<each hourly node_order_statuses file in the window, oldest first>" --seed "$l4/seed-H0.json" --check "$l4/check-H1.json" \
    --strict "[--no-gaps only on a build without --allow-gaps]" --out "$SESSION_DIR/node.jsonl"
  plan "$BIN/book-check" "$SESSION_DIR/node.jsonl"
  note "book-check on this base compares nothing if the dataset holds no book records; read its output, a pass is not read as a result until task 4 has merged"
  plan "$BIN/p2-node" replay --blocks "$input/blocks.jsonl" --diffs "$input/diffs.jsonl" --snapshot-height "<H0>" --engine hl-exec --grids "<grids file>" --out "$SESSION_DIR/replay-out"
  note "DEPENDS ON A LATER PR: --seed-snapshot $l4/seed-H0.json --end-snapshot $l4/check-H1.json are added to the replay command only when the built p2-node lists them in its usage; without them the run prints not like-for-like"
  unconfirmed "the --grids file for hl-exec is a JSON array of {asset,coin,pxDecimals,szDecimals}; no tool in the repo writes it from meta.json. MISSING STEP: the replay runs only when SESSION1_GRIDS names such a file, made on the Mac beforehand from a meta.json of the same day; otherwise it is recorded as not run"
  check "run the above with every failure recorded in step6.log instead of stopping" run_step6_tools
  put steps.log "step 6 end"
}

pick_states() {
  local first last
  first="$(ls "$SESSION_DIR/abci" | sed 's/\.rmp$//' | sort -n | head -n1)"
  last="$(ls "$SESSION_DIR/abci" | sed 's/\.rmp$//' | sort -n | tail -n1)"
  if [ -z "$first" ] || [ "$first" = "$last" ]; then halt "fewer than two state files linked: no seed and end snapshot"; fi
  printf '%s\n%s\n' "$first" "$last" > "$SESSION_DIR/abci/HEIGHTS"
}

build_input() {
  local h0 f0 skip
  h0="$(head -n1 "$SESSION_DIR/abci/HEIGHTS")"
  files_since "$HL_HOME/data/replica_cmds" "$SESSION_DIR/capture-A.start" > "$SESSION_DIR/input/blocks.list" || true
  files_since "$HL_HOME/data/node_raw_book_diffs" "$SESSION_DIR/start_marker" > "$SESSION_DIR/input/diffs.list" || true
  files_since "$HL_HOME/data/node_order_statuses" "$SESSION_DIR/start_marker" > "$SESSION_DIR/input/statuses.list" || true
  f0="$(head -n1 "$SESSION_DIR/input/blocks.list" | xargs -r basename)"
  skip=$((h0 + 1 - f0))
  if ((skip < 0)); then skip=0; fi
  xargs -r cat < "$SESSION_DIR/input/blocks.list" | tail -n "+$((skip + 1))" > "$SESSION_DIR/input/blocks.jsonl"
  xargs -r cat < "$SESSION_DIR/input/diffs.list" > "$SESSION_DIR/input/diffs.jsonl"
}

run_step6_tools() {
  local first last hlnode h0 gaps log="$SESSION_DIR/step6.log" args=() f
  first="$(head -n1 "$SESSION_DIR/abci/HEIGHTS")"
  last="$(tail -n1 "$SESSION_DIR/abci/HEIGHTS")"
  h0="$first"
  hlnode="$(cat "$SESSION_DIR/hl-node.path")"
  if [ ! -x "$hlnode" ]; then put step6.log "hl-node path $hlnode not executable" > /dev/null; return 0; fi
  gaps=--no-gaps
  if have_flag "$BIN/hl-node-convert" --allow-gaps; then gaps=""; fi
  {
    "$hlnode" --chain "$CHAIN" translate-abci-state "$SESSION_DIR/abci/$first.rmp" "$SESSION_DIR/l4/state-H0.json" || echo "translate H0 failed $?"
    "$hlnode" --chain "$CHAIN" translate-abci-state "$SESSION_DIR/abci/$last.rmp" "$SESSION_DIR/l4/state-H1.json" || echo "translate H1 failed $?"
    "$hlnode" --chain "$CHAIN" compute-l4-snapshots "$SESSION_DIR/abci/$first.rmp" "$SESSION_DIR/l4/seed-H0.json" || echo "l4 H0 failed $?"
    "$hlnode" --chain "$CHAIN" compute-l4-snapshots "$SESSION_DIR/abci/$last.rmp" "$SESSION_DIR/l4/check-H1.json" || echo "l4 H1 failed $?"
    "$BIN/hl-block" census --json "$HL_HOME/data/replica_cmds" > "$SESSION_DIR/census.json" || echo "census exit $?"
    args=(--meta "$SESSION_DIR/meta.json" --seed "$SESSION_DIR/l4/seed-H0.json" --check "$SESSION_DIR/l4/check-H1.json" --strict)
    if [ -n "$gaps" ]; then args+=("$gaps"); fi
    while IFS= read -r f; do if [ -n "$f" ]; then args+=(--diffs "$f"); fi; done < "$SESSION_DIR/input/diffs.list"
    while IFS= read -r f; do if [ -n "$f" ]; then args+=(--statuses "$f"); fi; done < "$SESSION_DIR/input/statuses.list"
    "$BIN/hl-node-convert" "${args[@]}" --out "$SESSION_DIR/node.jsonl" || echo "convert exit $?"
    "$BIN/book-check" "$SESSION_DIR/node.jsonl" || echo "book-check exit $?"
    local rargs=(replay --blocks "$SESSION_DIR/input/blocks.jsonl" --diffs "$SESSION_DIR/input/diffs.jsonl" --snapshot-height "$h0" --engine hl-exec --out "$SESSION_DIR/replay-out")
    if [ -n "${SESSION1_GRIDS:-}" ]; then
      rargs+=(--grids "$SESSION1_GRIDS")
    else
      echo "no SESSION1_GRIDS: replay not run"
      return 0
    fi
    if have_flag "$BIN/p2-node" --seed-snapshot; then
      rargs+=(--seed-snapshot "$SESSION_DIR/l4/seed-H0.json" --end-snapshot "$SESSION_DIR/l4/check-H1.json")
    else
      echo "p2-node has no --seed-snapshot/--end-snapshot yet: replay is not like-for-like"
    fi
    "$BIN/p2-node" "${rargs[@]}" || echo "replay exit $?"
  } >> "$log" 2>&1
  say "    step 6 tool output in $log"
}

step7() {
  WRAPUP=1
  step_begin 7 "Stop native, host record, checksums, pack; then the aws agent copies and stops" "$B7"
  check "stop native" stop_native || true
  cmd_soft "$here/capture-host.sh" "$SESSION_DIR/host-after"
  cmd_soft sudo "$here/tune.sh" --undo
  check "record the final hash and version (from the stored path; start hash compared)" final_hash
  check "pack: window files, states, snapshots, records into session1-<utc>.tar.zst (gzip if no zstd) with SHA256SUMS" pack_session
  manual "copy $SESSION_DIR/out/* to s3://<BUCKET>/<PREFIX>/ in <REGION> with profile <PROFILE>; read the checksums back and compare with SHA256SUMS"
  manual "copy the small records (not the raw data) to the Mac with 10 GB free: steps.log, binary-hash.txt, binary-version.txt, flags-*.txt, test-*.txt, accept.txt, memory-start.txt, census.json, step6.log, host-before, host-after, STOPPED.txt if any"
  manual "close inbound 4001 and 4002 in <SG>; stop the machine <INSTANCE>; confirm it is stopped"
  manual "write hours run (this session's elapsed time is in steps.log) and the bill estimate in the spend record and the ledger"
  put steps.log "step 7 end $(date -u +%FT%TZ); session over"
  say ""
  say "SESSION OVER. Hand to the aws agent: the MANUAL lines above. Nothing else runs."
}

final_hash() {
  local exe sum
  exe="$(cat "$SESSION_DIR/hl-node.path" 2> /dev/null || true)"
  if [ -n "$exe" ] && [ -f "$exe" ]; then
    sum="$(sha256sum "$exe" | cut -d' ' -f1)"
    printf '%s  %s  end  %s\n' "$sum" "$exe" "$(date -u +%FT%TZ)" >> "$SESSION_DIR/binary-hash.txt"
    if [ "$sum" != "$(head -n1 "$SESSION_DIR/binary-hash.txt" | cut -d' ' -f1)" ]; then
      put STOPPED.txt "$(date -u +%FT%TZ) the hl-node hash at the end differs from the start: the run is void" > /dev/null
      say "    HASH CHANGED between start and end: the run is void (recorded in STOPPED.txt)"
    fi
    { echo "== end $(date -u +%FT%TZ)"; "$exe" --version 2>&1 | head -n3; } >> "$SESSION_DIR/binary-version.txt" || true
  else
    put STOPPED.txt "$(date -u +%FT%TZ) no hl-node binary path to hash at the end" > /dev/null
  fi
}

pack_session() {
  local out="$SESSION_DIR/out" stamp list d
  stamp="$(date -u +%Y%m%dT%H%M%SZ)"
  mkdir -p "$out"
  list="$SESSION_DIR/bundle.list"
  : > "$list"
  for d in replica_cmds node_raw_book_diffs node_order_statuses node_fills misc_events node_fast_block_times; do
    files_since "$HL_HOME/data/$d" "$SESSION_DIR/start_marker" >> "$list"
  done
  ls -d "$SESSION_DIR"/* 2> /dev/null | grep -v -e "/out$" >> "$list" || true
  if command -v zstd > /dev/null; then
    tar -cf - -T "$list" 2> /dev/null | zstd -T4 -3 -o "$out/session1-$stamp.tar.zst" || true
  else
    tar -cf - -T "$list" 2> /dev/null | gzip -1 > "$out/session1-$stamp.tar.gz" || true
  fi
  sha256sum "$out"/session1-"$stamp".tar.* > "$out/SHA256SUMS" || true
  find "$SESSION_DIR" -maxdepth 1 -type f -exec sha256sum {} + >> "$out/SHA256SUMS" || true
  ls -l "$out"
}

# ================= driver =================

on_exit() {
  local rc=$?
  if ((rc != 0 && rc != 2 && DRY == 0)); then
    echo "session1.sh: ended with exit $rc during step $CURRENT_STEP. Native may still be running and the machine is still billed." >&2
    echo "session1.sh: run 'host/session1.sh --i-have-ahmeds-yes --only 7' to stop native and pack, then hand the MANUAL lines to the aws agent." >&2
  fi
}
trap on_exit EXIT

if ((DRY == 1)); then
  say "session1.sh DRY RUN: nothing is started, written or run. Repo $REPO_DIR, session directory $SESSION_DIR."
  say "total budget ${TOTAL_BUDGET} min; hard stop at ${TOTAL_STOP_MIN} min. Stop conditions: sync over ${SYNC_STOP_MIN} min, hash changed, disk under ${MIN_FREE_GB} GB, memory pressure, total over ${TOTAL_STOP_MIN} min."
else
  mkdir -p "$SESSION_DIR"
  if [ -n "$ONLY" ] && [ "$ONLY" != 1 ] && [ ! -s "$SESSION_DIR/start_epoch" ]; then
    echo "session1.sh: --only $ONLY needs the state of an earlier run in $SESSION_DIR" >&2; exit 2
  fi
fi

if [ -n "$ONLY" ]; then
  "step$ONLY"
else
  step1
  step2
  step3
  step4
  step5
  step6
  step7
fi
