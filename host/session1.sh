#!/usr/bin/env bash
# Host session 1: record the native node at the tip, as a list of commands with
# no decisions left. Page: docs/bench/SESSION1.md. Method: docs/bench/METHOD.md B1.
#
# Usage: host/session1.sh --dry-run               print every step, command and budget; change nothing
#        host/session1.sh --preflight             on the host: the checks that need no synced node; only reads
#        host/session1.sh --i-have-ahmeds-yes --port-3001-closed
#                                                 the real run, on the Tokyo host, after Ahmed said yes
#                                                 and after port 3001 was seen closed from outside
#        add --only N to run one step again (1..5, 7) after a stop or a crash
#        add --upload-unchecked to start without a working upload: step 1 refuses without one
#        add --detach to the real run: it goes on as the systemd unit session1 when the connection drops
#
#        host/session1.sh replay DIR              later, on any machine: build our tools and replay the recording in DIR
#
# The paid session records: steps 1 to 5, then 7 (pack and check). Then the host
# uploads and stops itself (session1_post.sh), when $SESSION1_DIR/upload.conf
# exists; the aws agent only installs host/p2-s1-sudoers-rm.service (preflight
# checks it), writes upload.conf and the grant, and later verifies S3. Step 1
# uploads a test file and refuses when that fails. With --upload-unchecked and no
# upload.conf the aws agent uploads. The replay is no step of it (there is no
# step 6): DIR holds the files of out/ (session1-<utc>.tar.zst, records.tgz, SHA256SUMS), results go to DIR/replay.
#
# This script runs no AWS command. Starting and stopping the machine, reading
# the security group rule and the copy to the bucket are printed as MANUAL steps
# for the `aws` agent. Names are placeholders: <INSTANCE>, <BUCKET>, <PROFILE>.
#
# Writes only under $SESSION1_DIR (default $HOME/session1). A stop condition
# stops native, packs what was captured (step 7; before the tip only the small
# records) and exits 3. A pack that fails exits 4 and leaves the raw files. A
# recording that lacks a must-have item (RECORDING.txt) is packed, and exits 5.
set -euo pipefail

# ---- limits (the plan's section 4; changing one is a commit with a reason) ----
SYNC_WARN_MIN=90        # budget for step 2
SYNC_STOP_MIN=120       # stop condition: not at the tip after this long
SYNC_FIRST_BLOCK_MIN=15 # stop condition: no block applied this long after native started
SYNC_WINDOW_MIN=10      # the sync speed is measured over this long, again and again
TOTAL_STOP_MIN=330      # stop condition: steps 1 to 5, counted from boot (the machine is billed from there)
PACK_STOP_MIN=30        # limit of step 7, enforced: the stop of native, the check, both archives and their hashes
CHECK_S=300             # of it, at most this long for the check of the recording
PACK_RESERVE_S=300      # of it, kept from the raw archive for records.tgz and the hashes
UPLOAD_MIN=30           # for the aws agent's copy after step 7
AUTO_STOP_MIN=400       # the machine powers itself off this long after boot: 330 + 30 + 30, 10 spare
BOOT_STOP_MIN=240       # what the machine sets for itself at every boot
TIMER_MIN_LEFT=30       # a timer with less than this left is moved to AUTO_STOP_MIN
TIMER_FAILS_STOP=5      # this many failed re-sets in a row stop the session
MIN_FREE_GB=100         # stop condition: disk free
START_FREE_GB=250       # preflight: disk free before the session (raw files, input copies and the archive)
MAX_CLOCK_OFF_S=0.5     # preflight: the tip test compares the local clock with the chain's
MIN_AVAIL_MB=4096       # stop condition: MemAvailable
MAJFLT_PER_MIN=1000     # native major faults per 60 s that count as "rising", whatever the poll interval
MAJFLT_STREAK_STOP=3    # this many such stretches of 60 s or more in a row stop the session
TIP_LAG_S=10            # at the tip: wall clock now minus the node's L1 time under this, 3 polls in a row
TIP_EARLY_S=-2          # and not under this: clocks differ a little, more than that is a wrong clock
LINE_LAG_S=60           # the newest written block may be this old at the tip (every line is flushed: --disable-output-file-buffering)
CAPTURE_A_MIN=120
STALL_STOP_MIN=5        # stop condition: capture A without a new, recent block for this long
STATE_SETTLE_S=60       # a state file that changed later than this ago is left for the next look: native may still write it
STOP_WAIT_S=300         # native gets this long to stop before the pack goes on without it
MAX_RECORD_BYTES=50000000 # a larger file is not a small record: it stays out of records.tgz
MAX_TGZ_BYTES=500000000 # a larger records.tgz is not for the Mac: its disk is small
DATASET_WAIT_MIN=3      # step 3: a must-have folder without a new file is waited for this long, then the session stops. Native writes a
                        # flushed line per block, a block every 0.07 s, and step 3 starts only at the tip: 3 min are about 2,500 blocks
SNAP_LATER_BLOCKS=10000 # a third book snapshot this long after the first
SNAP_END_MIN=5          # and a fourth this long before the end of capture A
SNAP_FIRST_MIN=60       # the first snapshot is asked for again this long; 20,100 blocks at 0.07 s (24 min) still fit after it
SNAP_RETRY_MIN=3        # with this pause: a request that ran out of time may still be at work in native; the second has it only while native writes no block
SNAP_TIMEOUT_S=120      # one snapshot request; under STALL_STOP_MIN, so that it never looks like a stall
# Replay window. 'p2-node replay' reads its blocks as a stream, so memory no longer
# limits it (91 MB for 20,000 blocks, measured on the Mac, not on the host); time does:
# the paced pass sleeps to native's own block times, about 0.07 s a block.
REPLAY_COUNTED_BLOCKS=20000 # blocks the paced pass counts
REPLAY_WARM_BLOCKS=100  # the paced pass counts none of these
REPLAY_BLOCKS=$((REPLAY_COUNTED_BLOCKS + REPLAY_WARM_BLOCKS)) # between the first two snapshots
# The second snapshot is taken at the next poll after the height is reached (up to 60 s, about
# 860 blocks) and takes up to SNAP_TIMEOUT_S (about 1,720 blocks); both twice when the first try
# fails, 5,143 blocks in all. A longer window is refused.
REPLAY_MAX_BLOCKS=$((REPLAY_BLOCKS + 5200))
TOOL_MEM_MB=24000       # cap of each replay tool; less when less is available
# Seconds for each replay tool, against a tool that hangs. T_REPLAY: the paced
# pass of REPLAY_MAX_BLOCKS (1,771 s at 0.07 s a block) and 929 s for the 8 other walks. The
# host rates of the tools on 20,000 blocks are NOT measured: these are limits, not estimates.
T_GRIDS=30 T_CUT=300 T_REPLAY=2700 T_CONVERT=420 T_BOOKS=240 T_CENSUS=300 T_L4=120 KILL_S=10
TEST_B_WINDOW_MIN=10
TEST_A_RECORD_MIN=30

B1=20 B2=90 B3=10 B4=120 B5=45 B7="$PACK_STOP_MIN"
TOTAL_BUDGET=$((B1 + B2 + B3 + B4 + B5 + B7))

# Flag sets for the native node. B1 of the method needs --batch-by-block.
# Whether native accepts --batch-by-block with --stream-with-block-info is
# UNCONFIRMED (the README is silent), so neither set uses the second flag.
FLAGS_A=(--write-order-statuses --write-raw-book-diffs --write-fills --write-misc-events
  --batch-by-block --replica-cmds-style actions-and-responses --serve-info --disable-output-file-buffering)
FLAGS_B=(--write-raw-book-diffs --write-fills
  --batch-by-block --replica-cmds-style actions-and-responses --serve-info --disable-output-file-buffering)

# The folders native writes under ~/hl/data, KEY:FOLDER. The only list of these names: capture, check, pack and replay
# take them from here, and the tests hold the fixtures and the page to it. --batch-by-block adds _by_block to four of them.
DATASETS=(blocks:replica_cmds diffs:node_raw_book_diffs_by_block statuses:node_order_statuses_by_block
  times:node_fast_block_times fills:node_fills_by_block misc:misc_events_by_block)
MUST_DATASETS=(blocks diffs statuses times fills) # without one of these the recording is not worth its price (misc is a should-have)
data_dir() { # data_dir KEY : the folder of one kind of data
  local d
  for d in "${DATASETS[@]}"; do if [ "${d%%:*}" = "$1" ]; then echo "${d#*:}"; return 0; fi; done
  echo "session1.sh: no dataset '$1'" >&2; return 1
}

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
PREFLIGHT=0
DETACH=0
PORT_CLOSED=0
UPLOAD_UNCHECKED=0 # 1 = step 1 does not ask for a working upload
PF_FAILED=0
ONLY=""
REPLAY_DIR=""
HALTED=0
INCOMPLETE=0
TOOLS_FAILED=0
PACK_END="" # uptime in s at which step 7 must be done
WRAPUP=0
NATIVE_LEFT=0 # 1 = native could not be stopped before the pack
REFUSED=0 # 1 = ended by refuse_session: no step 7, there is nothing to pack
STEP7_DONE=0 # 1 = step 7 came to its end, good or bad
PROC=/proc   # the tests put their own there
PACK_FAILED=0
CURRENT_STEP=0
SCHED_FILE=/run/systemd/shutdown/scheduled
TIMER_FAILS=0
LAST_MAJFLT=""
LAST_MAJFLT_AT=0
MAJ_STREAK=0
UNIT_NAME=p2-s1-sudoers-rm.service # the boot unit that removes the sudo grant (host/p2-s1-sudoers-rm.service)
UNIT_DIR=/etc/systemd/system       # where it is installed
UNIT_MARKER=p2-s1-sudoers-rm.done  # what it writes under RUN_DIR once it has run at this boot
RUN_DIR=/run                       # empty after every boot
NETDEV="${SESSION1_NETDEV:-/proc/net/dev}"
SENT_STOP_BYTES=45000000000        # stop condition: this many bytes sent since the session start (the limit is 45 GB)

usage() {
  cat <<'EOF'
usage: host/session1.sh --dry-run
       host/session1.sh --preflight
       host/session1.sh --i-have-ahmeds-yes --port-3001-closed [--upload-unchecked] [--detach] [--only N]
       host/session1.sh replay DIR
--dry-run prints every step, its commands and budget and changes nothing.
--preflight checks on the host what can be checked before native runs; it only
reads, and exits 2 when something is missing.
The real run starts native and needs Ahmed's yes for the paid session.
--port-3001-closed says that the inbound rule was read and lets nobody reach port
3001: native answers requests there that write files. Only --only 7 goes without it.
Step 1 uploads a small test file with the names in upload.conf and refuses when
that fails. --upload-unchecked goes on without: the recording may then stay on
this disk only.
--detach starts it as the systemd unit session1 and returns: a dropped
connection does not stop it. Its output goes to run.log in the session directory.
replay DIR works on a saved recording, on any machine: it checks the hashes,
unpacks, builds our tools and runs them. It starts no native node.
EOF
}

parse_args() {
  if [ "${1:-}" = replay ]; then
    if (($# != 2)) || [ ! -d "$2" ]; then echo "session1.sh: replay takes one argument, the folder of a recording" >&2; exit 2; fi
    REPLAY_DIR="$(cd "$2" && pwd)"
    return 0
  fi
  while (($# > 0)); do
    case "$1" in
      --dry-run) DRY=1; shift ;;
      --preflight) PREFLIGHT=1; shift ;;
      --i-have-ahmeds-yes) REAL=1; shift ;;
      --detach) DETACH=1; shift ;;
      --port-3001-closed) PORT_CLOSED=1; shift ;;
      --upload-unchecked) UPLOAD_UNCHECKED=1; shift ;;
      --only)
        if (($# < 2)); then usage >&2; exit 2; fi
        ONLY="$2"; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) echo "session1.sh: unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
  done
  if ((DETACH == 1 && REAL == 0)); then
    echo "session1.sh: refused. --detach is for the real run only and needs --i-have-ahmeds-yes." >&2; exit 2
  fi
  if ((DRY + REAL + PREFLIGHT > 1)); then
    echo "session1.sh: take one of --dry-run, --preflight and --i-have-ahmeds-yes" >&2; exit 2
  fi
  if ((DRY + REAL + PREFLIGHT == 0)); then
    echo "session1.sh: refused. Nothing runs without --dry-run, --preflight or the explicit flag --i-have-ahmeds-yes." >&2
    usage >&2
    exit 2
  fi
  case "$ONLY" in "" | [1-57]) ;; *) echo "session1.sh: --only takes 1 to 5 or 7; the replay is 'session1.sh replay DIR'" >&2; exit 2 ;; esac
  if ((REAL == 1 && PORT_CLOSED == 0)) && [ "$ONLY" != 7 ]; then # 7 stops native, the others need it running
    echo "session1.sh: refused, nothing was started. Native answers requests on port 3001 that write files as this user. Read the inbound rule; when nobody outside can reach 3001, add --port-3001-closed." >&2; exit 2
  fi
  if ((DRY == 0)) && [ "$(uname -s)" != Linux ]; then
    echo "session1.sh: a real run or a preflight is for the Linux host only (this is $(uname -s))" >&2; exit 2
  fi
}

