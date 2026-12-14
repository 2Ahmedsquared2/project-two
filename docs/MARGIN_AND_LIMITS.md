# MARGIN_AND_LIMITS.md: when Hyperliquid accepts or refuses an order

Spec for task 10a of project hl-node. Our clean-room engine models only the order book. The next
build (10b, 10c) adds account state (balances, positions, margin) and must copy native's rules
exactly, so every rule below says how sure we are. Written 2026-12-14.

Clean room: only Hyperliquid's public docs and the answers native recorded in public mainnet blocks.
Nothing here comes from the `hl-node` binary or decompiled sources. No orders were placed; this is
read-only reading of recorded blocks and the public info API.

## Labels

- **VERIFIED**: stated in a public doc, URL given. Doc base: `https://hyperliquid.gitbook.io/hyperliquid-docs/` (short `D/` below).
- **OBSERVED**: measured in the recorded blocks, with n and the command that gives n.
- **GUESS**: nobody has shown it. Do not implement as fact; implement behind a flag or leave a TODO naming the rule.

Docs read (all fetched 2026-12-13/14; a stored number older than 30 days is a hint, look it up again):
`D/trading/margining`, `D/trading/margin-tiers`, `D/trading/contract-specifications`,
`D/trading/order-types`, `D/hypercore/order-book`, `D/for-developers/api/tick-and-lot-size`,
`D/for-developers/api/exchange-endpoint`, `D/for-developers/api/error-responses`,
`D/for-developers/api/rate-limits-and-user-limits`, `D/trading/account-abstraction-modes`,
`D/for-developers/nodes/l1-data-schemas`,
`D/support/faq/trade-outcome-looks-incorrect/what-does-action-already-expired-mean`.

## The data and its limit

Two files of recorded mainnet blocks, one JSON block per line with every action and native's answer:
file A = blocks starting at height 1256340000, file B = starting at 1256350000, 10,000 blocks each
(2026-12-13, about 16:10 UTC onward). A is where rules are fitted, B is where they are reported.

**The blocks have no balances, positions, margin, open-order counts or order book.** They hold the
action and native's answer, nothing about the account state that produced the answer. So every rule
that needs state (margin, spot holds, open-order limit, reduce-only, open interest) can be counted
(how often it refuses, with what text) but not tested. Only rules that need the order alone
(tick, lot, minimum value, expiry) are tested, and minimum value only in part (it needs a price
and, for a few cases, the position).

Public asset facts (`szDecimals`, spot or perp, quote token) come from the public info API at the
time of the scan (`meta`, `spotMeta`, `perpDexs` and `meta` per dex). Asset ids: perp = index,
builder perp = 100000 + 10000 x dex index + index, spot pair = 10000 + pair index. Legs on ids not in
those lists (outcome markets and assets listed later) are skipped and counted (see section 3).

## Commands (reproduce every n)

All from the repo root, with `A=<path of file A>` and `B=<path of file B>`; `M` is a folder holding
`meta.json`, `spotmeta.json`, `dexmeta.json` fetched with:

```
curl -s -X POST https://api.hyperliquid.xyz/info -H 'Content-Type: application/json' -d '{"type":"meta"}' > M/meta.json
curl -s -X POST https://api.hyperliquid.xyz/info -H 'Content-Type: application/json' -d '{"type":"spotMeta"}' > M/spotmeta.json
curl -s -X POST https://api.hyperliquid.xyz/info -H 'Content-Type: application/json' -d '{"type":"perpDexs"}'   # then one {"type":"meta","dex":NAME} per dex, saved as {"<dex index>":{"name":..,"meta":..}} in M/dexmeta.json
```

| Id | Command | Gives |
|---|---|---|
| C1 | `python3 -I scripts/margin_scan.py census $A` (and `$B`) | section 1 |
| C2 | `python3 -I scripts/margin_scan.py rules --meta M --fit $A --report $B` | section 3 |
| C3 | `python3 -I scripts/margin_scan.py detail $A` (and `$B`) | refusal text by reduce-only flag and time in force; the numbers inside texts |
| C4 | `python3 -I scripts/margin_scan.py oids $A` (and `$B`) | whether refused legs use an order id |
| T | `python3 -I scripts/test_margin_scan.py` | the script's own tests, made-up blocks only |

