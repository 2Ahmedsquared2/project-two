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

Each rule row has exactly one label; `R14b` is a second claim about the same subject as `R14`. Command C5 counts them.

Docs read (all fetched 2026-12-13/14; a stored number older than 30 days is a hint, look it up again):
`D/trading/margining`, `D/trading/margin-tiers`, `D/trading/contract-specifications`,
`D/trading/order-types`, `D/hypercore/order-book`, `D/for-developers/api/tick-and-lot-size`,
`D/for-developers/api/exchange-endpoint`, `D/for-developers/api/error-responses`,
`D/for-developers/api/rate-limits-and-user-limits`, `D/trading/account-abstraction-modes`,
`D/for-developers/nodes/l1-data-schemas`,
`D/support/faq/trade-outcome-looks-incorrect/what-does-action-already-expired-mean`.

## The data and its limit

Two files of recorded mainnet blocks, one JSON block per line with every action and native's answer:
file A = heights 1256340001 to 1256350000 (2026-12-13, 16:09:58 to 16:22:00 UTC), file B = heights
1256350001 to 1256360000 (16:22:00 to 16:33:56 UTC), 10000 blocks each (C1 prints all of this). Rules
were fitted on A. B was held out, but part of its output was seen before the fit (section 3). The two
files are 24 minutes of one day, back to back: a rule that changes with the market or the date is not
tested by them.

**The blocks have no balances, positions, margin, open-order counts or order book.** They hold the
action and native's answer, nothing about the account state that produced the answer. So every rule
that needs state (margin, spot holds, open-order limit, reduce-only, open interest) can be counted
(how often it refuses, with what text) but not tested. Only rules that need the order alone
(tick, lot, minimum value, expiry) are tested, and minimum value only in part (it needs a price
and, for a few cases, the position).

Public asset facts (`szDecimals`, spot or perp, quote token) come from the public info API, fetched once
on 2026-12-13 and reused for every scan; a later fetch can change the counts of skipped legs (`meta`, `spotMeta`, `perpDexs` and `meta` per dex). Asset ids: perp = index,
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
| C1 | `python3 -I scripts/margin_scan.py census $A` (and `$B`) | section 1, and the `group` lines used in section 4 |
| C2 | `python3 -I scripts/margin_scan.py rules --meta M --fit $A --report $B` | section 3, with the table of recorded against predicted refusals |
| C3 | `python3 -I scripts/margin_scan.py detail $A` (and `$B`) | refusal text by reduce-only flag and time in force; the numbers inside texts |
| C4 | `python3 -I scripts/margin_scan.py oids $A` (and `$B`) | whether refused legs use an order id |
| C5 | `python3 -I scripts/margin_scan.py labels docs/MARGIN_AND_LIMITS.md` | rules per label; fails if a row has none or two |
| T | `python3 -I scripts/test_margin_scan.py` | the script's own tests, made-up blocks only |

## 1. Every refusal text, per leg kind (C1)

A leg is one order in an `order` action, one modify, one leg of a `batchModify`, one cancel or one
`cancelByCloid`. When a whole action is refused (status `err`) every leg of it carries that text.
Numbers, asset ids and hex strings are folded: `<n>`, `<asset>`, `<hex>`. Share = n divided by all
legs of that kind in the same file. Both files: 10,000 blocks. An action of several legs that native
answers with one error counts as one leg, the first; C1 prints how many there are and how many legs
that leaves out.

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
| R10 | Refusal `Insufficient margin to place order.` exists on order legs; `... during modify:` on batchModify legs | OBSERVED | order legs: A 53,845 (1.4789 %), B 41,555 (1.2067 %); batchModify A 2, B 2 (C1). Mostly ALO that is not reduce-only (A 50,767, B 38,577; C3) |
| R11 | Refusal `Cannot automatically accept new margin tiers on <asset>` exists | OBSERVED | A 12, B 12 (C1), only asset `xyz:NVDA`, only GTC orders that are not reduce-only (C3) |
| R11b | R11 fires when the margin tiers of a HIP-3 asset changed under an open position | GUESS | read from the text only |
| R12 | Spot orders: refusal `Insufficient spot balance` (docs name it `InsufficientSpotBalance`) | OBSERVED | order legs A 8,231 (0.2261 %), B 8,126 (0.2360 %); batchModify A 407, B 258 (C1) |
| R13 | A resting spot order holds its full amount of the token it would pay with (quote for a buy, base for a sell) | GUESS | docs silent on holds |
| R14 | Unified-account and portfolio-margin accounts are limited to 50,000 user actions per day | VERIFIED | `D/trading/account-abstraction-modes` |
| R14b | Refusal `Too many abstraction operations. Automated users should manually manage collateral.` exists | OBSERVED | order legs A 4,217, B 4,732; batchModify legs A 23, B 18 (C1) |
| R14c | R14b is the daily limit of R14 | GUESS | the docs do not give the refusal text |

