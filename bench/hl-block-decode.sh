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
[ "$(uname -s)" = Darwin ] || { echo "macOS only: needs /usr/bin/time -l with CPU counters" >&2; exit 2; }
/usr/bin/time -l true 2>&1 | grep -q "instructions retired" || { echo "/usr/bin/time -l gives no CPU counters here (a sandbox blocks them)" >&2; exit 2; }
[ -f "$1" ] || { echo "$1: not a file" >&2; exit 2; }
DATA=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
BEFORE_REV=$2
RUNS=${3:-5}
REPO=$(cd "$(dirname "$0")/.." && pwd)
AFTER_SHA=$(git -C "$REPO" rev-parse --short HEAD) || exit 2
BEFORE_SHA=$(git -C "$REPO" rev-parse --short "$BEFORE_REV") || exit 2

LOAD1=$(sysctl -n vm.loadavg | awk '{print $2}')
MARK=
SUFFIX=
if awk -v l="$LOAD1" 'BEGIN{exit !(l > 2)}'; then
  [ "${FORCE:-0}" = 1 ] || { echo "load average $LOAD1 is above 2: not a quiet machine (FORCE=1 to run anyway)" >&2; exit 3; }
  MARK="not valid: machine under load"
  SUFFIX=-not-valid-under-load
  echo "$MARK (load average $LOAD1)"
fi
WORK=${WORK:-${TMPDIR:-/tmp}/hl-block-decode-$BEFORE_SHA-$AFTER_SHA}
OUT=${OUT:-$REPO/bench/results/hl-block-decode-$AFTER_SHA$SUFFIX}

mkdir -p "$WORK/loads" "$OUT" || exit 2
build() { # <name> <rev>
  mkdir -p "$WORK/$1-src" || return 1
  (set -o pipefail; git -C "$REPO" archive "$2" | tar -x -C "$WORK/$1-src") || return 1
  (cd "$WORK/$1-src" && CARGO_TARGET_DIR="$WORK/target-$1" cargo build --release --locked -p hl-block) || return 1
  cp "$WORK/target-$1/release/hl-block" "$WORK/hl-block-$1"
}
build before "$BEFORE_SHA" || exit 2
build after "$AFTER_SHA" || exit 2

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
    if [ $((i % 2)) = 1 ]; then order="before after"; else order="after before"; fi
    for v in $order; do
      /usr/bin/time -l "$WORK/hl-block-$v" census --json "$WORK/loads/$load" > "$WORK/census.$load.$v.json" 2> "$WORK/time.txt"
      code=$?
      [ "$code" = 0 ] || { FAILED=1; echo "$load $v run $i: exit $code" >&2; cat "$WORK/time.txt" >&2; }
      awk -v p="$load\\t$v\\t$i" -v l="$(sysctl -n vm.loadavg | awk '{print $2}')" -v x="$code" '
        / real /{r=$1;u=$3;s=$5} /instructions retired/{k=$1} /cycles elapsed/{c=$1} /peak memory footprint/{m=$1}
        END{printf "%s\t%s\t%s\t%s\t%.0f\t%.0f\t%d\t%s\t%s\n",p,r,u,s,k,c,m,l,x}' "$WORK/time.txt" | tee -a "$ROWS"
    done
    cmp -s "$WORK/census.$load.before.json" "$WORK/census.$load.after.json" || same=DIFFERENT
  done
  [ "$same" = identical ] || FAILED=1
  echo "census output for $load: $same" | tee -a "$COMPARE"
done

{
  [ -z "$MARK" ] || echo "$MARK"
  echo "before $BEFORE_SHA, after $AFTER_SHA, runs $RUNS, load average at start $LOAD1"
  uname -srm
  sysctl -n machdep.cpu.brand_string
  cat "$COMPARE"
  python3 -I - "$ROWS" <<'PY'
import csv, statistics, sys
rows = list(csv.DictReader(open(sys.argv[1]), delimiter="\t"))
cols = ["wall", "user", "instructions", "cycles", "peak_mem"]
print("load\tmetric\tbefore (median)\tafter (median)\tchange\tbefore min..max\tafter min..max")
for load in dict.fromkeys(r["load"] for r in rows):
    for c in cols:
        b = [float(r[c]) for r in rows if r["load"] == load and r["variant"] == "before"]
        a = [float(r[c]) for r in rows if r["load"] == load and r["variant"] == "after"]
        mb, ma = statistics.median(b), statistics.median(a)
        pct = (ma - mb) / mb * 100 if mb else 0.0
        print(f"{load}\t{c}\t{mb:.12g}\t{ma:.12g}\t{pct:+.2f}%\t{min(b):.12g}..{max(b):.12g}\t{min(a):.12g}..{max(a):.12g}")
PY
  [ -z "$MARK" ] || echo "$MARK"
} | tee "$OUT/summary.txt"
exit "$FAILED"
