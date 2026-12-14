#!/usr/bin/env bash
# Checks for host/session1.sh that need no host and no AWS: the dry run prints
# all seven steps with budgets, exits 0 and creates no file; a run without the
# explicit flag is refused; the two flags together are refused.
# Usage: bash host/session1_test.sh        (exit 0 = all pass)
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
script="$here/session1.sh"
fail=0
ok() { printf 'ok   %s\n' "$1"; }
bad() { printf 'FAIL %s\n' "$1"; fail=1; }

work="$(mktemp -d "${TMPDIR:-/tmp}/s1test.XXXXXX")"
trap 'rm -rf "$work"' EXIT
mkdir "$work/home"

# Dry run: exit 0, every step, a budget on each, no file created anywhere we
# point it (HOME and the session directory), and the tree stays unchanged.
before="$(cd "$work/home" && find . | sort)"
out="$(HOME="$work/home" SESSION1_DIR="$work/home/session1" bash "$script" --dry-run 2>"$work/err")"
rc=$?
after="$(cd "$work/home" && find . | sort)"
[ "$rc" = 0 ] && ok "dry run exits 0" || bad "dry run exits 0 (got $rc)"
for n in 1 2 3 4 5 6 7; do
  if grep -Eq "^=== STEP $n: .*\[budget [0-9]+ min\]" <<<"$out"; then ok "step $n printed with budget"; else bad "step $n printed with budget"; fi
done
grep -q 'total budget' <<<"$out" && ok "total budget printed" || bad "total budget printed"
grep -q 'MANUAL (aws agent)' <<<"$out" && ok "manual aws steps printed" || bad "manual aws steps printed"
[ "$before" = "$after" ] && ok "dry run created no file" || bad "dry run created no file"
[ -e "$work/home/session1" ] && bad "session dir not created" || ok "session dir not created"

# No explicit flag: refused, nothing started.
HOME="$work/home" SESSION1_DIR="$work/home/session1" bash "$script" >"$work/o2" 2>"$work/e2"
rc=$?
[ "$rc" = 2 ] && ok "no flag refused with exit 2" || bad "no flag refused with exit 2 (got $rc)"
[ -e "$work/home/session1" ] && bad "refused run created nothing" || ok "refused run created nothing"

# Dry run and real flag together: refused.
HOME="$work/home" bash "$script" --dry-run --i-have-ahmeds-yes >/dev/null 2>&1
rc=$?
[ "$rc" = 2 ] && ok "both flags refused with exit 2" || bad "both flags refused (got $rc)"

# Unknown argument: refused.
HOME="$work/home" bash "$script" --nonsense >/dev/null 2>&1
rc=$?
[ "$rc" = 2 ] && ok "unknown argument refused" || bad "unknown argument refused (got $rc)"

# A real run off Linux (this Mac) is refused even with the flag.
if [ "$(uname -s)" != Linux ]; then
  HOME="$work/home" SESSION1_DIR="$work/home/session1" bash "$script" --i-have-ahmeds-yes >/dev/null 2>&1
  rc=$?
  [ "$rc" = 2 ] && [ ! -e "$work/home/session1" ] && ok "real run off Linux refused, nothing created" || bad "real run off Linux refused (got $rc)"
fi

# ---- single functions: the script is sourced (it must not run anything then),
# programs of the host are stubs on PATH, GNU-only helpers are replaced ----
stubs="$work/stubs"
mkdir "$stubs"
stub() { printf '#!/bin/sh\n%s\n' "$2" > "$stubs/$1"; chmod +x "$stubs/$1"; }
stub sudo '[ "$1" = -n ] && shift; exec "$@"'
stub timeout 'shift; exec "$@"'
stub cargo 'exit 0'
stub timedatectl '[ "$1" = show ] && echo "${T_SYNCED:-yes}"; exit 0'
stub chronyc 'echo "System time     : ${T_OFFSET:-0.000012} seconds slow of NTP time"'
stub uname 'if [ -n "$T_LINUX" ]; then echo Linux; else exec /usr/bin/uname "$@"; fi'
stub pgrep 'exit 1'
stub systemd-run 'echo "systemd-run $*" >> "$HOME/calls"; [ ! -e "$HOME/unit-broken" ]'
stub systemctl 'echo "systemctl $*" >> "$HOME/calls"'
stub nice 'echo "nice $*" >> "$HOME/calls"; shift 2; exec "$@"'
for n in free nproc pkill; do stub "$n" 'exit 0'; done