# ---- output helpers: one place prints, and runs only when not a dry run ----
say() { printf '%s\n' "$*"; }
cmd() { # print a command; run it unless dry
  printf '    $ %s\n' "$*"
  if ((DRY == 0)); then "$@"; fi
}
run_unit() { # run_unit NAME CMD... : run CMD as this user in its own systemd unit, output to $SESSION_DIR/NAME.log
  # Its own unit, so that neither a dropped connection nor the end of this script stops it.
  # TimeoutStopSec is over STOP_WAIT_S: systemd must not kill a node that is still writing.
  local log="$SESSION_DIR/${LOG_NAME:-$1}.log"
  local c=(sudo -n systemd-run "--unit=$1" --collect "--uid=$(id -u)" "--gid=$(id -g)" "--setenv=HOME=$HOME" "--setenv=PATH=$PATH"
    -p "WorkingDirectory=$HOME" -p "StandardOutput=append:$log" -p "StandardError=append:$log" -p "TimeoutStopSec=$((STOP_WAIT_S * 2))")
  shift
  if ((DRY == 0)); then : >> "$log"; fi # else systemd makes it, owned by root
  cmd "${c[@]}" "$@"
}
cmd_bg() { # cmd_bg UNIT CMD... : start native
  if ! run_unit "$@"; then halt "the unit $1 did not start"; fi
  if ((DRY == 0)); then echo "$1" > "$SESSION_DIR/native.unit"; fi
}
detach() { # detach ARGS... : this script again, with ARGS, as the unit session1
  local v e=("SESSION1_DIR=$SESSION_DIR")
  for v in SESSION1_HL_HOME SESSION1_VISOR SESSION1_HL_NODE; do
    if [ -n "${!v:-}" ]; then e+=("$v=${!v}"); fi
  done
  mkdir -p "$SESSION_DIR"
  if ! LOG_NAME=run run_unit session1 env "${e[@]}" bash "$here/session1.sh" "$@"; then
    say "NOT STARTED: systemd-run failed (is a unit session1 still running?). The machine is on and billed until its timer or the aws agent stops it."
    exit 2
  fi
  say "started as the unit session1. A refusal or a failed preflight shows in the log within minutes:"
  say "    systemctl is-active session1"
  say "    tail -n 50 $SESSION_DIR/run.log"
  say "    systemctl is-active visor-A visor-B      (native; B from step 5 on)"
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
status() { # status TEXT : for the operator who polls STATUS.txt; what needs a look starts with ATTENTION
  say "STATUS: $*"
  if ((DRY == 0)) && [ -d "$SESSION_DIR" ]; then printf '%s %s\n' "$(date -u +%FT%TZ)" "$*" >> "$SESSION_DIR/STATUS.txt"; fi
}
step_begin() { # step_begin N TITLE BUDGET
  CURRENT_STEP="$1"
  printf '\n=== STEP %s: %s [budget %s min]\n' "$1" "$2" "$3"
  if ((DRY == 0)); then put steps.log "step $1 start $(date -u +%FT%TZ)" > /dev/null; status "step $1 begins" > /dev/null; fi
}

# ---- stop conditions, checked in code ----
uptime_s() { cut -d. -f1 /proc/uptime; }
now_ms() { date +%s%3N; }
elapsed_min() { echo $(($(uptime_s) / 60)); } # since boot, not since the script started

# ---- the auto-stop timer: without it a lost session is billed without end ----
timer_at() { # epoch second of the scheduled power-off, or "none"
  local u
  u="$(sed -n 's/^USEC=\([0-9][0-9]*\)$/\1/p' "$SCHED_FILE" 2> /dev/null || true)"
  if [ -z "$u" ] || ! grep -q '^MODE=poweroff$' "$SCHED_FILE"; then echo none; else echo $((u / 1000000)); fi
}
set_timer() { # set_timer MIN : power off MIN minutes after boot, read back; 1 when that did not work
  local up in_min at due
  up="$(uptime_s)"
  in_min=$(($1 - (up + 59) / 60))
  if ((in_min < 1)); then say "auto-stop timer: ${1} min after boot has passed (up $((up / 60)) min)"; return 1; fi
  # No 'shutdown -c' first: if setting fails, the timer that was there must stand.
  sudo -n shutdown -h "+$in_min" > /dev/null 2>&1 || true
  at="$(timer_at)"
  due=$(($(now_ms) / 1000 - $(uptime_s) + $1 * 60))
  if [ "$at" = none ] || ((at > due + 5 || at < due - 120)); then
    say "auto-stop timer: cannot be set to ${1} min after boot (read back: $at, wanted about $due)"; return 1
  fi
  timer_log "power-off ${1} min after boot, read back as $at (in $in_min min)"
}
timer_log() {
  say "auto-stop timer: $*"
  if [ -d "$SESSION_DIR" ]; then echo "auto-stop timer: $*" >> "$SESSION_DIR/steps.log"; fi
}
keep_timer() { # at every check: the timer is there, not too near and not past the limit
  local at now limit why=""
  at="$(timer_at)"
  now=$(($(now_ms) / 1000))
  limit=$((now - $(uptime_s) + AUTO_STOP_MIN * 60))
  if [ "$at" = none ]; then why="it was missing"
  elif ((at > limit + 60)); then why="it was later than ${AUTO_STOP_MIN} min after boot"
  elif ((at - now < TIMER_MIN_LEFT * 60 && limit - at > 120)); then why="under ${TIMER_MIN_LEFT} min were left"; fi
  if [ -z "$why" ]; then TIMER_FAILS=0; return 0; fi
  timer_log "set again: $why"
  if set_timer "$AUTO_STOP_MIN"; then TIMER_FAILS=0; return 0; fi
  TIMER_FAILS=$((TIMER_FAILS + 1))
  timer_log "WARNING: not set ($TIMER_FAILS of $TIMER_FAILS_STOP)"
  if ((TIMER_FAILS >= TIMER_FAILS_STOP)); then halt "the auto-stop timer cannot be set: the machine would run, and be billed, without end"; fi
}
refuse_session() { # nothing worth keeping yet: exit 2, with the short timer back so that a refusal is not billed longer
  if [ ! -e "$SESSION_DIR/flags-A.txt" ]; then set_timer "$BOOT_STOP_MIN" || true; fi
  say "The machine is on and billed until the timer or the aws agent stops it."
  REFUSED=1
  exit 2
}

free_gb() { df -BG --output=avail "$HL_HOME" | tail -n1 | tr -dc '0-9'; }
avail_mb() { awk '/^MemAvailable:/ {print int($2/1024)}' /proc/meminfo; }
native_pid() { pgrep -x hl-node | head -n1 || true; }
native_majflt() { # major faults of the native process, or empty
  local pid
  pid="$(native_pid)"
  if [ -n "$pid" ] && [ -r "/proc/$pid/stat" ]; then
    { sed 's/^.*) //' "/proc/$pid/stat" 2> /dev/null | awk '{print $10}'; } || true
  fi
}
stamp() { input_py stamp "$1" 2> /dev/null || true; } # "SIZE MTIME_NS AGE_S" of a file, empty when it cannot be read
settled() { # settled FILE : unchanged for STATE_SETTLE_S, so native is not in the middle of writing it
  local age
  age="$(stamp "$1" | cut -d' ' -f3)"
  if [ -n "$age" ] && ((age >= STATE_SETTLE_S)); then return 0; fi
  say "    state file $1 changed ${age:-?} s ago: not taken now, native may still write it"
  return 1
}
copy_state() { # copy_state FROM TO : TO is there only when FROM did not change while it was read and TO has its size
  local before after got
  before="$(stamp "$1" | cut -d' ' -f1,2)"
  if [ -n "$before" ] && cp -p "$1" "$2.part"; then
    after="$(stamp "$1" | cut -d' ' -f1,2)"
    got="$(stamp "$2.part" | cut -d' ' -f1)"
    if [ "$after" = "$before" ] && [ "$got" = "${before% *}" ]; then mv "$2.part" "$2"; return; fi
  fi
  rm -f "$2.part"
  return 1
}
keep_state() { # keep_state FILE : a hard link in abci/ (a copy where that fails, with its time); a failure is said and stops nothing
  local to="$SESSION_DIR/abci/$(basename "$1")"
  if ! ln "$1" "$to" 2> /dev/null && ! copy_state "$1" "$to"; then status "ATTENTION: state file $1 was not kept: it cannot be copied, or changed while it was"; fi
}
recheck_states() { # after native has stopped: a copy in abci/ that is not native's file any more is made again, or taken out
  local f own
  rm -f "$SESSION_DIR"/abci/*.part
  for f in "$SESSION_DIR"/abci/*; do
    if [ ! -f "$f" ]; then continue; fi
    own="$({ find "$HL_HOME/data/periodic_abci_states" -type f -name "$(basename "$f")" 2> /dev/null || true; } | sort -V | tail -n1)"
    if [ -z "$own" ]; then put states.txt "$(basename "$f"): native's own file is gone, so the one in abci/ cannot be compared again"; continue; fi
    if [ "$f" -ef "$own" ] || [ "$(stamp "$f" | cut -d' ' -f1)" = "$(stamp "$own" | cut -d' ' -f1)" ]; then continue; fi
    if copy_state "$own" "$f"; then put states.txt "$(basename "$f"): the copy had another size than native's file and was made again"
    else rm -f "$f"; status "ATTENTION: state file $own: the copy in abci/ was not whole and cannot be made again, so it was taken out"; fi
  done
}
hash_now() {
  local pid
  pid="$(native_pid)"
  if [ -n "$pid" ]; then sha256sum "$PROC/$pid/exe" | cut -d' ' -f1; fi
}
start_hash() { head -n1 "$SESSION_DIR/binary-hash.txt" | cut -d' ' -f1; }
HASHED_ID="" # exe_id of the binary that was last read whole and has the start hash
exe_id() { # "<pid> <device>:<inode>" of the running binary, or empty. Linux lets nobody write a file that runs: another build is another process or file
  local pid id
  pid="$(native_pid)"
  if [ -n "$pid" ] && id="$(stat -L -c '%d:%i' "$PROC/$pid/exe" 2> /dev/null)"; then echo "$pid $id"; fi
}
hash_changed() { # for the stop checks: reads the binary only when its process or file is another one, since each read loads the machine beside native
  local id h
  id="$(exe_id)"
  if [ -n "$id" ] && [ "$id" = "$HASHED_ID" ]; then return 1; fi
  h="$(hash_now 2> /dev/null || true)"
  if [ -z "$h" ]; then return 1; fi # native between two starts: looked at again next time
  if [ "$h" != "$(start_hash)" ]; then return 0; fi
  HASHED_ID="$id"
  return 1
}

halt() { # halt REASON : stop native, pack what exists, exit 3
  local reason="$1"
  say ""
  say "STOP CONDITION: $reason"
  status "ATTENTION: stopped: $reason" > /dev/null
  if [ -d "$SESSION_DIR" ]; then
    printf '%s %s\n' "$(date -u +%FT%TZ)" "$reason" >> "$SESSION_DIR/STOPPED.txt"
  fi
  if ((WRAPUP == 1)); then
    say "stopped inside the wrap-up; see $SESSION_DIR/STOPPED.txt"
    exit 3
  fi
  say "stopping native and packing what is worth keeping (step 7), then exit 3"
  HALTED=1
  step7
  exit 3
}

sent_bytes() { # bytes sent on every interface but lo, since the machine booted (the transmit column of /proc/net/dev); 1 when unreadable
  [ -r "$NETDEV" ] || return 1
  awk -F: '$2 != "" && $1 !~ /^ *lo$/ { split($2, a, " "); s += a[9] } END { printf "%.0f\n", s }' "$NETDEV"
}
record_net_baseline() { # step 1: the count the 45 GB are measured from; a second go keeps the first
  local b
  if [ -s "$SESSION_DIR/net_sent_start" ]; then return 0; fi
  if b="$(sent_bytes)"; then echo "$b" > "$SESSION_DIR/net_sent_start"
  else status "ATTENTION: $NETDEV cannot be read: the 45 GB stop on sent traffic does not work in this session"; fi
}
sent_since_start() { # bytes sent since step 1; the counter starts again at a reboot, then all of it counts
  local base now
  base="$(cat "$SESSION_DIR/net_sent_start" 2> /dev/null || true)"
  case "$base" in "" | *[!0-9]*) return 0 ;; esac
  now="$(sent_bytes)" || return 0
  if ((now < base)); then base=0; fi
  echo $((now - base))
}

check_stops() {
  if ((WRAPUP == 1)); then return 0; fi
  local mins free avail mf now sent
  keep_timer
  sent="$(sent_since_start)"
  if [ -n "$sent" ] && ((sent >= SENT_STOP_BYTES)); then halt "sent traffic $((sent / 1000000000)) GB since the start has reached the limit of $((SENT_STOP_BYTES / 1000000000)) GB"; fi
  mins="$(elapsed_min)"
  if ((mins > TOTAL_STOP_MIN)); then halt "total time ${mins} min since boot is over ${TOTAL_STOP_MIN} min"; fi
  free="$(free_gb)"
  if ((free < MIN_FREE_GB)); then halt "disk free ${free} GB is under ${MIN_FREE_GB} GB"; fi
  avail="$(avail_mb)"
  if ((avail < MIN_AVAIL_MB)); then halt "memory pressure: MemAvailable ${avail} MB is under ${MIN_AVAIL_MB} MB"; fi
  if [ -s "$SESSION_DIR/binary-hash.txt" ]; then
    if hash_changed; then halt "the hl-node binary hash changed since the start (a run on two builds is void)"; fi
  fi
  mf="$(native_majflt)"
  now="$(uptime_s)"
  if [ -n "$mf" ] && { [ -z "$LAST_MAJFLT" ] || ((now - LAST_MAJFLT_AT >= 60)); }; then
    if [ -n "$LAST_MAJFLT" ] && (((mf - LAST_MAJFLT) * 60 > MAJFLT_PER_MIN * (now - LAST_MAJFLT_AT))); then
      MAJ_STREAK=$((MAJ_STREAK + 1))
    else
      MAJ_STREAK=0
    fi
    LAST_MAJFLT="$mf"
    LAST_MAJFLT_AT="$now"
    if ((MAJ_STREAK >= MAJFLT_STREAK_STOP)); then halt "memory pressure: native major faults rising by over ${MAJFLT_PER_MIN} per 60 s, ${MAJ_STREAK} times running"; fi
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
newest_files() { # newest_files DIR N : the N files changed last, newest first
  { find "$1" -type f -printf '%T@ %p\n' 2>/dev/null | sort -rn | awk -v n="$2" 'NR <= n' | cut -d' ' -f2-; } || true
}
newest_file() { newest_files "$1" 1; }
last_block_line() { # last_block_line FILE : its newest complete line (native may be in the middle of writing one)
  { tail -n 5 "$1" 2>/dev/null | grep '^{.*}$' | tail -n1; } || true
}
files_since() { # files_since DIR MARKER : files changed after MARKER, oldest hour first
  { find "$1" -type f -newer "$2" -print0 2>/dev/null | sort -zV | tr '\0' '\n'; } || true
}
recorded_files() { # recorded_files DIR : files changed since the tip and, when the state the replay starts from is older, since that state
  # The newest file from before the state comes too: it may hold the first heights after it.
  local d="$HL_HOME/data/$1" base
  base="$(input_py base "$SESSION_DIR" || true)"
  if [ -z "$base" ] || [ "$base" -nt "$SESSION_DIR/synced.marker" ]; then files_since "$d" "$SESSION_DIR/synced.marker"; return 0; fi
  { { find "$d" -type f ! -newer "$base" 2> /dev/null || true; } | sort -V | tail -n1; files_since "$d" "$base"; } || true
}
last_height() {
  local f
  f="$(newest_file "$HL_HOME/data/node_fast_block_times")"
  if [ -n "$f" ]; then last_block_line "$f" | sed -n 's/.*"height":\([0-9]*\).*/\1/p'; fi
}
utc_at() { date -u -d "@$1" +%FT%TZ; } # epoch seconds as text
utc_to_ms() { date -u -d "$1" +%s%3N 2> /dev/null || true; } # empty when it does not parse
block_ms() { # block_ms [MARKER] : block_time in ms of the newest written line, or "none"; with MARKER only from a file changed after it
  local f t=""
  f="$(newest_file "$HL_HOME/data/node_fast_block_times")"
  if [ -n "$f" ] && [ -n "${1:-}" ]; then f="$(find "$f" -newer "$1" 2> /dev/null || true)"; fi
  if [ -n "$f" ]; then t="$(last_block_line "$f" | sed -n 's/.*"block_time":"\([^"]*\)".*/\1/p')"; fi
  if [ -n "$t" ]; then t="$(utc_to_ms "$t")"; fi
  echo "${t:-none}"
}
l1_ms() { # L1 time in ms from the local node's exchangeStatus, or "none"
  # Node README: "exchangeStatus can be pinged periodically to compare L1 and
  # local timestamps". The answer is {"specialStatuses":..,"time":<ms, 13 digits>}.
  local a t
  a="$(curl -s -m 5 -X POST "$INFO_URL" -H 'content-type: application/json' -d '{"type":"exchangeStatus"}' 2> /dev/null || true)"
  t="$(sed -n 's/.*"time":[[:space:]]*\([0-9]\{13\}\)[^0-9].*/\1/p' <<< "$a" | head -n1)"
  echo "${t:-none}"
}
behind_s() { # behind_s MS|none : whole seconds (rounded down) that this time is behind the wall clock now, or "none"
  local d
  if [ "$1" = none ]; then echo none; return 0; fi
  d=$(($(now_ms) - $1))
  echo $(((d - ((d % 1000) + 1000) % 1000) / 1000))
}
# Not the two times of one written line: they stay close together in an old
# line, so a stalled node would look as if it were at the tip.
tip_lag_s() { behind_s "$(l1_ms)"; }
at_tip() { [ "$1" != none ] && (($1 >= TIP_EARLY_S && $1 < TIP_LAG_S)); }
sum_apply() { # sum_apply H0 H1 : "n seconds" for heights H0 < h <= H1, all after the restart of step 5: the files before it stay unread
  files_since "$HL_HOME/data/node_fast_block_times" "$SESSION_DIR/test-restart.marker" | xargs -r cat |
    awk -v h0="$1" -v h1="$2" '{
      if (match($0, /"height":[0-9]+/)) {
        h = substr($0, RSTART + 9, RLENGTH - 9) + 0
        if (h > h0 && h <= h1 && match($0, /"apply_duration":[0-9.eE+-]+/)) {
          s += substr($0, RSTART + 17, RLENGTH - 17); n++ } } }
      END { printf "%d %.6f\n", n, s }'
}

# ---- the early sync stop: a sync that cannot make it must not cost two hours ----
sync_verdict() { # sync_verdict GAINED_S WALL_S LAG_S ELAPSED_S : print speed and projection; 1 = stop
  local gained="$1" left
  if ((gained < 0)); then gained=0; fi
  printf 'speed %d.%02d (%s s of blocks in %s s), %s s behind' $((gained / $2)) $((gained * 100 / $2 % 100)) "$gained" "$2" "$3"
  if ((gained <= $2)); then printf ': not catching up\n'; return 1; fi
  left=$((($3 * $2 + gained - $2 - 1) / (gained - $2))) # the lag shrinks by speed - 1 each second
  printf ', %d min left, %d min in all\n' $(((left + 59) / 60)) $((($4 + left + 59) / 60))
  (($4 + left <= SYNC_STOP_MIN * 60))
}
newest_height() { # newest_height FIND-TEST... : the largest height that names a state or replica_cmds file
  { find "$HL_HOME/data/replica_cmds" "$HL_HOME/data/periodic_abci_states" -type f "$@" 2> /dev/null || true; } |
    sed -n 's|.*/\([0-9][0-9]*\)\(\.rmp\)\{0,1\}$|\1|p' | sort -n | tail -n1
}
files_moved() { # did native write a state or replica_cmds file above every height from before this start
  local new old
  new="$(newest_height -newer "$SESSION_DIR/sync.marker")"
  old="$(newest_height ! -newer "$SESSION_DIR/sync.marker")"
  ((${new:-0} > ${old:-0}))
}
SYNC_BLIND=0 # 1 = blocks are applied, but there are no block times to measure
SYNC_T="" SYNC_B="" SYNC_LAST="" # window start (s since boot), block time there (ms), newest block time seen (ms)
sync_watch() { # sync_watch BLOCK_MS|none WAITED_S : at every poll of the sync
  local b="$1" now wall behind line rc=0
  now="$(uptime_s)"
  if [ "$b" = none ]; then
    if [ -z "$SYNC_LAST" ]; then
      if ((SYNC_BLIND == 0)) && files_moved; then
        SYNC_BLIND=1
        put sync-time.txt "after $(($2 / 60)) min: height $(newest_height -newer "$SESSION_DIR/sync.marker") is written but node_fast_block_times has no line: the speed cannot be projected, the ${SYNC_STOP_MIN} min limit decides"
      fi
      if ((SYNC_BLIND == 0 && $2 >= SYNC_FIRST_BLOCK_MIN * 60)); then halt "no block was applied in the first ${SYNC_FIRST_BLOCK_MIN} min"; fi
      return 0
    fi
    b="$SYNC_LAST" # a reading that fails counts as no progress, so a dead node shows
  fi
  SYNC_LAST="$b"
  if [ -z "$SYNC_T" ]; then
    SYNC_T="$now" SYNC_B="$b"
    put sync-time.txt "first applied block seen after $(($2 / 60)) min, $(behind_s "$b") s behind"
    return 0
  fi
  wall=$((now - SYNC_T))
  if ((wall < SYNC_WINDOW_MIN * 60)); then return 0; fi
  behind="$(behind_s "$b")"
  if ((behind > LINE_LAG_S)); then # nearer than that the speed is 1 because there is nothing left to catch up
    line="$(sync_verdict $(((b - SYNC_B) / 1000)) "$wall" "$behind" "$2")" || rc=1
    put sync-time.txt "after $(($2 / 60)) min: $line"
    if ((rc == 1)); then halt "the sync does not reach the tip within ${SYNC_STOP_MIN} min: $line"; fi
  fi
  SYNC_T="$now" SYNC_B="$b"
}

wait_for_tip() { # wait_for_tip MINUTES LABEL : returns 0 at the tip, 1 on the limit
  local t0 waited=0 good=0 lag warned=0 mark="" block=none behind=0
  # While native catches up, exchangeStatus alone is not believed: if its time
  # is the server's own clock it says "at the tip" from the first answer on.
  case "$2" in sync) mark=sync.marker ;; catch-up) mark=test-restart.marker ;; esac
  t0="$(uptime_s)"
  while ((waited < $1 * 60)); do
    lag="$(tip_lag_s)"
    if [ -n "$mark" ]; then
      block="$(block_ms "$SESSION_DIR/$mark")"
      behind="$(behind_s "$block")"
      say "    $2, $((waited / 60)) min: lag ${lag} s, newest written block ${behind} s old"
    else
      say "    $2, $((waited / 60)) min: lag ${lag} s"
    fi
    if [ "$2" = sync ]; then sync_watch "$block" "$waited"; fi
    if at_tip "$lag" && [ "$behind" != none ] && ((behind <= LINE_LAG_S)); then good=$((good + 1)); else good=0; fi
    if [ "$lag" != none ] && ((lag < TIP_EARLY_S)); then
      say "    WARNING: the node's L1 time is ahead of this clock by $((-lag)) s: the clock is wrong, this never counts as the tip"
    fi
    if ((good >= 3)); then say "    at the tip after $((waited / 60)) min ($2)"; return 0; fi
    sleep 30
    waited=$(($(uptime_s) - t0))
    if [ "$2" = sync ] && ((warned == 0 && waited >= SYNC_WARN_MIN * 60)); then
      warned=1; say "    WARNING: ${SYNC_WARN_MIN} min and not at the tip; the stop is at ${SYNC_STOP_MIN} min"
    fi
    check_stops
  done
  return 1
}

