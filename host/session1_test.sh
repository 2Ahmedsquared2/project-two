#!/usr/bin/env bash
# Checks for host/session1.sh that need no host and no AWS: the dry run prints
# all steps with budgets, exits 0 and creates no file; a run without the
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
for n in 1 2 3 4 5 7; do
  if grep -Eq "^=== STEP $n: .*\[budget [0-9]+ min\]" <<<"$out"; then ok "step $n printed with budget"; else bad "step $n printed with budget"; fi
done
! grep -Eq 'cargo build|STEP 6|p2-node|hl-node-convert|book-check|hl-block' <<<"$out" && ok "the session builds and replays nothing" || bad "the session builds and replays nothing"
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
  HOME="$work/home" SESSION1_DIR="$work/home/session1" bash "$script" --i-have-ahmeds-yes --port-3001-closed >/dev/null 2>&1
  rc=$?
  [ "$rc" = 2 ] && [ ! -e "$work/home/session1" ] && ok "real run off Linux refused, nothing created" || bad "real run off Linux refused (got $rc)"
fi

# ---- single functions: the script is sourced (it must not run anything then),
# programs of the host are stubs on PATH, GNU-only helpers are replaced ----
stubs="$work/stubs"
mkdir "$stubs"
stub() { printf '#!/bin/sh\n%s\n' "$2" > "$stubs/$1"; chmod +x "$stubs/$1"; }
stub sudo '[ "$1" = -n ] && shift; exec "$@"'
stub timeout 'while [ "$1" = -k ]; do shift 2; done; shift; exec "$@"'
stub cargo 'exit 0'
stub timedatectl '[ "$1" = show ] && echo "${T_SYNCED:-yes}"; exit 0'
stub chronyc 'echo "System time     : ${T_OFFSET:-0.000012} seconds slow of NTP time"'
# gpg --batch --verify FILE.asc FILE: bad when the home says so; a line in calls only when a test asks for it
# A good signature also prints a GOODSIG line (not with no-goodsig) and the status line of the vendor key, or the home's own validsig file instead, or none (no-validsig).
stub gpg '[ -e "$HOME/gpg-log" ] && echo "gpg $*" >> "$HOME/calls"
for a; do sigf="$lastf"; lastf="$a"; done
[ -s "$sigf" ] && [ -s "$lastf" ] && [ ! -e "$HOME/bad-sig" ] || exit 1
echo "gpg: Good signature from test" >&2
[ -e "$HOME/no-goodsig" ] || echo "[GNUPG:] GOODSIG 0123456789ABCDEF test"
if [ -e "$HOME/validsig" ]; then cat "$HOME/validsig"; elif [ ! -e "$HOME/no-validsig" ]; then echo "[GNUPG:] VALIDSIG CF2C2EA3DC3E8F042A55FB6503254A9349F1820B 2026-12-18 1 0 4 0 22 10 00 CF2C2EA3DC3E8F042A55FB6503254A9349F1820B"; fi
exit 0'
stub uname 'if [ -n "$T_LINUX" ]; then echo Linux; else exec /usr/bin/uname "$@"; fi'
stub pgrep '[ -n "$T_PGREP" ] && exit "$T_PGREP"; [ -n "$T_RUNS" ] && [ "$2" = "$T_RUNS" ] && echo 4242 && exit 0; exit 1'
stub systemd-run 'echo "systemd-run $*" >> "$HOME/calls"; [ ! -e "$HOME/unit-broken" ]'
stub systemctl 'case "$1 $2" in # hl-visor.service, off unless a test says else
  "is-enabled hl-visor.service") echo "${T_OLD_ENABLED:-disabled}"; [ "$T_OLD_ENABLED" = enabled ]; exit ;;
  "is-active hl-visor.service") echo "${T_OLD_ACTIVE:-inactive}"; [ "$T_OLD_ACTIVE" = active ]; exit ;;
esac
if [ "$1" = is-enabled ]; then echo "${T_ENABLED:-enabled}"; [ "${T_ENABLED:-enabled}" = enabled ]; exit; fi # a read, not logged
echo "systemctl $*" >> "$HOME/calls"'
stub systemd-analyze 'case "$T_VERIFY" in
  other) echo "/lib/systemd/system/other.service:23: Unknown key name in section Service, ignoring." >&2; exit 1 ;;
  ours) echo "/lib/systemd/system/other.service:23: Unknown key name" >&2; echo "p2-s1-sudoers-rm.service: Command /usr/bin/rm is not executable" >&2; exit 1 ;;
  fail) exit 1 ;;
esac'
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
UNIT_DIR="$HOME/unit"                                   # where the boot unit is installed
RUN_DIR="$HOME/run"                                     # stands for /run
NETDEV="$HOME/netdev"                                   # stands for /proc/net/dev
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
# The folders under ~/hl/data: the fixtures take them from the script's one list. That list is held to the names a real
# host had with --batch-by-block (2026-12-19), written out here: fixtures with names of their own once hid wrong ones.
seen="replica_cmds node_raw_book_diffs_by_block node_order_statuses_by_block node_fast_block_times node_fills_by_block misc_events_by_block"
folder() { local d; d="$(fn "$work/home" "data_dir $1")" || d="$(tr ' ' '\n' <<< "$seen" | grep "$1")"; echo "$d"; } # a script without the list gets the real name
DIFFS="$(folder diffs)" STATUSES="$(folder statuses)" FILLS="$(folder fills)" MISC="$(folder misc)"
export DIFFS STATUSES FILLS MISC # for the code that fn runs
[ "$(fn "$work/home" 'echo "${DATASETS[*]#*:}"')" = "$seen" ] && ok "F1: the script's folder names are those of a real host" || bad "F1: the script's folder names are those of a real host: $(fn "$work/home" 'echo "${DATASETS[*]#*:}"')"
[ "$(cat "$script" "$here/session1_input.py" "$here/session1_post.sh" | grep -cE 'node_raw_book_diffs|node_order_statuses|node_fills|misc_events')" = 2 ] && ok "F1: and they are written in one place only" || bad "F1: and they are written in one place only"
rows="$(sed -n '/^| Data | Path |/,/^$/p' "$here/../docs/bench/SESSION1.md" | sed -n 's/^|[^|]*| `\([a-z_]*\)\/.*/\1/p' | tr '\n' ' ')"
[ "$(tr ' ' '\n' <<< "$rows" | sort | xargs)" = "$(tr ' ' '\n' <<< "$seen periodic_abci_states" | sort | xargs)" ] && ok "F1: and the page's table has the same" || bad "F1: and the page's table has the same: $rows"

node_home() { # node_home NAME : a home with the files a machine that ran native before has
  local h="$work/$1" d
  mkdir -p "$h/bin"; echo 420 > "$h/up"; printf 'USEC=%s\nMODE=poweroff\n' "$(((1800000000 + 240 * 60) * 1000000))" > "$h/scheduled" # as set at boot
  mkdir -p "$h/bin" "$h/hl/data/node_fast_block_times/hourly/20261201" "$h/hl/data/periodic_abci_states/20261201"
  for d in hl-visor hl-visor.asc visor.json override_gossip_config.json; do echo x > "$h/$d"; done
  echo "--write-order-statuses --write-raw-book-diffs --write-fills --write-misc-events --batch-by-block --replica-cmds-style <S> --serve-info --disable-output-file-buffering" > "$h/help.txt"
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
  mkdir -p "$h/unit" "$h/run" # the boot unit installed as committed, and the marker it wrote at this boot
  cp "$here/p2-s1-sudoers-rm.service" "$h/unit/" 2> /dev/null || echo "[Unit]" > "$h/unit/p2-s1-sudoers-rm.service"
  : > "$h/run/p2-s1-sudoers-rm.done"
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
out="$(fn "$work/pf" 'have_cargo() { false; }; preflight')"; expect "preflight needs no cargo: the session builds nothing" 0 $? PASSED "$out"
stub python3 'if [ -z "$T_PY" ]; then exit 127; fi; echo "$T_PY"'
out="$(fn "$work/pf" preflight)"; pf_refuses "no python3" "python3" "$out" $?
for v in 2.7 3.8 garbage; do out="$(T_PY=$v fn "$work/pf" preflight)"; pf_refuses "python3 is $v" "python3.*3.9" "$out" $?; done
for v in 3.9 3.10 4.0; do out="$(T_PY=$v fn "$work/pf" preflight)"; expect "preflight: python3 $v is enough" 0 $? "ok: python3 $v" "$out"; done
rm "$stubs/python3"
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
pf_refuses "an old timing line is not read" "lacks height, block_time or apply_duration" "$out" $rc
pf_refuses "an old state is not read" "compute-l4-snapshots" "$out" $rc
echo good > "$work/pf4/hl/data/periodic_abci_states/20261201/9000.rmp"
touch -t 202611300000 "$work/pf4/hl/data/periodic_abci_states/20261201/9000.rmp"
out="$(fn "$work/pf4" preflight)"
expect "preflight: the state before a cut-off newest one counts" 0 0 "ok: compute-l4-snapshots" "$out"
node_home pf5
rm -r "$work/pf5/hl/data" "$work/pf5/bin/p2-node" "$work/pf5/hl-node"
out="$(fn "$work/pf5" preflight)"; rc=$?
expect "preflight with no old file passes" 0 "$rc" "not checked: native-times.*step 3" "$out"
expect "preflight names the later check of the state file" 0 "$rc" "not checked: compute-l4-snapshots.*the replay" "$out"
expect "preflight names the later check of the binary" 0 "$rc" "not checked: hl-node.*step 2" "$out"
out="$(T_LINUX=1 fn "$work/pf" 'set_timer() { echo TIMER; }; step1() { echo STEP1; }; main --preflight')"
expect "--preflight alone passes" 0 $? "PREFLIGHT PASSED" "$out"
refute "--preflight alone starts no step and sets no timer" "STEP\|TIMER" "$out"
[ -e "$work/pf/session1" ] && bad "--preflight creates no session directory" || ok "--preflight creates no session directory"
HOME="$work/home" bash "$script" --preflight --dry-run >/dev/null 2>&1; rc=$?
[ "$rc" = 2 ] && ok "--preflight with --dry-run refused" || bad "--preflight with --dry-run refused (got $rc)"
out="$(HOME="$work/home" SESSION1_DIR="$work/home/session1" bash "$script" --dry-run)"
grep -A3 '^=== STEP 1' <<<"$out" | grep -q 'CHECK: preflight' && ok "preflight comes first in step 1" || bad "preflight comes first in step 1"

real='step1() { echo STEP1; }; step2() { :; }; step3() { :; }; step4() { :; }; step5() { :; }; step7() { echo STEP7; }; '
# ---- N1: 3001 answers requests that write files, so "closed" is said before anything starts ----
node_home port
for a in "" "--detach" "--only 2" "--detach --only 5"; do
  rm -f "$work/port/calls"
  out="$(T_LINUX=1 fn "$work/port" "$real"'set_timer() { echo TIMER; }; step2() { echo STEP2; }; step5() { echo STEP5; }; main --i-have-ahmeds-yes '"$a")"
  expect "a real run ($a) without --port-3001-closed is refused" 2 $? "refused.*3001.*--port-3001-closed" "$out"
  refute "and starts nothing ($a)" "TIMER\|STEP" "$out"
  [ ! -e "$work/port/calls" ] && [ ! -e "$work/port/session1" ] && ok "no unit, no file ($a)" || bad "no unit, no file ($a)"
done
out="$(T_LINUX=1 fn "$work/port" "$real"'main --i-have-ahmeds-yes --detach --only 7')"
expect "--only 7 starts no native and needs no word on 3001" 0 $? "started as the unit" "$out"

# ---- N3: the timer the machine sets at boot is seen by --preflight ----
node_home boot; rm -f "$work/boot/scheduled"
out="$(fn "$work/boot" preflight)"; pf_refuses "no power-off scheduled at boot" "power-off" "$out" $?
out="$(fn "$work/boot" 'sched 240 reboot; preflight')"; pf_refuses "a scheduled reboot" "power-off" "$out" $?
out="$(fn "$work/boot" 'sched 240; preflight')"; expect "preflight names the power-off it found" 0 $? "ok: .*power-off.*240 min after boot" "$out"
out="$(fn "$work/boot" 'sched 401; preflight')"; pf_refuses "a power-off past boot + 400" "power-off" "$out" $?

# ---- item 2: the auto-stop timer, and the session limit counted from boot ----
t="$work/tm"
node_home tm
run_main() { T_LINUX=1 fn "$t" "$real$1"; }
out="$(run_main 'at_min 7; sched 240; main --i-have-ahmeds-yes --port-3001-closed; echo "stops at $(left_min)"')"; rc=$?
expect "a real run sets the timer to 400 min after boot" 0 "$rc" "stops at 400" "$out"
[ "$(cat "$t/calls")" = "shutdown -h +393" ] && ok "one shutdown call, the old timer never cancelled first" || bad "one shutdown call: $(cat "$t/calls")"
expect "the timer is read back and logged" 0 0 "timer.*400 min after boot" "$(cat "$t/session1/steps.log" 2>/dev/null)"
out="$(run_main 'set_timer() { echo TIMER; }; step1() { echo STEP1; exit 0; }; main --i-have-ahmeds-yes --port-3001-closed')"
[ "$(grep -n TIMER <<<"$out" | cut -d: -f1)" = 1 ] && ok "the timer is the first action" || bad "the timer is the first action: $out"
out="$(run_main 'echo 421 > "$HOME/up"; main --i-have-ahmeds-yes --port-3001-closed; left_min')"
expect "a part of a minute is never rounded past 400" 0 $? "^399$" "$out"
for how in broken silent; do
  rm -rf "$t/session1" "$t/scheduled"; : > "$t/timer-$how"
  out="$(run_main 'at_min 7; main --i-have-ahmeds-yes --port-3001-closed')"; rc=$?
  expect "a timer that is $how refuses the session" 2 "$rc" "timer" "$out"
  refute "no step runs without a timer ($how)" STEP "$out"
  rm "$t/timer-$how"
done
out="$(run_main 'at_min 7; sched 240 reboot; : > "$HOME/timer-silent"; main --i-have-ahmeds-yes --port-3001-closed')"
expect "a scheduled reboot is not a power-off timer" 2 $? "timer" "$out"
mkdir -p "$t/session1"; echo 1 > "$t/session1/start_epoch"
out="$(run_main 'at_min 7; main --i-have-ahmeds-yes --only 7')"
expect "--only 7 still packs when the timer cannot be set" 0 $? "STEP7" "$out"
rm -rf "$t/session1" "$t/timer-silent"
out="$(T_LINUX=1 T_FREE=10 fn "$t" 'at_min 7; main --i-have-ahmeds-yes --port-3001-closed')"; rc=$?
expect "a refused preflight exits 2 in a real run" 2 "$rc" "PREFLIGHT FAILED" "$out"
expect "a refused session gets the short timer back" 0 0 "^240$" "$(fn "$t" left_min)"
echo x > "$t/session1/flags-A.txt"
out="$(T_LINUX=1 T_FREE=10 fn "$t" 'at_min 7; main --i-have-ahmeds-yes --port-3001-closed --only 1')"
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
out="$(fn "$t" "$stops"'at_min 329; sched 355; check_stops; left_min')"
expect "never past boot + 400" 0 $? "^400$" "$out"
out="$(fn "$t" "$stops"': > "$HOME/timer-broken"; at_min 100; rm "$SCHED_FILE"; check_stops; check_stops; check_stops; check_stops; echo FOUR; check_stops')"; rc=$?
expect "four failed re-sets warn" 3 "$rc" FOUR "$out"
expect "the fifth stops the session: no timer is an unbounded bill" 3 "$rc" "STOP CONDITION.*timer" "$out"
rm "$t/timer-broken"
out="$(fn "$t" "$stops"'sched 400; echo 1 > "$SESSION_DIR/start_epoch"; at_min 330; check_stops; echo PAST; at_min 331; check_stops')"; rc=$?
expect "330 min after boot is still inside the limit" 3 "$rc" PAST "$out"
expect "331 min after boot is over, whatever start_epoch says" 3 "$rc" "STOP CONDITION: total time 331" "$out"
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
touch -t 202611300000 "$blocks/5" "$q/hl/data/periodic_abci_states/20261201/10000.rmp"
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
    list_expected() { :; }; hash_unchanged() { :; }; link_new_states() { echo LINKED; }; snapshot_first() { :; }; snapshot_due() { :; }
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

# Round 2, N2: a slow snapshot is not a stall. The clock jumps 240 s inside the first snapshot_due; with SKIP set, the block of one poll is not written.
slow() { # slow SKIP : the poll after the slow snapshot writes no block when SKIP is 2 (a late poll), else all do
  fresh
  cap 999 999 'cnt=0; on_sleep() { cnt=$((cnt + 1)); if [ "$cnt" = '"$1"' ]; then return 0; fi
      echo "{\"height\":$(uptime_s),\"block_time\":\"$(($(uptime_s) - 1))\"}" > "$HOME/hl/data/node_fast_block_times/hourly/20261201/6"; }
    jumped=0; snapshot_due() { if [ "$jumped" = 0 ]; then jumped=1; echo $(($(uptime_s) + 240)) > "$HOME/up"; fi; }
    step4; echo DONE'
}
out="$(slow 9999)"; rc=$?
expect "a slow first snapshot does not stop capture A" 0 "$rc" "^DONE" "$out"
refute "and is not written down as a stall" "stall" "$(cat "$c/capture-A.txt")"
out="$(slow 2)"; rc=$?
expect "a slow first snapshot and one late poll do not stop capture A" 0 "$rc" "^DONE" "$out"
refute "and are not written down as a stall" "stall: no new block since" "$(cat "$c/capture-A.txt")"
fresh
out="$(cap 20 999 'step4')"; rc=$?
expect "a real stall of 5 min still stops capture A after the change" 3 "$rc" "STOP CONDITION.*no new block for 5 min" "$out"

# Round 2, N5: the state files of the last minutes are linked after the last poll of capture A.
fresh
out="$(cap 999 999 'link_new_states() { echo "LINK $(uptime_s)"; }; step4; echo "END $(uptime_s)"')"
last="$(grep '^LINK' <<<"$out" | tail -n1 | cut -d' ' -f2)"; end="$(grep '^END' <<<"$out" | cut -d' ' -f2)"
[ -n "$last" ] && [ "$last" = "$end" ] && ok "the state files of the last minutes are linked at the end of capture A" || bad "the state files of the last minutes are linked at the end of capture A (last link at $last, end at $end)"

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
  mkdir -p "$c/abci" "$c/l4" "$c/check" "$c/host-before" "$k/hl/data/replica_cmds/s/d" "$k/hl/data/$FILLS/hourly/d"
  echo old > "$k/hl/data/replica_cmds/s/d/100"; echo new > "$k/hl/data/replica_cmds/s/d/200"; echo fill > "$k/hl/data/$FILLS/hourly/d/3"
  touch -t 202612010000 "$c/start_marker"
  touch -t 202612010100 "$k/hl/data/replica_cmds/s/d/100" "$k/hl/data/node_fast_block_times/hourly/20261201/5"
  touch -t 202612010200 "$c/synced.marker" "$c/capture-A.start"
  echo s > "$c/abci/10000.rmp"; echo l > "$c/l4/seed-H0.json"; echo i > "$c/check/blocks.list"
  echo log > "$c/steps.log"; echo cpu > "$c/host-before/cpu.txt"
}
wrap='cmd_soft() { :; }; check_recording() { :; }; final_hash() { :; }; kill() { :; }; native_pid() { :; }; '
names() { /usr/bin/tar -tzf "$1" 2>&1; } # the zstd stub writes gzip
packed
out="$(fn "$k" "$wrap$clock step7")"; rc=$?
expect "step 7 packs and ends well" 0 "$rc" "SESSION OVER" "$out"
raw="$(names "$c"/out/session1-*.tar.zst)"
expect "the raw archive has the data since the tip" 0 0 "replica_cmds/s/d/200" "$raw"
expect "and the linked states" 0 0 "abci/10000.rmp" "$raw"
expect "and the snapshots" 0 0 "l4/seed-H0.json" "$raw"
refute "no catch-up output" "replica_cmds/s/d/100\|20261201/5" "$raw"
refute "nor the lists of the check" "session1/check" "$raw"
rec="$(names "$c/out/records.tgz")"
expect "records.tgz has the log" 0 0 "steps.log" "$rec"
expect "and the host record" 0 0 "host-before/cpu.txt" "$rec"
expect "D3: records.tgz has the raw archive's file list, for the check from outside" 0 0 "/data/$FILLS/hourly/d/3" "$(/usr/bin/tar -xzOf "$c/out/records.tgz" ./raw.list 2>&1)"
refute "and no raw data" "replica_cmds\|\.rmp\|check/" "$rec"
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
packed; out="$(fn "$k" "$seven step7")"
expect "records.tgz is named for the Mac, with its size" 0 0 "MANUAL.*copy records.tgz ([0-9]* bytes), and nothing else.*to the Mac" "$out"
expect "SHA256SUMS is read back against the local file" 0 0 "session1-.*/SHA256SUMS - .*| sha256sum .*sha256sum .*/out/SHA256SUMS" "$out"
refute "and not against a line it does not have" "line for SHA256SUMS" "$out"
expect "an archive is read back against its line" 0 0 "line for records.tgz in SHA256SUMS" "$out"
packed; out="$(fn "$k" "$seven MAX_TGZ_BYTES=10; step7")"; rc=$?
expect "a records.tgz over the limit is refused for the Mac, with its size" 0 "$rc" "MANUAL.*do NOT copy records.tgz to the Mac: [0-9]* bytes" "$out"
refute "and is not called ready for it" "copy records.tgz (" "$out"
[ -s "$c/out/records.tgz" ] && ok "it stays on the disk" || bad "it stays on the disk"
expect "the size is in pack.txt too" 0 0 "over the limit for the Mac" "$(cat "$c/pack.txt")"
packed; out="$(T_TAR=fail fn "$k" "$seven step7")"; expect "without a records.tgz nothing goes to the Mac" 4 $? "MANUAL.*no records.tgz.*copy nothing to the Mac" "$out"
expect "the limit is 500 MB" 0 0 "^500000000$" "$(fn "$k" 'echo "$MAX_TGZ_BYTES"')"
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
packed; mkdir -p "$k/hl/data/periodic_abci_states/d"; echo a > "$k/hl/data/periodic_abci_states/d/1.rmp"; touch -t 202612010130 "$k/hl/data/periodic_abci_states/d/1.rmp"; echo b > "$k/hl/data/periodic_abci_states/d/2.rmp"; touch -t 202612010300 "$k/hl/data/periodic_abci_states/d/2.rmp"
fn "$k" link_new_states > /dev/null
[ ! -e "$c/abci/1.rmp" ] && [ -e "$c/abci/2.rmp" ] && ok "states of the catch-up are not linked" || bad "states of the catch-up are not linked"

# Step 7 has a limit of its own, and it is enforced: what runs over is stopped.
packed; out="$(fn "$k" "$seven"'timeout() { echo "$*" >> "$HOME/limits"; case "$*" in *" tar -C "*raw.list.rel*) return 124 ;; esac; while [ "$1" = -k ]; do shift 2; done; shift; "$@"; }; step7')"
pack_fails "a raw archive that runs over its time" "ran out of time" $? "$out"
expect "the small records are packed all the same" 0 0 "steps.log" "$(names "$c/out/records.tgz")"
raw_s="$(sed -n 's/^-k [0-9]* \([0-9]*\) tar -C .*raw.list.rel.*/\1/p' "$k/limits")"
[ "${raw_s:-0}" -gt 600 ] && [ "$raw_s" -le 1500 ] && ok "the raw archive gets what is left of 30 min less 5 ($raw_s s)" || bad "the raw archive gets what is left of 30 min less 5 (${raw_s:-no limit})"
rm "$k/limits"; packed; fn "$k" "$seven"'timeout() { echo "$*" >> "$HOME/limits"; while [ "$1" = -k ]; do shift 2; done; shift; "$@"; }; step7' > /dev/null
[ "$(grep -c -E 'tar -C|-q -t|-q -dc|sha256sum' "$k/limits")" = 8 ] && ok "every long command of the pack has a limit" || bad "every long command of the pack has a limit"
packed; out="$(fn "$k" "$seven"'native_pid() { uptime_s > /dev/null; echo $((600 + 1801)) > "$HOME/up"; }; step7')"
expect "with no time left nothing long is started" 4 $? "no time left in step 7 for: tar" "$out"
# All limits together end before the machine powers itself off.
out="$(fn "$k" 'echo "$((B1 + SYNC_STOP_MIN + 2 + B3 + CAPTURE_A_MIN + 4 + STOP_WAIT_S / 60 + 2 + 15 + TEST_A_RECORD_MIN)) $TOTAL_STOP_MIN $PACK_STOP_MIN $UPLOAD_MIN $AUTO_STOP_MIN"')"
read -r s15 tot pk up auto <<<"$out"
[ "$s15" -le "$tot" ] && ok "steps 1 to 5 at their limits ($s15 min) fit $tot min" || bad "steps 1 to 5 at their limits fit ($out)"
[ $((tot + pk + up + 10)) -le "$auto" ] && ok "with the pack ($pk) and the upload ($up) 10 min are spare before $auto" || bad "all limits fit the power-off ($out)"

# ---- item 7: detached, native in its own unit ----
d="$work/det"
node_home det
for a in "--detach" "--detach --dry-run" "--detach --preflight"; do
  out="$(T_LINUX=1 fn "$d" "main $a")"; rc=$?
  expect "$a without the yes flag is refused" 2 "$rc" "refused" "$out"
done
[ ! -e "$d/calls" ] && [ ! -e "$d/session1" ] && ok "and nothing was started or created" || bad "and nothing was started or created"
det() { T_LINUX=1 SESSION1_VISOR=/v fn "$d" "$real main --detach --i-have-ahmeds-yes --port-3001-closed $1"; }
out="$(det "")"; rc=$?
expect "--detach starts a unit and returns" 0 "$rc" "systemctl is-active session1" "$out"
expect "it prints how to read the log" 0 "$rc" "tail -n 50 $d/session1/run.log" "$out"
refute "it runs no step itself" "STEP" "$out"
call="$(cat "$d/calls" 2> /dev/null)"
[ "$(grep -c systemd-run <<<"$call")" = 1 ] && ok "one unit" || bad "one unit: $call"
expect "the unit is session1" 0 0 "--unit=session1 " "$call"
expect "it runs as this user" 0 0 "--uid=$(id -u) " "$call"
expect "its log is in the session directory" 0 0 "StandardOutput=append:$d/session1/run.log" "$call"
expect "it gets the session directory and the settings" 0 0 "SESSION1_DIR=$d/session1 .*SESSION1_VISOR=/v" "$call"
expect "it runs this script with the yes flag" 0 0 "host/session1.sh --i-have-ahmeds-yes --port-3001-closed\$" "$call"
rm "$d/calls"; det "--only 4" > /dev/null
expect "--only is passed on" 0 0 "--i-have-ahmeds-yes --port-3001-closed --only 4\$" "$(cat "$d/calls" 2> /dev/null)"
: > "$d/unit-broken"
out="$(det "")"; expect "a unit that does not start is reported" 2 $? "NOT STARTED" "$out"
out="$(fn "$d" "$polls"'cmd_bg visor-A "$VISOR" run-non-validator --x')"
expect "native that does not start stops the session" 3 $? "STOP CONDITION.*visor-A" "$out"
rm "$d/unit-broken" "$d/calls"

two="$wrap$polls"'record_hash() { :; }; wait_sync() { echo WAITED; }; native_pid() { echo 1; }; step2; '
out="$(fn "$d" "$two")"; rc=$?
expect "step 2 waits for the tip" 0 "$rc" "WAITED" "$out"
call="$(cat "$d/calls" 2> /dev/null)"
expect "native runs in its own unit" 0 0 "--unit=visor-A .*append:$d/session1/visor-A.log.* $d/hl-visor run-non-validator --write-order-statuses" "$call"
refute "step 2 builds nothing" "cargo build" "$call"
stub cargo 'echo "cargo $*" >> "$HOME/calls"'
mkdir -p "$d/host"; for n in capture-host.sh tune.sh; do printf '#!/bin/sh\n' > "$d/host/$n"; chmod +x "$d/host/$n"; done
cp "$here/p2-s1-sudoers-rm.service" "$d/host/"
rm "$d/calls"
out="$(fn "$d" "$polls"'here="$HOME/host"; UPLOAD_UNCHECKED=1; step1')"; expect "step 1 runs" 0 $? "STEP 1" "$out"
refute "step 1 builds nothing" "cargo build" "$(cat "$d/calls" 2> /dev/null)"
out="$(fn "$d" "$wrap$polls"'stop_native')"
expect "native is stopped through its unit" 0 $? "systemctl stop --no-block visor-A" "$(cat "$d/calls" 2> /dev/null)"
out="$(fn "$d" 'have_units() { false; }; preflight')"; pf_refuses "no systemd-run" "systemd-run" "$out" $?

# ---- item 8: no block times yet is not the same as no block applied ----
refute "set A and B flush each line" "missing" "$(fn "$p" 'for f in "${FLAGS_A[*]}" "${FLAGS_B[*]}"; do case "$f" in *--disable-output-file-buffering*) ;; *) echo missing ;; esac; done')"
mkdir -p "$q/hl/data/replica_cmds/s/d"
echo old > "$q/hl/data/replica_cmds/s/d/900"; touch -t 202611300000 "$q/hl/data/replica_cmds/s/d/900"
signs() { # signs DIR HEIGHT : no block times; one file HEIGHT appears in DIR after 10 min
  rm -f "$q/hl/data/replica_cmds/s/d/"[1-8]* "$q/hl/data/periodic_abci_states/20261201/"[1-9]*
  sync "FIRST=99999; on_sleep() { if ((\$(uptime_s) > 1200)); then echo x > \"\$HOME/hl/data/$1/$2\"; fi; };"
}
out="$(signs replica_cmds/s/d 1000)"; rc=$?
expect "a new replica_cmds height is progress: the 120 min limit decides" 3 "$rc" "STOP CONDITION.*within 120 min" "$out"
expect "the log says that the speed cannot be projected" 0 0 "cannot be projected" "$(cat "$q/session1/sync-time.txt")"
[ "$(grep -c "cannot be projected" "$q/session1/sync-time.txt")" = 1 ] && ok "once" || bad "once"
out="$(signs periodic_abci_states/20261201 1000.rmp)"; expect "a new state height is progress too" 3 $? "STOP CONDITION.*within 120 min" "$out"
out="$(signs replica_cmds/s/d 800)"; expect "a height under the old one is not" 3 $? "STOP CONDITION.*no block.*15 min" "$out"
rm -f "$q/hl/data/replica_cmds/s/d/800" "$q/hl/data/periodic_abci_states/20261201/1000.rmp"

# ---- item 9: book snapshots in capture A ----
s="$work/snap"; node_home snap
# $HOME/snap: ok, cut (no end), fail. The height is the clock times 10: 10 blocks a second.
stub curl 'case "$*" in *fileSnapshot*) ;; *) exit 7 ;; esac
echo "$*" >> "$HOME/calls"
[ "$(cat "$HOME/snap")" = fail ] && exit 28
o="$(printf "%s" "$*" | sed "s/.*\"outPath\":\"\([^\"]*\)\".*/\1/")"
e="]"; [ "$(cat "$HOME/snap")" = cut ] && e=""
echo "[$(($(cat "$HOME/up") * $(cat "$HOME/rate"))),[]$e" > "$o"'
snaps() { # snaps MODE CODE : the clock gives 10 blocks a second unless a test writes a rate file
  rm -rf "$s/session1" "$s/calls"; mkdir "$s/session1"; echo "$1" > "$s/snap"; echo "${RATE:-10}" > "$s/rate"
  fn "$s" "$polls"'last_height() { echo $(($(uptime_s) * $(cat "$HOME/rate"))); }; block_ms() { echo $((($(now_ms) - 1000))); }
    list_expected() { :; }; hash_unchanged() { :; }; link_new_states() { :; }; '"$2"
}
out="$(snaps ok 'step4; echo "DONE at $(($(uptime_s) / 60 - 10)) min"; cat "$SESSION_DIR/l4/PAIR"; ls "$SESSION_DIR/l4"')"; rc=$?
expect "the capture still ends at 120 min" 0 "$rc" "DONE at 12[01] min" "$out"
expect "the pair is 20,100 blocks apart (20,000 counted after 100 of warm-up), taken within a minute of it" 0 "$rc" "^6000 26[1-7][0-9][0-9]\$" "$out"
refute "and it is not cut short" "short" "$(cat "$s/session1/snapshots.txt")"
expect "snapshots.txt says how many blocks the pair holds" 0 0 "pair: 20[1-9][0-9][0-9] blocks.*reached" "$(cat "$s/session1/snapshots.txt")"
expect "one about 10,000 blocks later" 0 "$rc" "^later-1[67][0-9]*.json" "$out"
expect "one near the end" 0 "$rc" "^end-7[4-8][0-9]*.json" "$out"
[ "$(grep -c fileSnapshot "$s/calls")" = 5 ] && ok "five requests" || bad "five requests: $(grep -c fileSnapshot "$s/calls")"
[ "$(grep -c '"includeTriggerOrders":true' "$s/calls")" = 1 ] && [ "$(grep -c '"includeTriggerOrders":false' "$s/calls")" = 4 ] && ok "one of them with trigger orders" || bad "one of them with trigger orders"
expect "it has its own file" 0 "$rc" "^triggers-6000.json" "$out"
expect "users and height are asked for" 0 0 '"includeUsers":true.*"includeHeightInOutput":true' "$(cat "$s/calls")"
[ "$(grep -c 'wall_ms' "$s/session1/snapshots.txt")" = 5 ] && ok "the wall time of each is kept" || bad "the wall time of each is kept"
for m in cut fail; do
  out="$(snaps $m 'step4; echo "DONE"; ls "$SESSION_DIR/l4"')"; rc=$?
  expect "a snapshot that is $m does not stop the capture" 0 "$rc" "^DONE" "$out"
  refute "and gives no pair ($m)" "^PAIR" "$out"
  expect "it is recorded ($m)" 0 0 "start FAILED" "$(cat "$s/session1/snapshots.txt")"