replaced='
source "$S1"
BIN="$HOME/bin"
free_gb() { echo "${T_FREE:-300}"; }
other_homes() { echo "$T_OTHER"; }
newest_files() {
  local l
  l="$(find "$1" -type f 2> /dev/null)"
  if [ -n "$l" ]; then ls -t $l | head -n "$2"; fi
}
SCHED_FILE="$HOME/scheduled"
uptime_s() { cat "$HOME/up"; }                          # the test moves this clock
now_ms() { echo $(((1800000000 + $(uptime_s)) * 1000)); } # booted at 1800000000
avail_mb() { echo 9000; }
at_min() { echo $(($1 * 60)) > "$HOME/up"; }
utc_at() { date -u -r "$1" +%FT%TZ 2> /dev/null || date -u -d "@$1" +%FT%TZ; }
left_min() { echo $((($(sed -n "s/USEC=//p" "$SCHED_FILE") / 1000000 - 1800000000) / 60)); } # minutes after boot
sched() { printf "USEC=%s\nWARN_WALL=1\nMODE=%s\n" "$(((1800000000 + $1 * 60) * 1000000))" "${2:-poweroff}" > "$SCHED_FILE"; }
'
# The shutdown stub keeps its schedule where the replaced SCHED_FILE reads it.
stub shutdown 'echo "shutdown $*" >> "$HOME/calls"
[ -e "$HOME/timer-broken" ] && exit 1
[ -e "$HOME/timer-silent" ] && exit 0
m="${2#+}"
printf "USEC=%s\nMODE=poweroff\n" "$(((1800000000 + $(cat "$HOME/up") + m * 60) * 1000000))" > "$HOME/scheduled"'
fn() { # fn HOME CODE : run CODE in a fresh bash that has sourced the script
  HOME="$1" SESSION1_DIR="$1/session1" S1="$script" PATH="$stubs:$PATH" "$BASH" -c "$replaced$2" 2>&1
}
node_home() { # node_home NAME : a home with the files a machine that ran native before has
  local h="$work/$1" d
  mkdir -p "$h/bin" "$h/hl/data/node_fast_block_times/hourly/20261201" "$h/hl/data/periodic_abci_states/20261201"
  for d in hl-visor visor.json override_gossip_config.json; do echo x > "$h/$d"; done
  echo "--write-order-statuses --write-raw-book-diffs --write-fills --write-misc-events --batch-by-block --replica-cmds-style <S> --serve-info" > "$h/help.txt"
  cat > "$h/hl-node" <<'EOF'
#!/bin/sh
case "$*" in
  --version) if [ -e "$HOME/no-version" ]; then exit 1; fi; echo "hl-node test build" ;;
  *--help) cat "$HOME/help.txt" ;;
  *compute-l4-snapshots*) grep -q good "$4" && echo '[1,[]]' > "$5" ;;
  *) exit 9 ;;
esac
EOF
  cat > "$h/bin/p2-node" <<'EOF'
#!/bin/sh
[ "$1" = native-times ] && grep -q apply_duration "$2"
EOF
  chmod +x "$h/hl-node" "$h/bin/p2-node"
  echo '{"height":7,"block_time":"2026-12-01T00:00:00.5","begin_block_wall_time":"2026-12-01T00:00:00.6","apply_duration":0.01}' > "$h/hl/data/node_fast_block_times/hourly/20261201/5"
  echo good > "$h/hl/data/periodic_abci_states/20261201/10000.rmp"
}
expect() { # expect NAME WANTED_RC RC WANTED_TEXT OUTPUT
  if [ "$2" = "$3" ] && grep -q -- "$4" <<<"$5"; then ok "$1"; else bad "$1 (exit $3, wanted $2 and: $4)"; printf '%s\n' "$5" | tail -n 5 | sed 's/^/       | /'; fi
}
refute() { if grep -q -- "$2" <<<"$3"; then bad "$1"; else ok "$1"; fi; }

# ---- item 1: preflight ----
node_home pf
out="$(fn "$work/pf" 'echo sourced')"; rc=$?
[ "$out" = sourced ] && ok "sourcing runs nothing" || bad "sourcing runs nothing (exit $rc)"
before="$(cd "$work/pf" && find . | sort)"
out="$(fn "$work/pf" preflight)"; rc=$?
expect "preflight passes on a good machine" 0 "$rc" "PREFLIGHT PASSED" "$out"
refute "preflight on a good machine leaves nothing out" "not checked" "$out"
[ "$before" = "$(cd "$work/pf" && find . | sort)" ] && ok "preflight writes nothing" || bad "preflight writes nothing"
pf_refuses() { # pf_refuses NAME TEXT OUTPUT RC
  expect "preflight refuses: $1" 2 "$4" "FAIL.*$2" "$3"
  refute "preflight does not halt or pack: $1" "STEP 7\|STOP CONDITION" "$3"
}
out="$(T_FREE=249 fn "$work/pf" preflight)"; pf_refuses "249 GB free" "249 GB" "$out" $?
out="$(T_FREE=250 fn "$work/pf" preflight)"; expect "preflight: 250 GB free is enough" 0 $? PASSED "$out"
out="$(T_FREE=none fn "$work/pf" preflight)"; pf_refuses "free disk unreadable" "disk" "$out" $?
out="$(T_SYNCED=no fn "$work/pf" preflight)"; pf_refuses "clock not synced" "clock" "$out" $?
out="$(T_OFFSET=0.6 fn "$work/pf" preflight)"; pf_refuses "clock 0.6 s off" "0.6 s" "$out" $?
out="$(T_OFFSET=0.5 fn "$work/pf" preflight)"; expect "preflight: 0.5 s off is accepted" 0 $? PASSED "$out"
out="$(T_OFFSET=unknown fn "$work/pf" preflight)"; pf_refuses "clock offset unreadable" "clock" "$out" $?
out="$(fn "$work/pf" 'have_cargo() { false; }; preflight')"; pf_refuses "no cargo" "cargo" "$out" $?
node_home pf2
rm "$work/pf2/visor.json"
out="$(T_FREE=10 fn "$work/pf2" preflight)"; rc=$?
pf_refuses "visor.json missing" "visor.json" "$out" $rc
expect "preflight reports every failure, not only the first" 2 "$rc" "FAIL.*10 GB" "$out"
mkdir "$work/ssm"
out="$(T_OTHER="$work/pf" fn "$work/ssm" preflight)"; pf_refuses "node files in another home" "hl-visor" "$out" $?
expect "preflight names the home that has the node" 0 0 "node files are in $work/pf" "$out"
node_home pf3
echo "--write-fills --serve-info" > "$work/pf3/help.txt"
out="$(fn "$work/pf3" preflight)"; pf_refuses "a flag of set A is not in --help" "--batch-by-block" "$out" $?
echo "usage" > "$work/pf3/help.txt"
out="$(fn "$work/pf3" preflight)"; expect "preflight: a help text with no flag at all is not a check" 0 $? "not checked.*step 2" "$out"
: > "$work/pf3/no-version"
out="$(fn "$work/pf3" preflight)"; pf_refuses "--version fails" "--version" "$out" $?
node_home pf4
echo garbage > "$work/pf4/hl/data/node_fast_block_times/hourly/20261201/5"
echo broken > "$work/pf4/hl/data/periodic_abci_states/20261201/10000.rmp"
out="$(fn "$work/pf4" preflight)"; rc=$?
pf_refuses "an old timing line is not read" "native-times" "$out" $rc
pf_refuses "an old state is not read" "compute-l4-snapshots" "$out" $rc
echo good > "$work/pf4/hl/data/periodic_abci_states/20261201/9000.rmp"
touch -t 202611300000 "$work/pf4/hl/data/periodic_abci_states/20261201/9000.rmp"
out="$(fn "$work/pf4" preflight)"
expect "preflight: the state before a cut-off newest one counts" 0 0 "ok: compute-l4-snapshots" "$out"
node_home pf5
rm -r "$work/pf5/hl/data" "$work/pf5/bin/p2-node" "$work/pf5/hl-node"
out="$(fn "$work/pf5" preflight)"; rc=$?
expect "preflight with no old file passes" 0 "$rc" "not checked: native-times.*step 3" "$out"
expect "preflight names the later check of the state file" 0 "$rc" "not checked: compute-l4-snapshots.*step 6" "$out"
expect "preflight names the later check of the binary" 0 "$rc" "not checked: hl-node.*step 2" "$out"
rm "$work/pf/bin/p2-node"
out="$(fn "$work/pf" preflight)"; expect "preflight: tool not built yet, checked after the build" 0 $? "not checked: native-times.*after the build" "$out"
out="$(T_LINUX=1 fn "$work/pf" 'set_timer() { echo TIMER; }; step1() { echo STEP1; }; main --preflight')"
expect "--preflight alone passes" 0 $? "PREFLIGHT PASSED" "$out"
refute "--preflight alone starts no step and sets no timer" "STEP\|TIMER" "$out"
[ -e "$work/pf/session1" ] && bad "--preflight creates no session directory" || ok "--preflight creates no session directory"
HOME="$work/home" bash "$script" --preflight --dry-run >/dev/null 2>&1; rc=$?
[ "$rc" = 2 ] && ok "--preflight with --dry-run refused" || bad "--preflight with --dry-run refused (got $rc)"
out="$(HOME="$work/home" SESSION1_DIR="$work/home/session1" bash "$script" --dry-run)"
grep -A3 '^=== STEP 1' <<<"$out" | grep -q 'CHECK: preflight' && ok "preflight comes first in step 1" || bad "preflight comes first in step 1"