record_hash() { # record_hash LABEL
  local pid exe sum id
  pid="$(native_pid)"
  if [ -z "$pid" ]; then halt "no hl-node process: its hash cannot be recorded"; fi
  exe="$(readlink "$PROC/$pid/exe")"
  id="$(exe_id)"
  sum="$(sha256sum "$PROC/$pid/exe" | cut -d' ' -f1)"
  printf '%s  %s  %s  %s\n' "$sum" "$exe" "$1" "$(date -u +%FT%TZ)" >> "$SESSION_DIR/binary-hash.txt"
  if [ "$sum" = "$(start_hash)" ]; then HASHED_ID="$id"; fi # the stop checks need not read it again
  printf '%s\n' "$exe" > "$SESSION_DIR/hl-node.path"
  { echo "== $1 $(date -u +%FT%TZ)"; "$exe" --version 2>&1 | head -n3; } >> "$SESSION_DIR/binary-version.txt" || true
}

copy_binary() { # copy_binary FROM TO : TO is whole or not there
  cp -p "$1" "$2.part" && mv "$2.part" "$2"
}
save_binary() { # at the start of capture A: the running binary and its hash; the build that can read the state files this capture writes
  local pid
  pid="$(native_pid)"
  if [ -z "$pid" ]; then status "ATTENTION: no hl-node process at the start of capture A: its binary is not saved now"; return 0; fi
  record_hash capture-A
  # Called once for a capture. A copy that is there already is from a run that stopped before capture A: no state file belongs to it.
  if [ -e "$SESSION_DIR/hl-node.bin" ]; then mv "$SESSION_DIR/hl-node.bin" "$SESSION_DIR/hl-node.before.bin"; fi
  copy_binary "$PROC/$pid/exe" "$SESSION_DIR/hl-node.bin" || status "ATTENTION: native's binary was not saved at the start of capture A"
}

stop_native() {
  local i
  if [ -s "$SESSION_DIR/native.unit" ]; then # ends the visor and the node; a unit that is gone already is no error
    sudo -n systemctl stop --no-block "$(cat "$SESSION_DIR/native.unit")" || true
  fi
  for ((i = 0; i < STOP_WAIT_S / 5; i++)); do
    if [ -z "$(native_pid)" ]; then say "    native stopped"; return 0; fi
    if ((i == 12)); then pkill -TERM -x hl-visor || true; kill -TERM "$(native_pid)" 2> /dev/null || true; fi
    sleep 5
  done
  say "    native still running after ${STOP_WAIT_S} s"
  return 1
}

stop_native_or_halt() { if ! stop_native; then halt "native does not stop"; fi; }

link_new_states() { # keep every periodic_abci_states file written since capture A started, and those link_state_before passed over; none of the catch-up (hard link: no copy, no loss)
  local f
  mkdir -p "$SESSION_DIR/abci"
  while IFS= read -r f; do
    if [ -f "$f" ] && [ ! -e "$SESSION_DIR/abci/$(basename "$f")" ]; then
      if settled "$f"; then keep_state "$f"; fi # one that native is stopped in the middle of is never settled
    fi
  done < <(files_since "$HL_HOME/data/periodic_abci_states" "$SESSION_DIR/capture-A.start"; cat "$SESSION_DIR/states-wait.txt" 2> /dev/null || true)
}

link_state_before() { # the newest state from before capture A: the window starts from it. A newer one that has not settled goes to states-wait.txt
  local f
  while IFS= read -r f; do
    if [ -z "$f" ]; then continue; fi
    if settled "$f"; then
      mkdir -p "$SESSION_DIR/abci"
      keep_state "$f"
      return 0
    fi
    echo "$f" >> "$SESSION_DIR/states-wait.txt"
  done < <({ find "$HL_HOME/data/periodic_abci_states" -type f ! -newer "$SESSION_DIR/capture-A.start" 2> /dev/null || true; } | sort -rV)
  say "    no finished state file from before capture A yet"
}

# ================= preflight =================
# What can be checked before native runs, so that a missing file or a changed
# format costs minutes and not a sync. Reads only (one scratch directory, removed
# again). A failure never reaches halt or step 7: nothing runs yet, nothing to pack.
pf_ok() { say "    PREFLIGHT ok: $*"; }
pf_fail() { say "    PREFLIGHT FAIL: $*"; PF_FAILED=1; }
pf_skip() { say "    PREFLIGHT not checked: $*"; }

other_homes() { echo "/home/* /root"; } # left as patterns: the caller expands them
have_cargo() { command -v cargo > /dev/null; }
have_units() { command -v systemd-run > /dev/null; }
node_bin() { # the node binary the visor left, or empty
  local f
  for f in "${SESSION1_HL_NODE:-}" "$HOME/hl-node" "$(dirname "$VISOR")/hl-node"; do
    if [ -n "$f" ] && [ -x "$f" ]; then echo "$f"; return 0; fi
  done
}

preflight() {
  PF_FAILED=0
  pf_none_running
  pf_files
  pf_visor
  pf_units
  pf_python
  pf_disk
  pf_zstd
  pf_clock
  pf_timer
  pf_boot_unit
  if ((SIGNED == 1)); then pf_binary; else pf_skip "hl-node --version and --help: nothing is run while the signature of hl-visor fails"; fi
  pf_native_times
  if ((SIGNED == 1)); then pf_states; else pf_skip "compute-l4-snapshots: not run for the same reason"; fi
  if ((PF_FAILED == 1)); then
    say "PREFLIGHT FAILED: native was not started and there is nothing to pack. The machine is on and billed: fix the lines above, or have the aws agent stop it."
    exit 2
  fi
  say "PREFLIGHT PASSED"
}

OLD_UNIT=hl-visor.service # the machine's own service for native; session1_post.sh enables it again at the end
native_there() { # what runs native now, or could start it by itself: one line, empty when nothing does
  local n rc out="" s
  for n in hl-visor hl-node; do
    rc=0
    pgrep -x "$n" > /dev/null || rc=$?
    case "$rc" in 0) out="$out, $n is running" ;; 1) ;; *) out="$out, pgrep -x $n failed (exit $rc)" ;; esac
  done
  s="$(systemctl is-active "$OLD_UNIT" 2> /dev/null || true)"
  case "$s" in "" | inactive | failed | unknown) ;; *) out="$out, $OLD_UNIT is $s" ;; esac
  s="$(systemctl is-enabled "$OLD_UNIT" 2> /dev/null || true)"
  case "$s" in enabled*) out="$out, $OLD_UNIT is $s" ;; esac
  echo "${out#, }"
}
pf_none_running() { # step 2 would take any hl-node process for its own: another build, and one whose signature nobody checked
  local there
  there="$(native_there)"
  if [ -z "$there" ]; then pf_ok "no native runs and $OLD_UNIT is off"
  else pf_fail "$there: stop it first ('systemctl disable --now $OLD_UNIT' as root), then wait until 'pgrep -x hl-node' prints nothing"; fi
}

