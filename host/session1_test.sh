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
'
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

exit "$fail"