### Order value, size, price, time

| Id | Rule | Label | Evidence |
|---|---|---|---|
| R15 | Order refused if its value is under $10: `Order must have minimum value of $10.` | VERIFIED | `D/for-developers/api/exchange-endpoint` and `D/for-developers/api/error-responses` (`MinTradeNtl`) |
| R16 | Value = limit price x size, refused when under 10, for perps and USDC-quoted spot | OBSERVED | correct refusals A 10,647, B 7,611; missed A 63, B 7; accepted legs wrongly refused A 98, B 125 (C2). The misses show the rule is not exact (R19, R21) |
| R17 | Trigger orders (take profit, stop loss) are not refused for value | OBSERVED | fitted on A: trigger legs accepted although their value is under 10: 366 order, 74 modify and 52 batchModify legs of size 0, and 87 order and 2 modify legs of another size. With the exception, accepted legs wrongly refused go from 679 to 98 in A and from 714 to 125 in B (C2, `minvalue, no trigger exception`) |
| R18 | Reduce-only is NOT a general exemption from the minimum value | OBSERVED | reduce-only order legs refused for value: A 1,356 ALO, 875 GTC, 480 IOC, 3 market; B 261 ALO, 674 GTC, 429 IOC, 2 market (C3) |
| R19 | A reduce-only order that closes a whole position smaller than $10 is accepted | GUESS | reduce-only legs of a size above 0 that we refuse and native accepted: A 14 ALO, 28 IOC, 2 GTC, 4 market, 11 + 10 batchModify; B 18 ALO, 13 IOC, 5 GTC, 1 market, 43 batchModify (C2). It cannot explain the accepted legs that are not reduce-only: A 8 IOC, 4 market, 2 ALO, 1 GTC; B 13 IOC, 5 market, 5 ALO, 3 GTC |
| R20 | Spot value text is `Order must have minimum value of 10 USDC.` (docs: `MinTradeSpotNtl`, `10 {quote_token}`) | OBSERVED | A 199, B 202 (C1). Non-USDC quote tokens are not tested |
| R21 | For some orders native computes the value with another price than the limit price (mark or execution price) | GUESS | value refusals we miss: A 36 reduce-only IOC, 25 IOC, 1 market, 1 reduce-only market; B 5 IOC, 1 reduce-only IOC, 1 GTC (C2) |
| R22 | Price: integer, or at most 5 significant figures and at most `MAX_DECIMALS - szDecimals` decimals (6 perp, 8 spot) | VERIFIED | `D/for-developers/api/tick-and-lot-size` |
| R23 | The tick rule above predicts native's price refusals (`Price must be divisible by tick size.` or `Order has invalid price.`) | OBSERVED | correct refusals A 6,846, B 8,503; missed A 0, B 2 (both GTC); accepted legs wrongly refused 0 in both (C2) |
| R24 | Size has at most `szDecimals` decimals | VERIFIED | `D/for-developers/api/tick-and-lot-size` |
| R25 | Size 0 is accepted on trigger orders | OBSERVED | fitted on A: accepted trigger legs of size 0: A 366 order, 74 modify, 52 batchModify; B 389, 61, 65 (C2, `lot, no trigger exception`) |
| R25b | Size 0 on an order that is neither trigger nor reduce-only is refused: `Order has zero size.` | OBSERVED | every zero-size refusal is on such a leg: A 24 GTC, 5 IOC, 4 batchModify ALO; B 27 GTC, 1 IOC (C3) |
| R25c | Size 0 on a reduce-only order that is not a trigger order can be accepted | OBSERVED | accepted: A 8 ALO, 6 IOC; B 11 ALO, 8 batchModify ALO (C2). Our script's rule refuses these, so they are its only lot errors; the rule was left as fitted because this was noticed after reading B. Test the corrected rule on a third file |
| R25d | Size 0 means the whole position | GUESS | not found in the docs read; no positions in the blocks |
| R26 | An action carrying `expiresAfter` (ms) is rejected after that time | VERIFIED | `D/for-developers/api/exchange-endpoint` |
| R26b | Every leg of an expired action is refused with `Action already expired` | OBSERVED | correct refusals A 1,805, B 1,733; no miss and no accepted leg wrongly refused over 7,236,648 and 6,542,273 legs (C2) |
| R27 | The block `time` field is the clock for R26: refused when block time, cut to whole milliseconds, is greater than `expiresAfter` | OBSERVED | follows from R26b's zero errors |

