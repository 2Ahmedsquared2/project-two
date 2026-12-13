# Things you need to run Project Two yourself

A checklist for moving Project Two to Claude Code. Names only: no secret values
are in this file or anywhere in the repo. Status is as of 2026-12-13
(`main` at `93dc390`).

## 1. Where the project stands

- **End goal:** an open-source, non-validator Hyperliquid node in Rust that
  replays HyperCore blocks and serves L2/L4 order books faster than the
  official closed-source `hl-node`, then an HFT path (node output -> strategy
  -> signed order) with the lowest tick-to-order latency and tail (p99, p99.9).
- **Done (all local, offline, no keys):**
  - Phase 1 ground truth: reference order book (`hl-book-ref`), dataset format
    and converters (`hl-dataset`, `hl-node-convert`), divergence checker
    (`book-check`), golden datasets (`golden/`).
  - Testnet-only signer and order client (`hl-order`), byte-identical to the
    Python SDK by golden vectors; mainnet is not constructible; nothing is sent.
  - Replay/latency harness (`hl-replay`, `hl-latency`, `hl-race`,
    `hl-capture`, `hl-warm`), block-replay pipeline with `hl-exec` wired into
    `p2-node` (PRs #94, #95).
  - Formal proofs and fuzzing (`formal/`, `fuzz/`), secrets hygiene
    (gitleaks hook, `.env.example`, secret-scan workflow, PR #93).
- **Left to do:**
  1. Create the Tokyo host and run the reference `hl-node` (plan only so far,
     `docs/NODE_SETUP.md`; needs your approval because it costs money).
  2. Record real `hl-node` output and run `book-check` against it (L4 ground
     truth, oid-assignment rule still unverified, `docs/ACTION_ORDERING.md`).
  3. Measure local node vs public WebSocket latency (`docs/LATENCY_PROBE.md`).
  4. Testnet order probe: actually send signed orders to testnet (transport not
     built yet; `docs/ORDER_CLIENT.md` lists what is unverified).
  5. HFT path on the host (`docs/HFT_PATH.md`, design only, not measured).
  6. Long term: our own node replaying HyperCore (Phase 3+). Mainnet orders
     need your explicit approval and a separate PR.

## 2. Accounts and logins

| Need | What for | Where |
|---|---|---|
| GitHub account `2Ahmedsquared2` (owner) | Repo `2Ahmedsquared2/project-two`; related: `hyperliquid-node-streaming`, `hypersdk`, `rust-async-runtime-latency`, `p2-trading-agent` | github.com |
| AWS account (Tokyo, `ap-northeast-1`) | The node host; today only the AWS Reason touches it | console.aws.amazon.com |
| Hyperliquid testnet account + wallet | Testnet order probe (testnet funds via the testnet faucet) | app.hyperliquid-testnet.xyz |
| Anthropic / Claude Code subscription or API key | Running the work in Claude Code | console.anthropic.com / claude.ai |
| Optional: 0xArchive account | Historical Hyperliquid data | 0xarchive (their dashboard) |

## 3. Secrets and API keys (names only)

The code reads **no credentials today** (`.env.example`). These are the names
stored in Reason today that relate to this project; copy their values into
your own `.env` (gitignored) or a password manager, never into the repo.

| Name | What it is for | Provider that makes/shows it |
|---|---|---|
| `TESTNET_USER_KEY` | Private key of the Hyperliquid **testnet** wallet for signing testnet orders (testnet only) | Your wallet (e.g. MetaMask/Rabby export) or a Hyperliquid testnet API wallet at app.hyperliquid-testnet.xyz -> API |
| `GITHUB_PAT` | Push/PR access to the repos if you are not using `gh auth login` | github.com -> Settings -> Developer settings -> Personal access tokens |
| `OXARCHIVE_API_KEY` | Optional historical market data | 0xarchive dashboard |
| AWS credentials (none stored; use SSO / `aws configure sso`) | Creating and reaching the host (SSM, not SSH) | AWS IAM Identity Center |
| `ANTHROPIC_API_KEY` (only if not on a subscription) | Claude Code | console.anthropic.com |

Not needed for Project Two (belong to other projects): `CURSOR_API_KEY`,
`CURSOR_GITHUB_TOKEN`, `JEV_API_KEY`, `PRIVY_APP_ID`, `PRIVY_APP_SECRET`,
`TRADING_AGENT_OPENAI_API_KEY`, `TRADING_EVAL_ANTHROPIC_API_KEY`.

Non-secret build knobs (optional): `HL_REPLAY_GIT_SHA`, `HL_CAPTURE_BIN`,
`HL_SIGN_N`, `PROPTEST_CASES`.

## 4. Wallets

- **Testnet wallet** for the order probe: its key is `TESTNET_USER_KEY`. Keep
  only testnet funds on it. No mainnet wallet is needed or allowed yet.
- The address `0x14791697260E4c9A71f18484C9f997B308e59325` in
  `docs/ORDER_CLIENT.md` is a public throwaway test key from the SDK golden
  vectors, not a real wallet.

## 5. Machines

- **Dev machine:** any Linux/macOS box with the Rust toolchain from
  `rust-toolchain.toml` (install `rustup`), plus Python 3 with the
  `hyperliquid-python-sdk` only to regenerate golden vectors
  (`scripts/gen_hl_order_golden.py`). Local gate: `scripts/check.sh`.
- **Node host (not created yet):** Ubuntu 24.04, 16 vCPU, 128 GB RAM,
  500 GB+ SSD (output is ~100 GB/day), AWS Tokyo AZ ID `apne1-az1`,
  PHC-capable current-gen instance, precision-time placement group, IMDSv2,
  SSM access, inbound only ports 4001/4002; info port 3001 never public.
- Optional: `gitleaks` installed for the pre-commit hook.

## 6. Services and data

- `hl-visor` / `hl-node` binary from `binaries.hyperliquid.xyz` (verify with
  the GPG key in the `hyperliquid-dex/node` repo).
- Gossip seed IPs from the public info API (`{"type":"gossipRootIps"}`) in
  `~/override_gossip_config.json`.
- Public Hyperliquid API/WebSocket (mainnet read-only) and the testnet API
  `https://api.hyperliquid-testnet.xyz`.
- Recorded datasets: `golden/` is in the repo; real `hl-node` captures will
  live on the host (not in git).

## 7. Decisions only you can make

- Approve creating (and paying for) the Tokyo node host.
- When to move from testnet to mainnet (separate PR, your explicit sign-off).