## 1. Every refusal text, per leg kind (C1)

A leg is one order in an `order` action, one modify, one leg of a `batchModify`, one cancel or one
`cancelByCloid`. When a whole action is refused (status `err`) every leg of it carries that text.
Numbers, asset ids and hex strings are folded: `<n>`, `<asset>`, `<hex>`. Share = n divided by all
legs of that kind in the same file. Both files: 10,000 blocks.

#### order

Legs: file A 3,640,844 (refused 1,802,378, 49.50 %); file B 3,443,633 (refused 1,815,495, 52.72 %).

| Refusal text (folded) | n in A | share of A legs | n in B | share of B legs |
|---|---:|---:|---:|---:|
| `Post only order would have immediately matched, bbo was <n>@<n>. asset=<asset>` | 1,652,941 | 45.3999 % | 1,686,905 | 48.9862 % |
| `Order could not immediately match against any resting orders. asset=<asset>` | 62,890 | 1.7273 % | 55,251 | 1.6044 % |
| `Insufficient margin to place order. asset=<asset>` | 53,845 | 1.4789 % | 41,555 | 1.2067 % |
| `Insufficient spot balance asset=<asset>` | 8,231 | 0.2261 % | 8,126 | 0.2360 % |
| `Price must be divisible by tick size. asset=<asset>` | 6,292 | 0.1728 % | 7,805 | 0.2267 % |
| `Too many abstraction operations. Automated users should manually manage collateral.` | 4,217 | 0.1158 % | 4,732 | 0.1374 % |
| `Order must have minimum value of $<n>. asset=<asset>` | 5,197 | 0.1427 % | 3,600 | 0.1045 % |
| `Too many open orders asset=<asset>` | 4,764 | 0.1308 % | 3,310 | 0.0961 % |
| `Action already expired` | 1,804 | 0.0495 % | 1,732 | 0.0503 % |
| `Order has invalid price.` | 554 | 0.0152 % | 700 | 0.0203 % |
| `Reduce only order would increase position. asset=<asset>` | 536 | 0.0147 % | 517 | 0.0150 % |
| `Order price cannot be more than <n>% away from the reference price` | 333 | 0.0091 % | 339 | 0.0098 % |
| `Cannot increase position when open interest is at cap. asset=<asset>` | 178 | 0.0049 % | 360 | 0.0105 % |
| `Order must have minimum value of <n> USDC. asset=<asset>` | 199 | 0.0055 % | 202 | 0.0059 % |
| `Invalid TP/SL price. asset=<asset>` | 109 | 0.0030 % | 147 | 0.0043 % |
| `Builder fee has not been approved.` | 61 | 0.0017 % | 62 | 0.0018 % |
| `Order has invalid size.` | 46 | 0.0013 % | 49 | 0.0014 % |
| `Cannot flip position when open interest is at cap. asset=<asset>` | 86 | 0.0024 % | 3 | 0.0001 % |
| `Cannot trade fallback token` | 32 | 0.0009 % | 32 | 0.0009 % |
| `Order has zero size.` | 29 | 0.0008 % | 28 | 0.0008 % |
| `Trigger order has unexpected type.` | 12 | 0.0003 % | 12 | 0.0003 % |
| `Cannot automatically accept new margin tiers on xyz:NVDA. Manually set leverage to acknowledge new margin tiers. Alternatively, reduce position using ` | 12 | 0.0003 % | 12 | 0.0003 % |
| `Post only order would have immediately matched. asset=<asset>` | 9 | 0.0002 % | 13 | 0.0004 % |
| `Order value too large. Max is $<n>.` | 0 | - % | 2 | 0.0001 % |
| `Main order cannot be trigger order.` | 1 | 0.0000 % | 0 | - % |
| `Invalid spot` | 0 | - % | 1 | 0.0000 % |

#### modify

Legs: file A 37,545 (refused 277, 0.74 %); file B 33,353 (refused 236, 0.71 %).

| Refusal text (folded) | n in A | share of A legs | n in B | share of B legs |
|---|---:|---:|---:|---:|
| `Cannot modify canceled or filled order` | 160 | 0.4262 % | 146 | 0.4377 % |
| `Error placing new order during modify: Post only order would have immediately matched, bbo was <n>@<n>.` | 117 | 0.3116 % | 89 | 0.2668 % |
| `Action already expired` | 0 | - % | 1 | 0.0030 % |