# The full fingerprint of the vendor's signing key (pub_key.asc of hyperliquid-dex/node). Read from the key file and from the
# issuer of the signature on the vendor's binary host, 2026-12-18; the README prints none. The same one is on docs/bench/SESSION1.md.
VENDOR_FPR=CF2C2EA3DC3E8F042A55FB6503254A9349F1820B
visor_signed() { # the check of docs/NODE_SETUP.md; prints what gpg says. A good signature counts only with a GOODSIG line and a VALIDSIG line of the vendor key
  local out rc=0
  out="$(LC_ALL=C timeout 20 gpg --batch --status-fd 1 --verify "$VISOR.asc" "$VISOR" 2>&1 < /dev/null)" || rc=$?
  grep -v '^\[GNUPG:\]' <<< "$out" || true
  if ((rc != 0)); then return "$rc"; fi
  # GOODSIG: gpg prints VALIDSIG for an expired or revoked key too, but GOODSIG only for a key that is still good
  if ! awk '$1 == "[GNUPG:]" && $2 == "GOODSIG" { found = 1 } END { exit !found }' <<< "$out"; then
    echo "gpg: no GOODSIG line (an expired or revoked key signs this)"
    return 1
  fi
  # VALIDSIG <signing key> <date> <stamp> <expiry> <version> <reserved> <algo> <hash> <class> <primary key>: either end is the vendor key
  if ! awk -v f="$VENDOR_FPR" '$1 == "[GNUPG:]" && $2 == "VALIDSIG" && ($3 == f || $NF == f) { found = 1 } END { exit !found }' <<< "$out"; then
    echo "gpg: a good signature, but not of the vendor key $VENDOR_FPR (no VALIDSIG line with it)"
    return 1
  fi
}
SIGNED=0 # 1 = pf_visor found a good signature: only then does the preflight run the hl-node that the visor left on the disk
pf_visor() {
  local said
  SIGNED=0
  if said="$(visor_signed)"; then SIGNED=1; pf_ok "signature of $VISOR: $(grep -m1 'Good signature' <<< "$said" || true)"
  else pf_fail "signature of $VISOR against $VISOR.asc: $(tail -n1 <<< "$said") (Install section of docs/NODE_SETUP.md: hl-visor.asc next to it, pub_key.asc imported by this user)"; fi
}
pf_files() {
  local f h missing=""
  for f in "$VISOR" "$HOME/visor.json" "$HOME/override_gossip_config.json" "$HL_HOME"; do
    if [ ! -e "$f" ]; then missing="$missing $f"; fi
  done
  if [ -z "$missing" ]; then pf_ok "node files are in $HOME"; return 0; fi
  pf_fail "missing:$missing (Install section of docs/NODE_SETUP.md)"
  for h in $(other_homes); do # a home of another user may be closed to us, hence sudo
    if [ "$h" != "$HOME" ] && { [ -e "$h/hl-visor" ] || sudo -n test -e "$h/hl-visor" 2> /dev/null; }; then
      say "      node files are in $h but this run's HOME is $HOME: run this script as the user who owns $h"
    fi
  done
}

pf_timer() { # alone, this sees what the machine set at boot; in a real run, what the script has just set
  local at after
  at="$(timer_at)"
  if [ "$at" = none ]; then pf_fail "no power-off is scheduled ($SCHED_FILE): nothing bounds the bill before the script runs"; return 0; fi
  after=$(((at - $(now_ms) / 1000 + $(uptime_s) + 30) / 60))
  if ((after > AUTO_STOP_MIN)); then pf_fail "the power-off is scheduled $after min after boot, past the limit of ${AUTO_STOP_MIN}"
  else pf_ok "a power-off is scheduled $after min after boot"; fi
}

have_analyze() { command -v systemd-analyze > /dev/null; }
pf_boot_unit() { # the unit that takes the sudo grant away at every boot: as committed, enabled, and run at THIS boot
  local installed="$UNIT_DIR/$UNIT_NAME" good=1 said
  if [ ! -e "$installed" ]; then
    pf_fail "boot unit $UNIT_NAME is not installed in $UNIT_DIR (the aws agent copies host/$UNIT_NAME there, enables it and reboots once)"; return 0
  fi
  if ! cmp -s "$installed" "$here/$UNIT_NAME"; then pf_fail "boot unit $UNIT_NAME differs from host/$UNIT_NAME in this repo"; good=0; fi
  if [ "$(systemctl is-enabled "$UNIT_NAME" 2> /dev/null || true)" != enabled ]; then pf_fail "boot unit $UNIT_NAME is not enabled (systemctl is-enabled)"; good=0; fi
  if [ ! -e "$RUN_DIR/$UNIT_MARKER" ]; then pf_fail "boot unit $UNIT_NAME has not run at this boot: $RUN_DIR/$UNIT_MARKER is missing (reboot once after installing it)"; good=0; fi
  if have_analyze; then
    if ! said="$(systemd-analyze verify "$installed" 2>&1)"; then
      # It loads the units ours is ordered with too, and fails on theirs. The marker shows that ours ran.
      if [ -e "$RUN_DIR/$UNIT_MARKER" ] && [ -n "$said" ] && ! grep -qF "$UNIT_NAME" <<< "$said"; then
        say "    PREFLIGHT WARNING: systemd-analyze verify complains about other units only, and $UNIT_NAME ran at this boot: $(head -n1 <<< "$said")"
      else pf_fail "systemd-analyze verify of $installed fails: $(head -n1 <<< "$said")"; good=0; fi
    fi
  else
    pf_skip "systemd-analyze verify of the boot unit (systemd-analyze is not installed)"
  fi
  if ((good == 1)); then pf_ok "boot unit $UNIT_NAME is installed as committed, enabled, and ran at this boot"; fi
}

pf_units() {
  if have_units; then pf_ok "systemd-run is there"; else pf_fail "systemd-run is missing: native runs in its own unit"; fi
}

pf_python() { # session1_input.py needs 3.9 (re.Pattern[bytes], dict[int, bytes])
  local v
  v="$(python3 -I -c 'import sys; print("%d.%d" % sys.version_info[:2])' 2> /dev/null || true)"
  if awk -v v="$v" 'BEGIN { n = split(v, a, "."); exit !(n == 2 && (a[1] + 0 > 3 || (a[1] + 0 == 3 && a[2] + 0 >= 9))) }'; then
    pf_ok "python3 $v"
  else
    pf_fail "python3 is '${v:-missing}', host/session1_input.py needs 3.9 or later"
  fi
}

pf_disk() {
  local free
  free="$(free_gb 2> /dev/null || true)"
  case "$free" in
    "" | *[!0-9]*) pf_fail "free disk of $HL_HOME cannot be read" ;;
    *) if ((free >= START_FREE_GB)); then pf_ok "${free} GB free"; else
      pf_fail "${free} GB free is under ${START_FREE_GB} GB (deleting old node data is Ahmed's decision)"; fi ;;
  esac
}

clock_offset_s() { # seconds the system clock is off, without sign; empty when no time service says
  local o
  o="$({ chronyc tracking 2> /dev/null | awk '/^System time/ && $4 ~ /^[0-9.]+$/ {print $4}'; } || true)"
  if [ -z "$o" ]; then
    o="$({ timedatectl timesync-status 2> /dev/null | awk '$1 == "Offset:" {
      v = $2; sub(/^[+-]/, "", v)
      if (v ~ /^[0-9.]+us$/) printf "%.6f\n", v / 1000000
      else if (v ~ /^[0-9.]+ms$/) printf "%.6f\n", v / 1000
      else if (v ~ /^[0-9.]+s$/) printf "%.6f\n", v + 0 }'; } || true)"
  fi
  echo "$o"
}

pf_clock() {
  local off
  if [ "$(timedatectl show -p NTPSynchronized --value 2> /dev/null || true)" != yes ]; then
    pf_fail "the clock is not synchronized (timedatectl); the tip test needs it"; return 0
  fi
  off="$(clock_offset_s)"
  if [ -z "$off" ]; then pf_fail "the clock offset cannot be read (chronyc tracking, timedatectl timesync-status)"; return 0; fi
  if awk -v o="$off" -v m="$MAX_CLOCK_OFF_S" 'BEGIN { exit !(o <= m) }'; then
    pf_ok "clock synchronized, off by $off s"
  else
    pf_fail "the clock is off by $off s, over $MAX_CLOCK_OFF_S s: 'sudo chronyc makestep', then again"
  fi
}

pf_binary() {
  local n v help f missing="" seen=0
  n="$(node_bin)"
  if [ -z "$n" ]; then pf_skip "hl-node (no binary yet, the visor fetches it): step 2 records its hash and version, and halts when no process comes up"; return 0; fi
  if v="$(timeout 20 "$n" --version 2>&1 < /dev/null)" && [ -n "$v" ]; then
    pf_ok "$n --version: $(head -n1 <<< "$v")"
  else
    pf_fail "$n --version fails or prints nothing: $(head -n1 <<< "$v")"
  fi
  help="$({ timeout 20 "$n" --help; timeout 20 "$n" run-non-validator --help; } 2>&1 < /dev/null || true)"
  for f in "${FLAGS_A[@]}"; do
    case "$f" in --*) ;; *) continue ;; esac
    if grep -Eq -- "(^|[^a-z-])$f([^a-z-]|\$)" <<< "$help"; then seen=1; else missing="$missing $f"; fi
  done
  if [ -z "$missing" ]; then pf_ok "--help names every flag of set A"
  elif ((seen == 0)); then pf_skip "the flags of set A (--help names none of them): step 2 halts when native does not come up with them"
  else pf_fail "--help does not name these flags of set A:$missing"; fi
}

native_times_reads() { # native_times_reads FILE : has its newest complete line the three values the replay reads
  local line k
  line="$(last_block_line "$1")"
  for k in '"height":[0-9]+' '"block_time":"[^"]+"' '"apply_duration":[0-9.]+'; do
    if ! grep -Eq "$k" <<< "$line"; then return 1; fi
  done
}

have_zstd() { command -v zstd > /dev/null; }
pf_zstd() { if ! have_zstd; then say "    PREFLIGHT WARNING: no zstd: the raw archive is made by gzip on one core and may not fit the ${PACK_STOP_MIN} min of step 7. Install zstd first"; fi; }

pf_native_times() {
  local f
  f="$(newest_file "$HL_HOME/data/node_fast_block_times")"
  if [ -z "$f" ]; then pf_skip "native-times (no old node_fast_block_times file): step 3 checks the first new line"
  elif native_times_reads "$f"; then pf_ok "native-times reads a line of $f"
  else pf_fail "the newest line of $f lacks height, block_time or apply_duration"; fi
}

pf_states() { # the newest state may be cut off by the last stop, so the one before it counts too
  local n d f any=0 done_=0
  n="$(node_bin)"
  if [ -z "$n" ]; then pf_skip "compute-l4-snapshots (no hl-node binary yet): the replay runs it on the new states"; return 0; fi
  d="$(mktemp -d "${TMPDIR:-/tmp}/s1pf.XXXXXX")" || { pf_fail "no scratch directory can be made in ${TMPDIR:-/tmp}"; return 0; }
  while IFS= read -r f; do
    if [ -z "$f" ] || ((done_ == 1)); then continue; fi
    any=1
    if timeout 300 "$n" --chain "$CHAIN" compute-l4-snapshots "$f" "$d/l4.json" > /dev/null 2>&1 < /dev/null && [ -s "$d/l4.json" ]; then
      pf_ok "compute-l4-snapshots reads $f"; done_=1
    fi
  done < <(newest_files "$HL_HOME/data/periodic_abci_states" 2)
  rm -rf "$d"
  if ((any == 0)); then pf_skip "compute-l4-snapshots (no old .rmp state): the replay runs it on the new states"
  elif ((done_ == 0)); then pf_fail "compute-l4-snapshots reads neither of the two newest old states"; fi
}

# ================= the steps =================

step1() {
  step_begin 1 "Start, disk and memory, host record" "$B1"
  check "preflight (also alone: --preflight): node files and their home, systemd-run, python3, ${START_FREE_GB} GB free, clock within ${MAX_CLOCK_OFF_S} s, a scheduled power-off, hl-node --version and flags, an old timing line, an old state; a failure exits 2 before anything starts" step1_preflight
  manual "start the machine <INSTANCE> with profile <PROFILE> in <REGION>; re-read the list price first (the plan quotes it from 2026-11-19)"
  manual "read the inbound rule for 4001 and 4002 in the security group <SG> and write it down; change nothing. If it does not let them in, or if 3001 is open, report it before going on"
  note "the auto-stop timer was set before this step: power-off ${AUTO_STOP_MIN} min after boot. It is read again at every stop check"
  manual "before this script: Ahmed's sign-in works and the Mac has 10 GB free for the results"
  manual "before this script: port 3001 is closed to the outside in <SG>; --port-3001-closed says so"
  manual "before this script: the shutdown behaviour of <INSTANCE> is 'stop', not 'terminate': the auto-stop timer powers off from inside, and 'terminate' would delete the disk with the recording"
  if ((DRY == 0)); then
    mkdir -p "$SESSION_DIR"
    if [ ! -s "$SESSION_DIR/start_epoch" ]; then date +%s > "$SESSION_DIR/start_epoch"; fi
    if [ ! -e "$SESSION_DIR/start_marker" ]; then : > "$SESSION_DIR/start_marker"; fi
    put steps.log "session start $(date -u +%FT%TZ) on $(uname -srm)" > /dev/null
  else
    put start_epoch "<epoch seconds now>"
  fi
  check "the upload works: upload.conf is valid, aws is on PATH, a small test file goes to the bucket (session1_post.sh --test-upload); else exit 2, before anything starts; --upload-unchecked skips this" step1_upload
  check "disk free is at least ${MIN_FREE_GB} GB on the data volume" check_stops
  check "MemAvailable is at least ${MIN_AVAIL_MB} MB" check_stops
  check "the bytes sent so far (/proc/net/dev) into net_sent_start: the 45 GB stop counts from it" record_net_baseline
  check "the commit this runs from: git rev-parse HEAD, into steps.log" log_commit
  cmd free -m
  cmd df -h "$HL_HOME"
  cmd nproc
  cmd "$here/capture-host.sh" "$SESSION_DIR/host-before"
  cmd sudo "$here/tune.sh" --hugepages 0
  note "--hugepages 0: our side runs nothing timed in this session, so no memory is taken from native (risk 5)"
  put steps.log "step 1 end"
}

