# ACCOUNT_STATE_DESIGN.md: account state for the engine

A design, not code. The engine (`crates/hl-exec`) models only the order book. Most recorded blocks
need account state. This page says what state to keep, how it changes, where each check sits, what
host session 1's snapshot must hold, and how each rule is tested. Written 2026-12-14.

Tasks, numbered as in the project's block table: **3** positions and reduce-only, **4** perp margin
with `updateLeverage` and `updateIsolatedMargin`, **5** spot balances and holds, **7** limits
(open-order count, abstraction limit, open-interest cap, price band).

Clean room: public docs, the recorded public blocks and files the node writes. Nothing from the
`hl-node` binary or decompiled sources. No orders were placed.

## Labels

- **VERIFIED**: a public doc says it, and the page was read in this run. `D/` is
  `https://hyperliquid.gitbook.io/hyperliquid-docs/`.
- **OBSERVED**: counted in recorded blocks. The count and its command are given, or the rule id of
  `docs/MARGIN_AND_LIMITS.md` (short `M&L`, rules `R1` to `R44`, commands `C1` to `C5`) that holds them.
- **GUESS**: nobody has shown it. Build it behind a setting, never as fact. A doc fact that I know of
  but did not re-read in this run is also a GUESS here, with the page to re-read.
- **DECISION**: a choice of this design, with its reason.

Counts quoted from `M&L`, from `docs/ACTION_TYPES.md` and from the lead's block table were not rerun
for this page. No count of my own was run. Files A and B are those of `M&L`: 10,000 blocks each.

Docs read in this run: `D/trading/margining`, `D/trading/liquidations`, `D/trading/funding`,
`D/trading/account-abstraction-modes`, `D/for-developers/api/rate-limits-and-user-limits`,
`D/for-developers/api/info-endpoint`, `D/for-developers/api/info-endpoint/perpetuals`,
`D/for-developers/api/info-endpoint/spot`.

Reference read: NautilusTrader, `nautilustrader.io/docs/latest/concepts/accounting`. Taken from it:
(1) a balance is three numbers with `total == locked + free` always exact, and only two are stored;
(2) a cash account locks the notional of open buys and the quantity of open sells, which is rule R13
here; (3) a margin account reserves initial margin per open order plus margin for positions, which
is the first candidate for R2 and R9 here; (4) pre-trade checks read the free balance, they do not
recompute it. Not taken: its float-based prices and its event objects. Its positions page was not read.

## 0. What every task shares

### 0.1 Units (all integers)

| Quantity | Type | Unit | Bound, and why it cannot overflow |
|---|---|---|---|
| price | `Px(u64)` (exists) | ticks, `price = ticks / 10^px_decimals` | exists |
| size | `Sz(u64)` (exists) | lots, `size = lots / 10^szDecimals` | exists |
| notional of one fill or order | `u128` (exists in `OrderStatus::Placed`) | ticks x lots | `2^64 x 2^64 = 2^128` is one past `u128::MAX`; both factors are below `2^64`, so the product fits |
| perp notional in USDC | same number | micro-USDC | see below |
| USDC amount | `i64` | micro-USDC (6 decimals) | `2^63` micro = 9.2 x 10^12 USDC. No account holds nine trillion dollars. Every add is `checked_add`; a failure stops the block as an engine error, it never wraps |
| spot token amount | `u64` | the token's wei (`weiDecimals` of `spotMeta`) | checked at load per token, see 5.1 |

**Perp notional is already micro-USDC.** A perp price has at most `6 - szDecimals` decimals
(VERIFIED, `D/for-developers/api/tick-and-lot-size`, quoted in `M&L` R22). If the grid uses
`px_decimals = 6 - szDecimals`, then ticks x lots = USDC x 10^6 with no division. For spot the sum is
8, so ticks x lots = quote x 10^8. That `AssetGrid.px_decimals` is exactly `6 - szDecimals` for every
perp and `8 - szDecimals` for every spot pair is a GUESS: I did not read `p2-node grids`. The loader
must assert it per asset. An asset that fails gets a per-asset factor `10^(6 - px_decimals - szDecimals)`
(a multiply, never a divide, when the sum is under 6).

### 0.2 Ids

DECISION: users and assets get dense ids, so the hot path indexes arrays.

- `UserId(u32)`: given at first sight of an address. One hash map `address -> UserId` (the engine's
  `FxHasher`, preallocated). It is looked up **once per action** in the adapter, never per leg and
  never per fill. Bound: `u32` holds 4.29 x 10^9 users.
- `AssetIx(u16)`: the engine's book index (`by_asset` exists). Bound: 65,535 books; the public lists
  hold a few thousand.
- `TokenIx(u16)`: `index` of `spotMeta.tokens`.
- A resting order stores its owner's `UserId` next to the address it stores today, so a fill finds the
  maker's account with no hash. This changes the book slot (`crates/hl-exec` book code): it needs the
  latency review, because the slot is on the hot path.

### 0.3 Storage

| Table | Key | Storage | Why |
|---|---|---|---|
| `users` | `UserId` | `Vec<UserAcct>`, dense | one cache line per user for the fields every leg reads |
| `positions` | (`UserId`, `AssetIx`) | slab `Vec<Position>` plus one hash map `(u32, u16) -> slot` | users x assets is far too big to be dense (10^6 users x 10^3 assets). This is the one hash per leg |
| a user's positions | `UserId` | linked list through `Position.next_of_user: u32`, head in `UserAcct` | the cross margin check walks a user's positions without allocating |
| `spot` | (`UserId`, `TokenIx`) | slab plus hash map, as positions | same reason |
| per asset | `AssetIx` | `Vec<AssetState>`, dense | mark, oracle, open interest, cap, margin table |
| per token | `TokenIx` | `Vec<TokenInfo>`, dense, read-only after load | decimals |

All maps and slabs are preallocated from `Capacity` (new fields `users`, `positions`, `spot_cells`), as
the oid and cloid indexes are today. Growing still works but allocates, as today. DECISION: no cached
"account value" per user. Marks move for every user at every price update, so a cache would cost a
pass over all users per update. The check walks the user's own positions instead (most users hold a
few). Speed: not measured.

### 0.4 Undo

`Engine::resync` undoes a block. Account state needs the same. DECISION: a per-block journal of
`(cell id, old value)` pairs in a reused buffer, written on the first change of a cell in a block, as
`cloid_journal` does today. After a resync our account state is no longer native's unless the block's
fills are applied too: the adapter must feed `node_fills` of that block to a new
`Engine::resync_accounts`, or mark the accounts of every user in that block as unknown (their later
legs are then Unsupported). The second is the fallback when fills are not in the input.

### 0.5 One source for three hypotheses

Many rules below are guesses with two or three candidates. DECISION: each such rule is one value of an
`AccountRules` struct in `EngineConfig` (for example `ro_oversize: Clip | Refuse`). The replay tool can
then run the same window under each candidate and count wrong answers. A candidate becomes the default
only with zero wrong answers on a window it was not chosen on.