done
# A slow chain: capture A ends before 20,100 blocks. The second snapshot is then taken at the end.
out="$(RATE=2 snaps ok 'step4; echo "DONE at $(($(uptime_s) / 60 - 10)) min"; cat "$SESSION_DIR/l4/PAIR"')"; rc=$?
expect "a slow chain: the capture still ends at 120 min" 0 "$rc" "DONE at 12[01] min" "$out"
expect "and the second snapshot is taken at the end, with fewer blocks" 0 "$rc" "^1200 15[0-9][0-9][0-9]\$" "$out"
expect "snapshots.txt says how many blocks and why" 0 0 "pair: 14[0-9][0-9][0-9] blocks, fewer than the 20100 wanted: capture A ended first" "$(cat "$s/session1/snapshots.txt")"
# The second snapshot fails: no pair, recorded, nothing stops.
out="$(snaps ok 'curl() { case "$*" in *second.part*) return 28 ;; esac; command curl "$@"; }; step4; echo "DONE"; ls "$SESSION_DIR/l4"')"; rc=$?
expect "a failed second snapshot does not stop the capture" 0 "$rc" "^DONE" "$out"
refute "and gives no pair" "^PAIR" "$out"
expect "it is recorded" 0 0 "second FAILED" "$(cat "$s/session1/snapshots.txt")"
# Round 2, N1: the second snapshot is asked for again: native busy for the first two polls still gives the pair (the old script tried twice, at two polls in a row, and gave up). Round 3, S1: asked again at the next poll, not after a pause (a pause used up the blocks that were left); the pause is only for a native that writes no block, tested in the S1 section.
out="$(snaps ok 'curl() { case "$*" in *second.part*) if (($(uptime_s) < 2760)); then return 28; fi ;; esac; command curl "$@"; }; step4; echo "DONE"; cat "$SESSION_DIR/l4/PAIR"')"; rc=$?
expect "a second snapshot that fails at the first two polls is asked for again at the next poll, and the pair is made" 0 "$rc" "^6000 27[0-9][0-9][0-9]\$" "$out"
n="$(grep -c 'second FAILED' "$s/session1/snapshots.txt")"; [ "$n" = 2 ] && ok "asked again at every poll: two failures before it came" || bad "asked again at every poll: $n failures, wanted 2"
out="$(snaps ok 'curl() { case "$*" in *second.part*) return 28 ;; esac; command curl "$@"; }; step4; echo "DONE"')"
n="$(grep -c 'second FAILED' "$s/session1/snapshots.txt")"; [ "$n" -ge 8 ] && [ "$n" -le 10 ] && ok "a second that never comes is asked at every poll until the longest window is used up ($n tries)" || bad "a second that never comes is asked at every poll until the longest window is used up ($n tries, wanted 8 to 10)"
# A second run of step 4 keeps the first snapshot: it is not taken again and the pair starts from its height.
out="$(snaps ok 'step4; rm "$SESSION_DIR/l4/PAIR" "$SESSION_DIR/l4"/second-*.json "$SESSION_DIR/l4"/later-*.json "$SESSION_DIR/l4"/end-*.json; SNAP_SECOND=0 SNAP_SECOND_NEXT=0 SNAP_SECOND_OVER=0; step4; echo AGAIN; cat "$SESSION_DIR/l4/PAIR"; ls "$SESSION_DIR/l4"')"; rc=$?
expect "a second run of step 4 keeps the first snapshot's height as the start of the pair" 0 "$rc" "^6000 78[0-9][0-9][0-9]\$" "$out"
[ "$(grep -c '^start height' "$s/session1/snapshots.txt")" = 1 ] && ok "and takes the first snapshot once" || bad "and takes the first snapshot once"
[ "$(grep -c 'start-' <<<"$out")" = 1 ] && ok "one start file" || bad "one start file"

