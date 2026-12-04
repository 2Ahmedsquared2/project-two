# AGENTS.md

Rules for every human and AI agent working in this repository. Based on the team template (13 sections).

## 1. Project
Project Two: an open-source, non-validator Hyperliquid node in Rust that replays HyperCore blocks and serves L2/L4 order books (see `README.md`). Owner Reason: CI/CD for quality; public repository. Assume everything WILL be public.
- Layout: Rust workspace in `crates/` (`hl-book-ref`, `hl-dataset`, `hl-latency`, `hl-alloc-gate`, `hl-order`, `hl-replay`, `book-check`, `hl-node-convert`), plus `golden/`, `fuzz/`, `formal/`, `bench/`, `docs/`, `scripts/`.
- Toolchain pinned in `rust-toolchain.toml`; floats banned by `clippy.toml` (integer ticks and lots only); `#![forbid(unsafe_code)]` workspace-wide.
- Build/test: `scripts/check.sh` (fmt, clippy `-D warnings`, tests, docs, golden vectors). No GitHub Actions minutes: run it locally and put the output in the PR.
- Testnet-only signing; mainnet must not be constructible. Benchmarks back every performance claim.

## 2. Secrets and config
- Secrets and config ONLY in a gitignored `.env`. Commit `.env.example` with placeholders (KEY=changeme).
- Never put keys, tokens, passwords in code, tests, fixtures, logs, evidence files, READMEs, commit messages or PR bodies.

## 3. No infrastructure identifiers
- Never write AWS account IDs, instance IDs, IAM names, bucket names, IPs, hostnames of our machines. Use placeholders (123456789012, 192.0.2.x).

## 4. gitleaks before every commit
- Install: `pre-commit install` (hook: gitleaks, pinned >= 8.25). Run `gitleaks git --staged` before every commit. A commit on a public repo is permanent.
- On any hit: STOP, do not push, report to CTO (session 49ca65bc-665d-4d9a-8fe9-2505e1af17a0). Rotate first, then purge history.

## 5. Change only what you were asked to
- Read the code before editing. Smallest diff. Never rewrite, delete or "clean up" working code you were not asked to change. Unrelated problems: file an issue.

## 6. Tests first
- Write a failing test, then the code. Every bug fix gets a regression test. Never skip, delete or weaken a test or check to go green.

## 7. Error handling and input validation
- Validate all external input (types, ranges, sizes). Handle every error explicitly; no silent catch. Never log secrets or personal data.

## 8. Dependencies
- Add a dependency only if needed; check maintenance, licence, downloads, advisories. Commit the lockfile. Pin GitHub Actions to full commit SHAs.

## 9. Git workflow
- Never push to main. One small focused PR per change. Run the local check script (fmt, lint, typecheck, tests, gitleaks) before every push.

## 10. Review before merge
- Every PR is reviewed by CI/CD and passes its gate (gitleaks on diff + history, AGENTS.md from template, .gitignore, hook, CI secret-scan). No self-merge without that verdict.

## 11. Forbidden repos
- Never touch any strat-xyz repo (clone-to-change, push, PR, review, merge, close) without Ahmed's explicit OK for that task.

## 12. Reporting
- New repo: report to CTO (name, visibility, first SHA, checklist, gitleaks result). Leaks and blockers: report to CTO immediately.

## 13. Done means verified
- Never claim done without running the check and quoting command + result. Say what was not verified.