log_commit() { put steps.log "commit $(git -C "$REPO_DIR" rev-parse HEAD 2> /dev/null || echo unknown)"; }

step1_preflight() { if ! (preflight); then refuse_session; fi; }
step1_upload() { # at the end nobody is there to repair it: what the upload needs is tried now, from where it will run
  if ((UPLOAD_UNCHECKED == 1)); then status "ATTENTION: --upload-unchecked: the upload was not tried. The recording may stay on this disk only"; return 0; fi
  if bash "$here/session1_post.sh" --test-upload; then status "the test upload worked (upload-test.log)"; return 0; fi
  status "ATTENTION: REFUSED: the test upload failed (the reason is above and in upload-test.log). Native was not started. Repair $SESSION_DIR/upload.conf, or add --upload-unchecked"
  refuse_session
}

step2() {
  step_begin 2 "Start native (flag set A), record binary hash and version, wait for the tip" "$B2"
  check "no native runs yet and $OLD_UNIT is off; else exit 2, native is not started" step2_none_running
  check "the signature of hl-visor again, right before it runs: gpg --verify $VISOR.asc $VISOR; a failure exits 2, native is not started and nothing is recorded" step2_signature
  cmd touch "$SESSION_DIR/sync.marker"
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
  note "early stop: no block applied in ${SYNC_FIRST_BLOCK_MIN} min; or, every ${SYNC_WINDOW_MIN} min from the first one, a speed of 1 or less or a projection over ${SYNC_STOP_MIN} min. With new state or replica_cmds heights but no block times only the ${SYNC_STOP_MIN} min limit stops"
  put steps.log "step 2 end"
}

step2_none_running() {
  local there
  there="$(native_there)"
  if [ -z "$there" ]; then return 0; fi
  status "ATTENTION: REFUSED: $there. This run started no native and stopped none: stop that one, then start again"
  if [ -z "$ONLY" ]; then cmd_soft sudo "$here/tune.sh" --undo; fi # as in step2_signature; with --only 2 the session goes on, tuned
  refuse_session
}
step2_signature() {
  local said
  if said="$(visor_signed)"; then put steps.log "signature of $VISOR: $(grep -m1 'Good signature' <<< "$said" || true)"; return 0; fi
  status "ATTENTION: REFUSED: the signature of $VISOR does not verify: $(tail -n1 <<< "$said"). Native was not started and nothing is recorded"
  cmd_soft sudo "$here/tune.sh" --undo # step 1 tuned the host; step 7 does not run after a refusal, and tune.sh refuses to run again while its state is there
  refuse_session
}

wait_sync() {
  local t0 t1 mins
  t0="$(date +%s)"
  if wait_for_tip "$SYNC_STOP_MIN" sync; then
    t1="$(date +%s)"
    mins=$(((t1 - t0) / 60))
    put sync-time.txt "reached the tip after ${mins} min"
    if [ ! -e "$SESSION_DIR/synced.marker" ]; then cmd touch "$SESSION_DIR/synced.marker"; fi
  else
    halt "sync did not reach the tip within ${SYNC_STOP_MIN} min"
  fi
}

step3() {
  step_begin 3 "Acceptance: heights, files growing, memory headroom, major faults" "$B3"
  check "still at the tip (exchangeStatus), and the newest node_fast_block_times line is under ${LINE_LAG_S} s old, height printed" accept_height
  manual_height_check
  check "a timing line written in this session has height, block_time and apply_duration (recorded in accept.txt; the raw file is kept either way)" accept_native_times
  check "a file written since native started in each of: ${DATASETS[*]#*:}; a must-have one (all but $(data_dir misc)) that stays without for ${DATASET_WAIT_MIN} min STOPS the session; then the files grow over 60 s" accept_growth
  unconfirmed "node_fast_block_times is written under flag set A and lives in ${HL_HOME}/data/node_fast_block_times/hourly/{date}/{hour}; check: 'ls ${HL_HOME}/data' in the first 10 minutes. An earlier node that also had --stream-with-block-info wrote it; if it is absent here the session stops (nothing to compare with)"
  unconfirmed "the local info server answers meta per dex; check: meta-source.txt. An answer it does not give comes from the public API and is named there"
  check "keep the info answers (info-*.json) and write meta.json from them" write_meta
  check "memory headroom and native major faults written to memory-start.txt" write_memory_start
  put steps.log "step 3 end"
}

manual_height_check() {
  note "by hand, once: compare the printed height with the public API's latest block height; they must be within a few blocks"
  unconfirmed "which public request gives the latest height; check: try the explorer 'blockDetails' request used in docs/LATENCY_PROBE.md, or compare with 'hl-latency'. The in-code lag test is the stop rule"
}

accept_height() {
  local h lag line_lag
  if ! wait_for_tip 5 acceptance; then halt "native is not at the tip any more at acceptance"; fi
  h="$(last_height)"
  lag="$(tip_lag_s)"
  line_lag="$(behind_s "$(block_ms)")"
  put accept.txt "height $h lag_s $lag newest_line_lag_s $line_lag $(date -u +%FT%TZ)" > /dev/null
  say "    height $h lag ${lag} s, newest written block ${line_lag} s old"
  if [ -z "$h" ] || [ "$line_lag" = none ]; then halt "node_fast_block_times has no readable line after sync: no apply_duration source"; fi
  # A second witness: that exchangeStatus gives L1 time and not the server's own clock has never been seen on a host.
  if ((line_lag > LINE_LAG_S)); then halt "exchangeStatus says tip, but the newest written block is ${line_lag} s old (over ${LINE_LAG_S} s)"; fi
}

accept_native_times() {
  local r="native-times reads a new line: yes"
  if ! native_times_reads "$(newest_file "$HL_HOME/data/node_fast_block_times")"; then r="native-times reads a new line: NO"; fi
  put accept.txt "$r" > /dev/null
  say "    $r"
}

bytes_written() { # a file may vanish while this reads: its size is then missing, no more
  { find "$HL_HOME/data" -type f -newer "$SESSION_DIR/start_marker" -printf '%s\n' 2> /dev/null || true; } | awk '{t+=$1} END {print t+0}'
}
datasets_missing() { # datasets_missing KEY... : the folders of these that have no file written since native started
  local k d out=""
  for k in "$@"; do
    d="$(data_dir "$k")"
    if [ -z "$(files_since "$HL_HOME/data/$d" "$SESSION_DIR/sync.marker")" ]; then out="$out${out:+ }$d"; fi
  done
  echo "$out"
}
accept_growth() {
  local s0 s1 missing t0
  t0="$(uptime_s)"
  while missing="$(datasets_missing "${MUST_DATASETS[@]}")"; [ -n "$missing" ]; do
    if (($(uptime_s) - t0 >= DATASET_WAIT_MIN * 60)); then
      put accept.txt "MISSING after ${DATASET_WAIT_MIN} min: $missing; in $HL_HOME/data: $(ls "$HL_HOME/data" 2>&1 | tr '\n' ' ')" > /dev/null
      halt "no new file for ${DATASET_WAIT_MIN} min in: $missing (accept.txt has the folders that are there): the recording would lack it"
    fi
    say "    no new file yet in: $missing"
    sleep 30
    check_stops
  done
  missing="$(datasets_missing misc)"
  if [ -n "$missing" ]; then put accept.txt "MISSING $missing" > /dev/null; status "ATTENTION: no new file in $missing: a should-have, the session goes on"; fi
  s0="$(bytes_written)"
  sleep 60
  s1="$(bytes_written)"
  put accept.txt "bytes written since start: $s0 then $s1 after 60 s" > /dev/null
  if ((s1 <= s0)); then halt "no output file grew in 60 s"; fi
  check_stops
}

info_answer() { # info_answer NAME BODY : keep the answer as info-NAME.json, local first, public as the fallback
  local a src=local f="$SESSION_DIR/info-$1.json"
  a="$(curl -s -f -m 20 -X POST "$INFO_URL" -H 'content-type: application/json' -d "$2")" || a=""
  if [ -z "$a" ] || [ "$a" = null ]; then
    src=public
    a="$(curl -s -f -m 20 -X POST https://api.hyperliquid.xyz/info -H 'content-type: application/json' -d "$2")" || a=""
  fi
  if [ -z "$a" ] || [ "$a" = null ]; then
    src="NO answer"
    if [ -s "$f" ]; then src="NO answer, the earlier one is kept"; else : > "$f"; fi
  else
    src="$src answer"
    printf '%s\n' "$a" > "$f.part"
    mv "$f.part" "$f"
  fi
  put meta-source.txt "info-$1.json: $src, $(date -u +%FT%TZ)" > /dev/null
}
info_dexes() { # info_dexes TYPE : one answer for the main dex and one for each builder dex
  local d
  info_answer "$1" "{\"type\":\"$1\"}"
  for d in $(input_py dexs "$SESSION_DIR/info-perpDexs.json" || true); do
    info_answer "$1-$d" "{\"type\":\"$1\",\"dex\":\"$d\"}"
  done
}
write_meta() {
  info_answer spotMeta '{"type":"spotMeta"}'
  info_answer perpDexs '{"type":"perpDexs"}'
  info_dexes meta
  printf '{"meta":%s,"spotMeta":%s}\n' "$(cat "$SESSION_DIR/info-meta.json")" "$(cat "$SESSION_DIR/info-spotMeta.json")" > "$SESSION_DIR/meta.json"
}
input_py() { python3 -I "$here/session1_input.py" "$@"; }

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
  check "start the window, or continue the one an earlier run of this step started (capture-A.start is written once)" capture_start
  plan curl -X POST "$INFO_URL" -d "$(snapshot_body "$SESSION_DIR/l4/<label>.part")"
  check "book snapshots: the first now, and again every ${SNAP_RETRY_MIN} min for ${SNAP_FIRST_MIN} min until it is there; each failure is in STATUS.txt (a second run of this step keeps the first one)" snapshot_first
  note "the second ${REPLAY_BLOCKS} blocks after the first (the replay pair: ${REPLAY_COUNTED_BLOCKS} counted blocks after ${REPLAY_WARM_BLOCKS} of warm-up), taken from the minute loop below with its stop checks; if capture A ends first it is taken then, with fewer blocks, and snapshots.txt and RECORDING.txt say how many"
  note "right after the first: metaAndAssetCtxs and perpsAtOpenInterestCap per dex, answers for ${USERS_WANTED} users of the newest fills (local node only), and a snapshot with trigger orders"
  note "another ${SNAP_LATER_BLOCKS} blocks after the first and one ${SNAP_END_MIN} min before the end; all are kept, with the wall time of each in snapshots.txt, since a snapshot may slow native"
  unconfirmed "fileSnapshot is answered when the file is complete; check: snapshots.txt. A file without height or end is kept as .bad and recorded"
  note "expected files: see the capture table in docs/bench/SESSION1.md; periodic_abci_states files are hard-linked into ${SESSION_DIR}/abci once unchanged for ${STATE_SETTLE_S} s, or copied when that is another mount (the node may prune them)"
  check "until ${CAPTURE_A_MIN} min after capture-A.start: every minute the stop conditions and a new block under ${LINE_LAG_S} s old, STOP after ${STALL_STOP_MIN} min without one; every 5 minutes new state files are linked" capture_wait
  cmd touch "$SESSION_DIR/capture-A.end"
  put capture-A.txt "end $(date -u +%FT%TZ) height $( ((DRY == 0)) && last_height || echo '<height>')"
  check "list expected paths with sizes in capture-A-files.txt (missing ones are findings, not stops)" list_expected
  check "the hash is still the start hash" hash_unchanged
  put steps.log "step 4 end"
}

capture_start() {
  local f="$SESSION_DIR/capture-A.start"
  if [ -s "$f" ]; then
    put capture-A.txt "continued $(date -u +%FT%TZ) height $(last_height): the window started $(utc_at "$(cat "$f")"). A gap may exist: nothing watched the node between the two runs"
  else
    echo $(($(now_ms) / 1000)) > "$f"
    put capture-A.txt "start $(date -u +%FT%TZ) height $(last_height)"
    save_binary
    link_state_before
  fi
}