### Limits, caps, bands

| Id | Rule | Label | Evidence |
|---|---|---|---|
| R28 | Open-order limit = 1000 + 1 per 5 M USDC of volume, capped at 5000; with at least 1000 open orders a reduce-only or trigger order is rejected | VERIFIED | `D/for-developers/api/rate-limits-and-user-limits` |
| R29 | The refusal `Too many open orders` also hits ordinary orders, not only reduce-only and trigger orders as R28's source says | OBSERVED | A 4,166 ALO, 62 GTC, 6 trigger that are not reduce-only, and 530 reduce-only trigger; B 2,727 ALO, 51 GTC, 6 trigger, and 526 reduce-only trigger (C3) |
| R29b | At which open-order count an ordinary order is refused (the capped limit of R28, or another number) | GUESS | no open-order counts in the blocks |
| R30 | Orders are refused with the text `Order price cannot be more than 95% away from the reference price` | OBSERVED | the text says 95 in all 333 legs of A and all 339 of B (C3 `numbers` line); legs A 333 (0.0091 %), B 339 (0.0098 %) |
| R30b | The band is 20 times the reference price either way, not 95 % either way; each leg's price is tested | GUESS | in blocks 1232430001 to 1232440000 every leg from 0.053 to 16.4 times the market was accepted and all 169 below 0.023 or above 23.5 were refused, so 95 % upward (1.95 times) is ruled out; no leg lies between those bounds |
| R31 | What the reference price is (oracle, mark, last trade, book mid) | GUESS | the docs' own name is `Order price too far from oracle` (`D/for-developers/api/error-responses`); our text says "reference price" |
| R32 | Open-interest cap refusals: `Cannot increase position when open interest is at cap.` and `Cannot flip position when open interest is at cap.` | OBSERVED | increase A 178, B 360; flip A 86, B 3 (C1). Docs list other names (`PositionIncreaseAtOpenInterestCap` and others, `D/for-developers/api/error-responses`) |
| R33 | A per-asset open-interest cap exists for builder perps and is readable | OBSERVED | the `perpDexs` info answer holds `assetToStreamingOiCap` per builder dex (curl above) |
| R33b | How native applies the cap of R33 | GUESS | not found in the docs read |
| R34 | When the cap binds, increases and flips are refused and reductions allowed | GUESS | from the texts of R32. The docs' two other texts (price more aggressive than oracle at the cap; open interest rising too quickly) are not in the C1 output of either file |
| R35 | Order value above a maximum is refused: `Order value too large. Max is $2000000.` | OBSERVED | B 2 legs, both with 2000000, both reduce-only market orders (C3); none in A |
| R35b | R35 is the docs' market-order cap by max leverage (limit orders 10x that) | GUESS | `D/trading/contract-specifications` lists $2,000,000 for max leverage 10 to under 20; the blocks do not show that the two are the same rule |
| R36 | A reduce-only order that would increase the position is refused: `Reduce only order would increase position.` | VERIFIED | `D/for-developers/api/error-responses` (`ReduceOnly`) |
| R36b | That refusal is in the recorded blocks | OBSERVED | order legs A 536, B 517 (C1) |
| R36c | What a reduce-only order larger than the position does (clip or refuse) | GUESS | not found in the docs read; no positions in the blocks |

### Order of checks and ids