# ---- item 2: the auto-stop timer, and the session limit counted from boot ----
t="$work/tm"
node_home tm
real='step1() { echo STEP1; }; step2() { :; }; step3() { :; }; step4() { :; }; step5() { :; }; step6() { :; }; step7() { echo STEP7; }; '
run_main() { T_LINUX=1 fn "$t" "$real$1"; }
out="$(run_main 'at_min 7; sched 240; main --i-have-ahmeds-yes; echo "stops at $(left_min)"')"; rc=$?
expect "a real run sets the timer to 400 min after boot" 0 "$rc" "stops at 400" "$out"
[ "$(cat "$t/calls")" = "shutdown -h +393" ] && ok "one shutdown call, the old timer never cancelled first" || bad "one shutdown call: $(cat "$t/calls")"
expect "the timer is read back and logged" 0 0 "timer.*400 min after boot" "$(cat "$t/session1/steps.log" 2>/dev/null)"
out="$(run_main 'set_timer() { echo TIMER; }; step1() { echo STEP1; exit 0; }; main --i-have-ahmeds-yes')"
[ "$(grep -n TIMER <<<"$out" | cut -d: -f1)" = 1 ] && ok "the timer is the first action" || bad "the timer is the first action: $out"
out="$(run_main 'echo 421 > "$HOME/up"; main --i-have-ahmeds-yes; left_min')"
expect "a part of a minute is never rounded past 400" 0 $? "^399$" "$out"
for how in broken silent; do
  rm -rf "$t/session1" "$t/scheduled"; : > "$t/timer-$how"
  out="$(run_main 'at_min 7; main --i-have-ahmeds-yes')"; rc=$?
  expect "a timer that is $how refuses the session" 2 "$rc" "timer" "$out"
  refute "no step runs without a timer ($how)" STEP "$out"
  rm "$t/timer-$how"
done
out="$(run_main 'at_min 7; sched 240 reboot; : > "$HOME/timer-silent"; main --i-have-ahmeds-yes')"
expect "a scheduled reboot is not a power-off timer" 2 $? "timer" "$out"
mkdir -p "$t/session1"; echo 1 > "$t/session1/start_epoch"
out="$(run_main 'at_min 7; main --i-have-ahmeds-yes --only 7')"
expect "--only 7 still packs when the timer cannot be set" 0 $? "STEP7" "$out"
rm -rf "$t/session1" "$t/timer-silent"
out="$(T_LINUX=1 T_FREE=10 fn "$t" 'at_min 7; main --i-have-ahmeds-yes')"; rc=$?
expect "a refused preflight exits 2 in a real run" 2 "$rc" "PREFLIGHT FAILED" "$out"
expect "a refused session gets the short timer back" 0 0 "^240$" "$(fn "$t" left_min)"
echo x > "$t/session1/flags-A.txt"
out="$(T_LINUX=1 T_FREE=10 fn "$t" 'at_min 7; main --i-have-ahmeds-yes --only 1')"
expect "the timer is not shortened once native has run" 0 0 "^400$" "$(fn "$t" left_min)"

