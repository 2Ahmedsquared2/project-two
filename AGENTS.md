# AGENTS.md

Rules for every human and AI agent working in this repository.

## Secrets
- Secrets and config only in a gitignored `.env`; `.env.example` holds placeholders only.
- Never commit keys, tokens, account IDs, instance IDs, IAM names, bucket names or IPs (code, docs, logs, evidence, commit messages, PR bodies).
- The gitleaks pre-commit hook must pass before every commit. On a hit: stop, do not push, report it. Treat this repo as public.

## Workflow
- Tests first: write the failing test, then the code.
- No direct pushes to main. Branch, open a PR, get an independent review (CI/CD), merge only when checks pass.
- Run the local checks (format, lint, typecheck, tests) before pushing. Never skip or weaken a check.
- Benchmarks back every performance claim.

## Project
Project Two: an open-source, non-validator Hyperliquid node in Rust that replays HyperCore blocks and serves L2/L4 order books (see `README.md`).
- Layout: Rust workspace in `crates/` (`hl-book-ref`, `hl-dataset`, `hl-latency`, `hl-order`, `hl-replay`, `book-check`, ...), plus `golden/`, `fuzz/`, `formal/`, `bench/`, `docs/`, `scripts/`.
- Toolchain pinned in `rust-toolchain.toml`; floats are banned by `clippy.toml` (integer ticks and lots only).
- Build/test: `scripts/check.sh` (fmt, clippy `-D warnings`, tests, docs, golden vectors). No GitHub Actions minutes: run it locally and put the output in the PR.
- Testnet-only signing; mainnet must not be constructible.
