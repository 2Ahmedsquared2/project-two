#!/bin/bash
# Before/after cost of hl-block's block decode at five loads, on one Mac.
#
#   bench/hl-block-decode.sh <replica_cmds file> <before-rev> [runs]
#
# "after" is HEAD of the checkout this script is in, "before" is <before-rev>.
# Both are built from `git archive` in a scratch folder, so uncommitted changes
# are not measured. Loads are cut from the given file by line size (bytes per
# block), each repeated as often as fits in 256 MB so that process start-up does
# not dominate:
#   idle      the smallest 2% of blocks
#   expected  the 2% around the median
#   peak      blocks ranked 97% to 99%
#   burst     the largest 0.5%
#   whole     the file as it is
# Each load runs [runs] times (default 5) per binary, order alternating.
# Columns: wall, user, sys (s), instructions, cycles, peak memory (bytes),
# 1-minute load average at the end of the run, exit code. These are totals per
# run; there is no per-block distribution.
#
# Wall time means something only on a quiet machine, so the script refuses to
# start above load average 2. FORCE=1 runs anyway: the output is then marked
# "not valid: machine under load" and proves only that the script works.
# OUT=<dir> changes the result folder, WORK=<dir> the scratch folder.
# Exit 0: done. 1: a run failed or the two census outputs differ. 2: usage,
# build or input error. 3: machine not quiet.
set -u
[ $# -ge 2 ] || { echo "usage: $0 <replica_cmds file> <before-rev> [runs]" >&2; exit 2; }
[ "$(uname -s)" = Linux ] || { echo "linux copy of the script" >&2; exit 2; }
HAVE_PERF=0; perf stat -x, -e instructions,cycles -o /dev/stdout true 2>/dev/null | grep -qE "^[0-9]+,,instructions" && HAVE_PERF=1
echo "perf counters: $HAVE_PERF"
[ -f "$1" ] || { echo "$1: not a file" >&2; exit 2; }
DATA=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
BEFORE_REV=$2
OLD_REV=${OLD_REV:?}
RUNS=${3:-5}
REPO=$(cd "$(dirname "$0")/.." && pwd)
AFTER_SHA=$(git -C "$REPO" rev-parse --short HEAD) || exit 2
BEFORE_SHA=$(git -C "$REPO" rev-parse --short "$BEFORE_REV") || exit 2
OLD_SHA=$(git -C "$REPO" rev-parse --short "$OLD_REV") || exit 2

LOAD1=$(cut -d' ' -f1 /proc/loadavg)
MARK=
SUFFIX=
if awk -v l="$LOAD1" 'BEGIN{exit !(l > 2)}'; then
  [ "${FORCE:-0}" = 1 ] || { echo "load average $LOAD1 is above 2: not a quiet machine (FORCE=1 to run anyway)" >&2; exit 3; }
  MARK="not valid: machine under load"
  SUFFIX=-not-valid-under-load
  echo "$MARK (load average $LOAD1)"
fi
WORK=${WORK:-${TMPDIR:-/tmp}/hl-block-decode-$BEFORE_SHA-$OLD_SHA-$AFTER_SHA}
OUT=${OUT:-$REPO/bench/results/hl-block-decode-$AFTER_SHA$SUFFIX}

mkdir -p "$WORK/loads" "$OUT" || exit 2
build() { # <name> <rev>
  mkdir -p "$WORK/$1-src" || return 1
  (set -o pipefail; git -C "$REPO" archive "$2" | tar -x -C "$WORK/$1-src") || return 1
  (cd "$WORK/$1-src" && CARGO_TARGET_DIR="$WORK/target-$1" cargo build --release --locked -p hl-block) || return 1
  cp "$WORK/target-$1/release/hl-block" "$WORK/hl-block-$1"
}
build before "$BEFORE_SHA" || exit 2
build old "$OLD_SHA" || exit 2
build after "$AFTER_SHA" || exit 2

for _ in $(seq 120); do awk -v l="$(cut -d' ' -f1 /proc/loadavg)" 'BEGIN{exit !(l < 0.5)}' && break; sleep 5; done
python3 -I - "$DATA" "$WORK/loads" <<'PY' || exit 2
import sys
src, out = sys.argv[1], sys.argv[2]
TARGET = 256 << 20
lines = []  # (length, offset) of every line that is not blank
with open(src, "rb") as f:
    off = 0
    for raw in f:
        if raw.strip():
            lines.append((len(raw), off))
        off += len(raw)
lines.sort()
n = len(lines)
if n < 400:
    sys.exit(f"{src}: {n} blocks, need at least 400 to cut four loads")
cuts = {
    "idle": (0.0, 0.02),
    "expected": (0.49, 0.51),
    "peak": (0.97, 0.99),
    "burst": (0.995, 1.0),
}
with open(src, "rb") as f:
    for name, (lo, hi) in cuts.items():
        pick = lines[int(n * lo):max(int(n * hi), int(n * lo) + 1)]
        chunk = []
        for length, offset in pick:
            f.seek(offset)
            b = f.read(length)
            chunk.append(b if b.endswith(b"\n") else b + b"\n")
        body = b"".join(chunk)
        reps = max(1, TARGET // len(body))
        with open(f"{out}/{name}", "wb") as w:
            for _ in range(reps):
                w.write(body)
        print(f"load {name}: {len(pick)} blocks of {pick[0][0]} to {pick[-1][0]} bytes, repeated {reps} times")
PY
ln -sf "$DATA" "$WORK/loads/whole"

ROWS=$OUT/rows.tsv
COMPARE=$OUT/census-compare.txt
: > "$COMPARE"
FAILED=0
printf 'load\tvariant\trun\twall\tuser\tsys\tinstructions\tcycles\tpeak_mem\tload1\texit\n' > "$ROWS"
for load in idle expected peak burst whole; do
  same=identical
  for i in $(seq 1 "$RUNS"); do
    case $(( (i - 1) % 3 )) in 0) order="before old after";; 1) order="after before old";; *) order="old after before";; esac
    for v in $order; do
      if [ "$HAVE_PERF" = 1 ]; then
        perf stat -x, -e instructions,cycles -o "$WORK/perf.txt" -- /usr/bin/time -f 'TIME %e %U %S %M' -o "$WORK/time.txt" "$WORK/hl-block-$v" census --json "$WORK/loads/$load" > "$WORK/census.$load.$v.json"
      else
        /usr/bin/time -f 'TIME %e %U %S %M' -o "$WORK/time.txt" "$WORK/hl-block-$v" census --json "$WORK/loads/$load" > "$WORK/census.$load.$v.json"
      fi
      code=$?
      [ "$code" = 0 ] || { FAILED=1; echo "$load $v run $i: exit $code" >&2; cat "$WORK/time.txt" >&2; }
      read -r _ r u sy m < <(grep '^TIME' "$WORK/time.txt" | tail -1)
      k=0; c=0
      if [ "$HAVE_PERF" = 1 ]; then k=$(awk -F, '$3 ~ /^instructions/{print $1}' "$WORK/perf.txt"); c=$(awk -F, '$3 ~ /^cycles/{print $1}' "$WORK/perf.txt"); fi
      printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$load" "$v" "$i" "$r" "$u" "$sy" "${k:-0}" "${c:-0}" "$((${m:-0} * 1024))" "$(cut -d' ' -f1 /proc/loadavg)" "$code" | tee -a "$ROWS"
    done
    cmp -s "$WORK/census.$load.before.json" "$WORK/census.$load.after.json" || same=DIFFERENT
    cmp -s "$WORK/census.$load.before.json" "$WORK/census.$load.old.json" || same=DIFFERENT
    sha256sum "$WORK/census.$load.before.json" "$WORK/census.$load.old.json" "$WORK/census.$load.after.json" | awk -v l="$load" -v i="$i" '{print l, i, $1}' >> "$OUT/census-sha256.txt"
  done
  [ "$same" = identical ] || FAILED=1
  echo "census output for $load: $same" | tee -a "$COMPARE"