#### batchModify

Legs: file A 597,488 (refused 282,143, 47.22 %); file B 527,778 (refused 249,840, 47.34 %).

| Refusal text (folded) | n in A | share of A legs | n in B | share of B legs |
|---|---:|---:|---:|---:|
| `Cannot modify canceled or filled order` | 275,844 | 46.1673 % | 245,234 | 46.4654 % |
| `Error placing new order during modify: Order must have minimum value of $<n>.` | 5,317 | 0.8899 % | 3,822 | 0.7242 % |
| `Error placing new order during modify: Post only order would have immediately matched, bbo was <n>@<n>.` | 516 | 0.0864 % | 486 | 0.0921 % |
| `Error placing new order during modify: Insufficient spot balance` | 407 | 0.0681 % | 258 | 0.0489 % |
| `Too many abstraction operations. Automated users should manually manage collateral.` | 23 | 0.0038 % | 18 | 0.0034 % |
| `Attempted to modify to invalid new order` | 24 | 0.0040 % | 16 | 0.0030 % |
| `Error placing new order during modify: Post only order would have immediately matched.` | 5 | 0.0008 % | 4 | 0.0008 % |
| `Error placing new order during modify: Insufficient margin to place order.` | 2 | 0.0003 % | 2 | 0.0004 % |
| `Order has zero size.` | 4 | 0.0007 % | 0 | - % |
| `Action already expired` | 1 | 0.0002 % | 0 | - % |

#### cancel

Legs: file A 968,551 (refused 208,027, 21.48 %); file B 874,804 (refused 166,369, 19.02 %).

| Refusal text (folded) | n in A | share of A legs | n in B | share of B legs |
|---|---:|---:|---:|---:|
| `Order was never placed, already canceled, or filled. asset=<asset>` | 208,025 | 21.4780 % | 166,366 | 19.0175 % |
| `Invalid spot` | 2 | 0.0002 % | 3 | 0.0003 % |

#### cancelByCloid

Legs: file A 1,992,220 (refused 943,003, 47.33 %); file B 1,662,705 (refused 769,673, 46.29 %).

| Refusal text (folded) | n in A | share of A legs | n in B | share of B legs |
|---|---:|---:|---:|---:|
| `Order was never placed, already canceled, or filled. asset=<asset>` | 942,727 | 47.3204 % | 769,468 | 46.2781 % |
| `Invalid spot` | 204 | 0.0102 % | 205 | 0.0123 % |
| `Order not eligible for fast cancel. asset=<asset>` | 72 | 0.0036 % | 0 | - % |

Reading the tables: `Post only order would have immediately matched` is the book itself (an ALO that
would cross) and is already modelled by the engine; most `Cannot modify canceled or filled order` and
`Order was never placed, already canceled, or filled` are also book state (is the order id still
resting). Texts that carry account state are the ones in section 2.

## 2. Rules, one line each, with a label

"File A" and "file B" below are the two files; counts come from C1, C3 and C4 unless a test is named.

### Margin

