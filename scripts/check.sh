#!/usr/bin/env bash
# The local PR gate. Ahmed is out of GitHub Actions minutes, so this runs on the
# developer's machine and its output goes in the PR description.
set -euo pipefail
cd "$(dirname "$0")/.."
echo "== cargo fmt --all --check";   cargo fmt --all --check
echo "== cargo clippy -D warnings";  cargo clippy --workspace --all-targets -- -D warnings
# hl-replay is the only crate with cargo features: lint the configurations the
# workspace run above (default features) does not build.
echo "== cargo clippy -D warnings (hl-replay --no-default-features)"
cargo clippy -p hl-replay --no-default-features --all-targets -- -D warnings
echo "== cargo clippy -D warnings (hl-replay --features prototype-signer)"
cargo clippy -p hl-replay --features prototype-signer --all-targets -- -D warnings
echo "== cargo clippy -D warnings (hl-replay --no-default-features --features prototype-signer)"
cargo clippy -p hl-replay --no-default-features --features prototype-signer --all-targets -- -D warnings
echo "== cargo test";                cargo test --workspace
# The workspace run above tests hl-replay with default features only: a test
# that breaks only without the io_uring arms must fail the gate too (#73).
echo "== cargo test (hl-replay --no-default-features)"
cargo test -p hl-replay --no-default-features
echo "== cargo doc";                 RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
echo "== golden vectors"
cargo run -q -p book-check -- golden/basic.jsonl
cargo run -q -p book-check -- golden/l2.jsonl
cargo run -q -p book-check -- golden/basic.jsonl --candidate hl-exec
cargo run -q -p book-check -- golden/l2.jsonl --candidate hl-exec
# A check that compared no book must fail, not pass: strip the book records.
nobooks="$(mktemp)"
grep -v '"kind":"l[24]_book"' golden/basic.jsonl > "$nobooks"
# Exit 1 with its own message, so that a crash does not count as caught.
nobooks_exit=0
nobooks_err="$(cargo run -q -p book-check -- "$nobooks" 2>&1 > /dev/null)" || nobooks_exit=$?
rm -f "$nobooks"
if [ "$nobooks_exit" != 1 ] || [[ "$nobooks_err" != *"FAIL: compared 0 books"* ]]; then
  echo "book-check on a dataset with no book records: exit $nobooks_exit, not the expected failure: $nobooks_err"; exit 1
fi
for bad in golden/basic-corrupt-*.jsonl golden/l2-corrupt-*.jsonl; do
  if cargo run -q -p book-check -- "$bad"; then
    echo "golden corrupt vector $bad was NOT caught"; exit 1
  fi
done
cargo run -q -p book-check -- golden/replay.jsonl --replay > /dev/null
for bad in "golden/replay-corrupt-modify-queue.jsonl --replay" "golden/replay.jsonl --replay --no-stp"; do
  # shellcheck disable=SC2086
  if cargo run -q -p book-check -- $bad > /dev/null 2>&1; then
    echo "golden replay vector '$bad' was NOT caught"; exit 1
  fi
done
# Node-output converter: golden node files -> dataset -> book-check.
node_out="$(mktemp -d)"
trap 'rm -rf "$node_out"' EXIT
node_convert() {
  cargo run -q -p hl-node-convert -- --meta golden/node/meta.json \
    --diffs golden/node/node_raw_book_diffs --statuses golden/node/node_order_statuses \
    --seed golden/node/seed.json --coin BTC --coin PURR/USDC --check "$1" --out "$2" > /dev/null
}
node_convert golden/node/check.json "$node_out/ok.jsonl"
cargo run -q -p book-check -- "$node_out/ok.jsonl"
node_convert golden/node/check-corrupt-queue.json "$node_out/bad.jsonl"
if cargo run -q -p book-check -- "$node_out/bad.jsonl"; then
  echo "golden node vector check-corrupt-queue.json was NOT caught"; exit 1
fi
echo "== python probe scripts (stdlib unittest)"
python3 -m unittest discover -s scripts/tests
echo "== python scan scripts (stdlib unittest)"
python3 -m unittest discover -s scripts
echo "== hl-order golden vectors (testnet signer vs Python SDK)"
cargo test -q -p hl-order --test golden
# Regenerate the vectors and diff them when the pinned SDK is importable
# (pip install --target "$HOME/pysdk" hyperliquid-python-sdk==0.24.0). Offline: no network calls.
if PYTHONPATH="${HL_PYSDK:-$HOME/pysdk}" python3 -c "import hyperliquid.utils.signing" 2>/dev/null; then
  PYTHONPATH="${HL_PYSDK:-$HOME/pysdk}" python3 scripts/gen_hl_order_golden.py | diff -q - golden/hl-order/vectors.json \
    || { echo "golden/hl-order/vectors.json drifted from the SDK generator"; exit 1; }
else
  echo "(python SDK not installed: skipping hl-order vector regeneration diff)"
fi
echo "== commands of docs/bench/SESSION1.md against host/session1.sh"
bash host/session1_page_test.sh
echo "== tests of host/session1.sh (stand-ins only)"
# They take about 8 minutes, so they run only when something they read differs from
# main, committed or not. Without origin/main to compare with they always run.
s1_reads=(host docs/bench/SESSION1.md .gitignore scripts/check.sh)
for tool in p2-node hl-node-convert book-check hl-block; do s1_reads+=("crates/$tool/src/main.rs"); done
s1_base="$(git merge-base origin/main HEAD 2> /dev/null || true)"
if [ -n "$s1_base" ] && git diff --quiet "$s1_base" -- "${s1_reads[@]}" &&
  [ -z "$(git ls-files --others --exclude-standard -- "${s1_reads[@]}")" ]; then
  echo "(nothing they read differs from main: skipped)"
else
  bash host/session1_test.sh | { grep -v '^ok ' || true; } # pipefail keeps the exit of the tests
  echo "(passed)"
fi
echo "all checks passed"