stops='step7() { echo STEP7; }; '
out="$(fn "$t" "$stops"'at_min 100; sched 400; rm -f "$HOME/calls"; check_stops; [ ! -e "$HOME/calls" ] && echo untouched')"
expect "a good timer is left alone" 0 $? untouched "$out"
out="$(fn "$t" "$stops"'at_min 100; rm "$SCHED_FILE"; check_stops; left_min')"
expect "a missing timer is set again" 0 $? "^400$" "$out"
out="$(fn "$t" "$stops"'at_min 211; sched 240; check_stops; left_min')"
expect "a timer with 29 min left is moved" 0 $? "^400$" "$out"
out="$(fn "$t" "$stops"'at_min 210; sched 240; check_stops; left_min')"
expect "a timer with 30 min left is left alone" 0 $? "^240$" "$out"
out="$(fn "$t" "$stops"'at_min 100; sched 500; check_stops; left_min')"
expect "a timer past boot + 400 is brought back" 0 $? "^400$" "$out"
out="$(fn "$t" "$stops"'at_min 360; sched 380; check_stops; left_min')"
expect "never past boot + 400" 0 $? "^400$" "$out"
out="$(fn "$t" "$stops"': > "$HOME/timer-broken"; at_min 100; rm "$SCHED_FILE"; check_stops; check_stops; check_stops; check_stops; echo FOUR; check_stops')"; rc=$?
expect "four failed re-sets warn" 3 "$rc" FOUR "$out"
expect "the fifth stops the session: no timer is an unbounded bill" 3 "$rc" "STOP CONDITION.*timer" "$out"
rm "$t/timer-broken"
out="$(fn "$t" "$stops"'sched 400; echo 1 > "$SESSION_DIR/start_epoch"; at_min 360; check_stops; echo PAST; at_min 361; check_stops')"; rc=$?
expect "360 min after boot is still inside the limit" 3 "$rc" PAST "$out"
expect "361 min after boot is over, whatever start_epoch says" 3 "$rc" "STOP CONDITION: total time 361" "$out"
out="$(HOME="$work/home" SESSION1_DIR="$work/home/session1" bash "$script" --dry-run)"
expect "the dry run shows the timer command" 0 $? "shutdown -h +" "$out"

# ---- item 3: the tip is wall clock now minus the L1 time of the local node ----
# curl answers as exchangeStatus does: $HOME/lag = seconds behind the clock,
# $HOME/l1 = a fixed L1 time (seconds after boot), $HOME/answer = these bytes.
stub curl 'u="$(cat "$HOME/up")"
if [ -e "$HOME/answer" ]; then cat "$HOME/answer"; exit 0; fi
if [ -e "$HOME/l1" ]; then s="$(cat "$HOME/l1")"; elif [ -e "$HOME/lag" ]; then s=$((u - $(cat "$HOME/lag"))); else exit 7; fi
echo "{\"specialStatuses\":null,\"time\":$(((1800000000 + s) * 1000))}"'
p="$work/tip"
node_home tip
mkdir "$p/session1"
# From here a sleep moves the test clock; on_sleep lets a test change the world.
clock='on_sleep() { :; }; sleep() { echo $(($(uptime_s) + $1)) > "$HOME/up"; on_sleep; }; at_min 10; sched 400; '
polls="$clock"'step7() { echo STEP7; }; '
tip() { # tip LAG|none : wait 5 min for the tip at this constant lag
  rm -f "$p/lag" "$p/l1" "$p/answer"
  [ "$1" = none ] || echo "$1" > "$p/lag"
  fn "$p" "$polls"'if wait_for_tip 5 test; then echo AT-TIP; else echo NOT-AT-TIP; fi'
}
for lag in 1 0 9 -1 -2; do out="$(tip "$lag")"; expect "lag $lag s is at the tip" 0 $? "^AT-TIP" "$out"; done
for lag in 10 -3 -10; do out="$(tip "$lag")"; expect "lag $lag s is not" 0 $? "^NOT-AT-TIP" "$out"; done
[ "$(grep -c 'lag -10 s' <<<"$out")" = 10 ] && ok "the lag is printed on each poll" || bad "the lag is printed on each poll"
[ "$(grep -c 'WARNING.*clock' <<<"$out")" = 10 ] && ok "a large negative lag warns on each poll" || bad "a large negative lag warns on each poll"
rm -f "$p/lag"; echo 590 > "$p/l1"
out="$(fn "$p" "$polls"'if wait_for_tip 5 test; then echo AT-TIP; else echo NOT-AT-TIP; fi')"
expect "a stalled node is not at the tip, though its last line looks fresh" 0 $? "^NOT-AT-TIP" "$out"
rm "$p/l1"
for a in '' '<html>busy</html>' '{"specialStatuses":null,"time":"soon"}' '{"time":12}' '{"specialStatuses":null}'; do
  printf '%s' "$a" > "$p/answer"
  out="$(fn "$p" "$polls"'tip_lag_s; wait_for_tip 1 test || echo SURVIVED')"
  expect "survived, no lag read: '$a'" 0 $? SURVIVED "$out"
  [ "$(head -n1 <<<"$out")" = none ] && ok "lag is none: '$a'" || bad "lag is none: '$a'"
done
out="$(tip none)"; expect "no info server: survived" 0 $? "^NOT-AT-TIP" "$out"