# ---- item 10: the window is exactly H0 < h <= H1 ----
w="$work/cut"; mkdir "$w"
lines() { # lines FROM TO : blocks.jsonl, diffs.jsonl, statuses and times with one line per height
  local h t; : > "$w/b"; : > "$w/d"; : > "$w/t"
  for ((h = $1; h <= $2; h++)); do t="2026-12-01T00:00:$h.123456"
    echo "{\"abci_block\":{\"time\":\"${t}789\",\"round\":1},\"resps\":{}}" >> "$w/b"
    echo "{\"local_time\":\"x\",\"block_time\":\"$t\",\"block_number\":$h,\"events\":[]}" >> "$w/d"
    echo "{\"height\":$h,\"block_time\":\"$t\",\"apply_duration\":0.01}" >> "$w/t"; done
  echo "$w/b" > "$w/blocks.list"; echo "$w/d" > "$w/diffs.list"; cp "$w/diffs.list" "$w/statuses.list"; echo "$w/t" > "$w/times.list"
}
cut_it() { rm -rf "$w/out"; mkdir "$w/out"; python3 -I "$here/session1_input.py" cut --h0 "$1" --h1 "$2" --lists "$w" --out "$w/out" 2>&1; }
n() { wc -l < "$w/out/$1" 2> /dev/null | tr -d ' '; }
lines 10 30
out="$(cut_it 14 20)"; expect "a good window is cut" 0 $? "6 blocks" "$out"
[ "$(n blocks.jsonl) $(n diffs.jsonl) $(n statuses.jsonl) $(n times.jsonl)" = "6 6 6 6" ] && ok "six lines in each file" || bad "six lines in each file"
expect "it starts at H0+1" 0 0 ":15.123" "$(head -n 1 "$w/out/blocks.jsonl" 2> /dev/null)"
expect "it ends at H1" 0 0 ":20.123" "$(tail -n 1 "$w/out/blocks.jsonl" 2> /dev/null)"
cut_bad() { out="$(cut_it 14 20)"; expect "refused: $1" 1 $? "$2" "$out"; [ ! -s "$w/out/blocks.jsonl" ] && ok "no input is left: $1" || bad "no input is left: $1"; }
drop() { grep -v "$2" "$w/$1" > "$w/x"; mv "$w/x" "$w/$1"; }
lines 10 30; drop d ":17.123"; cut_bad "a gap in the diffs" "17"
lines 10 30; drop b ":17.123"; cut_bad "a gap in the blocks" "17"
# A restarted native writes heights again. Two records are equal when the block and its diffs are: then it is
# taken once. local_time and native's measured times are no state. A height recorded twice has no native sample
# (its line is not in times.jsonl); the time written first is kept in measured-twice.jsonl. Another block, or
# other diffs, is refused: nothing here picks one of the two.
heights() { grep -o '"height":[0-9]*' "$w/out/$1" 2> /dev/null | cut -d: -f2 | tr '\n' ' '; }
again() { # again FILE SED-EXPR [FROM-TO] : the lines of these seconds once more, in a second file as after a restart
  sed -n "/:${3:-17}\\.123/p" "$w/$1" | sed "$2" > "$w/$1-2"
  case "$1" in s) echo "$w/s-2" >> "$w/statuses.list" ;; b) echo "$w/b-2" >> "$w/blocks.list" ;; d) echo "$w/d-2" >> "$w/diffs.list" ;; t) echo "$w/t-2" >> "$w/times.list" ;; esac
}
once() { # once NAME TEXT TWICE : TWICE, the heights without a native sample
  local left want=""; for left in 15 16 17 18 19 20; do case " $3 " in *" $left "*) ;; *) want="$want$left " ;; esac; done
  out="$(cut_it 14 20)"; expect "$1" 0 $? "$2" "$out"
  [ "$(n blocks.jsonl) $(n diffs.jsonl) $(n statuses.jsonl)" = "6 6 6" ] && ok "six lines each: $1" || bad "six lines each: $1"
  [ "$(heights times.jsonl)" = "$want" ] && ok "native samples of the others only: $1" || bad "native samples of the others only: $1 ($(heights times.jsonl))"
  [ "$(heights measured-twice.jsonl)" = "${3:+$3 }" ] && ok "the rest is kept aside: $1" || bad "the rest is kept aside: $1 ($(heights measured-twice.jsonl))"
  [ "$(grep -o '"block_number":[0-9]*' "$w/out/diffs.jsonl" | cut -d: -f2 | tr '\n' ' ')" = "15 16 17 18 19 20 " ] && ok "in order: $1" || bad "in order: $1"
}
lines 10 30; again d 's/"x"/"y"/'; once "a height twice in the diffs, equal but for local_time" "diffs: .*written twice, equal, taken once: 17" 17
lines 10 30; again b ''; once "a block twice, equal" "blocks: .*written twice, equal, taken once: 17" 17
lines 10 30; again t ''; once "block times twice, equal" "measured twice, left out of native's speed figures: 17$" 17
lines 10 30; again t 's/0\.01/0.02/'; once "block times twice, native took another time" "measured twice, left out of native's speed figures: 17$" 17
expect "the time written first is the one kept" 0 0 '"height":17,.*"apply_duration":0.01}' "$(cat "$w/out/measured-twice.jsonl" 2> /dev/null)"
lines 10 30; again b '' '1[78]'; again d 's/"x"/"y"/' '1[78]'; again t 's/0\.01/0.02/' '1[78]'; once "a restart: everything twice, another time" "measured twice, left out of native's speed figures: 17-18$" "17 18"
lines 10 30; cp "$w/d" "$w/s"; echo "$w/s" > "$w/statuses.list"; again s 's/\[\]/[1]/'; once "order statuses twice, different, refuse nothing" "statuses: .*written twice, different, the first taken: 17" 17
expect "the statuses written first are the ones taken" 0 0 '"block_number":17,"events":\[\]}' "$(cat "$w/out/statuses.jsonl")"
lines 10 30; again t ''; again d 's/\[\]/[1]/'; cut_bad "diffs different, with the times twice" "diffs: .*WRITTEN TWICE, DIFFERENT, both kept: 17"
lines 10 30; again d 's/\[\]/[1]/'; cut_bad "a height twice in the diffs, different" "diffs: .*WRITTEN TWICE, DIFFERENT, both kept: 17"
lines 10 30; again b 's/{}}/{"a":1}}/'; cut_bad "a block twice, different" "blocks: .*WRITTEN TWICE, DIFFERENT, both kept: 17"
lines 10 30; for f in b d t; do again "$f" '' '2[1-5]'; done; once "heights twice after the window are not its matter" "diffs: 6 of 6 heights$" ""
refute "and nothing is called measured twice" "measured twice" "$out"
lines 10 30; for f in b d t; do { grep -v ":16.123" "$w/$f"; grep ":16.123" "$w/$f"; } > "$w/x"; mv "$w/x" "$w/$f"; done; once "a height out of order" "diffs: .*out of order: 16" ""
lines 10 19; cut_bad "the last height is missing" "20"
lines 10 30; echo '{"abci_block":{"ti' >> "$w/b"; out="$(cut_it 14 20)"; expect "a half line at the end of a file is left out" 0 $? "6 blocks" "$out"
# 20,000 blocks do not fit in memory as lines: the cut holds the position of each line, not the line.
# 400 blocks of 40 KB (blocks and diffs, 32 MB in all): the peak must stay far under that.
m="$work/cutmem"; mkdir "$m"
peak="$(python3 -I -c '
import sys, tracemalloc
sys.path.insert(0, sys.argv[1])
from pathlib import Path
import session1_input as si
d = Path(sys.argv[2])
pad = "x" * 20000
b = open(d / "b", "w"); f = open(d / "d", "w")
for h in range(1, 401):
    t = f"2026-12-01T00:00:00.{h:03d}000"
    b.write("{\"abci_block\":{\"time\":\"" + t + "789\",\"round\":1},\"pad\":\"" + pad + "\"}\n")
    f.write("{\"block_time\":\"" + t + "\",\"block_number\":" + str(h) + ",\"pad\":\"" + pad + "\"}\n")
b.close(); f.close()
(d / "blocks.list").write_text(str(d / "b") + "\n")
(d / "diffs.list").write_text(str(d / "d") + "\n")
(d / "statuses.list").write_text(str(d / "d") + "\n")
(d / "times.list").write_text(str(d / "t") + "\n")
(d / "t").write_text("")
(d / "out").mkdir()
tracemalloc.start()
si.cut(0, 400, d, d / "out")
print(tracemalloc.get_traced_memory()[1])
' "$here" "$m")"
[ "$(wc -l < "$m/out/blocks.jsonl" | tr -d ' ')" = 400 ] && ok "the streamed cut still writes all 400 blocks" || bad "the streamed cut writes all 400 blocks"
[ -n "$peak" ] && [ "$peak" -lt 4000000 ] && ok "the cut's peak memory is $peak bytes, not the 32 MB of the window" || bad "the cut's peak memory is ${peak:-unknown} bytes (window 32 MB)"

# ---- item 11: the replay calls the final tools, and one that fails does not stop the others ----
g="$work/six"
tool() { printf '#!/bin/sh\necho "%s $*" >> "$HOME/calls"\n%s\n' "$1" "$2" > "$g/bin/$1"; chmod +x "$g/bin/$1"; }
converts() { # converts MISMATCHES OUT_OF_RANGE GAPS : a good run, with the stats hl-node-convert prints
  printf 'for a; do o="$a"; done; echo data > "$o"; printf "{\\n  \\"gap_blocks\\": %s,\\n  \\"orig_sz_mismatches\\": %s,\\n  \\"unknown_coin_diffs\\": 41,\\n  \\"checks_out_of_range\\": %s,\\n  \\"examples\\": []\\n}\\n"' "$3" "$1" "$2"
}
six() { # six CODE
  rm -rf "$g"; node_home six; mkdir -p "$g/session1/abci" "$g/session1/l4" "$g/hl/data/replica_cmds/s/d" "$g/hl/data/$DIFFS/hourly/d" "$g/hl/data/$STATUSES/hourly/d"
  touch -t 202612010100 "$g/session1/synced.marker" "$g/session1/capture-A.start"
  echo "14 20" > "$g/session1/l4/PAIR"; echo "[14,[]]" > "$g/session1/l4/start-14.json"; echo "[20,[]]" > "$g/session1/l4/second-20.json"
  cp "$g/hl-node" "$g/session1/hl-node.bin"; shasum -a 256 "$g/hl-node" > "$g/session1/binary-hash.txt"; echo good > "$g/session1/abci/10000.rmp"
  lines 10 30
  cp "$w/b" "$g/hl/data/replica_cmds/s/d/10"; cp "$w/d" "$g/hl/data/$DIFFS/hourly/d/0"; cp "$w/d" "$g/hl/data/$STATUSES/hourly/d/0"; cp "$w/t" "$g/hl/data/node_fast_block_times/hourly/20261201/5"
  echo '{"universe":[{"name":"A"},{"name":"B"}]}' > "$g/session1/info-meta.json"
  echo '{"universe":[{"name":"X"}],"tokens":[]}' > "$g/session1/info-spotMeta.json"
  echo '[null,{"name":"dexa"},{"name":"dexb"}]' > "$g/session1/info-perpDexs.json"
  echo '{"universe":[]}' > "$g/session1/info-meta-dexa.json"; cp "$g/session1/info-meta-dexa.json" "$g/session1/info-meta-dexb.json"
  for n in p2-node book-check hl-block; do tool "$n" "exit 0"; done
  tool hl-node-convert "$(converts 0 0 0)"
  T_LINUX=1 fn "$g" "$polls$1 build_input; run_tools; echo WENT-ON failed=\$TOOLS_FAILED"
}
logged_timeout='echo "timeout $*" >> "$HOME/calls"; while case "$1" in -k | -s) ;; *) false ;; esac; do shift 2; done; shift; exec "$@"'
stub timeout "$logged_timeout"
stub systemd-run 'echo "systemd-run $*" >> "$HOME/calls"; [ -e "$HOME/unit-broken" ] && exit 1
case "$*" in *--scope*) while [ "$1" != -- ]; do shift; done; shift; exec "$@" ;; esac'
out="$(six "")"; rc=$?; call="$(cat "$g/calls")"; S="$g/session1"
expect "the tools run, none fails" 0 "$rc" "WENT-ON failed=0" "$out"
expect "grids from the info answers" 0 0 "^p2-node grids --meta $S/info-meta.json --spot-meta $S/info-spotMeta.json --perp-dexs $S/info-perpDexs.json --dex-meta dexa=$S/info-meta-dexa.json,dexb=$S/info-meta-dexb.json --out $S/grids.json\$" "$call"
expect "the replay is seeded, checked, paced and next to native" 0 0 "^p2-node replay .*--snapshot-height 14 --engine hl-exec --grids $S/grids.json --seed-snapshot $S/l4/start-14.json --end-snapshot $S/l4/second-20.json .*--paced sleep --native-times $S/input/times.jsonl" "$call"
expect "convert has seed and check" 0 0 "^hl-node-convert --meta $S/meta.json .*--seed $S/l4/start-14.json --check $S/l4/second-20.json" "$call"
expect "book-check: 3 coins times 1 check snapshot" 0 0 "^book-check $S/input/node.jsonl --candidate hl-exec --expect-books 3\$" "$call"
[ "$(grep -c '^timeout -k' <<<"$call")" -ge 7 ] && ok "every tool has a timeout" || bad "every tool has a timeout"
refute "and a memory cap" "nocap" "$(grep '^systemd-run' <<<"$call" | grep -v 'MemoryMax=4904M.*MemorySwapMax=0' | sed 's/^/nocap /')"
[ "$(grep -c '^systemd-run.*--scope' <<<"$call")" -ge 7 ] && ok "each in its own scope" || bad "each in its own scope"
# The paced pass sleeps to native's block times: about 0.07 s a block, for the longest window the script accepts.
maxb="$(fn "$g" 'echo "$REPLAY_MAX_BLOCKS"')"; tr_="$(sed -n 's/^timeout -k [0-9]* \([0-9]*\) \(.*\/\)\{0,1\}p2-node replay .*/\1/p' <<<"$call")"
[ -n "$tr_" ] && [ "$tr_" -ge $((maxb * 70 / 1000 * 3 / 2)) ] && ok "the replay's time limit ($tr_ s) is 1.5 times the paced pass of the longest window ($maxb blocks at 0.07 s)" || bad "the replay's time limit ($tr_ s) against $maxb blocks"
expect "the log says how many blocks the window has and that it is short of the wanted ones" 0 0 "window: 6 blocks.*fewer than the 20100 wanted" "$(cat "$S/replay.log")"
# Diffs of builder dex coins are always there, and --strict fails on the first one, with or without --coin.
refute "convert runs without --strict: builder dex coins would always fail it" "^hl-node-convert.* --strict" "$call"
refute "and gaps stay an error" "^hl-node-convert.* --allow-gaps" "$call"
expect "the coins it left out are counted in the records" 0 0 "convert.*41 diffs.*not in meta.json" "$(cat "$S/replay.log")"
no_check() { # no_check NAME CONVERT-BODY : no book-check after this convert, though an older node.jsonl is there
  B="$2" six 'mkdir -p "$SESSION_DIR/input"; echo old > "$SESSION_DIR/input/node.jsonl"; echo old > "$SESSION_DIR/node.jsonl"; printf "#!/bin/sh\n%s\n" "$B" > "$BIN/hl-node-convert";' > "$work/o"
  expect "$1: the rest goes on, and it counts as failed" 0 $? "WENT-ON failed=1" "$(cat "$work/o")"
  refute "$1: no book-check" "^book-check" "$(cat "$g/calls")"
  expect "$1: the reason is recorded" 0 0 "book-check: not run" "$(cat "$S/replay.log")"
  grep -q "^hl-block census" "$g/calls" && ok "$1: the census still runs" || bad "$1: the census still runs"
  [ ! -s "$S/input/node.jsonl" ] || [ "$(cat "$S/input/node.jsonl")" != old ] && ok "$1: no older output is left" || bad "$1: no older output is left"
}
no_check "convert exits 1" "exit 1"
no_check "convert exits 2" "exit 2"
no_check "convert is killed half way" 'for a; do o="$a"; done; echo half > "$o"; exit 137'
no_check "a size differs from the tracked one" "$(converts 1 0 0)"
no_check "the check snapshot is outside the window" "$(converts 0 1 0)"
no_check "a gap was filled" "$(converts 0 0 1)"
no_check "convert prints no stats" "exit 0"
out="$(six 'timeout_broken=1; tool_fails() { for n in p2-node hl-node-convert book-check hl-block; do printf "#!/bin/sh\nexit 137\n" > "$BIN/$n"; done; }; tool_fails;')"
expect "killed tools stop nothing" 0 $? "WENT-ON failed=1" "$out"
expect "they are recorded" 0 0 "replay: exit 137" "$(cat "$S/replay.log")"
out="$(six 'rm "$SESSION_DIR/l4/PAIR";')"; expect "no pair: nothing to replay, a failure" 0 $? "WENT-ON failed=1" "$out"
expect "and the reason is recorded" 0 0 "no snapshot pair" "$(cat "$S/replay.log")"
out="$(six 'echo "14 30000" > "$SESSION_DIR/l4/PAIR";')"; expect "a window longer than the replay's time limit allows is not replayed" 0 $? "WENT-ON" "$out"
expect "and that is recorded" 0 0 "29986 blocks" "$(cat "$S/replay.log")"
refute "no tool ran on it" "^p2-node replay" "$(cat "$g/calls")"
twice='d2="$HL_HOME/data/$DIFFS/hourly/d"; t2="$HL_HOME/data/node_fast_block_times/hourly/20261201"; grep ":17.123" "$d2/0" | sed "$E" > "$d2/1"; grep ":17.123" "$t2/5" | sed "s/0\.01/0.02/" > "$t2/6";'
out="$(E='s/"x"/"y"/' six "$twice")"; expect "a height recorded twice: the window is replayed" 0 $? "WENT-ON failed=0" "$out"
expect "the log lists it as measured twice" 0 0 "measured twice, left out of native's speed figures: 17$" "$(cat "$S/replay.log")"
expect "the replay ran" 0 0 "^p2-node replay" "$(cat "$g/calls")"
out="$(E='s/\[\]/[1]/' six "$twice")"; expect "with other diffs it is not replayed" 0 $? "WENT-ON failed=1" "$out"
refute "no tool ran on other diffs" "^p2-node replay" "$(cat "$g/calls")"
out="$(six 'avail_mb() { echo 4500; };')"; expect "no memory to spare: no tool runs" 0 0 "not run.*memory" "$(cat "$S/replay.log")"

# The flags the script passes are flags of the tools, when this repo has those tools.
src="$here/../crates"
flags() { # flags TOOL FILE FIRST-WORDS
  if [ ! -f "$src/$2" ] || { [ "$1" = p2-node ] && ! grep -q '"--paced"' "$src/$2"; }; then echo "skip flags of $1: its final source is not on this branch"; return; fi
  local f
  for f in $(grep "^$1 " <<<"$call" | grep -oE ' --[a-z0-9-]+' | sort -u); do
    if grep -q -- "\"$f\"" "$src/$2"; then ok "$1 has $f"; else bad "$1 has no $f"; fi
  done
}
src="${SESSION1_TOOLS_SRC:-$src}"
flags p2-node p2-node/src/main.rs; flags hl-node-convert hl-node-convert/src/main.rs
flags hl-block hl-block/src/main.rs
if grep -q -- '"--expect-books"' "$src/book-check/src/main.rs" 2> /dev/null; then flags book-check book-check/src/main.rs; else echo "skip flags of book-check: its final source is not on this branch"; fi