| Id | Rule | Label | Evidence |
|---|---|---|---|
| R1 | Initial margin to open a position = `position_size * mark_price / leverage` | VERIFIED | `D/trading/margining` |
| R2 | Exact formula for the margin a new order needs (position after the order, resting orders included, fees, rounding) | GUESS | the docs give R1 for positions only |
| R3 | Maintenance margin rate = half the initial margin rate at the asset's max leverage | VERIFIED | `D/trading/margining`, `D/trading/margin-tiers` |
| R4 | Tiered: `maintenance_margin = notional * rate(tier) - maintenance_deduction`, deduction chosen so margin is continuous across tiers | VERIFIED | `D/trading/margin-tiers` |
| R5 | Tier bounds and max leverage per tier are in the `meta` info answer (`marginTables`) | VERIFIED | `D/trading/margin-tiers` ("Margin tables ... can be found in the `meta` Info response") |
| R6 | Cross margin shares collateral between cross positions; liquidation when account value is below maintenance margin | VERIFIED | `D/trading/margining` |
| R7 | Isolated margin is one position's own collateral; margin can be added and removed; unrealised PnL counts as that position's margin; strict-isolated assets cannot have margin removed | VERIFIED | `D/trading/margining` |
| R8 | Margin is checked when an order is opened and again for the resting side at each match | VERIFIED | `D/hypercore/order-book` |
| R9 | What a resting order reserves (how much of free margin, whether reduce-only orders reserve nothing, whether it is notional or initial margin) | GUESS | docs silent; no state in the blocks |
| R10 | Refusal `Insufficient margin to place order.` exists on order legs; `... during modify:` on batchModify legs | OBSERVED | order legs: A 53,845 (1.4789 %), B 41,555 (1.2067 %); batchModify A 2, B 2 (C1). Mostly ALO (A 50,767; C3) |
| R11 | Refusal `Cannot automatically accept new margin tiers on <asset>` (a HIP-3 asset whose margin tiers changed under an open position) | OBSERVED | A 12, B 12 (C1), only asset `xyz:NVDA`; the rule that triggers it is GUESS |
| R12 | Spot orders: refusal `Insufficient spot balance` (docs name it `InsufficientSpotBalance`) | OBSERVED | order legs A 8,231 (0.2261 %), B 8,126 (0.2360 %); batchModify A 407, B 258 (C1) |
| R13 | A resting spot order holds its full amount of the token it would pay with (quote for a buy, base for a sell) | GUESS | docs silent on holds |
| R14 | Unified-account and portfolio-margin accounts are limited to 50,000 user actions per day; beyond it `Too many abstraction operations. Automated users should manually manage collateral.` | VERIFIED (limit), OBSERVED (text, n below) | `D/trading/account-abstraction-modes`; text A 4,217 order legs + 23 batchModify, B 4,732 + 18 (C1). Whether the text is this limit is GUESS |

### Order value, size, price, time

| Id | Rule | Label | Evidence |
|---|---|---|---|
| R15 | Order refused if its value is under $10: `Order must have minimum value of $10.` | VERIFIED | `D/for-developers/api/exchange-endpoint` and `D/for-developers/api/error-responses` (`MinTradeNtl`) |
| R16 | Value = limit price x size, refused when under 10, for perps and USDC-quoted spot | OBSERVED | test in section 3: 10,647 right refusals in A, 7,611 in B; 63 and 7 wrong accepts, 98 and 125 wrong refusals (C2) |
| R17 | Trigger orders (take profit, stop loss) are not refused for value | OBSERVED | fitted on A: 453 + 76 + 52 refusals of trigger legs predicted wrongly before the exception, 0 after (C2 before and after, commits `4ca5fe2` and `7cfd543`) |
| R18 | Reduce-only is NOT a general exemption from the minimum value | OBSERVED | reduce-only legs refused for value: A 2,714, B 2,714 (C3, `Order must have minimum value` rows with flag `r`: A 1,356 ALO + 875 GTC + 480 IOC + 3 market) |
| R19 | A reduce-only order that closes a whole position smaller than $10 is accepted | GUESS | the wrong refusals with flag `r` (A 22 ALO + 34 IOC, B 29 + 13 + 51 batchModify, C2) fit this but cannot be told apart from a price effect without positions |
| R20 | Spot value text is `Order must have minimum value of 10 USDC.` (docs: `MinTradeSpotNtl`, `10 {quote_token}`) | OBSERVED | A 199, B 202 (C1). Non-USDC quote tokens are not tested |
| R21 | Value of IOC / market-style orders uses the order's limit price | GUESS | wrong accepts (A 25 IOC + 36 reduce-only IOC, B 7 in total, C2) hint that native uses a different price (mark or execution) for some of them |
| R22 | Price: integer, or at most 5 significant figures and at most `MAX_DECIMALS - szDecimals` decimals (6 perp, 8 spot) | VERIFIED | `D/for-developers/api/tick-and-lot-size` |
| R23 | The tick rule above predicts native's price refusals (`Price must be divisible by tick size.` or `Order has invalid price.`) | OBSERVED | section 3: A 6,846 right refusals, 0 wrong; B 8,503 right, 2 wrong accepts, 0 wrong refusals (C2) |
| R24 | Size has at most `szDecimals` decimals | VERIFIED | `D/for-developers/api/tick-and-lot-size` |
| R25 | Size 0 is refused (`Order has zero size.`) except on trigger orders (size 0 = whole position) | OBSERVED | fitted on A: 506 wrong refusals before the exception, 14 after; B 19 (C2) |
| R26 | An action carrying `expiresAfter` (ms) is refused when the block time is after it, whole action, every leg: `Action already expired` | VERIFIED (rule), OBSERVED (test) | `D/for-developers/api/exchange-endpoint`; A 1,805 right refusals and B 1,733, 0 wrong either way over 7.2 M and 6.5 M legs (C2) |
| R27 | Block time is the clock for R26 | OBSERVED | follows from R26's zero errors with the block `time` field (millisecond part of a nanosecond stamp) |