faults() { # faults SECONDS RISE CHECKS : check_stops every SECONDS with RISE new major faults each time
  fn "$p" "$polls"'echo 0 > "$HOME/mf"; native_majflt() { cat "$HOME/mf"; }
    on_sleep() { echo $(($(cat "$HOME/mf") + '"$2"')) > "$HOME/mf"; }
    check_stops; for ((i = 0; i < '"$3"'; i++)); do sleep '"$1"'; check_stops; done; echo CALM'
}
out="$(faults 30 600 6)"; expect "1200 faults per 60 s at 30 s polls stops" 3 $? "STOP CONDITION.*major faults" "$out"
out="$(faults 30 600 5)"; expect "but not before three full minutes" 0 $? CALM "$out"
out="$(faults 30 500 12)"; expect "1000 per 60 s does not" 0 $? CALM "$out"
out="$(faults 60 1200 3)"; expect "1200 at 60 s polls stops too" 3 $? "STOP CONDITION.*major faults" "$out"
out="$(faults 90 1400 6)"; expect "1400 in 90 s is 933 per 60 s: no stop" 0 $? CALM "$out"

accept="$polls"'block_ms() { echo $(((1800000000 + $(cat "$HOME/block")) * 1000)); }; accept_height'
echo 1 > "$p/lag"; echo 600 > "$p/block"
out="$(fn "$p" "$accept")"; expect "acceptance: at the tip, fresh line" 0 $? "height 7" "$out"
echo 400 > "$p/block"
out="$(fn "$p" "$accept")"; expect "acceptance: the server says tip, the newest line is old" 3 $? "STOP CONDITION.*newest" "$out"
echo 600 > "$p/block"; rm "$p/lag"; echo 500 > "$p/l1"
out="$(fn "$p" "$accept")"; expect "acceptance: a node that stalled after the sync" 3 $? "STOP CONDITION.*tip" "$out"
rm "$p/l1"

# ---- item 4: the early sync stop. The speed comes from the block time of blocks
# applied since native started, never from exchangeStatus (it may be server time). ----
verdict() { fn "$p" "if sync_verdict $1; then echo GO-ON; else echo STOP; fi"; } # GAINED_S WALL_S LAG_S ELAPSED_S
out="$(verdict "600 600 100 900")"; expect "speed exactly 1 stops" 0 $? "^STOP" "$out"
expect "the speed is printed" 0 0 "speed 1.00" "$out"
out="$(verdict "0 600 100 900")"; expect "speed 0 stops" 0 $? "^STOP" "$out"
out="$(verdict "-900 600 100 900")"; expect "block time going back stops" 0 $? "^STOP" "$out"
out="$(verdict "606 600 60 900")"; expect "just over 1 goes on when the lag is small" 0 $? "^GO-ON" "$out"
out="$(verdict "606 600 100 900")"; expect "just over 1 stops when the lag is not" 0 $? "^STOP" "$out"
out="$(verdict "1200 600 6600 600")"; expect "a projection of exactly 120 min goes on" 0 $? "^GO-ON" "$out"
expect "the minutes left are printed" 0 0 "110 min left" "$out"
out="$(verdict "1200 600 6601 600")"; expect "one second over 120 min stops" 0 $? "^STOP" "$out"
out="$(verdict "1200 600 6660 600")"; expect "121 min stops" 0 $? "^STOP" "$out"

q="$work/sync"
node_home sync
blocks="$q/hl/data/node_fast_block_times/hourly/20261201"
touch -t 202611300000 "$blocks/5"
sim='utc_to_ms() { echo $(((1800000000 + $1) * 1000)); }
on_sleep() { # from FIRST s after the start: blocks at SPEED hundredths, LAG s behind at first; from SLOW_AT s on at SPEED2
  local k=$(($(uptime_s) - 600 - FIRST)) k2=0 l
  if ((k < 0)); then return 0; fi
  if ((SLOW_AT > 0 && k > SLOW_AT)); then k2=$((k - SLOW_AT)); k=$SLOW_AT; fi
  l=$((LAG - (SPEED - 100) * k / 100 - (SPEED2 - 100) * k2 / 100))
  if ((l < 1)); then l=1; fi
  echo "{\"height\":$(uptime_s),\"block_time\":\"$(($(uptime_s) - l))\",\"apply_duration\":0.01}" > "$HOME/hl/data/node_fast_block_times/hourly/20261201/6"
}
FIRST=60 LAG=3000 SPEED=200 SLOW_AT=0 SPEED2=100; '
sync() { # sync SETTINGS : one wait for the tip; $q/lag stays what the local server says
  rm -rf "$q/session1"; rm -f "$blocks/6"; mkdir "$q/session1"
  touch -t 202612010000 "$q/session1/sync.marker"
  fn "$q" "$polls$sim$1"' wait_sync; echo "SYNCED at $(($(uptime_s) / 60 - 10)) min"'
}
echo 0 > "$q/lag" # the server says 0 s behind all the time: its own clock
out="$(sync "")"; rc=$?
expect "a sync at speed 2 reaches the tip" 0 "$rc" "SYNCED at 5[0-3]" "$out"
expect "speed and projection are in the records" 0 0 "speed 2.00" "$(cat "$q/session1/sync-time.txt")"
[ "$(grep -c 'speed 2.00' <<<"$out")" -ge 4 ] && ok "it is measured again every 10 min" || bad "it is measured again every 10 min"
[ -e "$q/session1/synced.marker" ] && ok "reaching the tip leaves synced.marker" || bad "reaching the tip leaves synced.marker"
out="$(sync "SPEED=100;")"; rc=$?
expect "a node that keeps its distance is stopped" 3 "$rc" "STOP CONDITION.*speed 1.00" "$out"
expect "10 min after the first block, not at 120 min" 3 "$rc" "sync, 1[01] min" "$out"
refute "and not later" "sync, 1[2-9] min" "$out"
[ -e "$q/session1/synced.marker" ] && bad "no synced.marker before the tip" || ok "no synced.marker before the tip"
out="$(sync "LAG=90000;")"; expect "a projection over 120 min is stopped" 3 $? "STOP CONDITION.*min left" "$out"
out="$(sync "SLOW_AT=1200;")"; rc=$?
expect "a node that slows down later is stopped at a recheck" 3 "$rc" "STOP CONDITION.*speed 1.00" "$out"
refute "within one more window" "sync, [4-9][0-9] min" "$out"
out="$(sync "FIRST=99999;")"; rc=$?
expect "no applied block in 15 min stops; the old file does not count" 3 "$rc" "STOP CONDITION.*no block.*15 min" "$out"
expect "at 14:30 it still goes on" 3 "$rc" "sync, 14 min" "$out"
refute "at 15:00 it does not" "sync, 16 min" "$out"
out="$(sync "FIRST=870; LAG=600;")"; expect "a first block at 14:30 is in time" 0 $? SYNCED "$out"
out="$(HOME="$work/home" SESSION1_DIR="$work/home/session1" bash "$script" --dry-run)"
[ "$(grep -n 'sync.marker' <<<"$out" | head -n1 | cut -d: -f1)" -lt "$(grep -n 'run-non-validator' <<<"$out" | head -n1 | cut -d: -f1)" ] 2> /dev/null &&
  ok "sync.marker is set before native starts" || bad "sync.marker is set before native starts"