# ---- item 13: the recording, item by item, and a replay from the packed files ----
r="$work/rec"; S="$r/session1"
recording() { # a session of 6 blocks with everything; what a test removes after it is missing
  rm -rf "$r"; node_home rec; lines 10 30
  mkdir -p "$S/l4" "$S/abci"; for n in replica_cmds/s/d $DIFFS/hourly/d $STATUSES/hourly/d $FILLS/hourly/d $MISC/hourly/d; do mkdir -p "$r/hl/data/$n"; done
  touch -t 202612010100 "$S/synced.marker" "$S/capture-A.start"
  cp "$w/b" "$r/hl/data/replica_cmds/s/d/10"; cp "$w/t" "$r/hl/data/node_fast_block_times/hourly/20261201/5"
  for n in $DIFFS $STATUSES $FILLS $MISC; do cp "$w/d" "$r/hl/data/$n/hourly/d/0"; done
  echo 14 > "$S/l4/START"; echo "14 20" > "$S/l4/PAIR"; for n in start-14 second-20 triggers-15; do echo "[14,[]]" > "$S/l4/$n.json"; done
  echo good > "$S/abci/10.rmp"; echo good > "$S/abci/20.rmp"
  for n in meta meta-dexa; do echo '{"universe":[{"name":"A"}],"marginTables":[]}' > "$S/info-$n.json"; done
  echo '{"universe":[],"tokens":[]}' > "$S/info-spotMeta.json"; echo '[null,{"name":"dexa"}]' > "$S/info-perpDexs.json"; echo '{"meta":{},"spotMeta":{}}' > "$S/meta.json"
  for n in metaAndAssetCtxs metaAndAssetCtxs-dexa perpsAtOpenInterestCap perpsAtOpenInterestCap-dexa; do echo '[]' > "$S/info-$n.json"; done
  for n in clearinghouseState spotClearinghouseState userAbstraction userRateLimit userFees; do echo '{"user":"u","answer":{}}' > "$S/users-$n.jsonl"; done
  echo flags > "$S/flags-A.txt"; echo "$r/hl-node" > "$S/hl-node.path"; shasum -a 256 "$r/hl-node" > "$S/binary-hash.txt"
}
rec7="$clock"'REPLAY_BLOCKS=6; cmd_soft() { :; }; kill() { :; }; native_pid() { :; }; step7'
recording; out="$(fn "$r" "$rec7")"; rc=$?
expect "a whole recording ends well" 0 "$rc" "^RECORDING COMPLETE: missing 0 must-have and 0 should-have" "$out"
expect "the upload comes next" 0 "$rc" "SESSION OVER.*Next comes the upload" "$out"
expect "RECORDING.txt says which binary belongs to the state files" 0 0 "hl-node.bin" "$(cat "$S/RECORDING.txt")"
expect "the list is in records.tgz" 0 0 "RECORDING.txt" "$(names "$S/out/records.tgz")"
mkdir "$work/got"; cp "$S"/out/* "$work/got/"
lacks() { # lacks NAME RC TEXT CODE : the recording after CODE
  recording; (cd "$S" && eval "$4"); out="$(fn "$r" "$rec7")"; expect "$1" "$2" $? "$3" "$out"
}
D="$r/hl/data"
lacks "no fills" 5 "MISSING must *fills" 'rm -r "$D/$FILLS"'
expect "it is in the list at the end, and the session is over" 0 0 "SESSION OVER" "$(sed -n '/RECORDING INCOMPLETE/,$p' <<<"$out")"
lacks "no order statuses" 5 "MISSING must *order statuses" 'rm -r "$D/$STATUSES"'
lacks "a gap in the blocks" 5 "MISSING must *blocks of every.*5 of 6 heights; MISSING: 17" 'grep -v ":17.123" "$w/b" > "$D/replica_cmds/s/d/10"'
lacks "a gap in the block times" 5 "MISSING must *native's block times.*5 of 6 heights; MISSING: 17" 'grep -v ":17.123" "$w/t" > "$D/node_fast_block_times/hourly/20261201/5"'
lacks "the first height is missing" 5 "MISSING must *native's block times" 'grep -v ":15.123" "$w/t" > "$D/node_fast_block_times/hourly/20261201/5"'
lacks "the last height is missing" 5 "MISSING must *native's block times" 'grep -v ":20.123" "$w/t" > "$D/node_fast_block_times/hourly/20261201/5"'
lacks "no state before the window" 5 "MISSING must *state file at or before" 'mv abci/10.rmp abci/15.rmp'
lacks "no state after it" 5 "MISSING must *state file after" 'mv abci/20.rmp abci/14.rmp'
lacks "no second snapshot" 5 "MISSING must *snapshots at both ends" 'rm l4/second-20.json'
lacks "meta of a builder dex without margin tables" 5 "MISSING must *meta of every dex.*marginTables" 'echo "{\"universe\":[]}" > info-meta-dexa.json'
lacks "no spotMeta" 5 "MISSING must *spotMeta" ': > info-spotMeta.json'
lacks "a short window is said, and is no failure" 0 "MISSING should *window length: 5 blocks, wanted 6" 'echo "15 20" > l4/PAIR; cp l4/start-14.json l4/start-15.json'
lacks "no trigger snapshot" 0 "MISSING should *snapshot with trigger" 'rm l4/triggers-*'
lacks "no user answers" 0 "MISSING should *answers for users" ': > users-userFees.jsonl'
recording; out="$(fn "$r" "$clock"'timeout() { case "$*" in *" check --session"*) return 124 ;; esac; while [ "$1" = -k ]; do shift 2; done; shift; "$@"; }; cmd_soft() { :; }; kill() { :; }; native_pid() { :; }; step7')"
expect "a check that does not finish is not a pass" 5 $? "^ *NOT CHECKED.*exit 124" "$out"
recording; out="$(fn "$r" "rm -r $D/$FILLS; $clock"'cmd_soft() { :; }; kill() { :; }; native_pid() { :; }; halt test')"
expect "after a stop condition the exit stays 3" 3 $? "RECORDING INCOMPLETE" "$out"
echo a > "$D/periodic_abci_states/20261201/9.rmp"; touch -t 202612010030 "$D/periodic_abci_states/20261201/9.rmp"; echo b > "$D/periodic_abci_states/20261201/21.rmp"
rm "$D/periodic_abci_states/20261201/10000.rmp"; rm -r "$S/abci" "$S/capture-A.start"; touch -t 202612010100 "$r/then"
out="$(fn "$r" 'last_height() { echo 1; }; link_state_before() { touch -r "$HOME/then" "$SESSION_DIR/capture-A.start"; '"$(sed -n '/^link_state_before/,/^}/p' "$script" | sed '1d;$d')"'; }; capture_start')"
[ "$(ls "$S/abci" 2> /dev/null)" = 9.rmp ] && ok "the newest state from before the capture is kept" || bad "the newest state from before the capture is kept: $(ls "$S/abci" 2>&1)"
# The heights of the window: twice and equal, twice and different, missing, out of order; all of them named.
rewrite() { # rewrite FILE EXPR SECONDS DIR : what a restarted native writes again, as a later file
  sed -n "/:$3\\.123/p" "$w/$1" | sed "$2" > "$D/$4"
}
blocks2=replica_cmds/s/d/11; diffs2=$DIFFS/hourly/d/1; times2=node_fast_block_times/hourly/20261201/6
lacks "heights twice, equal" 0 "^ok *must *diffs of every.*written twice, equal, taken once: 17-18" 'rewrite d "s/\"x\"/\"y\"/" "1[78]" "$diffs2"'
lacks "blocks twice, equal" 0 "^ok *must *blocks of every.*written twice, equal, taken once: 17" 'rewrite b "" 17 "$blocks2"'
lacks "diffs twice, different" 5 "^DIFFERS must *diffs of every.*WRITTEN TWICE, DIFFERENT, both kept: 17-18" 'rewrite d "s/\[\]/[1]/" "1[78]" "$diffs2"'
expect "it is named again at the end" 0 0 "DIFFERS must.*17-18" "$(sed -n '/RECORDING INCOMPLETE. /,$p' <<<"$out")"
expect "and counted" 0 0 "^RECORDING INCOMPLETE.*1 with heights written twice and DIFFERENT" "$out"
raw="$(ls "$S"/out/session1-*.tar.*)"; case "$raw" in *.zst) un=zstd ;; *) un=gzip ;; esac
[ "$("$un" -q -dc "$raw" | tar -xOf - "${D#/}/$DIFFS/hourly/d/0" "${D#/}/$diffs2" | grep -c ':17.123')" = 2 ] && ok "the raw archive keeps both lines" || bad "the raw archive keeps both lines"
lacks "blocks twice, different" 5 "^DIFFERS must *blocks of every.*DIFFERENT, both kept: 17" 'rewrite b "s/{}}/{\"a\":1}}/" 17 "$blocks2"'
lacks "block times twice, another time" 0 "^ok *must *native's block times.*6 of 6 heights; measured twice, left out of native's speed figures: 17" 'rewrite t "s/0\.01/0.02/" 17 "$times2"'
lacks "a height out of order" 0 "^ok *must *diffs of every.*out of order: 16" '{ grep -v ":16.123" "$w/d"; grep ":16.123" "$w/d"; } > "$D/$DIFFS/hourly/d/0"'
lacks "all four at once, each with its heights" 5 "^DIFFERS must *diffs of every.*MISSING: 15; WRITTEN TWICE, DIFFERENT, both kept: 18; written twice, equal, taken once: 19; out of order: 16" '{ grep -v ":1[56].123" "$w/d"; grep ":16.123" "$w/d"; } > "$D/$DIFFS/hourly/d/0"; { grep ":18.123" "$w/d" | sed "s/\[\]/[1]/"; grep ":19.123" "$w/d"; } > "$D/$diffs2"'
lacks "order statuses twice, different" 0 "^ok *must *order statuses.*written twice, different, the first taken: 17" 'rewrite d "s/\[\]/[1]/" 17 $STATUSES/hourly/d/1'
lacks "order statuses of some heights" 0 "^ok *must *order statuses.*no line for: 17" 'grep -v ":17.123" "$w/d" > "$D/$STATUSES/hourly/d/0"'
# Users of the newest fills, from the local node.
stub curl 'case "$*" in *api.hyperliquid*) echo PUBLIC >> "$HOME/calls" ;; *\"user\":*) echo "$*" >> "$HOME/calls"; echo "{\"v\":1}" ;; *) exit 7 ;; esac'
a1="0x$(printf 'a%.0s' {1..40})"; a2="0x$(printf 'b%.0s' {1..40})"
printf '{"events":[["%s",{"hash":"0x1"}],["%s",{}],["%s",{}]]}\n' "$a1" "$a2" "$a1" > "$D/$FILLS/hourly/d/0" 2> /dev/null || { mkdir -p "$D/$FILLS/hourly/d"; printf '{"events":[["%s",{"hash":"0x1"}],["%s",{}],["%s",{}]]}\n' "$a1" "$a2" "$a1" > "$D/$FILLS/hourly/d/0"; }
rm -f "$r/calls"; out="$(fn "$r" user_answers)"
expect "two users, five answers each" 0 0 "user answers: 10 for 2 users" "$(cat "$S/snapshots.txt" 2> /dev/null)"
refute "no address goes to the public API" PUBLIC "$(cat "$r/calls")"
[ "$(python3 -I -c 'import json, sys; print(len([json.loads(x) for x in open(sys.argv[1])]))' "$S/users-userFees.jsonl" 2>&1)" = 2 ] && ok "one JSON line per user" || bad "one JSON line per user"

# The replay takes the folder with the packed files, on any machine, and starts and stops nothing.
g="$r"; for n in p2-node book-check hl-block; do tool "$n" "exit 0"; done; tool hl-node-convert "$(converts 0 0 0)"
stub cargo 'echo "cargo $*" >> "$HOME/calls"; [ ! -e "$HOME/cargo-broken" ]'
rp() { rm -rf "$work/got/replay" "$r/calls"; fn "$r" 'set_timer() { echo TIMER; }; main replay "$HOME/../got"'; }
out="$(rp)"; rc=$?; call="$(cat "$r/calls")"
expect "the replay runs from the packed files" 0 "$rc" "REPLAY DONE" "$out"
expect "it builds with the lock file" 0 0 "^cargo build --locked --release .*-p p2-node" "$call"
expect "on the window of the recording" 0 0 "^p2-node replay .*got/replay/session/l4/second-20.json" "$call"
[ "$(wc -l < "$work/got/replay/session/input/blocks.jsonl" | tr -d ' ')" = 6 ] && ok "cut to its 6 blocks" || bad "cut to its 6 blocks"
refute "no node, no power-off, no unit" "hl-visor\|shutdown\|--unit=\|TIMER" "$call$out"
(cd "$work/got" && shasum -a 256 -c SHA256SUMS > /dev/null 2>&1) && ok "the recording is unchanged" || bad "the recording is unchanged"
out="$(fn "$r" 'main replay "$HOME/../got"')"; expect "results of an earlier replay are not overwritten" 1 $? "earlier replay" "$out"
: > "$r/cargo-broken"; out="$(rp)"; expect "a failed build ends the replay" 1 $? "the build failed" "$out"; rm "$r/cargo-broken"
tool p2-node "exit 9"; out="$(rp)"; expect "a failed tool is a failed replay" 1 $? "REPLAY INCOMPLETE" "$out"
echo x >> "$work/got/records.tgz"; out="$(rp)"; expect "a changed file is refused" 1 $? "does not match SHA256SUMS" "$out"
rm "$work/got/SHA256SUMS"; out="$(rp)"; expect "and so is a folder without hashes" 1 $? "needs session1-" "$out"
for a in "" "$work/nowhere" "$work/got --dry-run"; do bash "$script" replay $a > /dev/null 2>&1; rc=$?; [ "$rc" = 2 ] && ok "replay '${a##*/}' is refused" || bad "replay '${a##*/}' is refused ($rc)"; done
bash "$script" --dry-run --only 6 > /dev/null 2>&1; rc=$?; [ "$rc" = 2 ] && ok "there is no step 6" || bad "there is no step 6 ($rc)"
g="$work/six"; S="$g/session1"

# ---- item 12: info answers, commit and upload lines ----
stub curl 'case "$*" in
  *localhost*\"perpDexs\"*) echo "[null,{\"name\":\"dexa\"}]" ;; *localhost*\"dex\":\"dexa\"*) echo "{\"universe\":[]}" ;;
  *localhost*\"spotMeta\"*) [ -e "$HOME/no-spot" ] || echo "{\"universe\":[],\"tokens\":[]}" ;;
  *localhost*\"meta\"*) echo "{\"universe\":[{\"name\":\"A\"}]}" ;; *api.hyperliquid*) echo "{\"public\":1}" ;; esac'
rm -rf "$S"/info-* "$S/meta.json"
out="$(fn "$g" write_meta)"; expect "the info answers are kept" 0 $? "" "$out"
[ -s "$S/info-meta.json" ] && [ -s "$S/info-spotMeta.json" ] && [ -s "$S/info-perpDexs.json" ] && [ -s "$S/info-meta-dexa.json" ] && [ -s "$S/meta.json" ] && ok "one file each" || bad "one file each"
: > "$g/no-spot"; fn "$g" write_meta > /dev/null
expect "a public answer is named as one" 0 0 "info-spotMeta.json.*public" "$(cat "$S/meta-source.txt")"
cp "$S/info-spotMeta.json" "$g/spot-kept"; cp "$S/meta.json" "$g/meta-kept"
for a in 'exit 7' 'exit 0' 'echo null'; do
  stub curl "$a"; out="$(fn "$g" write_meta)"; rc=$?
  expect "no answer at all ($a) is no error" 0 "$rc" "" "$out"
  cmp -s "$S/info-spotMeta.json" "$g/spot-kept" && cmp -s "$S/meta.json" "$g/meta-kept" && ok "the saved answers are kept ($a)" || bad "the saved answers are kept ($a)"
  expect "and that is said ($a)" 0 0 "info-spotMeta.json: NO answer, the earlier one is kept" "$(tail -n 4 "$S/meta-source.txt")"
done
rm "$S/info-spotMeta.json"; fn "$g" "info_answer spotMeta '{}'" > /dev/null
[ -e "$S/info-spotMeta.json" ] && [ ! -s "$S/info-spotMeta.json" ] && ok "with none saved the file is there and empty" || bad "with none saved the file is there and empty"
[ -z "$(find "$S" -name '*.part')" ] && ok "no .part is left" || bad "no .part is left"
out="$(HOME="$work/home" SESSION1_DIR="$work/home/session1" bash "$script" --dry-run)"
expect "the commit is logged" 0 $? "rev-parse HEAD" "$out"
expect "the shutdown behaviour is read before the start" 0 0 "MANUAL.*before this script.*shutdown behaviour.*stop.*not.*terminate" "$out"
expect "3001 is confirmed closed before the start" 0 0 "MANUAL.*before this script.*3001.*closed" "$out"
expect "the records name the host: not for the repo" 0 0 "MANUAL.*records.tgz.*never commit" "$out"
for f in records.tgz session1-20261214T000000Z.tar.zst session1-20261214T000000Z.tar.gz; do
  git -C "$here/.." check-ignore -q --no-index "$f" && ok "git ignores $f" || bad "git ignores $f"
done
expect "the upload line" 0 0 "aws s3 cp .*records.tgz s3://<BUCKET>/session1-" "$out"
expect "the dry run names the limit for the Mac" 0 0 "MANUAL.*records.tgz.*to the Mac.*500 MB" "$out"
refute "no line for SHA256SUMS itself" "line for SHA256SUMS in" "$out"
expect "the read-back line" 0 0 "aws s3 cp s3://<BUCKET>/session1-.* - .*| sha256sum" "$out"
refute "no step opens or closes a port" "\(open\|close\) inbound" "$out"
[ "$(grep -c 'MANUAL.*4001 and 4002.*<SG>.*change nothing' <<<"$out")" = 1 ] && ok "the rule is read and not changed" || bad "the rule is read and not changed"
[ "$(grep -c 'MANUAL.*leave.*<SG>.*as it is' <<<"$out")" = 1 ] && ok "and left as it is at the end" || bad "and left as it is at the end"
refute "no gap text is left" "SESSION1_GRIDS\|MISSING STEP\|DEPENDS ON" "$(cat "$script")"

# ---- the numbers of the replay pair: its length, where the second snapshot is taken, what is said when short ----
# R is worked out here from the script's two constants, not copied from it: counted blocks after the warm-up blocks.
cnt="$(fn "$work/home" 'echo "$REPLAY_COUNTED_BLOCKS"')"; warm="$(fn "$work/home" 'echo "$REPLAY_WARM_BLOCKS"')"
want="$(fn "$work/home" 'echo "$REPLAY_BLOCKS"')"; R=$((cnt + warm))
[ "$want" = "$R" ] && ok "the pair is $R blocks: $cnt counted after $warm of warm-up" || bad "the pair is $R blocks, the script has $want"
due() { # due HEIGHT : the minute loop sees this last height with the first snapshot at 1000; says whether the pair was written
  local h="$work/due$1"; rm -rf "$h"; mkdir -p "$h/session1/l4"
  fn "$h" 'first_height() { echo 1000; }; last_height() { echo '"$1"'; }; take_snapshot() { SNAP_H='"$1"'; }; SNAP_LATER=1; SNAP_END=1
    snapshot_due 0 99999; cat "$SESSION_DIR/l4/PAIR" 2> /dev/null || echo NOPAIR'
}
expect "one block before the wanted height the second snapshot is not taken" 0 0 "^NOPAIR\$" "$(due $((1000 + R - 1)))"
expect "at the wanted height (first + $R) it is taken" 0 0 "^1000 $((1000 + R))\$" "$(due $((1000 + R)))"
expect "one block after it the pair was already taken at the wanted height" 0 0 "^1000 $((1000 + R + 1))\$" "$(due $((1000 + R + 1)))"
short() { # short HEIGHT-OF-SECOND : what snapshots.txt says of a pair taken at that height
  local h="$work/short$1"; rm -rf "$h"; mkdir -p "$h/session1/l4"
  fn "$h" 'first_height() { echo 1000; }; take_snapshot() { SNAP_H='"$1"'; }; take_second why; cat "$SESSION_DIR/snapshots.txt"'
}
expect "a pair one block short says so at the pair" 0 0 "pair: $((R - 1)) blocks, fewer than the $R wanted: why" "$(short $((1000 + R - 1)))"
refute "a pair of exactly $R blocks does not" "fewer" "$(short $((1000 + R)))"
expect "and says its length" 0 0 "pair: $R blocks, why" "$(short $((1000 + R)))"
# The replay: a window one block short is said, one of exactly R blocks is not; the warm-up goes to the tool as it is.
for r in 7 6; do
  out="$(six "REPLAY_BLOCKS=$r")"
  if [ "$r" = 7 ]; then expect "a window one block short (6 of 7) is said at the replay" 0 0 "window: 6 blocks, fewer than the 7 wanted" "$(cat "$g/session1/replay.log")"
  else expect "a window of exactly the wanted blocks (6 of 6) is not short" 0 0 "window: 6 blocks (6 wanted)" "$(cat "$g/session1/replay.log")"; refute "and is not called short" "fewer than" "$(cat "$g/session1/replay.log")"; fi
done
out="$(six "")"
expect "the replay is told all $warm warm-up blocks, no more and no fewer" 0 0 " --window-blocks $warm --paced sleep" "$(cat "$g/calls")"

# ---- whatever goes wrong, what was recorded is checked, packed and named, and STATUS.txt says it at once ----
# The first snapshot: asked again with a pause; it opens the window whenever it comes.
late='curl() { case "$*" in *start.part*) if (($(uptime_s) < '"1000"')); then return 28; fi ;; esac; command curl "$@"; }; '
stub curl 'case "$*" in *fileSnapshot*) ;; *) exit 7 ;; esac
echo "$*" >> "$HOME/calls"
[ "$(cat "$HOME/snap")" = fail ] && exit 28
o="$(printf "%s" "$*" | sed "s/.*\"outPath\":\"\([^\"]*\)\".*/\1/")"
echo "[$(($(cat "$HOME/up") * $(cat "$HOME/rate"))),[]]" > "$o"'
out="$(snaps ok "$late"'step4; echo "DONE at $(($(uptime_s) / 60 - 10)) min"; cat "$SESSION_DIR/l4/START" "$SESSION_DIR/l4/PAIR"')"; rc=$?
expect "a first snapshot that fails is asked for again" 0 "$rc" "^1[01][0-9][0-9][0-9]\$" "$out"
expect "and the pair is measured from the one that came" 0 "$rc" "^1[01][0-9]* 3[0-2][0-9][0-9][0-9]\$" "$out"
expect "with no time added to capture A" 0 "$rc" "DONE at 12[01] min" "$out"
out="$(snaps fail 'snapshot_first; cat "$SESSION_DIR/STATUS.txt"')"
expect "the first failure is in STATUS.txt at once" 0 $? "ATTENTION.*first book snapshot failed" "$out"
out="$(snaps fail 'step4; echo "DONE at $(($(uptime_s) / 60 - 10)) min"')"; rc=$?
expect "a first snapshot that never comes does not stop the recording" 0 "$rc" "DONE at 12[01] min" "$out"
expect "STATUS.txt says that it is given up" 0 0 "ATTENTION.*NO FIRST SNAPSHOT" "$(cat "$s/session1/STATUS.txt" 2> /dev/null)"
asked="$(grep -c 'start.part' "$s/calls")"; [ "$asked" -gt 5 ] && [ "$asked" -le 21 ] && ok "asked $asked times, with a pause" || bad "asked $asked times, wanted 6 to 21"
out="$(snaps ok 'curl() { case "$*" in *second.part*) return 28 ;; esac; command curl "$@"; }; step4; cat "$SESSION_DIR/STATUS.txt"')"
expect "a second snapshot that fails is in STATUS.txt too" 0 $? "ATTENTION.*second book snapshot failed" "$out"
# The longest window the script can make (two polls and two time limits late) is one the replay takes.
out="$(fn "$work/home" 'echo "$((REPLAY_BLOCKS + (2 * 60 + 2 * SNAP_TIMEOUT_S) * 100 / 7)) $REPLAY_MAX_BLOCKS"')"
[ "${out% *}" -le "${out#* }" ] && ok "a second try of the second snapshot still fits the longest window ($out)" || bad "a second try of the second snapshot is over the longest window ($out)"

# A step that dies, wherever: step 7 all the same, and the exit is the failure's.
x="$work/dies"; node_home dies
dies() { rm -rf "$x/session1"; T_LINUX=1 fn "$x" "$clock$real"'step7() { echo STEP7; STEP7_DONE=1; }; '"$1; main --i-have-ahmeds-yes --port-3001-closed"; }
for i in 2 4 5; do
  out="$(dies "step$i() { step_begin $i x 1; false; echo NOT-HERE; }")"; rc=$?
  expect "step $i dies: step 7 runs, exit 1" 1 "$rc" "^STEP7" "$out"
  refute "step $i is not gone on with" "NOT-HERE" "$out"
  expect "STATUS.txt names step $i" 0 0 "ATTENTION.*exit 1.*step $i" "$(cat "$x/session1/STATUS.txt" 2> /dev/null)"
done
out="$(dies 'step1() { step_begin 1 x 1; false; echo NOT-HERE; }')"; rc=$?
expect "step 1 dies: exit 1" 1 "$rc" "ended with exit 1 during step 1" "$out"
refute "step 1 is not gone on with" "NOT-HERE" "$out"
expect "STATUS.txt names step 1" 0 0 "ATTENTION.*exit 1.*step 1" "$(cat "$x/session1/STATUS.txt" 2> /dev/null)"
expect "the script says that the machine is to be stopped now" 1 "$rc" "[Ss]top the machine now" "$out"
refute "and does not advise a step 7 for a native that never started" "only 7" "$out"
out="$(dies 'step5() { step_begin 5 x 1; (exit 5); }')"; expect "a command's own exit 5 is not taken for the script's" 1 $? "^STEP7" "$out"
out="$(dies 'step5() { step_begin 5 x 1; false; }; step7() { STEP7_DONE=1; exit 4; }')"; expect "a pack that fails after it exits 4" 4 $? "exit 1.*step 5" "$out"
out="$(dies 'step7() { WRAPUP=1; step_begin 7 x 1; if [ ! -e "$HOME/session1/once" ]; then : > "$HOME/session1/once"; false; fi; echo PACKED; STEP7_DONE=1; }')"
expect "a step 7 that dies half way is run once more" 1 $? "^PACKED" "$out"
out="$(dies 'step4() { step_begin 4 x 1; halt why; }')"; expect "a stop condition packs once and exits 3" 3 $? "^STEP7" "$out"
[ "$(grep -c '^STEP7' <<<"$out")" = 1 ] && ok "once" || bad "once"
refute "and --only 7 is not advised after a step 7 that ran" "only 7" "$out"
# Native restarts, or is gone, inside test b.
mkdir -p "$x/session1" "$x/proc/11" "$x/proc/12"
echo "11 (hl node) S 1 1 1 0 0 0 0 0 5 0 100 100 0 0" > "$x/proc/11/stat"; cp "$x/proc/11/stat" "$x/proc/12/stat"
tb="$clock"'PROC="$HOME/proc"; getconf() { echo 100; }; check_stops() { :; }; echo 0 > "$SESSION_DIR/start_marker"; '
out="$(fn "$x" "$tb"'native_pid() { if (($(uptime_s) < 700)); then echo 11; else echo 12; fi; }; test_b; echo WENT-ON')"
expect "a native that restarts inside test b does not end the script" 0 $? "^WENT-ON" "$out"
expect "and test-b.txt says so" 0 0 "native restarted.*11.*12" "$(cat "$x/session1/test-b.txt" 2> /dev/null)"
out="$(fn "$x" "$tb"'native_pid() { :; }; test_b; echo WENT-ON')"; expect "no native at the start of test b neither" 0 $? "^WENT-ON" "$out"
rm "$x/session1/test-b.txt" 2> /dev/null
out="$(fn "$x" "$tb"'native_pid() { echo 11; }; on_sleep() { echo "11 (hl node) S 1 1 1 0 0 0 0 0 5 0 400 300 0 0" > "$HOME/proc/11/stat"; }; test_b')"
expect "a native that stays has its CPU seconds" 0 0 "native cpu seconds: 5;" "$(cat "$x/session1/test-b.txt" 2> /dev/null)"
# Small things that ended the script, or stopped it for a wrong reason.
out="$(fn "$x" 'find() { echo 5; return 1; }; sleep() { :; }; newest_file() { echo f; }; check_stops() { :; }; mkdir -p "$SESSION_DIR"; halt() { echo "HALT $*"; }; accept_growth; echo WENT-ON')"
expect "a file that vanishes while the sizes are read does not end the script" 0 $? "^WENT-ON" "$out"
# A must-have folder that stays without a new file stops the session after 3 min, not after the whole recording.
gr="$work/grow"
grow() { # grow CODE : step 3's check, 10 min after boot; CODE changes the six folders, which all have a new file
  rm -rf "$gr"; node_home grow; mkdir "$gr/session1"; touch -t 202612010000 "$gr/session1/sync.marker" "$gr/session1/start_marker"
  local d; for d in $seen; do mkdir -p "$gr/hl/data/$d/hourly/d"; echo x > "$gr/hl/data/$d/hourly/d/0"; done
  rm -r "$gr/hl/data/node_fast_block_times/hourly/20261201"
  fn "$gr" "$polls"'bytes_written() { uptime_s; }; cd "$HL_HOME/data"; '"$1"'; accept_growth; echo "WENT-ON at $(uptime_s)"'
}
out="$(grow :)"; expect "G1: all folders have a new file: no wait but the 60 s of growth" 0 $? "^WENT-ON at 660" "$out"
for n in $seen; do
  if [ "$n" = "$MISC" ]; then continue; fi
  out="$(grow "rm -r $n")"; rc=$?
  expect "G1: no $n: stopped and packed" 3 "$rc" "^STEP7" "$out"
  expect "G1: the stop names $n" 3 "$rc" "STOP CONDITION: no new file for 3 min in: $n (" "$out"
  [ "$(cat "$gr/up")" = 780 ] && ok "G1: 3 min after the check began ($n)" || bad "G1: 3 min after the check began ($n): $(cat "$gr/up")"
done
out="$(grow "mv $FILLS node_fills_other")"; expect "G1: accept.txt has the folders that are there" 0 0 "MISSING after 3 min: $FILLS; in .*node_fills_other" "$(cat "$gr/session1/accept.txt")"
out="$(grow "touch -t 202611300000 $DIFFS/hourly/d/0")"; expect "G1: a file from before native started does not count" 3 $? "STOP CONDITION.*$DIFFS" "$out"
out="$(grow "rm -r $FILLS; "'on_sleep() { if (($(uptime_s) == 720)); then mkdir "$HL_HOME/data/$FILLS"; echo x > "$HL_HOME/data/$FILLS/0"; fi; }')"
expect "G1: one that comes after 2 min is in time" 0 $? "^WENT-ON at 780" "$out"
out="$(grow "rm -r $MISC")"; expect "G1: no $MISC, a should-have: the session goes on" 0 $? "^WENT-ON at 660" "$out"
expect "G1: and STATUS.txt says it" 0 0 "ATTENTION.*$MISC" "$(cat "$gr/session1/STATUS.txt" 2> /dev/null)"

printf '{"height":8,"block_time":"x"}\n{"hei' > "$x/hl/data/node_fast_block_times/hourly/20261201/5"
out="$(fn "$x" last_height)"; expect "a half-written line is not the last height" 0 $? "^8\$" "$out"
echo "aaa  x" > "$x/session1/binary-hash.txt"
out="$(fn "$x" 'hash_now() { :; }; halt() { echo "HALT $*"; }; hash_unchanged; echo WENT-ON')"
refute "a native that is between two starts has no changed hash" "HALT" "$out"
out="$(fn "$x" 'hash_now() { echo bbb; }; halt() { echo "HALT $*"; }; hash_unchanged')"; expect "another hash still stops" 0 $? "HALT.*hash changed" "$out"
out="$(fn "$work/pf" 'have_zstd() { false; }; preflight')"; expect "preflight warns when zstd is not there" 0 $? "WARNING.*zstd" "$out"
# Tar ends with 1 when a file changed while it read it: good enough only when native could not be stopped.
tar1='tar() { command tar "$@"; local t=$?; case "$*" in *-cf*) return 1 ;; esac; return "$t"; }; limited() { shift; "$@"; }; '
packed; out="$(fn "$k" "$seven$tar1"'native_pid() { echo 123; }; step7')"; expect "native still writes: the archive that reads back is kept" 0 $? "changed while" "$out"
[ -n "$(ls "$c"/out/session1-* 2> /dev/null)" ] && ok "it is there" || bad "it is there"
packed; out="$(fn "$k" "$seven$tar1 step7")"; pack_fails "tar's exit 1 with native stopped" "tar or zstd failed" $? "$out"

# The stretch from the state file to the window: the check covers it and the pack holds it.
g="$r"; r="$work/rec"; S="$r/session1"; D="$r/hl/data"; lines 10 30
lacks "a missing block between the state file and the window" 5 "MISSING must *blocks from the state file.*MISSING: 12" 'grep -v ":12.123" "$w/b" > "$D/replica_cmds/s/d/10"'
lacks "missing diffs between the state file and the window" 5 "MISSING must *diffs from the state file.*MISSING: 13" 'grep -v ":13.123" "$w/d" > "$D/$DIFFS/hourly/d/0"'
before_tip='cd "$D/$DIFFS/hourly/d"; grep ":1[0-4]\.123" "$w/d" > 5; grep -v ":1[0-4]\.123" "$w/d" > 6; echo old > 3; echo old > 4; rm 0
  touch -t 202612010005 3; touch -t 202612010010 4; touch -t 202612010030 5; touch -t 202612010020 "$S/abci/10.rmp"'
lacks "an hourly file that closed between the state and the tip counts" 0 "^ok *must *diffs from the state file.*4 of 4 heights" "$before_tip"
raw="$(PATH="$stubs:$PATH"; for a in "$S"/out/session1-*.tar.zst; do zstd -q -dc "$a" | /usr/bin/tar -tf -; done 2>&1)"
expect "and it is in the raw archive" 0 0 "$DIFFS/hourly/d/5" "$raw"
refute "the catch-up before it is not" "$DIFFS/hourly/d/3" "$raw"
lacks "a window the replay would refuse is a must-have" 5 "MISSING must *window not over" 'echo "14 30000" > l4/PAIR'
# Round 2, N5: three places where the code was right and no test held it there.
closed_before='cd "$D/$DIFFS/hourly/d"; grep ":1[0-4]\.123" "$w/d" > 4; grep -v ":1[0-4]\.123" "$w/d" > 5; echo old > 3; rm 0
  touch -t 202612010005 3; touch -t 202612010010 4; touch -t 202612010030 5; touch -t 202612010020 "$S/abci/10.rmp"'
lacks "the hourly file closed before the state is the one that holds its first heights" 0 "^ok *must *diffs from the state file.*4 of 4 heights" "$closed_before"
lacks "statuses that stop halfway through the window are not ok" 5 "MISSING must *order statuses.*only heights" 'echo "14 2020" > l4/PAIR'
lacks "fills that stop halfway through the window are not ok" 5 "MISSING must *fills.*only heights" 'echo "14 2020" > l4/PAIR'
recording; out="$(fn "$r" "$clock"'timeout() { case "$*" in *" check --session"*) echo "ok      must   one"; return 124 ;; esac; while [ "$1" = -k ]; do shift 2; done; shift; "$@"; }; cmd_soft() { :; }; kill() { :; }; native_pid() { :; }; step7')"
expect "an incomplete recording is in STATUS.txt" 5 $? "ATTENTION.*RECORDING INCOMPLETE" "$out"
python3 -I -c 'import sys; sys.path.insert(0, sys.argv[1]); import session1_input as si; from pathlib import Path
try: si.check(Path("/nowhere"), Path("/nowhere"), 1, 2, lambda row: (print(row), sys.exit(0)))
except TypeError as e: print("ALL AT THE END", e)' "$here" > "$work/rows" 2>&1
expect "each item is printed when it is known, so a check cut off says how far it came" 0 0 "^MISSING must" "$(cat "$work/rows")"

# Round 2, N3: native's binary is saved with its hash when capture A starts, and again at the end when the hash changed.
mkbin() { # mkbin HOME : a home whose native process 77 runs the build in run-bin
  node_home "${1##*/}"; mkdir -p "$1/proc/77" "$1/session1"
  printf '#!/bin/sh\necho build-1\n' > "$1/run-bin"; chmod +x "$1/run-bin"; ln -s "$1/run-bin" "$1/proc/77/exe"
}
b3="$work/bin3"; mkbin "$b3"
nb='PROC="$HOME/proc"; native_pid() { echo 77; }; last_height() { echo 5; }; '
out="$(fn "$b3" "$nb"'touch "$SESSION_DIR/synced.marker"; capture_start')"
grep -q build-1 "$b3/session1/hl-node.bin" 2> /dev/null && ok "native's binary is saved when capture A starts" || bad "native's binary is saved when capture A starts"
sum1="$(shasum -a 256 "$b3/run-bin" | cut -d' ' -f1)"
grep -q "^$sum1  .*capture-A" "$b3/session1/binary-hash.txt" 2> /dev/null && ok "with its hash" || bad "with its hash: $(cat "$b3/session1/binary-hash.txt" 2> /dev/null)"
printf '#!/bin/sh\necho build-2\n' > "$b3/run-bin"
echo "aaa  x" > "$b3/session1/binary-hash.txt.tmp"; rm "$b3/session1/binary-hash.txt.tmp"
out="$(fn "$b3" 'final_hash')"
grep -q build-1 "$b3/session1/hl-node.bin" && ok "an upgraded native does not replace the copy from the start of capture A" || bad "an upgraded native does not replace the copy from the start of capture A"
grep -q build-2 "$b3/session1/hl-node.end.bin" 2> /dev/null && ok "the build at the end is saved apart" || bad "the build at the end is saved apart"
expect "and the note says which belongs to the state files" 0 0 "hl-node.bin.*state files.*hl-node.end.bin" "$(tr '\n' ' ' < "$b3/session1/binary-note.txt" 2> /dev/null)"
b4="$work/bin4"; mkbin "$b4"
fn "$b4" "$nb"'touch "$SESSION_DIR/synced.marker"; capture_start' > /dev/null
fn "$b4" 'final_hash' > /dev/null
[ ! -e "$b4/session1/hl-node.end.bin" ] && ok "a native that stayed has no second copy" || bad "a native that stayed has no second copy"
expect "and its note says that it is the same" 0 0 "same" "$(cat "$b4/session1/binary-note.txt" 2> /dev/null)"

# Round 3, S1: the second snapshot at the chain's own speed, 0.07 s a block, with a request that takes its time.
# FIRST and SECOND: one word for each request, its seconds and f (fails) or k (answers); after the last word 1k.
# No block is written from STALL_A to STALL_B (s since boot); then native is at the tip again at once.
pace='FIRST="" SECOND="" STALL_A=0 STALL_B=0 n1=0 n2=0
  wrote() { local t; t="$(uptime_s)"; if ((t >= STALL_A && t < STALL_B)); then t=$STALL_A; fi; echo "$t"; }
  last_height() { echo $(($(wrote) * 100 / 7)); }
  block_ms() { echo $(((1800000000 + $(wrote) - 1) * 1000)); }
  nth() { local n="$1"; shift; if ((n <= $#)); then echo "${!n}"; else echo 1k; fi; }
  list_expected() { :; }; hash_unchanged() { :; }; link_new_states() { :; }
  curl() {
    local w=1k o
    case "$*" in *fileSnapshot*) ;; *) return 7 ;; esac
    o="$(printf "%s" "$*" | sed "s/.*\"outPath\":\"\([^\"]*\)\".*/\1/")"
    case "$o" in
      */start.part) n1=$((n1 + 1)); w="$(nth "$n1" $FIRST)" ;;
      */second.part) n2=$((n2 + 1)); w="$(nth "$n2" $SECOND)"; echo "ASK $(uptime_s)" >> "$HOME/asks" ;;
    esac
    echo $(($(uptime_s) + ${w%?})) > "$HOME/up"
    case "$w" in *f) return 28 ;; esac
    echo "[$(last_height),[]]" > "$o"
  }
  run() { step4; echo "DONE at $(($(uptime_s) / 60 - 10)) min"; }; '
paced() { # paced SETTINGS : one capture A; asks has the time of each request for the second snapshot
  rm -rf "$s/session1"; mkdir "$s/session1"; : > "$s/asks"
  fn "$s" "$polls$pace$1; run"
}
pair_len() { if [ -s "$s/session1/l4/PAIR" ]; then awk '{print $2 - $1}' "$s/session1/l4/PAIR"; else echo 0; fi; }
usable() { # usable NAME RC OUTPUT : the capture went to its end and left a pair the replay takes
  local n; n="$(pair_len)"
  if [ "$2" = 0 ] && grep -q '^DONE' <<< "$3" && ((n >= 20100 && n <= 25300)); then ok "$1 ($n blocks)"; else bad "$1 (exit $2, pair of $n blocks)"; fi
}
asks() { wc -l < "$s/asks" | tr -d ' '; }
over() { grep -c "NO SECOND SNAPSHOT" "$s/session1/STATUS.txt" 2> /dev/null; }
out="$(paced 'SECOND="1f 1f 1f"')"; usable "three fast failures of the second snapshot still give a pair" $? "$out"
expect "a late second snapshot says after how many tries it came" 0 0 "second book snapshot is there after 4 tries" "$(cat "$s/session1/STATUS.txt")"
[ "$(over)" = 0 ] && ok "and nothing says that it was given up" || bad "and nothing says that it was given up"
for w in 30f 60f 120f; do
  out="$(paced "SECOND=$w")"; usable "a second snapshot that fails after ${w%f} s is asked for again and gives a pair" $? "$out"
done
out="$(paced 'SECOND="90f 60f"')"; [ "$(asks)" -ge 3 ] && ok "after two slow failures it is asked again while the height is inside the longest window" || bad "after two slow failures it is asked $(asks) times"
for w in 1f 120f; do
  out="$(paced 'SECOND="$(printf "'"$w"' %.0s" {1..200})"')"; rc=$?
  expect "a second snapshot that always fails (${w%f} s) does not stop the recording" 0 "$rc" "^DONE at 12[01] min" "$out"
  [ "$(over)" = 1 ] && [ "$(grep -c "NO SECOND SNAPSHOT" <<< "$out")" = 1 ] && ok "the give-up is one line in STATUS.txt and one in the log (${w%f} s)" || bad "the give-up is one line in STATUS.txt and one in the log (${w%f} s): $(over)"
  expect "and it is the last word on it (${w%f} s)" 0 0 "ATTENTION.*NO SECOND SNAPSHOT after $(asks) tries.*not asked again" "$(grep 'second\|SECOND' "$s/session1/STATUS.txt" | tail -n 1)"
done
# Capture A ends while the second is asked for: 27 min hold the 20,100 blocks and three polls.
out="$(paced 'CAPTURE_A_MIN=27; SECOND="1f 1f 119k"')"; usable "a success that comes as capture A ends counts" $? "$out"
[ "$(asks)" = 3 ] && ok "and it is not asked for once more after it" || bad "and it is not asked for once more after it ($(asks) requests)"
out="$(paced 'CAPTURE_A_MIN=27; SECOND="1f 1f 1f"')"; usable "after a failure in the last minute the end of capture A asks at once" $? "$out"
out="$(paced 'CAPTURE_A_MIN=27; SECOND="1f 1f 1f 1f 1f 1f 1f 1f"')"; rc=$?
expect "a failure at the end of capture A too is the give-up" 0 "$rc" "^DONE" "$out"
[ "$(over)" = 1 ] && ok "said once" || bad "said once ($(over))"
refute "and no line after it promises another try" "Asked again" "$(tail -n 1 "$s/session1/STATUS.txt")"
# Native stands still right after a slow failure: asked again, but not at every poll, since that request may be what holds it.
out="$(paced 'SECOND=120f; STALL_A=2150; STALL_B=2390')"; usable "a stall of native after a slow failure still leaves a pair" $? "$out"
first="$(sed -n '1s/ASK //p' "$s/asks")"; next="$(sed -n '2s/ASK //p' "$s/asks")"
[ -n "$next" ] && ((next - first - 120 >= 180)) && ok "native that stands still has 3 min before the next request" || bad "native that stands still has 3 min before the next request: $first, $next"
out="$(paced 'SECOND="120f 120f 120f 120f"; STALL_A=2150; STALL_B=9999')"; expect "a real stall still stops capture A" 3 $? "STOP CONDITION.*no new block for 5 min" "$out"
# The first comes late: everything counts from it.
out="$(paced 'FIRST="1f 120f 1f 120f 1f 1f 1f 1f"; SECOND=120f')"; usable "a late first snapshot and a slow failure of the second give a pair" $? "$out"
[ "$(cut -d' ' -f1 "$s/session1/l4/PAIR" 2> /dev/null)" -gt 25000 ] 2> /dev/null && ok "counted from the late one" || bad "counted from the late one"
expect "a pair over the longest window is said at once" 0 0 "ATTENTION.*25301 blocks.*longest window" "$(short 26301; cat "$work/short26301/session1/STATUS.txt" 2> /dev/null)"
refute "one of exactly the longest is fine" "ATTENTION" "$(short 26300; cat "$work/short26300/session1/STATUS.txt" 2> /dev/null)"

# Round 3, S2: the copy that belongs to the state files is never written over, whatever native's path looks like.
gone='readlink() { echo "$HOME/run-bin (deleted)"; }; '
b5="$work/bin5"; mkbin "$b5"
fn "$b5" "$nb$gone"'capture_start' > /dev/null
printf '#!/bin/sh\necho build-2\n' > "$b5/run-bin"
fn "$b5" final_hash > /dev/null
expect "a running binary that was replaced on the disk: its copy stays" 0 0 build-1 "$(cat "$b5/session1/hl-node.bin")"
expect "and the note says that it is the one for the state files" 0 0 "hl-node.bin ($sum1).*when capture A started.*state files" "$(cat "$b5/session1/binary-note.txt" 2> /dev/null)"
echo "$b5/run-bin" > "$b5/session1/hl-node.path" # a restart gives the path without the mark
fn "$b5" final_hash > /dev/null
expect "also when a restart named the new file: the copy stays" 0 0 build-1 "$(cat "$b5/session1/hl-node.bin")"
expect "the new build is saved apart" 0 0 build-2 "$(cat "$b5/session1/hl-node.end.bin" 2> /dev/null)"
expect "and the note names both" 0 0 "hl-node.bin ($sum1).*state files.*hl-node.end.bin" "$(cat "$b5/session1/binary-note.txt")"
b6="$work/bin6"; mkbin "$b6"
fn "$b6" "$nb"'cp() { echo half > "${!#}"; return 1; }; capture_start' > /dev/null
[ ! -e "$b6/session1/hl-node.bin" ] && ok "half a copy is not left as the copy" || bad "half a copy is not left as the copy"
printf '#!/bin/sh\necho build-2\n' > "$b6/run-bin"
for i in 1 2; do # step 7 may run twice
  fn "$b6" final_hash > /dev/null
  expect "a copy that failed at the start: the note does not call another build the right one ($i)" 0 0 "hl-node.bin .*is NOT the build.*$sum1" "$(cat "$b6/session1/binary-note.txt")"
done
b7="$work/bin7"; mkbin "$b7"; echo older > "$b7/session1/hl-node.bin"
fn "$b7" "$nb"'capture_start' > /dev/null
expect "a copy left by a run that stopped before capture A is not taken for this one" 0 0 build-1 "$(cat "$b7/session1/hl-node.bin")"
expect "it is kept under another name" 0 0 older "$(cat "$b7/session1/hl-node.before.bin" 2> /dev/null)"

# Round 3, S4: hl-visor's signature, in the preflight and again right before it runs.
v="$work/sig"; node_home sig; : > "$v/gpg-log"
started() { T_LINUX=1 fn "$v" "$polls"'step1() { step_begin 1 x 1; '"$1"'; }; record_hash() { :; }; wait_sync() { :; }; native_pid() { echo 1; }; step3() { :; }; step4() { :; }; step5() { :; }; main --i-have-ahmeds-yes --port-3001-closed'; }
out="$(started :)"; expect "a good signature: native starts" 0 $? "STEP7" "$out"
[ "$(grep -n '^gpg --batch --status-fd 1 --verify .*/hl-visor.asc .*/hl-visor$' "$v/calls" | cut -d: -f1)" -lt "$(grep -n 'unit=visor-A' "$v/calls" | cut -d: -f1)" ] 2> /dev/null && ok "it is checked before the start" || bad "it is checked before the start: $(cat "$v/calls")"
for how in 'echo BAD > "$HOME/bad-sig"' 'rm "$HOME/hl-visor.asc"'; do
  rm -rf "$v/session1" "$v/calls" "$v/bad-sig"; echo x > "$v/hl-visor.asc"
  out="$(started "$how")"; rc=$?
  expect "a signature that fails after step 1 refuses the session ($how)" 2 "$rc" "REFUSED.*signature of .*hl-visor" "$out"
  refute "native is not started" "unit=visor-A" "$(cat "$v/calls")"
  refute "there is nothing to pack" "STEP7" "$out"
  [ ! -e "$v/session1/sync.marker" ] && [ ! -e "$v/session1/flags-A.txt" ] && ok "nothing is recorded" || bad "nothing is recorded"
  expect "STATUS.txt says it" 0 0 "ATTENTION.*REFUSED.*signature" "$(cat "$v/session1/STATUS.txt" 2> /dev/null)"
  expect "the short timer is back" 0 0 "^240$" "$(fn "$v" left_min)"
done
node_home sig2; echo BAD > "$work/sig2/bad-sig"
out="$(fn "$work/sig2" preflight)"; pf_refuses "a bad signature of hl-visor" "signature" "$out" $?

node_home sig3; rm "$work/sig3/hl-visor.asc"
out="$(fn "$work/sig3" preflight)"; pf_refuses "a missing hl-visor.asc" "signature" "$out" $?
expect "and it says where to get it" 0 0 "docs/NODE_SETUP.md" "$out"

# Round 3, S7: native's state files stay where native wrote them; abci/ only gets a second name for them.
n7="$work/states"; node_home states; st="$n7/hl/data/periodic_abci_states/20261201"; mkdir "$n7/session1"
touch -t 202612010000 "$st/10000.rmp"; touch -t 202612010100 "$n7/session1/capture-A.start"; echo new > "$st/20000.rmp"; touch -t 202612010200 "$st/20000.rmp"
fn "$n7" 'link_state_before; link_new_states' > /dev/null
for f in 10000 20000; do
  [ -s "$st/$f.rmp" ] && cmp -s "$st/$f.rmp" "$n7/session1/abci/$f.rmp" && ok "state $f is in abci/ and still in native's folder" || bad "state $f is in abci/ and still in native's folder"
done
rm -r "$n7/session1/abci"
fn "$n7" 'ln() { return 1; }; link_state_before; link_new_states' > /dev/null
for f in 10000 20000; do
  [ -s "$st/$f.rmp" ] && cmp -s "$st/$f.rmp" "$n7/session1/abci/$f.rmp" && ok "also when it has to be copied ($f)" || bad "also when it has to be copied ($f)"
done

# Round 3 notes N1 to N3, and the page lines of round 2's S3 and S5.
vfpr=CF2C2EA3DC3E8F042A55FB6503254A9349F1820B
other=1111111111111111111111111111111111111111
page="$here/../docs/bench/SESSION1.md"
pagetext="$(tr '\n' ' ' < "$page")"
[ "$(grep -c "$vfpr" "$script")" -ge 1 ] && ok "N1: the script holds the vendor key's full fingerprint" || bad "N1: the script holds the vendor key's full fingerprint"
[ "$(grep -c "$vfpr" "$page")" -ge 1 ] && ok "N1: the page holds the same fingerprint" || bad "N1: the page holds the same fingerprint"
fpcase() { # fpcase NUM LABEL pass|refuse VALIDSIG-ARGS|NONE
  node_home "fp$1"
  if [ "$4" = NONE ]; then : > "$work/fp$1/no-validsig"; else echo "[GNUPG:] VALIDSIG $4" > "$work/fp$1/validsig"; fi
  out="$(fn "$work/fp$1" preflight)"; rc=$?
  if [ "$3" = pass ]; then expect "N1: preflight, $2" 0 "$rc" "PREFLIGHT PASSED" "$out"
  else
    pf_refuses "N1: $2" "signature" "$out" $rc
    expect "N1: it says the key is not the vendor's" 0 0 "not .*vendor key" "$out"
  fi
}
fpcase 1 "a good signature of another key" refuse "$other 2026-12-18 1 0 4 0 22 10 00 $other"
fpcase 2 "no VALIDSIG line at all" refuse NONE
fpcase 3 "the vendor fingerprint only in a date field" refuse "$other $vfpr 1 0 4 0 22 10 00 $other"
fpcase 4 "only a prefix of the fingerprint" refuse "${vfpr%????????} 2026-12-18 1 0 4 0 22 10 00 ${vfpr%????????}"
fpcase 5 "a signing subkey of the vendor key (primary at the end)" pass "$other 2026-12-18 1 0 4 0 22 10 00 $vfpr"
fpcase 6 "the vendor key itself" pass "$vfpr 2026-12-18 1 0 4 0 22 10 00 $vfpr"
# G2: a VALIDSIG of the vendor key without a GOODSIG line (an expired or revoked key) is refused.
node_home fpg; : > "$work/fpg/no-goodsig"
out="$(fn "$work/fpg" preflight)"; rc=$?
pf_refuses "G2: VALIDSIG of the vendor key but no GOODSIG line" "signature" "$out" $rc
expect "G2: it says there is no GOODSIG line" 0 0 "GOODSIG" "$out"
# G1: every command of the page's fetch block runs as the node user, in its home
fetchlines="$(grep -E '^[[:space:]]+(sudo .*)?(LC_ALL=C )?(curl|gpg|chmod) ' "$page" | grep -E 'binaries.hyperliquid|pub_key.asc|hl-visor' || true)"
[ -n "$fetchlines" ] && ok "G1: the page has a fetch block" || bad "G1: the page has a fetch block"
nouser="$(grep -vE '^[[:space:]]+sudo -u <NODE_USER> -H ' <<< "$fetchlines" || true)"
[ -z "$nouser" ] && ok "G1: every fetch line has sudo -u <NODE_USER> -H" || bad "G1: a fetch line has no user prefix: $nouser"
expect "G1: the fetch writes into <NODE_HOME>" 0 0 "curl -sSf https://binaries.hyperliquid.xyz/Mainnet/hl-visor -o <NODE_HOME>/hl-visor" "$pagetext"
expect "G1: hl-visor is made executable" 0 0 "chmod a+x <NODE_HOME>/hl-visor" "$pagetext"
# Step 2 with another key's good signature: refused, and N3: the tune is put back before the refusal.
v2="$work/fpr2"; node_home fpr2; echo "[GNUPG:] VALIDSIG $other 2026-12-18 1 0 4 0 22 10 00 $other" > "$v2/validsig"
mkdir -p "$v2/host"; printf '#!/bin/sh\necho "tune $*" >> "$HOME/calls"\n' > "$v2/host/tune.sh"; chmod +x "$v2/host/tune.sh"
out="$(T_LINUX=1 fn "$v2" 'here="$HOME/host"; '"$polls"'step1() { step_begin 1 x 1; :; }; record_hash() { :; }; wait_sync() { :; }; native_pid() { echo 1; }; step3() { :; }; step4() { :; }; step5() { :; }; main --i-have-ahmeds-yes --port-3001-closed')"; rc=$?
expect "N1: a good signature of another key refuses in step 2" 2 "$rc" "REFUSED.*signature of .*hl-visor" "$out"
refute "N1: native is not started" "unit=visor-A" "$(cat "$v2/calls")"
expect "N3: the refusal puts the tune back" 0 0 "^tune --undo$" "$(cat "$v2/calls")"
[ "$(grep -c '^tune --undo$' "$v2/calls")" = 1 ] && ok "N3: once" || bad "N3: once"
refute "N3: step 7 did not run" "STEP7" "$out"
expect "N2: the page says to fetch hl-visor and its signature together" 0 0 "hl-visor.asc together\|together.*hl-visor.asc" "$pagetext"
expect "N2: with the command for the signature" 0 0 "binaries.hyperliquid.xyz/Mainnet/hl-visor.asc" "$pagetext"
expect "N2: and for the key" 0 0 "hyperliquid-dex/node/.*pub_key.asc" "$pagetext"
expect "N1: the page says the VALIDSIG line is compared" 0 0 "VALIDSIG" "$pagetext"
expect "N3: the page says a refusal in step 2 puts the tune back" 0 0 "refus.*tune.sh --undo\|tune.sh --undo.*refus" "$pagetext"
expect "S3: the page names the left-over tune state" 0 0 "p2-tune.state" "$pagetext"
expect "S5: the page says native runs as a user that could become root" 0 0 "become root" "$pagetext"

# ---- the height in a book snapshot ----
# Native writes indented JSON, one token a line: "[" then "  <height>," then "[".
# A compact "[height,[...]]" is still accepted. No height, or no closing "]]", is refused.
shome="$work/snapheight"
node_home snapheight
take_one() { # take_one BODY : curl writes BODY as the snapshot file; print the height and what was kept
  printf '%s' "$1" > "$shome/body"
  rm -rf "$shome/session1"
  fn "$shome" 'curl() { o="$(printf "%s" "$*" | sed "s/.*\"outPath\":\"\([^\"]*\)\".*/\1/")"; cat "$HOME/body" > "$o"; }
    take_snapshot start; printf "H=%s\n" "$SNAP_H"; ls "$SESSION_DIR/l4"; echo "--"; cat "$SESSION_DIR/snapshots.txt"'
}
pretty="$(printf '[\n  1262940466,\n  [\n  ]\n]\n')"
compact='[1262940466,[]]'
no_height="$(printf '[\n  [\n  ]\n]\n')"
no_end="$(printf '[\n  1262940466,\n  [\n')"
out="$(take_one "$pretty")"; rc=$?
expect "a pretty-printed snapshot is accepted with its height" 0 "$rc" "^H=1262940466\$" "$out"
expect "and kept under that height" 0 0 "start-1262940466.json" "$out"
expect "and recorded as that height" 0 0 "start height 1262940466" "$out"
refute "a pretty-printed snapshot is not a bad file" "start.bad" "$out"
out="$(take_one "$compact")"; rc=$?
expect "a compact snapshot is still accepted with its height" 0 "$rc" "^H=1262940466\$" "$out"
expect "and the compact file is kept under that height" 0 0 "start-1262940466.json" "$out"
out="$(take_one "$no_height")"; rc=$?
expect "a snapshot with no height is refused" 0 "$rc" "^H=\$" "$out"
expect "a snapshot with no height is kept as a bad file" 0 0 "start.bad" "$out"
expect "a snapshot with no height is recorded as failed" 0 0 "start FAILED" "$out"
out="$(take_one "$no_end")"; rc=$?
expect "a snapshot with no end is refused" 0 "$rc" "^H=\$" "$out"
expect "a snapshot with no end is kept as a bad file" 0 0 "start.bad" "$out"
expect "a snapshot with no end is recorded as failed" 0 0 "start FAILED" "$out"

# ---- the unattended end: boot unit, its preflight check, the post script, the sent-bytes stop ----
unit="$here/p2-s1-sudoers-rm.service"
unittext="$(cat "$unit" 2> /dev/null)"
expect "U1: the boot unit is committed and is a oneshot" 0 0 "^Type=oneshot" "$unittext"
expect "U1: no default dependencies, so no cycle with the early boot" 0 0 "^DefaultDependencies=no" "$unittext"
expect "U1: after the local file systems" 0 0 "^After=local-fs.target" "$unittext"
expect "U1: before sysinit" 0 0 "^Before=sysinit.target" "$unittext"
refute "U1: no ordering on the network" "network" "$unittext"
expect "U1: wanted by sysinit" 0 0 "^WantedBy=sysinit.target" "$unittext"
expect "U1: it removes the grant" 0 0 "^ExecStart=.*rm -f /etc/sudoers.d/90-session1" "$unittext"
expect "U1: it writes a marker under /run afterwards" 0 0 "^ExecStartPost=.*/run/p2-s1-sudoers-rm.done" "$unittext"

# the preflight check of the installed unit
node_home pu
out="$(fn "$work/pu" preflight)"
expect "U2: a good unit passes" 0 $? "ok: .*p2-s1-sudoers-rm" "$out"
rm "$work/pu/unit/p2-s1-sudoers-rm.service"
out="$(fn "$work/pu" preflight)"; pf_refuses "U2: unit not installed" "p2-s1-sudoers-rm.*not installed" "$out" $?
echo "[Unit]" > "$work/pu/unit/p2-s1-sudoers-rm.service"
out="$(fn "$work/pu" preflight)"; pf_refuses "U2: unit differs from the committed one" "p2-s1-sudoers-rm.*differs" "$out" $?
cp "$unit" "$work/pu/unit/" 2> /dev/null
printf '\n' >> "$work/pu/unit/p2-s1-sudoers-rm.service"
out="$(fn "$work/pu" preflight)"; pf_refuses "U2: one added byte is a difference" "differs" "$out" $?
cp "$unit" "$work/pu/unit/" 2> /dev/null
out="$(T_ENABLED=disabled fn "$work/pu" preflight)"; pf_refuses "U2: unit not enabled" "p2-s1-sudoers-rm.*not enabled" "$out" $?
rm "$work/pu/run/p2-s1-sudoers-rm.done"
out="$(fn "$work/pu" preflight)"; pf_refuses "U2: no marker, the unit has not run at this boot" "p2-s1-sudoers-rm.*not run at this boot" "$out" $?
: > "$work/pu/run/p2-s1-sudoers-rm.done"
out="$(T_VERIFY=fail fn "$work/pu" preflight)"; pf_refuses "U2: systemd-analyze verify fails" "systemd-analyze" "$out" $?
out="$(T_VERIFY=other fn "$work/pu" preflight)"
expect "U2: verify complains about another unit only, and the marker is there: a warning" 0 $? "WARNING.*other units.*other.service:23" "$out"
expect "U2: and the unit is ok" 0 0 "ok: boot unit" "$out"
out="$(T_VERIFY=ours fn "$work/pu" preflight)"; pf_refuses "U2: verify names our unit too" "systemd-analyze" "$out" $?
rm "$work/pu/run/p2-s1-sudoers-rm.done"
out="$(T_VERIFY=other fn "$work/pu" preflight)"; pf_refuses "U2: another unit, but no marker of ours" "systemd-analyze" "$out" $?
: > "$work/pu/run/p2-s1-sudoers-rm.done"
out="$(fn "$work/pu" 'have_analyze() { false; }; preflight')"
expect "U2: without systemd-analyze the verify is skipped with a note" 0 $? "PREFLIGHT PASSED" "$out"
expect "U2: and the note says so" 0 0 "systemd-analyze" "$out"

# the sent-bytes stop
netfile() { # netfile HOME TX : a /proc/net/dev with TX sent on eth0 (lo is not counted)
  printf 'Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    lo: 1000 10 0 0 0 0 0 0 99999999999 10 0 0 0 0 0 0\n  eth0: 5000 10 0 0 0 0 0 0 %s 10 0 0 0 0 0 0\n' "$2" > "$1/netdev"
}
node_home nt
netfile "$work/nt" 7000
out="$(fn "$work/nt" 'sent_bytes')"
expect "S1: sent bytes are the transmit bytes of every interface but lo" 0 $? "^7000$" "$out"
mkdir -p "$work/nt/session1"
out="$(fn "$work/nt" 'record_net_baseline; record_net_baseline; cat "$SESSION_DIR/net_sent_start"')"
expect "S1: step 1 writes the baseline" 0 $? "^7000$" "$out"
netfile "$work/nt" 9000
out="$(fn "$work/nt" 'record_net_baseline; cat "$SESSION_DIR/net_sent_start"')"
expect "S1: a second go keeps the first baseline" 0 $? "^7000$" "$out"
rm "$work/nt/netdev"; rm -f "$work/nt/session1/net_sent_start"
out="$(fn "$work/nt" "$stops"'sched 400; at_min 100; record_net_baseline; ls "$SESSION_DIR"; check_stops; echo STILL-HERE')"
expect "S1: an unreadable /proc/net/dev is said, not fatal" 0 $? "ATTENTION.*45 GB stop" "$out"
expect "S1: and the checks go on" 0 0 "STILL-HERE" "$out"
refute "S1: and no baseline is written" "net_sent_start" "$out"
out="$(HOME="$work/home" SESSION1_DIR="$work/home/session1" bash "$script" --dry-run)"
expect "S1: the dry run lists the baseline" 0 $? "bytes sent" "$out"
sentcase() { # sentcase TX : check_stops with the baseline 1,000,000,000 and TX sent now
  netfile "$work/nt" "$1"
  fn "$work/nt" "$stops"'sched 400; at_min 100; mkdir -p "$SESSION_DIR"; echo 1000000000 > "$SESSION_DIR/net_sent_start"; check_stops; echo PAST'
}
out="$(sentcase 45999999999)"; rc=$?
expect "S1: 1 byte under 45 GB sent is no stop" 0 "$rc" PAST "$out"
out="$(sentcase 46000000000)"; rc=$?
expect "S1: 45 GB sent halts the session" 3 "$rc" "STOP CONDITION.*sent.*45" "$out"
refute "S1: and goes no further" PAST "$out"
rm "$work/nt/session1/net_sent_start"
out="$(netfile "$work/nt" 90000000000; rm -f "$work/nt/session1/net_sent_start"; fn "$work/nt" "$stops"'sched 400; at_min 100; check_stops; echo PAST')"; rc=$?
expect "S1: no baseline, no stop" 0 "$rc" PAST "$out"

# the post script, with aws, sudo and the clock as stubs
pstubs="$work/pstubs"; mkdir "$pstubs"
pstub() { printf '#!/bin/sh\n%s\n' "$2" > "$pstubs/$1"; chmod +x "$pstubs/$1"; }
pstub timeout "$logged_timeout"
pstub aws 'echo "aws $*" >> "$HOME/calls"; echo "env $AWS_CONFIG_FILE $AWS_PROFILE" >> "$HOME/awsenv"
case "$3" in */STATUS.txt | */pack.txt) cp "$3" "$HOME/sent-${3##*/}" ;; esac
case "$*" in *"$T_AWS_FAIL"*) [ -n "$T_AWS_FAIL" ] && exit 1 ;; esac
exit 0'
pstub sudo 'echo "sudo $*" >> "$HOME/calls"
shift
case "$1" in
  true) [ -e "$SESSION1_SUDOERS" ] ;;
  rm) [ -e "$HOME/rm-broken" ] && exit 1; exec rm "$2" "$3" ;;
  shutdown) [ -e "$HOME/shutdown-broken" ] && exit 1; exit 0 ;;
  *) exit 0 ;;