| Id | Rule | Label | Evidence |
|---|---|---|---|
| R37 | Checks that need only the payload (empty batch, non-reduce-only TP/SL, price too far from the reference, some tick checks) run first and return one error for the whole payload; per-order checks run after and give one answer per order | VERIFIED | `D/for-developers/api/error-responses` |
| R38 | Native gives these answers to legs that are also under the minimum value, so their checks seem to come first: invalid price, gone order id on modify, post-only cross, reduce-only increase, 95 % band, IOC no-match, spot balance, zero size, unexpected trigger type | OBSERVED | legs our value rule refuses and native refused with that text (C2 `masked_by`), same order: A 224, 157, 131, 122, 75, 57, 36, 33, 6; B 190, 136, 54, 116, 77, 26, 43, 28, 6 |
| R39 | `Invalid TP/SL price.` is answered before the tick check; then the order is `Order has invalid price.`, `Order has invalid size.`, `Price must be divisible by tick size.` | OBSERVED | off-tick legs answered `Invalid TP/SL price.`: A 109, B 147; bad-size legs answered `Order has invalid price.`: A 94, B 92; off-tick legs answered `Order has invalid size.`: A 1, B 2 (C2 `masked_by`). The last pair rests on 3 legs |
| R40 | Where the margin check sits (before or after minimum value, price band, post-only) | GUESS | 3 legs in B and none in A are under the minimum value and were answered `Insufficient margin` (C2 `masked_by`), which hints that margin is checked before value; 3 legs are too few to build on |
| R41 | Some refused legs use up an order id | OBSERVED | blocks with no refused order or batchModify leg have no holes in the ids handed out (A 1,408 blocks, B 1,487); in the other blocks A has 1,616,487 holes for 2,082,716 refused legs and B 1,578,608 for 2,063,602 (C4) |
| R41b | Which refusal kinds use an id | GUESS | not every kind does: in A the holes are fewer than the 1,802,378 refused legs of `order` actions alone (C1). The script does not see ids before the first or after the last one in a block, nor ids given by `modify`, whose answer carries none |
| R42 | `Post only order would have immediately matched` and `Order could not immediately match against any resting orders` are decided by the book at the time of the leg | OBSERVED | A 1,652,941 + 62,890 order legs (45.40 % and 1.73 %), B 1,686,905 + 55,251 (C1). The engine already models this |
| R43 | The new order of a modify or batchModify leg is checked like a new order, with the prefix `Error placing new order during modify:` | OBSERVED | on batchModify: value A 5,317, B 3,822; post-only with bbo A 516, B 486; spot balance A 407, B 258; margin A 2, B 2 (C1). Only these kinds were seen |
| R44 | Modify of an order id that is gone: `Cannot modify canceled or filled order` | OBSERVED | A 160 modify + 275,844 batchModify legs, B 146 + 245,234 (C1). Needs book state only |

## 3. Recorded refusals against our rules (C2)

**Correct** means: our rule of that kind says refuse, and native refused that leg with a text of that kind.

Texts per kind: tick = `divisible by tick size` or `invalid price`; lot = `invalid size` or `zero size`;
minimum value = `minimum value of`; expiry = `already expired`. Each leg has one answer, so it is counted once.

| Refusal kind | File | recorded refusals | predicted correctly | missed | not testable | accepted legs wrongly refused |
|---|---|---:|---:|---:|---:|---:|
| tick | A (fitted on) | 6,846 | 6,846 (100.00 %) | 0 | 0 | 0 |
| tick | B (held out, partly seen) | 8,505 | 8,503 (99.98 %) | 2 | 0 | 0 |
| lot and zero size | A (fitted on) | 79 | 79 (100.00 %) | 0 | 0 | 14 |
| lot and zero size | B (held out, partly seen) | 77 | 77 (100.00 %) | 0 | 0 | 19 |
| minimum value | A (fitted on) | 10,713 | 10,647 (99.38 %) | 63 | 3 | 98 |
| minimum value | B (held out, partly seen) | 7,624 | 7,611 (99.83 %) | 7 | 6 | 125 |
| expiry | A (fitted on) | 1,805 | 1,805 (100.00 %) | 0 | 0 | 0 |
| expiry | B (held out, partly seen) | 1,733 | 1,733 (100.00 %) | 0 | 0 | 0 |
| covered kinds together | A (fitted on) | 19,443 | 19,377 (99.66 %) | 63 | 3 | 98 |
| covered kinds together | B (held out, partly seen) | 17,939 | 17,924 (99.92 %) | 9 | 6 | 125 |
| kinds no rule covers | A (fitted on) | 3,216,385 | 0 (0.00 %) | 3,216,385 | - | - |
| kinds no rule covers | B (held out, partly seen) | 2,983,674 | 0 (0.00 %) | 2,983,674 | - | - |
| **all recorded refusals** | A (fitted on) | 3,235,828 | 19,377 (0.60 %) | 3,216,448 | 3 | 98 |
| **all recorded refusals** | B (held out, partly seen) | 3,001,613 | 17,924 (0.60 %) | 2,983,683 | 6 | 125 |