# ---- item 5: capture A notices a stall, and a second run of step 4 continues ----
c="$q/session1"
cap() { # cap STALL_FROM STALL_TO CODE : blocks 1 s behind, none written from STALL_FROM to STALL_TO min after the start
  rm -f "$blocks/6"
  fn "$q" "$polls"'utc_to_ms() { echo $(((1800000000 + $1) * 1000)); }
    list_expected() { :; }; hash_unchanged() { :; }; link_new_states() { echo LINKED; }
    on_sleep() {
      local m=$((($(uptime_s) - 600) / 60))
      if ((m >= '"$1"' && m < '"$2"')); then return 0; fi
      echo "{\"height\":$(uptime_s),\"block_time\":\"$(($(uptime_s) - 1))\"}" > "$HOME/hl/data/node_fast_block_times/hourly/20261201/6"
    }
    on_sleep; '"$3"
}
fresh() { rm -rf "$c"; mkdir "$c"; touch -t 202612010000 "$c/sync.marker" "$c/synced.marker"; }
fresh
out="$(cap 999 999 'step4; echo "DONE at $(($(uptime_s) / 60 - 10)) min"')"
expect "a capture without a stall runs its 120 min" 0 $? "DONE at 120 min" "$out"
fresh
out="$(cap 20 999 step4)"; rc=$?
expect "a stall of 5 min stops the capture and packs" 3 "$rc" STEP7 "$out"
expect "the stop names the stall" 3 "$rc" "STOP CONDITION.*no new block for 5 min" "$out"
grep -q "stall.*since 2027-01-15T08:2[89]" "$c/capture-A.txt" && ok "the time of the stall is recorded" || bad "the time of the stall is recorded: $(cat "$c/capture-A.txt")"
[ -e "$c/capture-A.end" ] && ok "a stopped capture has an end marker" || bad "a stopped capture has an end marker"
expect "the last states are linked before the pack" 0 0 "LINKED" "$(grep -B9 STEP7 <<<"$out")"
fresh
out="$(cap 20 24 'step4; echo "DONE at $(($(uptime_s) / 60 - 10)) min"')"
expect "a stall under 5 min does not stop it" 0 $? "DONE at 120 min" "$out"
grep -q "stall.*over" "$c/capture-A.txt" && ok "but it is recorded" || bad "but it is recorded"
fresh
echo 1800000600 > "$c/capture-A.start"; touch -t 202612010100 "$c/capture-A.start"
ls -l "$c/capture-A.start" > "$work/start-before"
out="$(cap 999 999 'at_min 80; on_sleep; step4; echo "DONE at $(($(uptime_s) / 60 - 10)) min"')"; rc=$?
expect "a second step 4 captures only the rest of the 120 min" 0 "$rc" "DONE at 120 min" "$out"
[ "$(ls -l "$c/capture-A.start")" = "$(cat "$work/start-before")" ] && ok "the start marker is not touched again" || bad "the start marker is not touched again"
grep -q "gap may exist" "$c/capture-A.txt" && ok "the record says that a gap may exist" || bad "the record says that a gap may exist"
out="$(cap 70 999 'at_min 180; step4')"
expect "a second step 4 after the 120 min still sees a dead node" 3 $? "STOP CONDITION.*no new block" "$out"

# ---- item 6: the pack. Only data since the tip, read back, and no error hidden. ----
stub zstd 'for a; do l="$a"; done
[ "$T_ZSTD" = fail ] && { cat > /dev/null; exit 1; }
case " $* " in *" -t "*) [ "$T_ZSTD" = corrupt ] && exit 1; exec gzip -t < "$l" ;; *" -dc "*) exec gzip -dc < "$l" ;; *) exec gzip -1 -c ;; esac'
stub sha256sum 'exec shasum -a 256 "$@"'
# tar as the script calls it to write: -C BASE -cf - -T LIST
stub tar 'case "$T_TAR:$*" in
  fail:*-cf*) echo "tar: read error" >&2; exit 2 ;;
  short:*-cf*) sed "\$d" "$6" > "$HOME/short"; exec /usr/bin/tar -C "$2" -cf - -T "$HOME/short" ;;