esac'
post="$here/session1_post.sh"
post_home() { # post_home NAME : a finished session with its out/ files and an upload.conf
  local h="$work/$1"
  mkdir -p "$h/session1/out" "$h/proc" "$h/sd"
  echo "x" > "$h/session1/out/SHA256SUMS"; echo "x" > "$h/session1/out/records.tgz"
  echo "x" > "$h/session1/out/session1-20261220T010000Z.tar.zst"
  echo "x" > "$h/session1/STATUS.txt"; echo "x" > "$h/session1/RECORDING.txt"; echo "x" > "$h/session1/pack.txt"
  printf '[profile up]\ns3 =\n  multipart_chunksize = 64MB\n' > "$h/s1-aws.cfg"
  printf 'bucket=test-bucket\nprefix=session1-20261220T000000Z\naws_config=%s/s1-aws.cfg\nprofile=up\n' "$h" > "$h/session1/upload.conf"
  echo "13000.50 1000.0" > "$h/proc/uptime"
  echo grant > "$h/sd/90-session1"
}
run_post() { # run_post HOME : the post script on that home
  HOME="$1" SESSION1_DIR="$1/session1" SESSION1_PROC="$1/proc" SESSION1_SUDOERS="$1/sd/90-session1" PATH="$pstubs:$PATH" bash "$post" 2>&1
}
dests() { grep '^aws ' "$1/calls" | awk '{print $5}' | sed 's|s3://test-bucket/session1-20261220T000000Z/||' | tr '\n' ' '; }
sudo_lines() { grep '^sudo ' "$1/calls" | sed 's|'"$1"'/sd/||' | tr '\n' '|'; }
post_home pg
out="$(run_post "$work/pg")"; rc=$?
expect "P1: a good ending exits 0" 0 "$rc" "" "$out"
expect "P1: the uploads go in order, post.txt last" 0 0 "^SHA256SUMS records.tgz STATUS.txt RECORDING.txt pack.txt session1-20261220T010000Z.tar.zst post.txt $" "$(dests "$work/pg")"
expect "P1: visor enabled, shutdown in 2 min, grant removed, then checked" 0 0 "^sudo -n systemctl enable hl-visor.service|sudo -n shutdown -h +2|sudo -n rm -f 90-session1|sudo -n true|$" "$(sudo_lines "$work/pg")"
n="$(grep -c '^aws .*--checksum-algorithm SHA256' "$work/pg/calls")"; [ "$n" = 7 ] && ok "P1: all 7 copies ask for the SHA256 checksum" || bad "P1: all 7 copies ask for the SHA256 checksum ($n)"
expect "P1: aws gets the config path and the profile" 0 0 "^env $work/pg/s1-aws.cfg up$" "$(head -n1 "$work/pg/awsenv")"
[ ! -e "$work/pg/sd/90-session1" ] && ok "P1: the grant file is gone" || bad "P1: the grant file is gone"
expect "P1: post.txt says the grant is refused now" 0 0 "sudo -n true.*refused" "$(cat "$work/pg/session1/post.txt")"
expect "P1: post.txt names each upload" 0 0 "upload records.tgz: ok" "$(cat "$work/pg/session1/post.txt")"
# size and the SHA256 that S3 shows, worked out here with other tools than the script's
b64() { shasum -a 256 | cut -d' ' -f1 | xxd -r -p | base64; }
expect "P7: post.txt has the size and the checksum of a small file" 0 0 "upload records.tgz: ok, 2 bytes, SHA256 $(echo x | b64)\$" "$(cat "$work/pg/session1/post.txt")"
s3sum() { python3 -I "$here/session1_input.py" s3sum "$1" 2>&1; }
big="$work/big"; { head -c 67108864 /dev/zero; printf y; } > "$big"
parts="$({ head -c 67108864 /dev/zero | shasum -a 256; printf y | shasum -a 256; } | cut -d' ' -f1 | xxd -r -p | b64)"
[ "$(s3sum "$big")" = "67108865 bytes, SHA256 $parts-2" ] && ok "P7: a file of 64 MiB and 1 byte is two parts" || bad "P7: a file of 64 MiB and 1 byte is two parts: $(s3sum "$big"), wanted $parts-2"
head -c 8388608 /dev/zero > "$big"; [ "$(s3sum "$big")" = "8388608 bytes, SHA256 $(shasum -a 256 "$big" | cut -d' ' -f1 | xxd -r -p | b64)-1" ] && ok "P7: 8 MiB goes as one part" || bad "P7: 8 MiB goes as one part: $(s3sum "$big")"
head -c 8388607 /dev/zero > "$big"; [ "$(s3sum "$big")" = "8388607 bytes, SHA256 $(b64 < "$big")" ] && ok "P7: 1 byte less goes whole" || bad "P7: 1 byte less goes whole: $(s3sum "$big")"
rm "$big"
# every copy has a time limit, and all of them end before the power-off at 400 min
limit() { grep "^timeout .* aws s3 cp .*/$2 s3" "$1/calls" | sed 's/^timeout -k 20 -s INT \([0-9]*\) .*/\1/'; } # limit HOME FILE
[ "$(limit "$work/pg" records.tgz)" = 180 ] && ok "P8: a small file has 180 s" || bad "P8: a small file has 180 s: $(limit "$work/pg" records.tgz)"
[ "$(limit "$work/pg" 'session1-.*')" = $((388 * 60 - 13000)) ] && ok "P8: the raw archive has until 388 min after boot" || bad "P8: the raw archive has until 388 min after boot: $(limit "$work/pg" 'session1-.*')"
post_home pl; echo "$((388 * 60 - 10)).5 1.0" > "$work/pl/proc/uptime"; run_post "$work/pl" > /dev/null
[ "$(limit "$work/pl" records.tgz)" = 10 ] && ok "P8: near the end a small file has what is left" || bad "P8: near the end a small file has what is left: $(limit "$work/pl" records.tgz)"
post_home pl2; echo "$((388 * 60)).0 1.0" > "$work/pl2/proc/uptime"; run_post "$work/pl2" > /dev/null
expect "P8: at 388 min no copy starts but the done marker" 0 0 "^post.txt \$" "$(dests "$work/pl2")"
[ "$(limit "$work/pl2" post.txt)" = 60 ] && ok "P8: which has 60 s" || bad "P8: which has 60 s: $(limit "$work/pl2" post.txt)"
expect "P8: and post.txt says so" 0 0 "upload records.tgz: FAILED, not started" "$(cat "$work/pl2/session1/post.txt")"
expect "P8: the grant and the shutdown are seen to all the same" 0 0 "sudo -n shutdown -h +2|sudo -n rm" "$(sudo_lines "$work/pl2")"
post_home pl3; echo "$((400 * 60)).0 1.0" > "$work/pl3/proc/uptime"; run_post "$work/pl3" > /dev/null
expect "P8: up past 400 min there is no such timer: the small files go" 0 0 "^SHA256SUMS records.tgz .*post.txt \$" "$(dests "$work/pl3")"
# a failed upload does not stop the rest
for bad_one in SHA256SUMS records.tgz tar.zst; do
  post_home pf1; out="$(T_AWS_FAIL=$bad_one run_post "$work/pf1")"; rc=$?
  expect "P2: a failed $bad_one makes the exit 1" 1 "$rc" "" "$out"
  expect "P2: ($bad_one) the failure is written" 0 0 "upload .*$bad_one.*FAILED" "$(cat "$work/pf1/session1/post.txt")"
  expect "P2: ($bad_one) the shutdown is still scheduled" 0 0 "sudo -n shutdown -h +2" "$(cat "$work/pf1/calls")"
  [ ! -e "$work/pf1/sd/90-session1" ] && ok "P2: ($bad_one) the grant is still removed" || bad "P2: ($bad_one) the grant is still removed"
  expect "P2: ($bad_one) the other uploads were tried" 0 0 "post.txt" "$(dests "$work/pf1")"