### Limits, caps, bands

| Id | Rule | Label | Evidence |
|---|---|---|---|
| R28 | Open-order limit = 1000 + 1 per 5 M USDC of volume, capped at 5000; with at least 1000 open orders a reduce-only or trigger order is rejected | VERIFIED | `D/for-developers/api/rate-limits-and-user-limits` |
| R29 | The refusal `Too many open orders` also hits ordinary orders, not only reduce-only and trigger orders | OBSERVED | A 4,764 legs: 4,234 not reduce-only (4,166 ALO, 62 GTC, 6 trigger), 530 reduce-only trigger (C3). The docs' sentence is therefore incomplete; the true limit for ordinary orders is GUESS |
| R30 | Orders with a price more than 95 % away from the reference price are refused: `Order price cannot be more than 95% away from the reference price` | OBSERVED | the percent is 95 in all 333 legs of A and all 339 of B (C3 `numbers` line); legs A 333 (0.0091 %), B 339 (0.0098 %) |
| R31 | What the reference price is (oracle, mark, last trade, book mid) | GUESS | the docs' own name is `Order price too far from oracle` (`D/for-developers/api/error-responses`); our text says "reference price" |
| R32 | Open-interest cap refusals: `Cannot increase position when open interest is at cap.` and `Cannot flip position when open interest is at cap.` | OBSERVED | increase A 178, B 360; flip A 86, B 3 (C1). Docs list other names (`PositionIncreaseAtOpenInterestCap` and others, `D/for-developers/api/error-responses`) |
| R33 | A per-asset open-interest cap exists for builder perps and is readable | OBSERVED | `perpDexs` info answer holds `assetToStreamingOiCap` per builder dex asset (curl above); how it is applied is GUESS (R34) |
| R34 | When the cap binds: increases and flips refused, reductions allowed; the "too aggressive vs oracle at cap" and "too quickly" variants in the docs' table never appear in our data | GUESS | the two extra doc texts: A 0, B 0 (C1) |
| R35 | Order value above a maximum is refused: `Order value too large. Max is $2000000.` | OBSERVED | B 2 legs, both with 2,000,000 (C3); A 0. Docs give market order caps by max leverage and limit orders 10x that (`D/trading/contract-specifications`); the link is GUESS |
| R36 | Refusals `Reduce only order would increase position.` | VERIFIED (text), OBSERVED (n) | `D/for-developers/api/error-responses` (`ReduceOnly`); A 536, B 517 (C1). What a reduce-only order larger than the position does (clip or refuse) is GUESS |

### Order of checks and ids