esac
exec /usr/bin/tar "$@"'
export COPYFILE_DISABLE=1
k="$work/pack"; c="$k/session1"
packed() { # a finished session: one raw file from the catch-up, two from after the tip
  rm -rf "$k"; node_home pack
  mkdir -p "$c/abci" "$c/l4" "$c/input" "$c/replay-out" "$c/host-before" "$k/hl/data/replica_cmds/s/d" "$k/hl/data/node_fills/hourly/d"
  echo old > "$k/hl/data/replica_cmds/s/d/100"; echo new > "$k/hl/data/replica_cmds/s/d/200"; echo fill > "$k/hl/data/node_fills/hourly/d/3"
  touch -t 202612010000 "$c/start_marker"
  touch -t 202612010100 "$k/hl/data/replica_cmds/s/d/100" "$k/hl/data/node_fast_block_times/hourly/20261201/5"
  touch -t 202612010200 "$c/synced.marker" "$c/capture-A.start"
  echo s > "$c/abci/10000.rmp"; echo l > "$c/l4/seed-H0.json"; echo i > "$c/input/blocks.jsonl"; echo r > "$c/replay-out/x"
  echo n > "$c/node.jsonl"; echo log > "$c/steps.log"; echo cpu > "$c/host-before/cpu.txt"
}
wrap='cmd_soft() { :; }; final_hash() { :; }; kill() { :; }; native_pid() { :; }; '
names() { /usr/bin/tar -tzf "$1" 2>&1; } # the zstd stub writes gzip
packed
out="$(fn "$k" "$wrap$clock step7")"; rc=$?
expect "step 7 packs and ends well" 0 "$rc" "SESSION OVER" "$out"
raw="$(names "$c"/out/session1-*.tar.zst)"
expect "the raw archive has the data since the tip" 0 0 "replica_cmds/s/d/200" "$raw"
expect "and the linked states" 0 0 "abci/10000.rmp" "$raw"
expect "and the snapshots" 0 0 "l4/seed-H0.json" "$raw"
refute "no catch-up output" "replica_cmds/s/d/100\|20261201/5" "$raw"
refute "nothing that can be rebuilt" "session1/input\|replay-out\|node.jsonl" "$raw"
rec="$(names "$c/out/records.tgz")"
expect "records.tgz has the log" 0 0 "steps.log" "$rec"
expect "and the host record" 0 0 "host-before/cpu.txt" "$rec"
refute "and no raw data" "replica_cmds\|\.rmp\|node.jsonl" "$rec"
expect "its size is printed" 0 0 "records.tgz.*[0-9] bytes" "$out"
(cd "$c/out" && shasum -a 256 -c SHA256SUMS > /dev/null 2>&1) && [ "$(wc -l < "$c/out/SHA256SUMS")" -eq 2 ] && ok "SHA256SUMS holds for both archives" || bad "SHA256SUMS holds for both archives"
pack_fails() { # pack_fails NAME TEXT RC OUTPUT
  expect "$1 makes the exit non-zero" 4 "$3" "PACK FAILED" "$4"
  expect "$1 is named" 4 "$3" "$2" "$4"
  refute "$1 is not reported as a good end" "SESSION OVER\. " "$4"
  [ -z "$(ls "$c"/out/session1-* 2> /dev/null)" ] && ok "$1: no bad archive is left to copy" || bad "$1: no bad archive is left to copy"
  [ -s "$k/hl/data/replica_cmds/s/d/200" ] && [ -s "$c/abci/10000.rmp" ] && ok "$1: the raw files stay" || bad "$1: the raw files stay"
}
seven="$wrap$clock"
packed; out="$(T_TAR=short fn "$k" "$seven step7")"; pack_fails "a short archive" "3 files of 4" $? "$out"
packed; out="$(T_TAR=fail fn "$k" "$seven step7")"; pack_fails "a failing tar" "tar or zstd failed" $? "$out"
packed; out="$(T_ZSTD=fail fn "$k" "$seven step7")"; pack_fails "a failing zstd" "tar or zstd failed" $? "$out"
packed; out="$(T_ZSTD=corrupt fn "$k" "$seven step7")"; pack_fails "an archive that does not read back" "does not read back" $? "$out"
packed; out="$(T_TAR=fail fn "$k" "$seven halt test")"; expect "a stop with a failed pack says so too" 4 $? "PACK FAILED" "$out"
packed; dd if=/dev/zero of="$c/visor-A.log" bs=1 seek=50000000 count=1 2> /dev/null
out="$(fn "$k" "$seven step7")"; rc=$?
expect "a record over 50 MB is refused and named" 0 "$rc" "visor-A.log.*not in records.tgz" "$out"
refute "it is not in records.tgz" visor-A.log "$(names "$c/out/records.tgz")"
expect "it is in the raw archive" 0 0 visor-A.log "$(names "$c"/out/session1-*.tar.zst)"
packed; dd if=/dev/zero of="$c/visor-A.log" bs=1 seek=49999999 count=1 2> /dev/null
fn "$k" "$seven step7" > /dev/null; expect "a record of 50 MB exactly is taken" 0 0 visor-A.log "$(names "$c/out/records.tgz")"
packed; mkdir "$c/out"; echo half > "$c/out/session1-x.tar.zst.part"
fn "$k" "$seven step7" > /dev/null
[ -z "$(ls "$c"/out/*.part 2> /dev/null)" ] && ! grep -q part "$c/out/SHA256SUMS" && ok "an archive cut off earlier is not kept as good" || bad "an archive cut off earlier is not kept as good"
packed; rm "$c/synced.marker"
out="$(fn "$k" "$seven halt early")"; rc=$?
expect "a stop before the tip keeps the small records" 3 "$rc" "only the small records" "$out"
[ "$(LC_ALL=C ls "$c/out")" = "$(printf 'SHA256SUMS\nrecords.tgz')" ] && ok "and nothing else" || bad "and nothing else: $(ls "$c/out")"
packed; out="$(fn "$k" "$seven"'native_pid() { echo 123; }; step7')"; rc=$?
expect "native that does not stop: packed all the same, and said" 0 "$rc" "still running after 300 s" "$out"
expect "the records say it too" 0 0 "did not stop" "$(/usr/bin/tar -xzOf "$c/out/records.tgz" ./pack.txt 2>&1)"
packed; out="$(fn "$k" "$seven"'native_pid() { if (($(uptime_s) < 890)); then echo 123; fi; }; step7')"
refute "native that needs 290 s is waited for" "still running" "$out"
packed; mkdir -p "$k/hl/data/periodic_abci_states/d"; echo a > "$k/hl/data/periodic_abci_states/d/1.rmp"; touch -t 202612010130 "$k/hl/data/periodic_abci_states/d/1.rmp"; echo b > "$k/hl/data/periodic_abci_states/d/2.rmp"
fn "$k" link_new_states > /dev/null
[ ! -e "$c/abci/1.rmp" ] && [ -e "$c/abci/2.rmp" ] && ok "states of the catch-up are not linked" || bad "states of the catch-up are not linked"

