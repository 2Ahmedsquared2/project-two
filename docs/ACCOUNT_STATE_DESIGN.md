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

## 1. The order of checks for one order leg, whole engine

One list. Each task section points at its steps here. "Before X" is OBSERVED only where a count
shows a leg that fails both checks and got this step's text. Everything else is a GUESS, and the
count that would decide it is named.

How a pair is decided, in general (`pair count`): take every leg that our model says fails both
check X and check Y, and count which text native gave. All legs with X's text: X is first. This
needs our model to know both failures, so a pair with a state check on either side can only be
counted once the snapshot is loaded. Pairs of stateless checks can be counted today with
`python3 -I scripts/margin_scan.py rules --meta M --fit $A --report $B` (`M&L` C2, its `masked_by` lines).

**A. Whole action (one answer for the action; no oid is taken)**

| # | Check | Rule | Label of the rule | Label of the position |
|---|---|---|---|---|
| 1 | `expiresAfter` below the block time: `Action already expired` | R26, R26b, R27 | OBSERVED | exists in the engine. First: GUESS, no leg with a second failure was counted |
| 2 | The user is known and may sign (blocker `shape:user-null`) | none | GUESS | GUESS. Not in tasks 3, 4, 5, 7 |
| 3 | Abstraction limit: `Too many abstraction operations. ...` | R14, R14b, R14c | OBSERVED text, GUESS cause | whole action: OBSERVED (`M&L` section 3 counts these as whole actions). Before or after 4: GUESS; decided by the pair count on (3, 4) |
| 4 | Payload checks: empty batch, TP/SL that is not reduce-only, price too far from the reference (step 4b), "some tick checks" | R37 | VERIFIED | VERIFIED that they come before the per-order checks (`D/for-developers/api/error-responses`, quoted in `M&L` R37) |
| 4b | Price band: `Order price cannot be more than 95% away from the reference price` | R30, R31 | OBSERVED text and percent, GUESS reference | part of 4 by R37. OBSERVED before minimum value (R38: A 75, B 77) |

**B. Per leg, from the order alone (no oid is taken)**

| # | Check | Rule | Label of the rule | Label of the position |
|---|---|---|---|---|
| 5 | `Invalid TP/SL price.` | R39 | OBSERVED | before 6: OBSERVED (A 109, B 147 off-tick legs got this text) |
| 6 | **TICK slot.** `Price must be divisible by tick size.` (over 5 significant figures) and `Order has invalid price.` (too many decimals, price 0) | R22, R23 | VERIFIED rule, OBSERVED fit | before 7: OBSERVED with 3 legs against (R39: A 94, B 92 for; A 1, B 2 against). Before every state check (9 to 16): OBSERVED only through the oid: a tick refusal takes no oid (gap 0) and state refusals take one (`engine.rs` header and `place_admitted`, counted on earlier blocks of our own node, not on A or B). GUESS for A and B until the pair count on (6, each of 9 to 16) |
| 7 | **LOT slot.** `Order has invalid size.` | R24 | VERIFIED rule | before the state checks: GUESS. No count. Same kind of check as 6, so placed with it. Decided by: does a lot refusal take an oid (`margin_scan.py oids`, C4, split by refusal text, which C4 does not do today) |
| 8 | Zero size: `Order has zero size.` Not for trigger orders (R25). A reduce-only leg of size 0 can be accepted (R25c) | R25, R25b, R25c, R25d | OBSERVED, R25d GUESS | GUESS. If size 0 means "the whole position" (R25d), this check needs the position and belongs after 10. Decided by: the 14 (A) and 19 (B) accepted legs of R25c, replayed with positions |

The engine's adapter does not produce steps 6 and 7 today: a leg off the grid is Unsupported
(blockers `ref:tick` on 2,740 / 3,344 blocks and `ref:lot` on 46 / 49 blocks of A / B, lead's count
with `scripts/block_count.py count`, not rerun). They are not part of tasks 3, 4, 5, 7. Their slots
are fixed here so that the account checks are built after them.

**C. The oid is taken here.** OBSERVED that some refusals use an oid (R41); which ones is a GUESS
(R41b). The engine's rule today: every leg past B takes one.

**D. Per leg, with state (an oid was taken)**

| # | Check | Rule | Label of the rule | Label of the position |
|---|---|---|---|---|
| 9 | Open-order limit: `Too many open orders asset=<asset>` (task 7) | R28, R29, R29b | VERIFIED limit, GUESS threshold for ordinary orders | GUESS. Decided by the pair count on (9, 10), (9, 12), (9, 13) |
| 10 | Reduce-only: `Reduce only order would increase position. asset=<asset>` (task 3) | R36, R36b, R36c | VERIFIED | before 15: OBSERVED (R38: A 122, B 116). Against 9, 11, 12, 13, 14: GUESS |
| 11 | Open-interest cap: `Cannot increase position when open interest is at cap.` and `Cannot flip position ...` (task 7) | R32, R33, R34 | OBSERVED texts, GUESS rule | GUESS. Needs the position, so after 10 in this design |
| 12 | Spot balance: `Insufficient spot balance asset=<asset>` (task 5) | R12, R13 | OBSERVED text, GUESS hold | before 15: OBSERVED (R38: A 36, B 43). Against 13, 14: GUESS |
| 13 | Perp margin: `Insufficient margin to place order. asset=<asset>` (task 4). Also `Cannot automatically accept new margin tiers ...` (R11) | R1, R2, R9, R10 | VERIFIED R1, GUESS R2 and R9 | GUESS (R40: 3 legs in B hint at before 15). Against 14: decided by legs that our book says would cross and native answered with the margin text, counted by the replay tool once task 4 runs |
| 14 | The book: post-only that would cross (`Post only order would have immediately matched, bbo was ...`), IOC with no match (`Order could not immediately match ...`) | R42 | OBSERVED | exists. Before 15: OBSERVED (R38: A 131 and 57, B 54 and 26) |
| 15 | **MINIMUM VALUE slot.** `Order must have minimum value of $10.` / `... of 10 USDC.` | R15 to R21 | VERIFIED rule, OBSERVED fit with errors | after 4b, 10, 12, 14: OBSERVED (R38). After 13: GUESS (R40). The rule itself mispredicts on 154 / 131 blocks (`mis:minvalue`, lead's count); the lead studies it apart. Its value may use the execution price (R21, GUESS), which is why it sits after 14 |
| 16 | Maximum value: `Order value too large. Max is $<n>.` | R35, R35b | OBSERVED (B 2 legs) | GUESS. Two legs. Not built |
| 17 | Match. For each fill, the **maker's** margin is checked again; a maker that fails is cancelled, not filled | R8 | VERIFIED that the check exists (`D/hypercore/order-book`, quoted in `M&L`). What happens to the maker's order: GUESS | n/a |
| 18 | Rest the remainder; add holds and counters | R9, R13 | GUESS | n/a |

DECISION: steps 9 to 13 are one function, `Engine::admit_state`, called from `place_admitted` after
`take_oid` and before the book. Its order is a table in `AccountRules`, not code, so a pair count can
change it without a rewrite. Reason: seven of the pair orders are guesses.

A modify leg: the old order is cancelled first, then the new one goes through 9 to 18 with the prefix
`Error placing new order during modify:` (R43 OBSERVED; the engine's `modify` comment has the
old-order counts: spot balance 0 alive / 421 gone). So the old order's hold, margin and count are
released **before** the new order is checked. Steps 5 to 8 run before the cancel (zero size: 2 / 0).