snapshot_body() { # snapshot_body OUT [true] : with trigger orders; the README's fileSnapshot request
  printf '{"type":"fileSnapshot","request":{"type":"l4Snapshots","includeUsers":true,"includeTriggerOrders":%s},"outPath":"%s","includeHeightInOutput":true}' "${2:-false}" "$1"
}
SNAP_H="" SNAP_LATER=0 SNAP_END=0
SNAP_FIRST_TRIES=0 SNAP_FIRST_NEXT=0 SNAP_FIRST_UNTIL="" SNAP_FIRST_OVER=0 # times in s since boot
take_snapshot() { # take_snapshot LABEL [true] : l4/LABEL-<height in the file>.json; sets SNAP_H, empty when it failed
  local tmp="$SESSION_DIR/l4/$1.part" t0 ms rc=0
  SNAP_H=""
  mkdir -p "$SESSION_DIR/l4"
  t0="$(now_ms)"
  curl -s -f -m "$SNAP_TIMEOUT_S" -X POST "$INFO_URL" -H 'content-type: application/json' -d "$(snapshot_body "$tmp" "${2:-false}")" > /dev/null || rc=$?
  ms=$(($(now_ms) - t0))
  # Native writes indented JSON, one token a line: "[" then the height, then "[".
  # The closing "]]" is already read with whitespace removed; the height needs the same.
  if ((rc == 0)) && [ -s "$tmp" ] && [ "$(tail -c 8 "$tmp" | tr -d '[:space:]' | tail -c 2)" = "]]" ]; then
    SNAP_H="$(head -c 200 "$tmp" | tr -d '[:space:]' | sed -n 's/^\[\([0-9][0-9]*\),.*/\1/p')"
  fi
  if [ -n "$SNAP_H" ]; then
    mv "$tmp" "$SESSION_DIR/l4/$1-$SNAP_H.json"
    put snapshots.txt "$1 height $SNAP_H wall_ms $ms at $(date -u +%FT%TZ)"
  else
    if [ -e "$tmp" ]; then mv "$tmp" "$SESSION_DIR/l4/$1.bad"; fi
    put snapshots.txt "$1 FAILED (curl exit $rc, or no height or end in the file) wall_ms $ms at $(date -u +%FT%TZ)"
  fi
}
first_height() { # the height IN the first snapshot's file: l4/START, written once; an earlier run's is kept
  if [ -s "$SESSION_DIR/l4/START" ]; then cat "$SESSION_DIR/l4/START"; fi
}
snapshot_first() { # the first snapshot of the replay window; l4/PAIR (two heights) is written when the second is taken
  # Called again by the minute loop until it is there, so the stop checks go on and capture A gets no longer.
  if [ -n "$(first_height)" ] || ((SNAP_FIRST_OVER == 1 || $(uptime_s) < SNAP_FIRST_NEXT)); then return 0; fi
  if [ -z "$SNAP_FIRST_UNTIL" ]; then SNAP_FIRST_UNTIL=$(($(uptime_s) + SNAP_FIRST_MIN * 60)); fi
  take_snapshot start
  SNAP_FIRST_TRIES=$((SNAP_FIRST_TRIES + 1))
  if [ -n "$SNAP_H" ]; then
    echo "$SNAP_H" > "$SESSION_DIR/l4/START"
    if ((SNAP_FIRST_TRIES > 1)); then status "the first book snapshot is there after $SNAP_FIRST_TRIES tries, height $SNAP_H: the window starts from it"; fi
    account_state
    return 0
  fi
  SNAP_FIRST_NEXT=$(($(uptime_s) + SNAP_RETRY_MIN * 60))
  if ((SNAP_FIRST_NEXT <= SNAP_FIRST_UNTIL)); then
    status "ATTENTION: the first book snapshot failed (try $SNAP_FIRST_TRIES, snapshots.txt). Asked again every $SNAP_RETRY_MIN min, for $SNAP_FIRST_MIN min in all; the recording goes on"
  else
    SNAP_FIRST_OVER=1
    status "ATTENTION: NO FIRST SNAPSHOT after $SNAP_FIRST_TRIES tries in $SNAP_FIRST_MIN min, not asked again: no replay pair. The recording goes on; a state file in abci/ may still give a start"
    account_state
  fi
}
account_state() { # what the account-state work compares with the first snapshot, right after it; a failure stops nothing
  info_dexes metaAndAssetCtxs
  info_dexes perpsAtOpenInterestCap
  user_answers
  take_snapshot triggers true
}
USERS_WANTED=20
user_answers() { # users-TYPE.jsonl for users of the newest fills, from the local node only
  local f t u a n=0 got=0 types="clearinghouseState spotClearinghouseState userAbstraction userRateLimit userFees"
  for t in $types; do : > "$SESSION_DIR/users-$t.jsonl"; done
  f="$(newest_file "$HL_HOME/data/$(data_dir fills)")"
  if [ -n "$f" ]; then
    for u in $(tail -n 500 "$f" | grep -oE '\["0x[0-9a-fA-F]{40}"' | tr -d '["' | awk -v n="$USERS_WANTED" '!seen[$0]++ && c++ < n'); do
      n=$((n + 1))
      for t in $types; do
        a="$(curl -s -f -m 2 -X POST "$INFO_URL" -H 'content-type: application/json' -d "{\"type\":\"$t\",\"user\":\"$u\"}")" || a=""
        if [ -n "$a" ]; then got=$((got + 1)); printf '{"user":"%s","answer":%s}\n' "$u" "$a" >> "$SESSION_DIR/users-$t.jsonl"; fi
      done
      if ((got == 0)); then break; fi # the local server does not answer these: not 100 time limits in a row
    done
  fi
  put snapshots.txt "user answers: $got for $n users at $(date -u +%FT%TZ)"
}
SNAP_SECOND=0 SNAP_SECOND_NEXT=0 SNAP_SECOND_OVER=0 # tries; after a failure: s since boot of the next try while native stands still; 1 = given up
take_second() { # take_second WHY : the second snapshot; writes l4/PAIR and how many blocks it holds and why
  local h0 n
  h0="$(first_height)"
  SNAP_SECOND=$((SNAP_SECOND + 1))
  take_snapshot second
  if [ -z "$SNAP_H" ]; then SNAP_SECOND_NEXT=$(($(uptime_s) + SNAP_RETRY_MIN * 60)); return 0; fi
  n=$((SNAP_H - h0))
  echo "$h0 $SNAP_H" > "$SESSION_DIR/l4/PAIR"
  echo "$1" > "$SESSION_DIR/l4/PAIR.why"
  if ((SNAP_SECOND > 1)); then status "the second book snapshot is there after $SNAP_SECOND tries, height $SNAP_H"; fi
  if ((n < REPLAY_BLOCKS)); then
    put snapshots.txt "pair: $n blocks, fewer than the $REPLAY_BLOCKS wanted: $1"
  else
    put snapshots.txt "pair: $n blocks, $1"
  fi
  if ((n > REPLAY_MAX_BLOCKS)); then status "ATTENTION: the replay pair is $n blocks, over the longest window ($REPLAY_MAX_BLOCKS): the replay refuses it. The recording goes on"; fi
}
second_due() { # second_due H0 HEIGHT [stalled|final] : the second of the pair, at its height or at the end of capture A
  # Before any failure nothing limits it: a late pair is better than none. After one it is asked again at every poll while a
  # pair can still fit the longest window: a pause would use up the blocks that are left. Only a native that writes no block
  # gets the pause, since the failed request may be what holds it, and a second one on top could make it the stall that ends capture A.
  local h0="$1" h="$2" when="${3:-}" tries="$SNAP_SECOND" why="a pair taken now would be over $REPLAY_MAX_BLOCKS blocks"
  if [ -z "$h0" ] || [ -s "$SESSION_DIR/l4/PAIR" ] || ((SNAP_SECOND_OVER == 1)); then return 0; fi
  if ((SNAP_SECOND == 0 || h <= h0 + REPLAY_MAX_BLOCKS)); then
    if ((h >= h0 + REPLAY_BLOCKS)); then
      if ((SNAP_SECOND > 0)) && [ "$when" = stalled ] && (($(uptime_s) < SNAP_SECOND_NEXT)); then return 0; fi
      take_second "reached the wanted height"
    elif [ "$when" = final ]; then
      take_second "capture A ended first"
    fi
    if [ -s "$SESSION_DIR/l4/PAIR" ] || ((SNAP_SECOND == 0)); then return 0; fi
    if [ "$when" != final ]; then
      if ((SNAP_SECOND > tries)); then status "ATTENTION: the second book snapshot failed (try $SNAP_SECOND, snapshots.txt). Asked again at the next poll, while a pair can still fit the longest window ($REPLAY_MAX_BLOCKS blocks); the recording goes on"; fi
      return 0
    fi
    why="capture A is over"
  fi
  SNAP_SECOND_OVER=1
  status "ATTENTION: NO SECOND SNAPSHOT after $SNAP_SECOND tries, not asked again: $why. No replay pair; the recording goes on"
}
snapshot_due() { # snapshot_due NOW END [stalled|final] : the other snapshots, once each; stalled: this poll saw no new block
  local h0 h
  if [ "${3:-}" != final ]; then snapshot_first; fi
  h0="$(first_height)"
  h="$(last_height)"
  if ((SNAP_LATER == 0)) && [ -n "$h0" ] && ((${h:-0} >= h0 + SNAP_LATER_BLOCKS)); then SNAP_LATER=1; take_snapshot later; fi
  second_due "$h0" "${h:-0}" "${3:-}"
  if [ "${3:-}" != final ] && ((SNAP_END == 0 && $2 - $1 <= SNAP_END_MIN * 60)); then SNAP_END=1; take_snapshot end; fi
}

capture_wait() {
  local i=0 now end good prev="" b lag ok
  now=$(($(now_ms) / 1000))
  good="$now"
  end=$(($(cat "$SESSION_DIR/capture-A.start") + CAPTURE_A_MIN * 60))
  # A second run with no time left still looks long enough to see a dead node.
  if ((end < now + STALL_STOP_MIN * 60)); then end=$((now + STALL_STOP_MIN * 60)); fi
  while ((now < end)); do
    ok=0
    sleep 60
    check_stops
    now=$(($(now_ms) / 1000))
    b="$(block_ms "$SESSION_DIR/synced.marker")"
    lag="$(behind_s "$b")"
    if [ "$lag" != none ] && ((lag <= LINE_LAG_S)) && [ "$b" != "$prev" ]; then
      if ((now - good > 90)); then put capture-A.txt "stall over: no new block from $(utc_at "$good") to $(utc_at "$now")"; fi
      good="$now"
      ok=1
    else
      say "    WARNING: no new recent block (newest is ${lag} s old), $(((now - good) / 60)) min so far"
      if ((now - good >= STALL_STOP_MIN * 60)); then
        put capture-A.txt "stall: no new block since $(utc_at "$good"), stopped $(utc_at "$now"), newest written block ${lag} s old"
        touch "$SESSION_DIR/capture-A.end"
        link_new_states
        halt "capture A: no new block for ${STALL_STOP_MIN} min"
      fi
    fi
    prev="$b"
    if ((i % 5 == 0)); then link_new_states; fi
    if ((ok == 1)); then snapshot_due "$now" "$end"; else snapshot_due "$now" "$end" stalled; fi
    # A snapshot may take minutes (the first one, with the account state and the trigger snapshot, up to 5): the
    # block that was read before it is still the last one seen, so the time it took is no stall.
    if ((ok == 1)); then good=$(($(now_ms) / 1000)); fi
    i=$((i + 1))
  done
  snapshot_due "$now" "$end" final
  link_new_states
}

list_expected() {
  local d
  {
    echo "== $(date -u +%FT%TZ)"
    for d in "${DATASETS[@]#*:}" periodic_abci_states; do
      echo "-- $d: $(files_since "$HL_HOME/data/$d" "$SESSION_DIR/capture-A.start" | wc -l) files changed in the window"
      files_since "$HL_HOME/data/$d" "$SESSION_DIR/synced.marker" | xargs -r ls -l
    done
    echo "-- linked states"; ls -l "$SESSION_DIR/abci" 2>&1
  } >> "$SESSION_DIR/capture-A-files.txt"
}

hash_differs() { # a native that is just starting again has no hash to read: that is no other hash
  local h
  h="$(hash_now 2> /dev/null || true)"
  [ -n "$h" ] && [ "$h" != "$(start_hash)" ]
}
hash_unchanged() {
  if hash_differs; then
    halt "the hl-node binary hash changed during capture A"
  fi
}

step5() {
  step_begin 5 "Three cheap tests of what apply_duration covers" "$B5"
  note "(a) restart with only the flags our input needs (flag set B) and record ${TEST_A_RECORD_MIN} min; compare apply_duration per load bin with capture A"
  note "(c) the restart makes native catch up; its catch-up apply_duration is kept for the fifth row"
  note "(b) over one ${TEST_B_WINDOW_MIN} min stretch: sum of apply_duration against the process CPU time and against wall time"
  cmd touch "$SESSION_DIR/test-restart.marker"
  check "stop native (visor then child), at most ${STOP_WAIT_S} s" stop_native_or_halt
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
  if hash_differs; then
    halt "the hl-node binary changed on restart (the visor upgraded it): the run is void"
  fi
}

catchup_wait() {
  local t0 h0 h1
  t0="$(date +%s)"
  h0="$(last_height)"
  put test-c-catchup.txt "restart-tip search started $(date -u +%FT%TZ) from height ${h0:-unknown}" > /dev/null
  if wait_for_tip 15 catch-up; then
    h1="$(last_height)"
    put test-c-catchup.txt "tip reached after $(($(date +%s) - t0)) s at height $h1; apply_duration of heights $h0 to $h1 is the catch-up row" > /dev/null
  else
    put test-c-catchup.txt "tip NOT reached within 15 min" > /dev/null
    say "    tip not reached in 15 min after the restart: recorded, session goes on"
  fi
}

cpu_ticks() { # cpu_ticks PID : user and system ticks of this process, or empty when it is gone
  { sed 's/^.*) //' "$PROC/${1:-none}/stat" 2> /dev/null | awk '{print $12 + $13}'; } || true
}
test_b() {
  local pid pid1 c0 c1 w0 w1 h0 h1 tck r cpu
  pid="$(native_pid)"
  tck="$(getconf CLK_TCK)"
  c0="$(cpu_ticks "$pid")"
  w0="$(date +%s)"
  h0="$(last_height)"
  wait_min "$TEST_B_WINDOW_MIN" "test b window"
  pid1="$(native_pid)"
  c1="$(cpu_ticks "$pid")"
  w1="$(date +%s)"
  h1="$(last_height)"
  r="$(sum_apply "$h0" "$h1")" || r="not summed"
  if [ -n "$c0" ] && [ -n "$c1" ] && [ "$pid" = "$pid1" ]; then cpu=$(((c1 - c0) / tck)); else
    cpu="unknown, native restarted in the window (pid ${pid:-none}, then ${pid1:-none})"
    status "ATTENTION: test b: $cpu"
  fi
  put test-b.txt "heights $h0 to $h1; apply_duration n and sum seconds: $r; native cpu seconds: $cpu; wall seconds: $((w1 - w0)); pid $pid" > /dev/null
}

test_a_rest() {
  wait_min "$((TEST_A_RECORD_MIN - TEST_B_WINDOW_MIN))" "test a record"
  put test-a.txt "flag set B recorded until $(date -u +%FT%TZ), height $(last_height); files since test-restart.marker are the B data" > /dev/null
}