done
post_home pf2; out="$(T_AWS_FAIL=s3:// run_post "$work/pf2")"; rc=$?
expect "P2: every upload failed" 1 "$rc" "" "$out"
expect "P2: the shutdown is still scheduled" 0 0 "sudo -n shutdown -h +2" "$(cat "$work/pf2/calls")"
[ ! -e "$work/pf2/sd/90-session1" ] && ok "P2: the grant is still removed" || bad "P2: the grant is still removed"
post_home pf3; : > "$work/pf3/shutdown-broken"; run_post "$work/pf3" > /dev/null
[ ! -e "$work/pf3/sd/90-session1" ] && ok "P2: a failed shutdown does not keep the grant" || bad "P2: a failed shutdown does not keep the grant"
expect "P2: it is written" 0 0 "shutdown.*FAILED" "$(cat "$work/pf3/session1/post.txt")"
post_home pf4; : > "$work/pf4/rm-broken"; out="$(run_post "$work/pf4")"; rc=$?
expect "P2: a grant that cannot be removed is written and fails" 1 "$rc" "" "$out"
expect "P2: with the check that sudo still works" 0 0 "sudo -n true.*FAILED.*still" "$(cat "$work/pf4/session1/post.txt")"
# the prefix and the config
post_home pp; printf 'bucket=test-bucket\nprefix=other-20261220\naws_config=%s/s1-aws.cfg\n' "$work/pp" > "$work/pp/session1/upload.conf"
out="$(run_post "$work/pp")"; rc=$?
expect "P3: a prefix not starting with session1- is refused" 1 "$rc" "prefix" "$out"
[ "$(grep -c '^aws ' "$work/pp/calls" 2> /dev/null)" = 0 ] && ok "P3: no aws call for it" || bad "P3: no aws call for it"
expect "P3: the shutdown and the removal still happen" 0 0 "sudo -n shutdown -h +2" "$(cat "$work/pp/calls")"
[ ! -e "$work/pp/sd/90-session1" ] && ok "P3: the grant is removed" || bad "P3: the grant is removed"
post_home pq; printf 'bucket=test-bucket\nprefix=session1-../x\naws_config=%s/c\n' "$work/pq" > "$work/pq/session1/upload.conf"
run_post "$work/pq" > /dev/null
[ ! -e "$work/pq/calls" ] || [ "$(grep -c '^aws ' "$work/pq/calls")" = 0 ] && ok "P3: a prefix with .. is refused" || bad "P3: a prefix with .. is refused"
# no upload.conf: no aws call at all, from the post script or from session1.sh
post_home pn; rm "$work/pn/session1/upload.conf"
out="$(run_post "$work/pn")"; rc=$?
expect "P4: the post script without upload.conf refuses" 2 "$rc" "upload.conf" "$out"
[ ! -e "$work/pn/calls" ] && ok "P4: it calls nothing, no aws and no sudo" || bad "P4: it calls nothing"
out="$(PATH="$pstubs:$PATH" SESSION1_SUDOERS="$work/pn/sd/90-session1" fn "$work/pn" 'post_session')"; rc=$?
expect "P4: post_session without upload.conf does nothing" 0 "$rc" "no upload.conf" "$out"
[ ! -e "$work/pn/calls" ] && ok "P4: and calls no aws" || bad "P4: and calls no aws"
# the raw archive: under 50 GB and under 375 min of uptime
pstub python3 'echo "0 bytes, SHA256 stub"' # 50 GB are not read here
post_home pr; truncate -s 49999999999 "$work/pr/session1/out/session1-20261220T010000Z.tar.zst"
run_post "$work/pr" > /dev/null
expect "P5: a raw archive of 50 GB less 1 byte is uploaded" 0 0 "tar.zst" "$(dests "$work/pr")"
post_home pr2; truncate -s 50000000000 "$work/pr2/session1/out/session1-20261220T010000Z.tar.zst"
run_post "$work/pr2" > /dev/null
refute "P5: a raw archive of 50 GB is not" "tar.zst" "$(dests "$work/pr2")"
expect "P5: and it is written" 0 0 "raw archive.*skipped.*50 GB" "$(cat "$work/pr2/session1/post.txt")"
expect "P5: the small files still went" 0 0 "^SHA256SUMS records.tgz STATUS.txt RECORDING.txt pack.txt post.txt $" "$(dests "$work/pr2")"
rm "$pstubs/python3"
post_home pu1; echo "22499.99 1.0" > "$work/pu1/proc/uptime"; run_post "$work/pu1" > /dev/null
expect "P5: 374 min 59 s up: the raw archive goes" 0 0 "tar.zst" "$(dests "$work/pu1")"
post_home pu2; echo "22500.00 1.0" > "$work/pu2/proc/uptime"; run_post "$work/pu2" > /dev/null
refute "P5: 375 min up: it does not" "tar.zst" "$(dests "$work/pu2")"
expect "P5: and it is written" 0 0 "raw archive.*skipped.*375 min" "$(cat "$work/pu2/session1/post.txt")"
# session1.sh runs it at every ending
for ending in 'step7' 'halt "test"'; do
  post_home pe; rm -f "$work/pe/calls"
  out="$(PATH="$pstubs:$PATH" SESSION1_SUDOERS="$work/pe/sd/90-session1" SESSION1_PROC="$work/pe/proc" fn "$work/pe" "$wrap$clock$ending")"
  expect "P6: $ending ends with the post script" 0 0 "post.txt" "$(dests "$work/pe")"
  expect "P6: ($ending) and the shutdown" 0 0 "^shutdown -h +2$" "$(cat "$work/pe/calls")"