| Id | Rule | Label | Evidence |
|---|---|---|---|
| R37 | Checks that need only the payload (empty batch, non-reduce-only TP/SL, price too far from the reference, some tick checks) run first and return one error for the whole payload; per-order checks run after and give one answer per order | VERIFIED | `D/for-developers/api/error-responses` |
| R38 | Among per-order checks, native answers with these before the minimum value: invalid price, post-only cross, reduce-only increase, 95 % band, IOC no-match, spot balance, zero size | OBSERVED | legs our value rule predicted refused that native refused with another text, file A: invalid price 224, `Cannot modify canceled or filled order` 157, post-only 131, reduce-only 122, band 75, IOC no-match 57, spot balance 36, zero size 33 (C2 `masked_by`). File B has the same order of size |
| R39 | A trigger order's TP/SL price is checked before its tick; a price-invalid order is reported before its size | OBSERVED | tick-invalid legs answered `Invalid TP/SL price.`: A 109, B 147; size-invalid legs answered `Order has invalid price.`: A 94, B 92 (C2 `masked_by`) |
| R40 | Where the margin check sits in the order (before or after minimum value, price band, post-only) | GUESS | `Insufficient margin` never appears among the masking texts of R38, which suggests it comes after them; the blocks cannot show it |
| R41 | A refused order leg uses up an order id | OBSERVED | in blocks with no refused order leg the ids handed out have no holes (A: 1,408 blocks, 0 holes; B: 1,487 blocks, 0 holes); in blocks with refused legs the holes number A 1,616,487 against 2,082,716 refused legs, B 1,578,608 against 2,063,602 (C4). Holes are fewer than refused legs because refused batchModify legs such as `Cannot modify canceled or filled order` probably use none; which refusal kinds use an id is GUESS |
| R42 | `Post only order would have immediately matched` and `Order could not immediately match against any resting orders` are decided by the book at the time of the leg | OBSERVED | A 1,652,941 + 62,890 order legs (45.40 % and 1.73 %), B 1,686,905 + 55,251 (C1). The engine already models this |
| R43 | A modify or batchModify leg's new order passes the same checks as a new order, with the prefix `Error placing new order during modify:` | OBSERVED | prefix on value, post-only, spot balance, margin texts (A 5,317 value, 516 post-only, 407 spot, 2 margin on batchModify; C1) |
| R44 | Modify of an order id that is gone: `Cannot modify canceled or filled order` | OBSERVED | A 160 modify + 275,844 batchModify legs, B 146 + 245,234 (C1). Needs book state only |

## 3. Rules testable from the order alone (C2)