# ---- item 7: detached, native in its own unit, the build next to the sync ----
d="$work/det"
node_home det
for a in "--detach" "--detach --dry-run" "--detach --preflight"; do
  out="$(T_LINUX=1 fn "$d" "main $a")"; rc=$?
  expect "$a without the yes flag is refused" 2 "$rc" "refused" "$out"
done
[ ! -e "$d/calls" ] && [ ! -e "$d/session1" ] && ok "and nothing was started or created" || bad "and nothing was started or created"
det() { T_LINUX=1 SESSION1_GRIDS=/g.json fn "$d" "$real main --detach --i-have-ahmeds-yes $1"; }
out="$(det "")"; rc=$?
expect "--detach starts a unit and returns" 0 "$rc" "systemctl is-active session1" "$out"
expect "it prints how to read the log" 0 "$rc" "tail -n 50 $d/session1/run.log" "$out"
refute "it runs no step itself" "STEP" "$out"
call="$(cat "$d/calls" 2> /dev/null)"
[ "$(grep -c systemd-run <<<"$call")" = 1 ] && ok "one unit" || bad "one unit: $call"
expect "the unit is session1" 0 0 "--unit=session1 " "$call"
expect "it runs as this user" 0 0 "--uid=$(id -u) " "$call"
expect "its log is in the session directory" 0 0 "StandardOutput=append:$d/session1/run.log" "$call"
expect "it gets the session directory and the settings" 0 0 "SESSION1_DIR=$d/session1 .*SESSION1_GRIDS=/g.json" "$call"
expect "it runs this script with the yes flag" 0 0 "host/session1.sh --i-have-ahmeds-yes\$" "$call"
rm "$d/calls"; det "--only 4" > /dev/null
expect "--only is passed on" 0 0 "--i-have-ahmeds-yes --only 4\$" "$(cat "$d/calls" 2> /dev/null)"
: > "$d/unit-broken"
out="$(det "")"; expect "a unit that does not start is reported" 2 $? "NOT STARTED" "$out"
out="$(fn "$d" "$polls"'cmd_bg visor-A "$VISOR" run-non-validator --x')"
expect "native that does not start stops the session" 3 $? "STOP CONDITION.*visor-A" "$out"
rm "$d/unit-broken" "$d/calls"

two="$wrap$polls"'record_hash() { :; }; wait_sync() { echo WAITED; }; native_pid() { echo 1; }; step2; wait; build_state; '
out="$(fn "$d" "$two")"; rc=$?
expect "step 2 starts the build and waits for the tip" 0 "$rc" "WAITED" "$out"
call="$(cat "$d/calls" 2> /dev/null)"
expect "native runs in its own unit" 0 0 "--unit=visor-A .*append:$d/session1/visor-A.log.* $d/hl-visor run-non-validator --write-order-statuses" "$call"
expect "the build runs under nice, after native started" 0 0 "^nice -n 19 cargo build --release" "$(tail -n 1 <<<"$call")"
expect "a good build is recorded" 0 "$rc" "release build: ok" "$out"
stub cargo 'echo "error: no such crate"; exit 101'
out="$(fn "$d" "$two")"; rc=$?
expect "a failed build does not stop step 2" 0 "$rc" "WAITED" "$out"
expect "it is recorded" 0 "$rc" "release build: FAILED (exit 101)" "$out"
grep -q "no such crate" "$d/session1/build.log" && ok "its output is in build.log" || bad "its output is in build.log"
rm "$d/bin/p2-node"
out="$(fn "$d" "$polls"'accept_native_times')"; expect "acceptance names the missing tool and goes on" 0 $? "not checked.*FAILED" "$out"
stub cargo 'echo "cargo $*" >> "$HOME/calls"'
mkdir -p "$d/host"; for n in capture-host.sh tune.sh; do printf '#!/bin/sh\n' > "$d/host/$n"; chmod +x "$d/host/$n"; done
rm "$d/calls"
out="$(fn "$d" "$polls"'here="$HOME/host"; step1')"; expect "step 1 runs" 0 $? "STEP 1" "$out"
refute "step 1 builds nothing: native starts first" "cargo build" "$(cat "$d/calls" 2> /dev/null)"
out="$(fn "$d" "$wrap$polls"'stop_native')"
expect "native is stopped through its unit" 0 $? "systemctl stop --no-block visor-A" "$(cat "$d/calls" 2> /dev/null)"
out="$(fn "$d" 'have_units() { false; }; preflight')"; pf_refuses "no systemd-run" "systemd-run" "$out" $?

exit "$fail"