step7() {
  WRAPUP=1
  step_begin 7 "Stop native, host record, check the recording, pack; then the aws agent copies and stops" "$B7"
  if ((DRY == 0)); then PACK_END="${PACK_END:-$(($(uptime_s) + PACK_STOP_MIN * 60))}"; fi # a second go keeps the first one's end
  note "all of it inside ${PACK_STOP_MIN} min, enforced: what runs over is stopped and named as a failed pack"
  if ! check "stop native, at most ${STOP_WAIT_S} s" stop_native; then
    NATIVE_LEFT=1
    put pack.txt "native did not stop within ${STOP_WAIT_S} s: files may have changed while they were packed"
  fi
  cmd_soft timeout -k "$KILL_S" 60 "$here/capture-host.sh" "$SESSION_DIR/host-after"
  cmd_soft sudo "$here/tune.sh" --undo
  check "record the final hash and version (from the stored path; start hash compared)" final_hash
  check "the state files in abci/ against native's own, now that nothing writes them: one of another size is copied again or taken out" recheck_states
  check "the recording, item by item, into RECORDING.txt: what the replay and docs/ACCOUNT_STATE_DESIGN.md need, at most ${CHECK_S} s" check_recording
  check "pack: data written since synced.marker (or since the state the window starts from), states and snapshots into session1-<utc>.tar.zst (gzip if no zstd); the small records into records.tgz; each read back (zstd -t, file count), SHA256SUMS" pack_session
  note "left out: catch-up output. Without synced.marker only records.tgz is made"
  upload_lines
  mac_line
  manual "leave the security group <SG> as it is; stop the machine <INSTANCE>; confirm it is stopped"
  manual "write hours run (this session's elapsed time is in steps.log) and the bill estimate in the spend record and the ledger"
  put steps.log "step 7 end $(date -u +%FT%TZ); session over"
  STEP7_DONE=1
  # Before post_session, which uploads STATUS.txt.
  if ((PACK_FAILED == 1)); then status "ATTENTION: PACK FAILED, see pack.txt"; fi
  if ((INCOMPLETE == 1)); then status "ATTENTION: RECORDING INCOMPLETE, see RECORDING.txt"; fi
  status "step 7 is over: pack $( ((PACK_FAILED == 1)) && echo FAILED || echo good), recording $( ((INCOMPLETE == 1)) && echo INCOMPLETE || echo complete), $( ((HALTED == 1)) && echo "the session stopped early" || echo "the session went to its end")"
  post_session
  say ""
  if ((PACK_FAILED == 1)); then
    local next="The machine is on and billed."
    if [ -s "$SESSION_DIR/upload.conf" ]; then next="The machine powers off in 2 min and the sudo grant is gone (post.txt): --only 7 needs a new start, then $OLD_UNIT turned off first, the volume mounted and the grant."; fi
    say "PACK FAILED: see the lines above. The raw files are still on this disk ($HL_HOME/data, $SESSION_DIR). Never delete the disk; run --only 7 again after the cause is fixed. $next"
    exit 4
  fi
  if ((INCOMPLETE == 1)); then
    say "RECORDING INCOMPLETE. Missing or not checked (all items: RECORDING.txt):"
    grep -E '^(MISSING|DIFFERS|NOT CHECKED)' "$SESSION_DIR/RECORDING.txt" | sed 's/^/    /' || true
  fi
  say "SESSION OVER: the recording is packed. Next comes the upload: hand the MANUAL lines above to the aws agent."
  say "The replay is not part of the session: later, on any machine, 'host/session1.sh replay <folder with the files of out/>'."
  if ((INCOMPLETE == 1 && HALTED == 0)); then exit 5; fi
}

post_session() { # at every ending: copy, power off in 2 min, take the sudo grant away (session1_post.sh); only with an upload.conf
  if ((DRY == 1)); then plan "bash $here/session1_post.sh   (only when $SESSION_DIR/upload.conf exists)"; return 0; fi
  if [ ! -s "$SESSION_DIR/upload.conf" ]; then
    say "post session: no upload.conf in $SESSION_DIR, so nothing is copied and the machine is not stopped from here: the aws agent copies and stops it."
    return 0
  fi
  say "post session: copying to the bucket from upload.conf, then power-off in 2 min (details in $SESSION_DIR/post.txt)"
  bash "$here/session1_post.sh" || status "ATTENTION: a step after the session did not work, see post.txt"
}

limited() { # limited RESERVE_S CMD... : CMD, stopped when step 7 has only RESERVE_S left
  local left=$((${PACK_END:-$(($(uptime_s) + PACK_STOP_MIN * 60))} - $(uptime_s) - $1))
  shift
  if ((left < 1)); then say "    no time left in step 7 for: $1" >&2; return 124; fi
  timeout -k "$KILL_S" "$left" "$@"
}

check_recording() { # RECORDING.txt; a missing must-have or a check that did not finish sets INCOMPLETE
  local d rc=0 lists="$SESSION_DIR/check" out="$SESSION_DIR/RECORDING.txt"
  if [ ! -e "$SESSION_DIR/synced.marker" ]; then
    INCOMPLETE=1; echo "MISSING must   everything: the node never reached the tip" | tee "$out"; return 0
  fi
  mkdir -p "$lists"
  for d in "${DATASETS[@]}"; do
    recorded_files "${d#*:}" > "$lists/${d%%:*}.list"
  done
  timeout -k "$KILL_S" "$CHECK_S" python3 -I "$here/session1_input.py" check --session "$SESSION_DIR" --lists "$lists" \
    --want "$REPLAY_BLOCKS" --most "$REPLAY_MAX_BLOCKS" > "$out" || rc=$?
  if ! grep -q '^RECORDING ' "$out"; then echo "NOT CHECKED: the check ended with exit $rc (124 = over $CHECK_S s)" >> "$out"; rc=1; fi
  if ((rc != 0)); then INCOMPLETE=1; fi
  if [ -s "$SESSION_DIR/binary-note.txt" ]; then cat "$SESSION_DIR/binary-note.txt" >> "$out"; fi # which binary belongs to the state files
  cat "$out"
}

upload_lines() { # the keys start with session1-, the only ones the upload role may write
  local id f want files="session1-<utc>.tar.zst records.tgz SHA256SUMS"
  id="session1-$( ((DRY == 0)) && date -u +%Y%m%dT%H%M%SZ || echo '<utc>')"
  if ((DRY == 0)); then files="$(ls "$SESSION_DIR/out")"; fi
  for f in $files; do
    manual "aws s3 cp $SESSION_DIR/out/$f s3://<BUCKET>/$id/$f --region <REGION>"
    want="the line for $f in SHA256SUMS"
    if [ "$f" = SHA256SUMS ]; then want="what 'sha256sum $SESSION_DIR/out/SHA256SUMS' prints: it has no line for itself"; fi
    manual "aws s3 cp s3://<BUCKET>/$id/$f - --region <REGION> | sha256sum    (must be $want)"
  done
  note "no upload role, or a refusal: the data stays on this disk, in $SESSION_DIR/out and $HL_HOME/data. Do not delete the disk"
}

mac_line() { # is records.tgz small enough for the Mac; it stays in out/ either way
  local f="$SESSION_DIR/out/records.tgz" n limit="$((MAX_TGZ_BYTES / 1000000)) MB"
  manual "records.tgz holds host names, addresses, peers, the asset tag and the bucket's name (logs, host-before, host-after, upload.conf): never commit a file from it as it is"
  if ((DRY == 1)); then
    manual "copy records.tgz, and nothing else, from the bucket to the Mac; not when it is over $limit (the real run prints its size and says which)"
  elif [ ! -s "$f" ]; then
    manual "there is no records.tgz: copy nothing to the Mac"
  else
    n=$(($(wc -c < "$f")))
    if ((n > MAX_TGZ_BYTES)); then
      put pack.txt "records.tgz: $n bytes is over the limit for the Mac ($limit)"
      manual "do NOT copy records.tgz to the Mac: $n bytes is over $limit. It stays on this disk, $f"
    else
      manual "copy records.tgz ($n bytes), and nothing else, from the bucket to the Mac"
    fi
  fi
}

binary_note() { # binary_note SUM EXE : the build at the end (both empty: none to read); says which copy belongs to the state files
  # Only the build that ran when capture A started is sure to read its state files. Its copy is hl-node.bin and is never
  # written over: what that file is, its own hash says, not the path, which may hold spaces ("... (deleted)").
  local sum="$1" exe="$2" bin="$SESSION_DIR/hl-node.bin" capsum binsum="" note
  capsum="$(awk '/  capture-A  [^ ]*$/ {s = $1} END {print s}' "$SESSION_DIR/binary-hash.txt" 2> /dev/null || true)"
  if [ ! -e "$bin" ] && [ -n "$exe" ]; then copy_binary "$exe" "$bin" || true; fi
  if [ -e "$bin" ]; then binsum="$(sha256sum "$bin" | cut -d' ' -f1)"; fi
  if [ -z "$binsum" ]; then note="BINARY none was saved"
  elif [ -z "$capsum" ]; then note="BINARY hl-node.bin ($binsum) was copied at the end only: the build that wrote the state files was not saved at the start of capture A"
  elif [ "$binsum" != "$capsum" ]; then note="BINARY hl-node.bin ($binsum) is NOT the build that ran when capture A started ($capsum): that one was not saved, so it may not read the state files"
  elif [ "$sum" = "$binsum" ]; then note="BINARY hl-node.bin ($binsum) is the build at the start of capture A and at the end, the same: it reads the state files"
  else note="BINARY hl-node.bin ($binsum) is the build that ran when capture A started: use it for the state files"; fi
  if [ -n "$binsum" ] && [ -n "$sum" ] && [ "$sum" != "$binsum" ]; then
    copy_binary "$exe" "$SESSION_DIR/hl-node.end.bin" || true
    note="$note. hl-node.end.bin ($sum) is the build at the end, a different one"
  fi
  printf '%s\n' "$note" > "$SESSION_DIR/binary-note.txt"
}

final_hash() {
  local exe sum
  exe="$(cat "$SESSION_DIR/hl-node.path" 2> /dev/null || true)"
  if [ -n "$exe" ] && [ -f "$exe" ]; then
    sum="$(sha256sum "$exe" | cut -d' ' -f1)"
    binary_note "$sum" "$exe"
    printf '%s  %s  end  %s\n' "$sum" "$exe" "$(date -u +%FT%TZ)" >> "$SESSION_DIR/binary-hash.txt"
    if [ "$sum" != "$(head -n1 "$SESSION_DIR/binary-hash.txt" | cut -d' ' -f1)" ]; then
      put STOPPED.txt "$(date -u +%FT%TZ) the hl-node hash at the end differs from the start: the run is void" > /dev/null
      say "    HASH CHANGED between start and end: the run is void (recorded in STOPPED.txt)"
    fi
    { echo "== end $(date -u +%FT%TZ)"; "$exe" --version 2>&1 | head -n3; } >> "$SESSION_DIR/binary-version.txt" || true
  else # also a path that ends in " (deleted)": the file of the running binary was replaced
    binary_note "" ""
    put STOPPED.txt "$(date -u +%FT%TZ) no hl-node binary path to hash at the end" > /dev/null
  fi
}

pack_failed() { PACK_FAILED=1; put pack.txt "FAILED: $*"; }

make_archive() { # make_archive OUT BASE LIST RESERVE_S : tar the files of LIST (paths under BASE), then read it back; 1 when anything is off
  local z=(gzip -1) rc=(0 0) want got
  case "$1" in *.zst) z=(zstd -q -3 -T4) ;; esac
  want=$(($(wc -l < "$3")))
  limited "$4" tar -C "$2" -cf - -T "$3" | "${z[@]}" -c > "$1.part" || rc=("${PIPESTATUS[@]}")
  if [ "${rc[*]}" = "1 0" ] && ((NATIVE_LEFT == 1)); then # GNU tar: a file changed while it was read
    put pack.txt "$(basename "$1"): files changed while they were packed (native could not be stopped); kept when it reads back"
    rc=(0 0)
  fi
  if [ "${rc[*]}" != "0 0" ]; then
    pack_failed "$(basename "$1"): tar or zstd failed or ran out of time (the error is above)"
  elif ! limited "$4" "${z[0]}" -q -t "$1.part"; then
    pack_failed "$(basename "$1"): does not read back"
  elif ! got="$(limited "$4" "${z[0]}" -q -dc "$1.part" | tar -tf - | wc -l)"; then
    pack_failed "$(basename "$1"): its file list does not read back"
  elif ((got != want)); then
    pack_failed "$(basename "$1"): holds $((got)) files of $want"
  else
    mv "$1.part" "$1"
    put pack.txt "$(basename "$1"): $want files, $(($(wc -c < "$1"))) bytes, read back"
    return 0
  fi
  rm -f "$1.part" # the files it was made from stay; a bad archive must not be copied as if it were good
  return 1
}