done
post_home pe; echo oops > "$work/pe/session1/out/SHA256SUMS"
out="$(T_TAR=fail PATH="$pstubs:$PATH" SESSION1_SUDOERS="$work/pe/sd/90-session1" SESSION1_PROC="$work/pe/proc" fn "$work/pe" "$wrap$clock step7")"; rc=$?
expect "P6: a failed pack (exit 4) still ends with the post script" 4 "$rc" "PACK FAILED" "$out"
expect "P6: and the shutdown" 0 0 "^shutdown -h +2$" "$(cat "$work/pe/calls")"
expect "P9: the uploaded STATUS.txt has the failed pack" 0 0 "ATTENTION.*PACK FAILED" "$(cat "$work/pe/sent-STATUS.txt")"
expect "P9: and its last line the outcome" 0 0 "step 7 is over: pack FAILED, recording complete, the session went to its end" "$(tail -n 1 "$work/pe/sent-STATUS.txt")"
expect "P9: pack.txt says why" 0 0 "FAILED: " "$(cat "$work/pe/sent-pack.txt" 2> /dev/null)"
rm -rf "$work/pe"; post_home pe
out="$(PATH="$pstubs:$PATH" SESSION1_SUDOERS="$work/pe/sd/90-session1" SESSION1_PROC="$work/pe/proc" fn "$work/pe" "$wrap$clock"'check_recording() { INCOMPLETE=1; echo "MISSING must x" > "$SESSION_DIR/RECORDING.txt"; }; halt test')"; rc=$?
expect "P9: a stop with an incomplete recording" 3 "$rc" "RECORDING INCOMPLETE" "$out"
expect "P9: the uploaded STATUS.txt has both" 0 0 "step 7 is over: pack good, recording INCOMPLETE, the session stopped early" "$(tail -n 1 "$work/pe/sent-STATUS.txt")"

# step 1 of the real run tries the upload, with the post script's own function, before anything starts
tu="$work/tu"
try_up() { # try_up CODE : step 1's upload check on a home whose upload.conf is good, after CODE
  rm -rf "$tu"; node_home tu; post_home tu; rm -r "$tu/session1/out"; (cd "$tu" && eval "$1")
  PATH="$pstubs:$PATH" SESSION1_SUDOERS="$tu/sd/90-session1" SESSION1_PROC="$tu/proc" fn "$tu" "${2:-}step1_upload; echo WENT-ON"
}
out="$(try_up :)"; expect "T1: a working upload: the session goes on" 0 $? "^WENT-ON" "$out"
expect "T1: one small file under the prefix, nothing else" 0 0 "^upload-test.txt \$" "$(dests "$tu")"
refute "T1: no power-off, no service, no sudo" "shutdown\|systemctl\|sudo" "$(cat "$tu/calls")"
[ -e "$tu/sd/90-session1" ] && [ ! -e "$tu/session1/post.txt" ] && ok "T1: the grant stays, and there is no post.txt yet" || bad "T1: the grant stays, and there is no post.txt yet"
expect "T1: its record has size and checksum" 0 0 "upload upload-test.txt: ok, [0-9]* bytes, SHA256 " "$(cat "$tu/session1/upload-test.log" 2> /dev/null)"
refute "T1: a config with 64 MB parts gives no warning" "WARNING" "$out"
out="$(try_up 'echo "[profile up]" > s1-aws.cfg')"; expect "T1: another part size is a warning" 0 $? "WARNING.*multipart_chunksize" "$out"
no_up() { # no_up NAME TEXT CODE
  out="$(try_up "$3")"; rc=$?
  expect "T2: $1: refused" 2 "$rc" "REFUSED: the test upload failed" "$out"
  expect "T2: $1: the reason is said" 2 "$rc" "$2" "$out"
  refute "T2: $1: the session does not go on" "WENT-ON" "$out"
  expect "T2: $1: STATUS.txt has it" 0 0 "ATTENTION: REFUSED.*--upload-unchecked" "$(cat "$tu/session1/STATUS.txt")"
  expect "T2: $1: the short timer is back" 0 0 "^240\$" "$(fn "$tu" left_min)"
}
no_up "no upload.conf" "no upload.conf" 'rm session1/upload.conf'
no_up "a wrong prefix" "prefix 'other' does not start" 'sed -i.x "s/^prefix=.*/prefix=other/" session1/upload.conf'
no_up "no bucket" "bucket '' is not" 'sed -i.x "/^bucket/d" session1/upload.conf'
no_up "no AWS config file" "aws_config .* cannot be read" 'rm s1-aws.cfg'
export T_AWS_FAIL=upload-test; no_up "a refused copy" "upload upload-test.txt: FAILED" :; unset T_AWS_FAIL
mkdir "$work/noaws"; printf '#!/bin/sh\nexit 1\n' > "$work/noaws/sudo"; chmod +x "$work/noaws/sudo" # never the real sudo: the post script powers off
out="$(HOME="$tu" SESSION1_DIR="$tu/session1" SESSION1_PROC="$tu/proc" PATH="$work/noaws:/usr/bin:/bin" bash "$post" --test-upload 2>&1)"; rc=$?
expect "T2: no aws command" 1 "$rc" "aws is not on PATH" "$out"
out="$(T_AWS_FAIL=s3 try_up 'rm session1/upload.conf' 'UPLOAD_UNCHECKED=1; ')"; expect "T3: --upload-unchecked goes on without" 0 $? "^WENT-ON" "$out"
expect "T3: and says so" 0 0 "ATTENTION: --upload-unchecked" "$(cat "$tu/session1/STATUS.txt")"
[ ! -e "$tu/calls" ] && ok "T3: with no aws call" || bad "T3: with no aws call"
rm -f "$d/calls"; det "--upload-unchecked" > /dev/null
expect "T3: --detach passes it on" 0 0 "--port-3001-closed --upload-unchecked\$" "$(cat "$d/calls" 2> /dev/null)"
out="$(HOME="$work/home" SESSION1_DIR="$work/home/session1" bash "$script" --dry-run)"
[ "$(grep -n 'CHECK: the upload works' <<< "$out" | cut -d: -f1)" -lt "$(grep -n 'tune.sh --hugepages' <<< "$out" | head -n 1 | cut -d: -f1)" ] 2> /dev/null && ok "T4: step 1 does it before it changes the host" || bad "T4: step 1 does it before it changes the host"
out="$(HOME="$work/home" PATH="$work/noaws:$PATH" bash "$post" --nonsense 2>&1)"; expect "T4: the post script refuses another argument" 2 $? "takes nothing or --test-upload" "$out"
# docs
expect "D1: the page says the host uploads and stops itself" 0 0 "upload.conf" "$(tr '\n' ' ' < "$page")"
expect "D1: the page names the boot unit" 0 0 "p2-s1-sudoers-rm" "$(tr '\n' ' ' < "$page")"
pagetext="$(tr '\n' ' ' < "$page")"
expect "D2: the page says step 1 tries the upload and names the override" 0 0 "test file.*--upload-unchecked" "$pagetext"
expect "D2: the page says how long a missing folder is waited for" 0 0 "no new file for 3 minutes" "$pagetext"
expect "D3: the temporary volume goes only after the raw archive is in S3" 0 0 "temporary volume may be deleted only when" "$pagetext"
for d in "$DIFFS" "$STATUSES" "$FILLS" "$MISC"; do
  sed -n '/temporary volume may be deleted only when/,/^## /p' "$page" | grep -q "$d" && ok "D3: with $d in its file list" || bad "D3: with $d in its file list"
done

# ==== the gate findings of PR 136 ====
# L1: the stop checks read native's binary once, and again only when its process or its file is another one.
stub stat '[ "$1 $2" = "-L -c" ] || exit 9
[ -e "$HOME/stat-broken" ] && exit 1
/usr/bin/stat -L -c "$3" "$4" 2> /dev/null || /usr/bin/stat -L -f %d:%i "$4"' # GNU, else macOS
h1="$work/hash1"
hashed() { # hashed CODE : native is process 77; $HOME/reads has a line for each time its binary is read whole
  rm -rf "$h1"; mkbin "$h1"; cp -R "$h1/proc/77" "$h1/proc/78"; echo 77 > "$h1/pid"
  fn "$h1" "$stops"'sched 400; at_min 100; PROC="$HOME/proc"; native_pid() { cat "$HOME/pid"; }; native_majflt() { :; }
    sha256sum() { echo read >> "$HOME/reads"; command sha256sum "$@"; }; record_hash start; for i in 1 2 3; do check_stops; done; '"$1"'; echo WENT-ON'
}
reads() { wc -l < "$h1/reads" | tr -d ' '; }
out="$(hashed :)"; expect "L1: the stop checks go on with the same binary" 0 $? "^WENT-ON" "$out"
[ "$(reads)" = 1 ] && ok "L1: it is read once, not at each check" || bad "L1: it is read once, not at each check ($(reads) times)"
out="$(hashed 'echo 78 > "$HOME/pid"; check_stops; check_stops')"; expect "L1: another process of the same build goes on" 0 $? "^WENT-ON" "$out"
[ "$(reads)" = 2 ] && ok "L1: and is read once more" || bad "L1: and is read once more ($(reads) times)"
out="$(hashed 'echo other > "$HOME/new"; mv "$HOME/new" "$HOME/run-bin"; check_stops')"
expect "L1: another file under the same process number still stops" 3 $? "STOP CONDITION.*hash changed" "$out"
out="$(hashed ': > "$HOME/stat-broken"; check_stops; check_stops')"
[ "$(reads)" = 3 ] && ok "L1: a file that cannot be told apart is read each time" || bad "L1: a file that cannot be told apart is read each time ($(reads) times)"
out="$(hashed 'echo "aaa  x" > "$SESSION_DIR/binary-hash.txt"; HASHED_ID=""; record_hash capture-A; check_stops')"
expect "L1: a build that is recorded later and is not the start build still stops" 3 $? "STOP CONDITION.*hash changed" "$out"

