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
exit "$fail"