pack_session() { # never stops half way: what fails sets PACK_FAILED, the rest is still packed
  local out="$SESSION_DIR/out" recs="$SESSION_DIR/records.d" raw="$SESSION_DIR/raw.list" synced=0 ext=tar.gz d f name
  mkdir -p "$out"
  rm -rf "$recs" "$out"/*.part # what a pack that was cut off left
  mkdir "$recs"
  : > "$raw"
  if [ -e "$SESSION_DIR/synced.marker" ]; then synced=1; fi
  if ((synced == 1)); then
    for d in "${DATASETS[@]#*:}"; do
      recorded_files "$d" >> "$raw"
    done
    for d in abci l4; do
      if [ -d "$SESSION_DIR/$d" ]; then find "$SESSION_DIR/$d" -type f >> "$raw"; fi
    done
  fi
  while IFS= read -r f; do # a size first, so that nothing large is copied
    if (($(wc -c < "$f") > MAX_RECORD_BYTES)); then
      put pack.txt "$f is over $((MAX_RECORD_BYTES / 1000000)) MB: not in records.tgz, $( ((synced == 1)) && echo "in the raw archive" || echo "it stays on this disk")"
      if ((synced == 1)); then echo "$f" >> "$raw"; fi
    fi
  done < <(record_files)
  if ((synced == 1)); then
    if have_zstd; then ext=tar.zst; fi
    sed 's|^/||' "$raw" > "$raw.rel"
    make_archive "$out/session1-$(date -u +%Y%m%dT%H%M%SZ).$ext" / "$raw.rel" "$PACK_RESERVE_S" || true
    rm -f "$raw.rel"
  else
    put pack.txt "the node never reached the tip: only the small records are packed, the rest stays on this disk"
  fi
  # A copy, because steps.log and the run log still grow while tar reads.
  while IFS= read -r f; do
    if (($(wc -c < "$f") > MAX_RECORD_BYTES)); then continue; fi
    name="${f#"$SESSION_DIR"/}"
    if ! { mkdir -p "$recs/$(dirname "$name")" && cp -p "$f" "$recs/$name"; }; then pack_failed "$f: cannot be copied"; fi
  done < <(record_files)
  (cd "$recs" && find . -type f) > "$out/records.list"
  make_archive "$out/records.tgz" "$recs" "$out/records.list" 60 || true
  rm -rf "$recs" "$out/records.list"
  # Every archive here was read back when it was made, so one of an earlier pack counts too.
  if ! (cd "$out" && limited 0 find . -type f ! -name SHA256SUMS -exec sha256sum {} + > SHA256SUMS && limited 0 sha256sum -c SHA256SUMS); then
    pack_failed "sha256 of the archives cannot be written or does not hold"
  fi
  ls -l "$out"
}
record_files() { # the small records: files at the top of the session directory and the two host records
  find "$SESSION_DIR" -maxdepth 1 -type f ! -name 'raw.list.rel'
  for d in host-before host-after; do
    if [ -d "$SESSION_DIR/$d" ]; then find "$SESSION_DIR/$d" -type f; fi
  done
}

# ================= the replay: not in the session, on a saved recording =================
BUILD=(cargo build --locked --release --manifest-path "$REPO_DIR/Cargo.toml" -p hl-block -p hl-node-convert -p book-check -p p2-node)

replay_refuse() { echo "session1.sh replay: refused: $*" >&2; exit 1; }
replay() { # replay : the recording in REPLAY_DIR; everything is written to REPLAY_DIR/replay
  local dir="$REPLAY_DIR/replay" raw l4 n
  for n in cargo timeout python3 sha256sum; do
    if ! command -v "$n" > /dev/null; then replay_refuse "$n is not on PATH"; fi
  done
  if [ -e "$dir" ]; then replay_refuse "$dir is there from an earlier replay: move it away first"; fi
  raw="$(find "$REPLAY_DIR" -maxdepth 1 -name 'session1-*.tar.*' ! -name '*.part' | sort | tail -n1)"
  if [ -z "$raw" ] || [ ! -s "$REPLAY_DIR/records.tgz" ] || [ ! -s "$REPLAY_DIR/SHA256SUMS" ]; then
    replay_refuse "$REPLAY_DIR needs session1-<utc>.tar.zst, records.tgz and SHA256SUMS"
  fi
  for n in "$(basename "$raw")" records.tgz; do
    if ! grep -Eq "^[0-9a-f]{64} [ *](\./)?$n\$" "$REPLAY_DIR/SHA256SUMS"; then replay_refuse "SHA256SUMS has no line for $n"; fi
  done
  if ! (cd "$REPLAY_DIR" && sha256sum -c SHA256SUMS); then replay_refuse "a file does not match SHA256SUMS"; fi
  if ! cmd "${BUILD[@]}"; then replay_refuse "the build failed"; fi
  mkdir -p "$dir/raw" "$dir/session"
  n=(gzip); case "$raw" in *.zst) n=(zstd) ;; esac
  if ! "${n[0]}" -q -dc "$raw" | tar -C "$dir/raw" -xf - || ! tar -C "$dir/session" -xzf "$REPLAY_DIR/records.tgz"; then replay_refuse "an archive does not unpack"; fi
  l4="$(find "$dir/raw" -type d -name l4)"
  HL_HOME="$(find "$dir/raw" -type d -path '*/data/node_fast_block_times')"
  if [ ! -d "$l4" ] || [ ! -d "$HL_HOME" ]; then replay_refuse "the raw archive does not hold one l4 and one data/node_fast_block_times folder"; fi
  HL_HOME="${HL_HOME%/data/*}"
  mv "$(dirname "$l4")"/* "$dir/session/" # the snapshots, the states and the records too large for records.tgz
  SESSION_DIR="$dir/session"
  put replay.log "replay of $(basename "$raw") on $(uname -srm), commit $(git -C "$REPO_DIR" rev-parse HEAD 2> /dev/null || echo unknown)"
  build_input
  run_tools
  if ((TOOLS_FAILED == 1)); then say "REPLAY INCOMPLETE: something failed or did not run, see $SESSION_DIR/replay.log"; exit 1; fi
  say "REPLAY DONE: results in $SESSION_DIR"
}

TOOL_RC=0
tool() { # tool NAME SECONDS CMD... : with a time limit and a memory cap; the exit goes to replay.log and TOOL_RC, and stops nothing
  local name="$1" secs="$2" mem rc=0
  shift 2
  TOOL_RC=1 # not run is not a success
  mem="$(avail_mb 2> /dev/null || true)" # empty off Linux
  mem=$((${mem:-$((TOOL_MEM_MB + MIN_AVAIL_MB))} - MIN_AVAIL_MB))
  if ((mem > TOOL_MEM_MB)); then mem="$TOOL_MEM_MB"; fi
  if ((mem < 1000)); then put replay.log "$name: not run, only $mem MB of memory to spare"; TOOLS_FAILED=1; return 0; fi
  local cap=()
  if have_units && sudo -n true 2> /dev/null; then
    cap=(sudo -n systemd-run --scope --quiet --collect "--uid=$(id -u)" "--gid=$(id -g)" -p "MemoryMax=${mem}M" -p MemorySwapMax=0 -- env "HOME=$HOME")
  fi
  ${cap[@]+"${cap[@]}"} timeout -k "$KILL_S" "$secs" "$@" > "$SESSION_DIR/tool-$name.log" 2>&1 || rc=$?
  TOOL_RC="$rc"
  if ((rc != 0)); then TOOLS_FAILED=1; fi
  put replay.log "$name: exit $rc (124 = time limit, 137 = killed), output in tool-$name.log"
}

data_files() { { find "$1" -type f 2> /dev/null || true; } | sort -V; } # all of them: the recording starts at the tip
build_input() {
  local in="$SESSION_DIR/input" h0 h1 d
  mkdir -p "$in"
  for d in blocks diffs statuses times node; do : > "$in/$d.jsonl"; done # nothing from an earlier run counts
  if [ ! -s "$SESSION_DIR/l4/PAIR" ]; then put replay.log "no snapshot pair: no window to cut or replay (snapshots.txt)"; return 0; fi
  read -r h0 h1 < "$SESSION_DIR/l4/PAIR"
  if ((h1 - h0 > REPLAY_MAX_BLOCKS)); then put replay.log "window refused: $((h1 - h0)) blocks, over $REPLAY_MAX_BLOCKS"; return 0; fi
  if ((h1 - h0 < REPLAY_BLOCKS)); then
    put replay.log "window: $((h1 - h0)) blocks, fewer than the $REPLAY_BLOCKS wanted ($REPLAY_COUNTED_BLOCKS counted after $REPLAY_WARM_BLOCKS of warm-up): $(cat "$SESSION_DIR/l4/PAIR.why" 2> /dev/null || echo 'reason not recorded')"
  else
    put replay.log "window: $((h1 - h0)) blocks ($REPLAY_BLOCKS wanted)"
  fi
  for d in blocks diffs statuses times; do
    data_files "$HL_HOME/data/$(data_dir "$d")" > "$in/$d.list"
  done
  tool cut "$T_CUT" python3 -I "$here/session1_input.py" cut --h0 "$h0" --h1 "$h1" --lists "$in" --out "$in"
  d="$(grep '^measured twice' "$SESSION_DIR/tool-cut.log" || true)"
  if [ -n "$d" ]; then put replay.log "$d"; fi
}

run_tools() {
  local first dexs="" d n hlnode
  if [ -s "$SESSION_DIR/input/blocks.jsonl" ]; then
    for d in $(input_py dexs "$SESSION_DIR/info-perpDexs.json" || true); do dexs="$dexs${dexs:+,}$d=$SESSION_DIR/info-meta-$d.json"; done
    n="$(input_py books "$SESSION_DIR/info-meta.json" "$SESSION_DIR/info-spotMeta.json" 1 || echo 0)"
    tool_calls $(cat "$SESSION_DIR/l4/PAIR") "$dexs" "$n"
  else
    put replay.log "replay, convert and book-check not run: no window input"
    TOOLS_FAILED=1
  fi
  # The second way to a snapshot, from a state file: only whether it works. The .rmp files are kept for later.
  hlnode="$SESSION_DIR/hl-node.bin"
  first="$(find "$SESSION_DIR/abci" -name '*.rmp' 2> /dev/null | sort -V | head -n1)"
  if [ "$(uname -s)" = Linux ] && [ -x "$hlnode" ] && [ -n "$first" ] &&
    [ "$(sha256sum "$hlnode" | cut -d' ' -f1)" = "$(head -n1 "$SESSION_DIR/binary-hash.txt" | cut -d' ' -f1)" ]; then
    tool compute-l4 "$T_L4" "$hlnode" --chain "$CHAIN" compute-l4-snapshots "$first" "$SESSION_DIR/l4/computed-$(basename "$first" .rmp).json"
  else
    put replay.log "compute-l4: not run: not Linux, no state file, or no hl-node.bin with the recorded hash"
  fi
}

convert_good() { # did this run's convert write a whole dataset that is worth a book-check
  local k log="$SESSION_DIR/tool-convert.log"
  if ((TOOL_RC != 0)); then return 1; fi
  for k in gap_blocks orig_sz_mismatches checks_out_of_range; do
    if ! grep -Eq "\"$k\": 0,?\$" "$log"; then return 1; fi
  done
  put replay.log "convert: $(sed -n 's/.*"unknown_coin_diffs": \([0-9]*\).*/\1/p' "$log") diffs left out, on coins not in meta.json (builder dexes)"
}

tool_calls() { # tool_calls H0 H1 DEX_METAS BOOKS
  local s="$SESSION_DIR" in="$SESSION_DIR/input" seed="$SESSION_DIR/l4/start-$1.json" last="$SESSION_DIR/l4/second-$2.json"
  local g=(grids --meta "$s/info-meta.json" --spot-meta "$s/info-spotMeta.json" --perp-dexs "$s/info-perpDexs.json")
  if [ -n "$3" ]; then g+=(--dex-meta "$3"); fi
  tool grids "$T_GRIDS" "$BIN/p2-node" "${g[@]}" --out "$s/grids.json"
  # --paced sleep, not spin: native keeps its cores if it still runs. 5 passes are the tool's minimum.
  tool replay "$T_REPLAY" "$BIN/p2-node" replay --blocks "$in/blocks.jsonl" --diffs "$in/diffs.jsonl" --snapshot-height "$1" \
    --engine hl-exec --grids "$s/grids.json" --seed-snapshot "$seed" --end-snapshot "$last" \
    --passes 5 --prewarm-passes 1 --window-blocks "$REPLAY_WARM_BLOCKS" --paced sleep --native-times "$in/times.jsonl" --out "$s/replay-out"
  # No --strict: it fails on the first diff of a builder dex coin, also with --coin. A missing height is an
  # error without it; convert_good reads its two other findings. A failed convert writes no --out file.
  tool convert "$T_CONVERT" "$BIN/hl-node-convert" --meta "$s/meta.json" --diffs "$in/diffs.jsonl" --statuses "$in/statuses.jsonl" \
    --seed "$seed" --check "$last" --out "$in/node.jsonl"
  if convert_good; then
    tool book-check "$T_BOOKS" "$BIN/book-check" "$in/node.jsonl" --candidate hl-exec --expect-books "$4"
  else
    put replay.log "book-check: not run, convert failed or its stats are not clean (tool-convert.log)"
    TOOLS_FAILED=1
  fi
  tool census "$T_CENSUS" "$BIN/hl-block" census --json "$in/blocks.jsonl"
}

# ================= driver =================

on_exit() {
  local rc=$? step="$CURRENT_STEP" pack=0
  if ((DRY == 1 || rc == 0)); then return 0; fi
  if ((REFUSED == 1)); then exit "$rc"; fi
  # Died in a step, not ended by halt, a refusal or step 7 (they set STEP7_DONE or come before step 2): what
  # was recorded is still checked and packed. In a subshell behind ||, so that set -e cannot end this too.
  if ((STEP7_DONE == 0 && step >= 2)); then
    if ((HALTED == 1)); then rc=3; else rc=1; fi
    HALTED=1
    status "ATTENTION: the script died with exit $rc in step $step (the error is above in run.log). Step 7 runs now: stop native, check, pack"
    (step7) || pack=$?
    status "ATTENTION: after the failure in step $step, step 7 ended with exit $pack (0 = packed)"
    if ((pack != 0)); then rc=4; else STEP7_DONE=1; fi
  elif ((STEP7_DONE == 1)); then
    status "ended with exit $rc; step 7 ran"
  fi
  if ((STEP7_DONE == 0 && step == 1 && rc != 2)); then # nothing was started: no step 7, but the machine is billed until its timer
    status "ATTENTION: the script died with exit $rc in step 1 (the error is above in run.log). Native was never started: nothing to pack. Stop the machine now"
  fi
  if ((STEP7_DONE == 0 && rc != 2)); then
    echo "session1.sh: ended with exit $rc during step $step. The machine is still billed." >&2
    if ((step == 1)); then
      echo "session1.sh: native was never started and there is nothing to pack. Stop the machine now: hand it to the aws agent; the timer would only stop it ${AUTO_STOP_MIN} min after boot." >&2
    else
      echo "session1.sh: native may still be running. Run 'host/session1.sh --i-have-ahmeds-yes --only 7' to stop native and pack, then hand the MANUAL lines to the aws agent." >&2
    fi
  fi
  exit "$rc"
}

main() {
  local timer_said
  parse_args "$@"
  if ! have_cargo && [ -x "$HOME/.cargo/bin/cargo" ]; then PATH="$HOME/.cargo/bin:$PATH"; fi # not a login shell
  if [ -n "$REPLAY_DIR" ]; then replay; exit 0; fi
  if ((PREFLIGHT == 1)); then preflight; exit 0; fi
  if ((DETACH == 1)); then
    local again=(--i-have-ahmeds-yes)
    if ((PORT_CLOSED == 1)); then again+=(--port-3001-closed); fi
    if ((UPLOAD_UNCHECKED == 1)); then again+=(--upload-unchecked); fi
    if [ -n "$ONLY" ]; then again+=(--only "$ONLY"); fi
    detach "${again[@]}"
    exit 0
  fi
  trap on_exit EXIT
  if ((DRY == 1)); then
    say "session1.sh DRY RUN: nothing is started, written or run. Repo $REPO_DIR, session directory $SESSION_DIR."
    say "total budget ${TOTAL_BUDGET} min; hard stop of steps 1 to 5 at ${TOTAL_STOP_MIN} min. Stop conditions: sync over ${SYNC_STOP_MIN} min, hash changed, disk under ${MIN_FREE_GB} GB, memory pressure, no auto-stop timer, total over ${TOTAL_STOP_MIN} min since boot."
    say "first action, before step 1: the auto-stop timer, ${AUTO_STOP_MIN} min after boot; without it the session is refused"
    plan "sudo shutdown -h +<${AUTO_STOP_MIN} - minutes since boot>; cat $SCHED_FILE"
  else
    if [ -n "$ONLY" ] && [ "$ONLY" != 1 ] && [ ! -s "$SESSION_DIR/start_epoch" ]; then
      echo "session1.sh: --only $ONLY needs the state of an earlier run in $SESSION_DIR" >&2; exit 2
    fi
    if timer_said="$(set_timer "$AUTO_STOP_MIN")"; then
      say "$timer_said"
    elif [ "$ONLY" = 7 ]; then # what was captured is still packed; stopping the machine is then up to the aws agent
      say "$timer_said"; say "WARNING: no auto-stop timer. Step 7 goes on; the aws agent must stop the machine after it."
    else
      say "$timer_said"; say "session1.sh: refused, nothing was started. Without this timer a lost session is billed without end."
      exit 2
    fi
    if [ ! -d "$SESSION_DIR" ]; then # else set_timer has logged it there already
      mkdir -p "$SESSION_DIR"
      printf '%s\n' "$timer_said" >> "$SESSION_DIR/steps.log"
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
    step7
  fi
}

# Sourced by the tests, which call one function at a time: run nothing then.
if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