done

{
  [ -z "$MARK" ] || echo "$MARK"
  echo "before $BEFORE_SHA, old $OLD_SHA, after $AFTER_SHA, runs $RUNS, load average at start $LOAD1"
  uname -srm
  lscpu | sed -n 's/^Model name: *//p'
  cat "$COMPARE"
  python3 -I - "$ROWS" <<'PY'
import csv, statistics, sys
rows = list(csv.DictReader(open(sys.argv[1]), delimiter="\t"))
cols = ["wall", "user", "instructions", "cycles", "peak_mem"]
print("load\tmetric\tbefore (median)\told (median)\tafter (median)\told vs before\tafter vs before\tbefore min..max\told min..max\tafter min..max")
for load in dict.fromkeys(r["load"] for r in rows):
    for c in cols:
        v = {k: [float(r[c]) for r in rows if r["load"] == load and r["variant"] == k] for k in ("before", "old", "after")}
        m = {k: statistics.median(x) for k, x in v.items()}
        p = lambda k: (m[k] - m["before"]) / m["before"] * 100 if m["before"] else 0.0
        mm = lambda k: f"{min(v[k]):.12g}..{max(v[k]):.12g}"
        print(f"{load}\t{c}\t{m['before']:.12g}\t{m['old']:.12g}\t{m['after']:.12g}\t{p('old'):+.2f}%\t{p('after'):+.2f}%\t{mm('before')}\t{mm('old')}\t{mm('after')}")
PY
  [ -z "$MARK" ] || echo "$MARK"
} | tee "$OUT/summary.txt"
exit "$FAILED"