# C1: a state file that native is still writing is never kept cut off and called ok.
c1="$work/c1"; own="$c1/hl/data/periodic_abci_states/20261201"; kept="$c1/session1/abci"
states() { # states CODE : no hard link works (two mounts); 9000.rmp is from before capture A, 10000.rmp after it, 10 of its 30 bytes written now
  rm -rf "$c1"; node_home c1; rm "$own"/*; mkdir -p "$c1/session1"
  echo before > "$own/9000.rmp"; touch -t 202612010000 "$own/9000.rmp"; touch -t 202612010100 "$c1/session1/capture-A.start"
  printf 0123456789 > "$own/10000.rmp"
  fn "$c1" "$clock"'own="$HL_HOME/data/periodic_abci_states/20261201"; ln() { return 1; }
    whole() { printf 012345678901234567890123456789 > "$own/10000.rmp"; touch -t 202612010200 "$own/10000.rmp"; }; '"$1"
}
size() { wc -c < "$1" 2> /dev/null | tr -d ' '; }
out="$(states 'link_new_states')"; expect "C1: a state that changed just now is left for the next look, and that is said" 0 $? "10000.rmp changed [0-9]* s ago" "$out"
[ ! -e "$kept/10000.rmp" ] && ok "C1: and is not in abci/" || bad "C1: and is not in abci/ ($(size "$kept/10000.rmp") bytes)"
out="$(states 'link_new_states; whole; link_new_states')"
[ "$(size "$kept/10000.rmp")" = 30 ] && ok "C1: at the next look the whole file is kept" || bad "C1: at the next look the whole file is kept ($(size "$kept/10000.rmp") bytes)"
out="$(states 'whole; cp() { command cp "$@"; echo more >> "$own/10000.rmp"; }; link_new_states; cat "$SESSION_DIR/STATUS.txt"')"
expect "C1: a file that changes while it is copied is said" 0 $? "ATTENTION: state file .*10000.rmp was not kept" "$out"
[ -z "$(ls "$kept")" ] && ok "C1: and neither it nor a part of it is kept" || bad "C1: and neither it nor a part of it is kept: $(ls "$kept")"
out="$(states 'whole; cp() { command cp "$@"; printf 0123 > "${!#}"; }; link_new_states')"
[ -z "$(ls "$kept")" ] && ok "C1: nor a copy that is shorter than the file" || bad "C1: nor a copy that is shorter than the file: $(ls "$kept")"
out="$(states 'mkdir "$SESSION_DIR/abci"; cp "$own/10000.rmp" "$SESSION_DIR/abci/"; whole; recheck_states')"
[ "$(size "$kept/10000.rmp")" = 30 ] && ok "C1: after native has stopped a cut-off copy is made again" || bad "C1: after native has stopped a cut-off copy is made again ($(size "$kept/10000.rmp") bytes)"
expect "C1: and that is recorded" 0 0 "10000.rmp: the copy had another size" "$(cat "$c1/session1/states.txt" 2> /dev/null)"
out="$(states 'mkdir "$SESSION_DIR/abci"; cp "$own/10000.rmp" "$SESSION_DIR/abci/"; whole; cp() { return 1; }; recheck_states; echo WENT-ON')"
expect "C1: one that cannot be made again ends nothing and is said" 0 $? "ATTENTION: state file .*10000.rmp.*taken out" "$out"
[ ! -e "$kept/10000.rmp" ] && ok "C1: and is not left as if it were good" || bad "C1: and is not left as if it were good"
out="$(states 'mkdir "$SESSION_DIR/abci"; echo x > "$SESSION_DIR/abci/8000.rmp"; recheck_states; echo WENT-ON')"
expect "C1: a state that native has deleted since is kept, and named" 0 $? "8000.rmp: native's own file is gone" "$out"
[ -e "$kept/8000.rmp" ] && ok "C1: it is still there" || bad "C1: it is still there"
out="$(states 'unset -f ln; whole; link_new_states; recheck_states; [ "$SESSION_DIR/abci/10000.rmp" -ef "$own/10000.rmp" ] && echo SAME-FILE')"
expect "C1: under one mount it is a link, and nothing is copied" 0 $? "SAME-FILE" "$out"
out="$(states 'touch -t 202612010030 "$own/10000.rmp"; echo now > "$own/11000.rmp"; : > "$SESSION_DIR/capture-A.start"; link_state_before; ls "$SESSION_DIR/abci"')"
expect "C1: the state from before capture A is the newest that is finished" 0 $? "^10000.rmp" "$out"
refute "C1: and not the one still being written" "^11000.rmp" "$out"
# N1: the state the window starts from may have been finished in the last minute before capture A.
fresh='rm "$own"/*; mkdir -p "$SESSION_DIR"; printf 0123456789 > "$own/9000.rmp"; sleep 1; : > "$SESSION_DIR/capture-A.start"; link_state_before; '
aged='settled() { return 0; }; '
out="$(states "$fresh"'link_new_states; ls "$SESSION_DIR/abci"')"
refute "N1: a state finished just before capture A is not taken before it has settled" "^9000.rmp" "$out"
out="$(states "$fresh$aged"'link_new_states; cat "$SESSION_DIR/abci/9000.rmp"')"
expect "N1: once it has settled a later look keeps it whole" 0 $? "0123456789$" "$out"
out="$(states "$fresh"'rm "$own/9000.rmp"; link_new_states; echo WENT-ON')"
expect "N1: one that native deleted before it settled stops nothing" 0 $? "WENT-ON" "$out"
out="$(states 'touch -t 202612010030 "$own/10000.rmp"; echo now > "$own/11000.rmp"; sleep 1; : > "$SESSION_DIR/capture-A.start"; link_state_before; '"$aged"'link_new_states; ls "$SESSION_DIR/abci"')"
expect "N1: with an older finished state there both are kept: the older" 0 $? "^10000.rmp" "$out"
expect "N1: and the newer" 0 0 "^11000.rmp" "$out"
refute "N1: but none from before the older one" "^9000.rmp" "$out"
out="$(HOME="$work/home" SESSION1_DIR="$work/home/session1" bash "$script" --dry-run)"
[ "$(grep -n 'CHECK: the state files in abci/' <<< "$out" | cut -d: -f1)" -lt "$(grep -n 'CHECK: the recording, item by item' <<< "$out" | cut -d: -f1)" ] 2> /dev/null && ok "C1: step 7 compares the states before it checks the recording" || bad "C1: step 7 compares the states before it checks the recording"

# S1: a native that runs already, or a service that can start one, refuses the session.
node_home s1
out="$(fn "$work/s1" preflight)"; expect "S1: with none running the preflight passes and says so" 0 $? "ok: no native runs and hl-visor.service is off" "$out"
for n in hl-visor hl-node; do out="$(T_RUNS=$n fn "$work/s1" preflight)"; pf_refuses "S1: $n runs" "$n is running" "$out" $?; done
for n in active activating; do out="$(T_OLD_ACTIVE=$n fn "$work/s1" preflight)"; pf_refuses "S1: the old service is $n" "hl-visor.service is $n" "$out" $?; done
out="$(T_OLD_ENABLED=enabled fn "$work/s1" preflight)"; pf_refuses "S1: the old service is enabled" "hl-visor.service is enabled" "$out" $?
out="$(T_PGREP=127 fn "$work/s1" preflight)"; pf_refuses "S1: pgrep does not work" "pgrep -x hl-node failed (exit 127)" "$out" $?
mkdir "$work/s1/host"; printf '#!/bin/sh\necho "tune $*" >> "$HOME/calls"\n' > "$work/s1/host/tune.sh"; chmod +x "$work/s1/host/tune.sh"
late_native() { # late_native ARGS : one that comes up after step 1
  rm -rf "$work/s1/session1" "$work/s1/calls"; mkdir "$work/s1/session1"; echo 1 > "$work/s1/session1/start_epoch"
  T_RUNS=hl-node T_LINUX=1 fn "$work/s1" 'here="$HOME/host"; '"$polls"'step1() { step_begin 1 x 1; }; main --i-have-ahmeds-yes --port-3001-closed '"$1"
}
for a in "" "--only 2"; do
  out="$(late_native "$a")"; expect "S1: step 2 ($a) looks again and refuses" 2 $? "REFUSED: hl-node is running" "$out"
  refute "S1: it starts no second one and packs nothing ($a)" "unit=visor-A\|STEP7" "$(cat "$work/s1/calls")$out"
  expect "S1: STATUS.txt has it ($a)" 0 0 "ATTENTION: REFUSED: hl-node is running" "$(cat "$work/s1/session1/STATUS.txt")"
  n="$(grep -c '^tune --undo$' "$work/s1/calls")"; [ "$n" = "$([ -z "$a" ] && echo 1 || echo 0)" ] && ok "S1: the tune is put back only when the session ends there ($a)" || bad "S1: the tune is put back only when the session ends there ($a): $n"
done

# S6: with a bad signature of hl-visor the hl-node on the disk is not run at all.
node_home s6; sed -i.bak '1a\
echo "ran $*" >> "$HOME/node-calls"
' "$work/s6/hl-node"
out="$(fn "$work/s6" preflight)"; expect "S6: with a good signature the preflight runs hl-node" 0 $? "ran .*compute-l4-snapshots" "$out$(cat "$work/s6/node-calls")"
rm "$work/s6/node-calls"; : > "$work/s6/bad-sig"
out="$(fn "$work/s6" preflight)"; pf_refuses "S6: a bad signature" "signature" "$out" $?
[ ! -e "$work/s6/node-calls" ] && ok "S6: and hl-node is not run" || bad "S6: and hl-node is not run: $(cat "$work/s6/node-calls")"
expect "S6: what was left out is named" 0 0 "not checked: compute-l4-snapshots" "$out"

# L2: a failed snapshot may have loaded native too, so its line has the time as well.
node_home l2; mkdir "$work/l2/session1"
fn "$work/l2" 'curl() { return 28; }; take_snapshot later' > /dev/null
expect "L2: a failed snapshot is recorded with its time" 0 0 "^later FAILED .* wall_ms [0-9]* at 20[0-9-]*T[0-9:]*Z\$" "$(cat "$work/l2/session1/snapshots.txt")"

# L3: test b reads only the block times written since the restart, not those of the whole session.
node_home l3; bt="$work/l3/hl/data/node_fast_block_times/hourly/20261201"; mkdir "$work/l3/session1"
echo '{"height":7,"apply_duration":5}' > "$bt/5"; echo '{"height":8,"apply_duration":0.25}' > "$bt/6"
touch -t 202612010000 "$work/l3/session1/start_marker"; touch -t 202612010100 "$bt/5"; touch -t 202612010200 "$work/l3/session1/test-restart.marker"
expect "L3: test b sums the files written since the restart" 0 0 "^1 0.250000\$" "$(fn "$work/l3" 'sum_apply 0 9')"

# S9: after a failed pack the last line fits what the host does next.
for n in yes no; do
  packed; if [ "$n" = yes ]; then echo x > "$c/upload.conf"; fi
  out="$(T_TAR=fail fn "$k" "$seven"'bash() { :; }; step7')"; rc=$?
  if [ "$n" = yes ]; then expect "S9: with an upload.conf it says that the machine powers off" 4 "$rc" "PACK FAILED.*powers off in 2 min and the sudo grant is gone.*needs a new start, then hl-visor.service turned off first, the volume mounted and the grant" "$out"
  else expect "S9: without one that it stays on" 4 "$rc" "PACK FAILED.*The machine is on and billed" "$out"; fi
done

# S8: what comes out of the archives names the machine and the bucket too: git ignores it, and the page says what it holds.
for f in session1/run.log host-before/x host-after/x upload.conf replay/x got/replay/raw/x got/replay/session/replay.log; do
  git -C "$here/.." check-ignore -q --no-index "$f" && ok "S8: git ignores $f" || bad "S8: git ignores $f"
done
git -C "$here/.." check-ignore -q --no-index formal/replay/run.sh && bad "S8: but not our own formal/replay" || ok "S8: but not our own formal/replay"
expect "S8: the page names the asset tag and the bucket among what records.tgz holds" 0 0 "No file from .records.tgz. is committed[^|]*asset tag[^|]*upload.conf[^|]*bucket" "$pagetext"

# C2, C3, S1, S2, S3: what only the page can say.
expect "C2: the page gives the least disk speed and calls it an estimate" 0 0 "At least \*\*1,000 MB/s\*\*. This is an estimate" "$pagetext"
expect "C2: with the arithmetic of the check" 0 0 "173 GB / 300 s = 577 MB/s" "$pagetext"
[ "$(fn "$work/home" 'echo "$CHECK_S $((PACK_STOP_MIN * 60 - STOP_WAIT_S - CHECK_S - PACK_RESERVE_S))"')" = "300 900" ] && ok "C2: on the script's own limits" || bad "C2: on the script's own limits: change the page too"
expect "C2: and how to read it back" 0 0 "describe-volumes.*Throughput.*iflag=direct" "$pagetext"
expect "C3: the page mounts the volume over native's folder" 0 0 "mount --bind /mnt/s1/hl <NODE_HOME>/hl" "$pagetext"
expect "C3: with the session folder under the same mount" 0 0 "<SESSION_DIR>. is .<NODE_HOME>/hl/session1" "$pagetext"
expect "S1: the page turns native's own service off before the download" 0 0 "systemctl disable --now hl-visor.service.*curl -sSf https://binaries.hyperliquid.xyz/Mainnet/hl-visor " "$pagetext"
expect "S2: the page tests the removal with a file that grants nothing" 0 0 "removal test, grants nothing' > /etc/sudoers.d/90-session1.*systemctl reboot.*test ! -e /etc/sudoers.d/90-session1" "$pagetext"
expect "S12: and sees that file before the reboot, which is a block of its own" 0 0 "removal test, grants nothing' > /etc/sudoers.d/90-session1 *\`\`\`.*test -s /etc/sudoers.d/90-session1 && echo THERE && cat /proc/sys/kernel/random/boot_id *\`\`\`[^\`]*\`send-command\`[^\`]*\`\`\` *systemctl reboot *\`\`\`" "$pagetext"
expect "S12: the real grant comes after the removal was seen, only when sudo is refused without it, is checked first, and the block stops at the first failure" 0 0 "echo REMOVED.*\`\`\` *set -e *sudo -u <NODE_USER> -H sudo -V > /dev/null *rc=0; sudo -u <NODE_USER> -H sudo -n true || rc=.? *\[ \"\$rc\" = 1 \] *echo '<NODE_USER> ALL=(ALL) NOPASSWD: ALL' > /root/90-session1 *visudo -cf /root/90-session1 *install -m 0440 /root/90-session1 /etc/sudoers.d/90-session1 *rm /root/90-session1 *sudo -u <NODE_USER> -H sudo -n true && echo GRANTED *\`\`\`" "$pagetext"
expect "S11: the volume is encrypted, and the page says what to do when it is not" 0 0 "create it with .--encrypted.\. Before it is attached, this must print .True.: *\`\`\` *aws ec2 describe-volumes --volume-ids <VOLUME> --region <REGION> --query 'Volumes\[\].Encrypted' --output text *\`\`\` *If it prints .False., do not attach or format it: [^\`]*Make a new one with .--encrypted. and check that one" "$pagetext"
expect "S11: the look at the disk ends well only on exit 2 of blkid for a disk that is there" 0 0 "\`\`\` *set -e *lsblk -o [A-Z,]* *\[ -b <DEVICE> \] *rc=0; blkid -p <DEVICE> || rc=.?; \[ \"\$rc\" = 2 \] && echo EMPTY *\`\`\`" "$pagetext"
expect "S11: after a failed format the page stops the machine" 0 0 "echo FORMATTED *\`\`\`[^\`]*mount nothing[^\`]*\`\`\` *aws ec2 stop-instances --instance-ids <INSTANCE> --region <REGION> *\`\`\`" "$pagetext"
expect "S11: mkfs is a block of its own that checks the disk itself" 0 0 "\`\`\` *rc=0; blkid -p <DEVICE> || rc=.?; . \"\$rc\" = 2 . && .*SERIAL <DEVICE>.*<VOLUME_ID_WITHOUT_DASH>.*&& mkfs.ext4 <DEVICE> && echo FORMATTED *\`\`\`" "$pagetext"
[ "$(grep -c 'mkfs.ext4 <DEVICE>' "$page")" = 1 ] && ok "S11: and mkfs stands nowhere else" || bad "S11: and mkfs stands nowhere else"
expect "S10: after a boot native's service goes off before the volume is mounted, and the mounts are a block of their own" 0 0 "after a boot, in this order.*systemctl disable --now hl-visor.service *rc=0; pgrep -a 'hl-visor|hl-node' || rc=.?; \[ \"\$rc\" = 1 \] && echo NONE-RUNS *\`\`\`.*\`\`\` *set -e *dev=\".(lsblk -dnpo NAME,SERIAL | awk '.2 == \"<VOLUME_ID_WITHOUT_DASH>\" { print .1 }')\" *\[ -b \"\$dev\" \] *mount \"\$dev\" /mnt/s1 *mount --bind /mnt/s1/hl <NODE_HOME>/hl *\`\`\`" "$pagetext"
# send-command reports the exit of a block's last command, so a good result must be exit 0 and an earlier failure must stop the block.
none="rc=0; pgrep -a 'hl-visor|hl-node' || rc=\$?; [ \"\$rc\" = 1 ] && echo NONE-RUNS"
[ "$(grep -cF -- "$none" "$page") $(grep -c '^ *pgrep ' "$page")" = "2 0" ] && ok "P6: both looks for a node take exit 1 of pgrep, and only that, as good" || bad "P6: both looks for a node take exit 1 of pgrep, and only that, as good"
for l in "systemctl disable --now hl-visor.service" "sudo -u <NODE_USER> -H curl -sSf https://binaries.hyperliquid.xyz/Mainnet/hl-visor -o" "install -m 0644 <REPO_DIR>/host/p2-s1-sudoers-rm.service" "mkdir -p /mnt/s1" "dd if=/dev/zero of=/mnt/s1/speed.tmp"; do
  n="$(awk -v l="$l" '{ sub(/^ +/, "") } index($0, l) == 1 { n++; if (prev == "set -e") s++ } { prev = $0 } END { print n + 0, s + 0 }' "$page")"
  [ "${n% *}" -gt 0 ] && [ "${n% *}" = "${n#* }" ] && ok "P6: set -e stands before: $l" || bad "P6: set -e stands before: $l (blocks, with set -e: $n)"
done
# The quotes in the blocks break a command typed into --parameters, so the page makes a file; its own command is run here.
[ "$(grep -c -- '--parameters file://<FILE>$' "$page") $(grep -c -- '--parameters ' "$page")" = "1 1" ] && ok "P3: send-command takes its parameters from a file, everywhere" || bad "P3: send-command takes its parameters from a file, everywhere"
conv="$(grep "^ *python3 -c '" "$page")"; conv="${conv%<BLOCK_FILE> > <FILE>}"
printf '%s\n' "set -e" "$none" 'dev="$(echo a\b)"' > "$work/block"
out="$(bash -c "$conv"' "$1"' page "$work/block" | python3 -c 'import json, sys; d = json.load(sys.stdin); print("\n".join(d["commands"])); print(d["executionTimeout"])')"
[ "$out" = "$(cat "$work/block"; echo "['3600']")" ] && ok "P3: and that file holds a block with its quotes unchanged" || bad "P3: and that file holds a block with its quotes unchanged: $out"
expect "N2: and so in the recovery after exit 4" 0 0 "Exit 4, .PACK FAILED.*disable --now hl-visor.service. before anything else.*the volume mounted again" "$pagetext"
expect "S13: records.tgz is unpacked into a folder that git ignores" 0 0 "mkdir session1 && tar -xzf records.tgz -C session1" "$pagetext"
expect "S3: the page names the grant file as the only one" 0 0 "without a password, by the file ./etc/sudoers.d/90-session1. and by no other" "$pagetext"

exit "$fail"