Read the last two rows first. The rules here cover 0.60 % of all recorded refusals in either file. The
other refusals are almost all book state (is the id still resting, would the order cross): 97.14 % of
all refusals in A and 97.41 % in B (C1, `group all legs book`). The high shares in the upper rows are
shares of the covered kinds only.

- missed: native refused with this kind of text and our rule says accept.
- not testable: native refused with this kind of text, but the asset id is not in the public lists or the
  pair is quoted in another token than USDC, so the rule was not run.
- accepted legs wrongly refused: native accepted, our rule says refuse. In the rows for several kinds a
  leg wrong in two rules counts once: the zero-size legs of R25c (A 14, B 19) fail both lot and value.
- Legs native refused for another reason than the rule that fired are not counted as correct: A 693, B 609.

**Which file was fitted.** The rules were fitted on A: R17 and R25 (trigger orders exempt from value, and
allowed size 0). Nothing else was tuned. B was held out, with a slip: the run that first showed A's
results printed B's output in the same file, so B's numbers for value and lot had been seen before the
two exceptions were written. B is therefore not a clean held-out test for those two rules. Both
exceptions are visible in A alone (R17, R25), and the script's rules were not changed afterwards.

Detail per rule, over every order, modify and batchModify leg with a known asset id (expiry: every leg,
cancels included). Masked = our rule says refuse and native refused with another text.

| Rule | File | n legs | right refuse | right accept | wrong accept | wrong refuse | masked |
|---|---|---:|---:|---:|---:|---:|---:|
| tick | A | 4,230,559 | 6,846 | 4,223,603 | 0 | 0 | 110 |
| tick | B | 3,962,475 | 8,503 | 3,953,821 | 2 | 0 | 149 |
| lot (incl. zero size) | A | 4,230,559 | 79 | 4,230,333 | 0 | 14 | 133 |
| lot (incl. zero size) | B | 3,962,475 | 77 | 3,962,255 | 0 | 19 | 124 |
| minimum value | A | 4,229,002 | 10,647 | 4,217,353 | 63 | 98 | 841 |
| minimum value | B | 3,960,733 | 7,611 | 3,952,310 | 7 | 125 | 680 |
| expiry | A | 7,236,648 | 1,805 | 7,234,843 | 0 | 0 | 0 |
| expiry | B | 6,542,273 | 1,733 | 6,540,540 | 0 | 0 | 0 |

Legs the tick, lot and value rules were not run on: asset id not in the public lists, A 23,645 order +
14,725 batchModify + 903 modify, B 21,540 + 13,366 + 900 (outcome markets and later listings); whole
action expired or over the abstraction limit, A 6,045, B 6,483. The value rule also leaves out pairs in
another quote token, A 1,557, B 1,742.

In plain words: tick and expiry hold on B except for 2 tick legs. Lot is wrong only on reduce-only legs
of size 0 (R25c). Minimum value is the weakest rule: it wrongly refuses 125 accepted legs on B, and R19
and R21 are guesses at why.

## 4. What is missing to predict accept or refuse for 99 % of legs

Refusals of `order` legs that need account state (margin, spot balance, open orders, abstraction limit,
reduce-only, open-interest caps, margin tiers, builder fee) are 71,930 of 3,640,844 legs in A (1.98 %)
and 58,677 of 3,443,633 in B (1.70 %). A predictor that gets everything else right, the book included,
and misses all of these is right on 98.02 % of A and 98.30 % of B. To reach 99 % it must predict at least
35,522 of them in A (49.4 %) and 24,241 in B (41.3 %) without refusing accepted legs, and that needs
account state. (C1, `group order legs` and the line after it.)

Nearly half of the `order` legs or more are refused for book state (A 47.13 %, B 50.59 %), so 99 % of
legs is a looser target than 99 % of refusals; say which one the test uses before building.

Missing fields and the public native file that holds each (names from `D/for-developers/nodes/l1-data-schemas`):

| Missing | Needed for | Native file | Record in the host session |
|---|---|---|---|
| Per-user spot and perp balances at the start of the window and every change after | R10, R12, R13 | `periodic_abci_states` (a snapshot every 10,000 blocks, says the docs page; contents not described in the docs, so GUESS whether it holds balances) and `misc_events` (ledger updates: deposits, withdrawals, transfers, funding, liquidations) | both streams for the same window as the blocks, plus the last snapshot at or before the first block |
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