Tested on every order, modify and batchModify leg whose asset id is known. Native's answer counts as
"this rule" when its text contains the rule's family: tick = `divisible by tick size` or `invalid
price`; lot = `invalid size` or `zero size`; value = `minimum value of`; expiry = `already expired`.

- right refuse: predicted refuse, native refused with this rule's text.
- right accept: predicted accept, native did not refuse with this rule's text (it may have refused for another reason; that is not this rule's business).
- wrong accept: predicted accept, native refused with this rule's text.
- wrong refuse: predicted refuse, native accepted.
- masked: predicted refuse, native refused with a different text. Native stops at its first failing check (R38), so these cannot be judged; they are not counted as errors.

Fit on file A, report on file B. What was fitted on A, and only on A: R17 (trigger orders exempt from
value), R25 (zero size refused except trigger). Nothing else was tuned. One slip, in the open: the
run that first showed A's results printed B's diagnostics in the same file, so I saw B's numbers for
the value and lot rules before writing the two fits. Both fits are visible in A's own numbers (453
trigger legs, 506 zero-size legs) and the rules were not changed after seeing B's final numbers.

| Rule | File | n legs | right refuse | right accept | wrong accept | wrong refuse | masked |
|---|---|---:|---:|---:|---:|---:|---:|
| tick | A (fit) | 4,230,559 | 6,846 | 4,223,603 | 0 | 0 | 110 |
| tick | B (report) | 3,962,475 | 8,503 | 3,953,821 | 2 | 0 | 149 |
| lot (incl. zero size) | A (fit) | 4,230,559 | 79 | 4,230,333 | 0 | 14 | 133 |
| lot (incl. zero size) | B (report) | 3,962,475 | 77 | 3,962,255 | 0 | 19 | 124 |
| minimum value | A (fit) | 4,229,002 | 10,647 | 4,217,353 | 63 | 98 | 841 |
| minimum value | B (report) | 3,960,733 | 7,611 | 3,952,310 | 7 | 125 | 680 |
| expiry | A (fit) | 7,236,648 | 1,805 | 7,234,843 | 0 | 0 | 0 |
| expiry | B (report) | 6,542,273 | 1,733 | 6,540,540 | 0 | 0 | 0 |

Skipped: legs whose asset id is not in the public lists: A 23,645 order + 14,725 batchModify + 903
modify, B 21,540 + 13,366 + 900 (outcome markets and later listings). Legs whose whole action was
refused with `Action already expired` or `Too many abstraction operations` are left out of the tick,
lot and value tests (their real answer hides the leg's own check); about 6,000 legs per file. The
value test covers perps and USDC-quoted spot only. Expiry covers every leg kind, cancels included.

Result in plain words. Tick and expiry are right on B to within 2 legs in about 4 M and 6.5 M. Lot
is right except 19 legs on B, all reduce-only (R19-like cases, unexplained). Minimum value is the
weakest: on B 125 wrong refusals and 7 wrong accepts in 3.96 M legs, 99.997 % right, but the
wrong refusals are 1.6 % of the 7,736 value refusals (R19, R21 explain the direction, not the size).

## 4. What is missing to predict accept or refuse for 99 % of 10,000 held-out legs

Counting the order legs of file A (3,640,844), the refusals that need account state are: margin
53,845 + spot balance 8,231 + open orders 4,764 + abstraction limit 4,217 + reduce-only 536 +
open-interest cap 264 + value-too-large 0 = 71,857, which is 1.97 % of legs (file B: 1.79 %: 41,555 +
8,126 + 3,310 + 4,732 + 517 + 363 + 2 = 58,605 of 3,443,633; sums of C1 rows). A predictor that gets
the book, tick, lot, expiry, band and trigger rules right and answers "accept" for every state-driven
case is about 98.0 to 98.2 % right at best. The 99 % line therefore needs at least half of margin and
spot refusals predicted, which needs account state. The 99 % target is measured on legs, and about
half of all legs are refusals of book state, so 99 % of legs is a looser target than 99 % of
refusals; say which one the test uses before building.

Missing fields and the public native file that holds each (names from `D/for-developers/nodes/l1-data-schemas`):

| Missing | Needed for | Native file | Record in the host session |
|---|---|---|---|
| Per-user spot and perp balances at the start of the window and every change after | R10, R12, R13 | `periodic_abci_states` (a snapshot every 10,000 blocks; contents not described in the docs, so GUESS whether it holds balances) and `misc_events` (ledger updates: deposits, withdrawals, transfers, funding, liquidations) | both streams for the same window as the blocks, plus the last snapshot at or before the first block |
| Per-user positions (size, entry, margin mode, leverage per asset) | R2, R9, R19, R36 | `node_fills` (`startPosition`, direction, `closedPnl`) to roll forward; the snapshot for the start | `node_fills`, `node_trades`, snapshot |
| Per-user open orders (count, sizes, reduce-only flag) | R9, R28, R29 | `node_order_statuses`, `node_raw_book_diffs`, and the L4 snapshot as a checkpoint | all three, same window |
| Account abstraction mode per user and `userSetAbstraction`, `updateLeverage`, `updateIsolatedMargin` history | R3 to R7, R14 | the blocks themselves (these actions are in the blocks) plus the snapshot for the start | snapshot at the window start |
| Cumulative volume per user (open-order limit) | R28 | `node_fills` summed; earlier volume only from the snapshot | snapshot |
| Mark and oracle prices per block (value check, band, margin) | R16, R21, R30, R31 | the blocks carry price actions (`SetGlobalAction` price pairs, oracle updates); which pair is the reference price is GUESS | nothing more; test which pair matches the band |
| Open interest per asset and caps | R32 to R34 | the snapshot; builder-perp caps from `perpDexs` | snapshot; one `perpDexs` and `meta` answer at the window start |
| `meta` with margin tables and `maxLeverage` at the window start | R4, R5 | public `meta` info answer (not a node file) | one `meta` per dex at the window start, saved with the date |

What to record in the host session, in one list: the ordinary block stream (already recorded), and for
the same heights `node_fills`, `node_order_statuses`, `node_raw_book_diffs`, `misc_events`,
`node_trades`, the `periodic_abci_states` snapshot at or before the first height (and the next one,
to check the roll-forward), an L4 snapshot at the first height, and one `meta`, `spotMeta` and
`perpDexs` answer taken at the first height. Check first that the snapshot holds balances; if it
does not, the roll-forward from a ledger start is impossible and the plan needs a different source.

## What this page does not cover

Liquidation, auto-deleveraging, funding, portfolio margin and vault rules; TWAP orders; builder fee
approval (`Builder fee has not been approved.`, A 61, B 62: account state, not modelled); the
fallback-token text (`Cannot trade fallback token`, A 32, B 32); `Order has invalid size.` is counted
inside lot (A 46, B 49).
