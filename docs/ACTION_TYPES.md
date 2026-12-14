# ACTION_TYPES.md: the actions that are not order flow

Census for project hl-node. Order flow is `order`, `modify`, `batchModify`, `cancel`, `cancelByCloid`
and `noop`. Every other action type is counted here, to decide which to build. Written 2026-12-14.

Clean room: only Hyperliquid's public docs, the MIT-licensed `hyperliquid-python-sdk` and the recorded
public blocks. Nothing here comes from the `hl-node` binary or decompiled sources.

## Labels and sources

- **VERIFIED**: stated in a public doc. `D/` is `https://hyperliquid.gitbook.io/hyperliquid-docs/`.
- **OBSERVED**: counted in the recorded blocks. The command is at the end.
- **GUESS**: read from the name, the keys or the answers. Do not build on it without a check.

SDK is `hyperliquid/exchange.py` of `hyperliquid-python-sdk`, branch `master`, read 2026-12-14. It
gives the form of an action, seldom its rule. Files A and B are those of `docs/MARGIN_AND_LIMITS.md`:
10,000 blocks each, 24 minutes of one day together. A type that is rare or missing here can be common
on another day.

## The table

All counts are OBSERVED (C1). Biggest type first, by actions in A and B together.

- **only type**: blocks where this type is the only blocker left once every blocker that is not an
  action type is cleared.
- **only today**: blocks where it is the only blocker left with what the engine handles now cleared
  (`HANDLED` in `scripts/block_count.py`: vault orders, tick, lot, zero-size and minimum-value refusals).
- **needs**: what the engine must have to reproduce it: nothing, snapshot (account state at the start),
  mark prices, agent table, or another thing, named.
- **answer text**: does native always give the same answer? OBSERVED. An answer that changes must be
  predicted, because we compare it.
- **order book**: can it change the book or the outcome of a later order? The label is for this
  column. The column **needs** is a GUESS in every row: it follows from the answers and the source.

| Type | n A | n B | blocks A | blocks B | only type A | only type B | only today A | only today B | Needs | Answer text | Order book | Label | Source of the rule |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---|---|---|---|---|
| `scheduleCancel` | 34,215 | 34,090 | 7,835 | 7,777 | 1,944 | 2,286 | 1 | 4 | other: timer | constant when ok, errors differ | yes: at the set time all open orders of the user are cancelled | VERIFIED | `D/for-developers/api/exchange-endpoint`, SDK |
| `evmRawTx` | 9,211 | 5,917 | 1,849 | 1,576 | 516 | 505 | 338 | 357 | other: EVM | constant when ok, errors differ | can: a contract can call CoreWriter, which can place and cancel orders | VERIFIED | `D/for-developers/hyperevm/interacting-with-hypercore` |
| `validatorL1UpdateReferenceOracle` | 4,309 | 4,274 | 2,398 | 2,318 | 39 | 34 | 0 | 0 | mark prices | constant | can: prices decide liquidations and trigger orders | GUESS | none found |
| `updateLeverage` | 2,355 | 2,434 | 1,935 | 1,954 | 34 | 46 | 0 | 1 | snapshot | constant when ok, errors differ | can: it changes the margin that later orders need | GUESS | `D/for-developers/api/exchange-endpoint`, SDK |
| `setReferrer` | 828 | 644 | 769 | 611 | 8 | 7 | 0 | 0 | snapshot | constant when ok, errors differ | no: fees only | GUESS | SDK (form only) |
| `updateIsolatedMargin` | 621 | 524 | 594 | 509 | 4 | 12 | 0 | 0 | snapshot | constant when ok, errors differ | can: it changes the margin of a position | VERIFIED | `D/for-developers/api/exchange-endpoint`, SDK |
| `userSetAbstraction` | 831 | 267 | 826 | 264 | 10 | 7 | 1 | 0 | snapshot | constant | can: it changes which balances back an order | GUESS | `D/for-developers/api/exchange-endpoint`, `D/trading/account-abstraction-modes`, SDK |
| `multiSig` | 524 | 518 | 517 | 503 | 7 | 10 | 0 | 0 | other: inner action | differs | yes: it runs the inner action, and one in B is an order | OBSERVED | SDK |
| `sendAsset` | 394 | 387 | 379 | 374 | 8 | 3 | 0 | 0 | snapshot | constant when ok, errors differ | can: it moves balance that backs orders | GUESS | `D/for-developers/api/exchange-endpoint`, SDK |
| `perpDeploy` | 373 | 371 | 373 | 371 | 6 | 8 | 0 | 0 | mark prices | differs | can: `setOracle` sets oracle and mark prices of a builder dex; `setFundingInterestRates` changes funding only | VERIFIED | `D/for-developers/api/hip-3-deployer-actions`, SDK |
| `voteAbciDigest` | 301 | 301 | 166 | 171 | 32 | 26 | 19 | 17 | other: validator set | differs | no: a vote on a digest | GUESS | none found |
| `SetGlobalAction` | 237 | 235 | 237 | 235 | 48 | 64 | 39 | 41 | mark prices | constant | can: prices decide liquidations and trigger orders | GUESS | none found |
| `l1ValidatorVoteBridgeDeposit` | 176 | 198 | 160 | 165 | 1 | 3 | 0 | 0 | snapshot | constant | can: enough votes credit a deposit | GUESS | none found |
| `approveBuilderFee` | 196 | 169 | 195 | 165 | 3 | 4 | 0 | 0 | snapshot | constant when ok, errors differ | can: an order with a builder that is not approved is refused | OBSERVED | `D/for-developers/api/exchange-endpoint`, SDK |
| `gossipPriorityBid` | 161 | 160 | 78 | 74 | 1 | 1 | 0 | 0 | other: auction | constant when ok, errors differ | no: it buys network priority | GUESS | SDK (form only) |
| `twapOrder` | 164 | 154 | 161 | 152 | 2 | 5 | 0 | 0 | other: TWAP scheduler | differs | yes: it sends suborders at intervals of at least 30 seconds, with no action in the block | VERIFIED | `D/trading/order-types`, `D/for-developers/api/exchange-endpoint` |
| `agentSetAbstraction` | 153 | 155 | 150 | 154 | 2 | 2 | 0 | 0 | snapshot | constant when ok, errors differ | can: same setting as `userSetAbstraction`, sent by an agent | GUESS | `D/for-developers/api/exchange-endpoint`, SDK |
| `approveAgent` | 148 | 160 | 146 | 157 | 1 | 6 | 0 | 0 | agent table | constant when ok, errors differ | can: an action signed by an unknown agent is refused | OBSERVED | `D/for-developers/api/exchange-endpoint`, SDK |
| `ValidatorSignWithdrawalAction` | 96 | 88 | 24 | 20 | 7 | 3 | 6 | 0 | nothing | constant | no: a signature for the bridge | GUESS | none found |
| `VoteEthFinalizedWithdrawalAction` | 104 | 80 | 16 | 15 | 7 | 5 | 3 | 2 | other: bridge withdrawals | constant when ok, errors differ | no: the balance left at `withdraw3` | GUESS | none found |
| `agentSendAsset` | 89 | 67 | 84 | 67 | 0 | 0 | 0 | 0 | snapshot | constant when ok, errors differ | can: it moves balance that backs orders | GUESS | `D/for-developers/api/exchange-endpoint` |
| `NetChildVaultPositionsAction` | 67 | 67 | 67 | 67 | 2 | 0 | 0 | 0 | snapshot | constant | can: by its name it nets positions of child vaults | GUESS | none found |
| `userOutcome` | 59 | 55 | 59 | 53 | 0 | 2 | 0 | 0 | snapshot | constant when ok, errors differ | can: it splits or merges outcome shares, which are balances | GUESS | `D/for-developers/api/exchange-endpoint` |
| `validatorL1Status` | 47 | 55 | 45 | 53 | 0 | 3 | 0 | 0 | nothing | constant | no: a status of a validator | GUESS | none found |
| `usdSend` | 49 | 46 | 49 | 46 | 1 | 0 | 0 | 0 | snapshot | constant when ok, errors differ | can: it moves balance that backs orders | GUESS | `D/for-developers/api/exchange-endpoint`, SDK |
| `spotSend` | 28 | 47 | 28 | 47 | 0 | 0 | 0 | 0 | snapshot | constant when ok, errors differ | can: it moves balance that backs orders | GUESS | `D/for-developers/api/exchange-endpoint`, SDK |
| `VoteEthDepositAction` | 32 | 36 | 8 | 8 | 2 | 2 | 1 | 2 | snapshot | constant | can: enough votes credit a deposit | GUESS | none found |
| `voteL1Hash` | 31 | 31 | 28 | 31 | 1 | 2 | 1 | 2 | other: validator set | differs | no: a vote on a hash | GUESS | none found |
| `withdraw3` | 26 | 23 | 26 | 23 | 0 | 0 | 0 | 0 | snapshot | constant when ok, errors differ | can: it takes balance that backs orders | GUESS | `D/for-developers/api/exchange-endpoint`, SDK |
| `outcomeDeploy` | 22 | 20 | 20 | 16 | 0 | 0 | 0 | 0 | other: outcome markets | constant | can: `settleOutcome` ends a market, `registerStandaloneOutcomeFromTemplate` adds one | GUESS | none found |
| `borrowLend` | 18 | 20 | 18 | 20 | 0 | 0 | 0 | 0 | snapshot | constant when ok, errors differ | can: it moves balance | GUESS | none found |
| `vaultTransfer` | 21 | 13 | 21 | 13 | 1 | 0 | 0 | 0 | snapshot | constant when ok, errors differ | can: it moves balance into or out of a vault | GUESS | `D/for-developers/api/exchange-endpoint`, SDK |
| `reserveRequestWeight` | 19 | 14 | 19 | 14 | 0 | 0 | 0 | 0 | snapshot | constant when ok, errors differ | can: it is paid from the perp balance | GUESS | `D/for-developers/api/exchange-endpoint` |
| `usdClassTransfer` | 15 | 14 | 15 | 14 | 0 | 0 | 0 | 0 | snapshot | constant when ok, errors differ | can: it moves balance between spot and perp | GUESS | `D/for-developers/api/exchange-endpoint`, SDK |
| `trailingStop` | 7 | 10 | 7 | 10 | 0 | 0 | 0 | 0 | mark prices | differs | yes: it sends a market order when the mark price has come back by the set distance | VERIFIED | `D/trading/order-types`, `D/for-developers/api/exchange-endpoint` |
| `twapCancel` | 6 | 11 | 6 | 11 | 0 | 0 | 0 | 0 | other: TWAP scheduler | differs | yes: it stops later suborders | VERIFIED | `D/for-developers/api/exchange-endpoint` |
| `sendToEvmWithData` | 11 | 5 | 11 | 5 | 0 | 0 | 0 | 0 | snapshot | constant | can: it takes balance that backs orders | GUESS | `D/for-developers/api/exchange-endpoint` |
| `claimRewards` | 5 | 9 | 5 | 9 | 0 | 0 | 0 | 0 | snapshot | constant when ok, errors differ | can: it adds balance | GUESS | none found |
| `tokenDelegate` | 5 | 1 | 5 | 1 | 0 | 0 | 0 | 0 | nothing | constant | no: it moves staked HYPE, not spot balance | GUESS | `D/for-developers/api/exchange-endpoint`, SDK |
| `evmUserModify` | 0 | 5 | 0 | 5 | 0 | 0 | 0 | 0 | nothing | constant | no: an EVM setting of the user | GUESS | SDK (form only) |
| `cDeposit` | 3 | 1 | 3 | 1 | 0 | 0 | 0 | 0 | snapshot | constant | can: it takes spot HYPE that can back a spot order | GUESS | `D/for-developers/api/exchange-endpoint` |
| `convertToMultiSigUser` | 2 | 2 | 2 | 2 | 0 | 0 | 0 | 0 | agent table | constant | can: it changes who may sign for the account | GUESS | SDK |
| `registerReferrer` | 2 | 2 | 2 | 2 | 0 | 0 | 0 | 0 | snapshot | constant | no: fees only | GUESS | none found |
| `subAccountTransfer` | 4 | 0 | 4 | 0 | 0 | 0 | 0 | 0 | snapshot | constant | can: it moves balance between accounts | GUESS | SDK |
| `createSubAccount` | 0 | 2 | 0 | 2 | 0 | 0 | 0 | 0 | snapshot | differs | no: it adds an empty account | GUESS | SDK |
| `cWithdraw` | 1 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | snapshot | constant | can: it returns HYPE to spot after a 7 day queue, so not in these files | GUESS | `D/for-developers/api/exchange-endpoint` |
| `linkStakingUser` | 1 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | snapshot | constant | no: fees only | GUESS | none found |
| `subAccountModify` | 0 | 1 | 0 | 1 | 0 | 0 | 0 | 0 | nothing | constant | no: by its name it changes the sub-account's own data | GUESS | none found |

"Constant" means constant in these files. For a type with few actions that says little:
`registerReferrer` (4) and `linkStakingUser` (1) were only ever refused, and their refusal depends on
state. `userSetAbstraction` was never refused, while `agentSetAbstraction` mostly was.

`multiSig` holds these inner actions (A, B), all answered ok: `perpDeploy` 488 and 484, `approveAgent`
26 and 18, `sendAsset` 10 and 15, `order` 0 and 1. OBSERVED (C1). So order flow can be inside a
`multiSig`: one block of B has an order that a scan of the outer types does not see.

## Question 1: does a `scheduleCancel` fire?

- With a `time`: A 34,134, B 34,014. Without: A 81, B 76. OBSERVED (C1).
- One refusal text, `Cannot set scheduled cancel time until enough volume traded. Required: $<n>.
  Traded: $<n>.`: A 1,019 (980 with a time, 39 without), B 1,016. OBSERVED (C1).
- The time must be at least 5 seconds ahead. At the time all open orders are cancelled. A call with no
  `time` removes the schedule. At most 10 triggers a day. VERIFIED (`D/for-developers/api/exchange-endpoint`).
- Block time is `abci_block.time` (UTC, nanoseconds). The script cuts it to milliseconds and calls it
  a firing when a block has a time at or after the scheduled time and the same user (native's response
  `user`) had no accepted later call in an earlier block. That native fires in that block is a GUESS.
- **Firings: A 0, B 1.** OBSERVED (C2). In B it is one user, and the block came 54 ms after the time.
- The firing does not show in the data. That user has no other action in B: no known order to cancel
  and no later cancel. So whether it changed the book is not known.
- Not seen by this count: schedules set before the first block of A. After the last block of B 314
  schedules are pending, so about that many may have been pending before A. A firing among those that
  were never renewed is missed.

So the timer itself is needed for one block at most in these files. The answer to the call needs
the user's traded volume, for 3 % of the calls.

## Question 2: which types need nothing?

A type needs nothing when its answer is constant and it has no effect on the order book. These are
left: `ValidatorSignWithdrawalAction`, `validatorL1Status`, `tokenDelegate`, `evmUserModify` and
`subAccountModify`. The constant answer is OBSERVED. "No effect" is a GUESS for each.
`evmUserModify` (5) and `subAccountModify` (1) are too few to be sure of the answer either.

Constant answer, but with an effect on later state: `validatorL1UpdateReferenceOracle`,
`SetGlobalAction` (prices), `l1ValidatorVoteBridgeDeposit`, `VoteEthDepositAction` (deposits),
`userSetAbstraction`, `NetChildVaultPositionsAction`, `sendToEvmWithData`, `outcomeDeploy`,
`subAccountTransfer`, `cDeposit`, `cWithdraw`, `convertToMultiSigUser`. For these the answer can be
given now, but the state after them is not followed. A block that is alone in holding one can be
reproduced while a later block diverges.

## Question 3: what changes the book with no order-flow action?

| Cause | How | Label | Source |
|---|---|---|---|
| `scheduleCancel` | cancels all open orders of the user at the set time | VERIFIED | `D/for-developers/api/exchange-endpoint` |
| `twapOrder` | sends suborders at intervals of at least 30 seconds | VERIFIED | `D/trading/order-types` |
| `trailingStop` | sends a market order when the mark price has come back by the set distance | VERIFIED | `D/trading/order-types` |
| `evmRawTx` | CoreWriter has limit order, cancel by oid and cancel by cloid; they act up to a few seconds later, so in a later block | VERIFIED | `D/for-developers/hyperevm/interacting-with-hypercore` |
| liquidation | market orders to the book, decided by the mark price | VERIFIED | `D/trading/liquidations` |
| `SetGlobalAction`, `validatorL1UpdateReferenceOracle` | they carry the prices that decide liquidations and trigger orders | GUESS | keys `pxs`, `oraclePxs`, `externalPerpPxs` (C1) |
| `perpDeploy` with `setOracle` | sets oracle and mark prices of a builder dex | VERIFIED | `D/for-developers/api/hip-3-deployer-actions` |
| `updateLeverage`, `updateIsolatedMargin` | later orders can be refused or accepted otherwise; whether a resting order is cancelled is not in the docs read | GUESS | `D/for-developers/api/exchange-endpoint` |
| `sendAsset` and the other transfers | same: they change the balance behind orders | GUESS | `D/for-developers/api/exchange-endpoint` |
| `NetChildVaultPositionsAction` | changes positions, so reduce-only and margin outcomes; no sign of a book change | GUESS | none found |
| `outcomeDeploy` with `settleOutcome` | a settled market should lose its resting orders | GUESS | none found |

How many `evmRawTx` call CoreWriter is not measured: the script does not decode the transaction.
Most are refused and then change nothing: A 6,517 of 9,211, B 3,779 of 5,917 (C1). The refusal texts are
about the EVM nonce and the pool of waiting transactions, so the answer needs EVM state.

## What this means for the headline count

`python3 -I scripts/block_count.py count FILE --meta M` gives 588 blocks in A and 641 in B with no known blocker.
Of the types, `evmRawTx` alone holds back the most blocks today (A 338, B 357), then `SetGlobalAction`
(39, 41) and `voteAbciDigest` (19, 17). Once everything else is done, `scheduleCancel` holds back the
most (A 1,944, B 2,286).

## Commands

From the repo root, with `A` and `B` the paths of the two files:

| Id | Command | Gives |
|---|---|---|
| C1 | `python3 -I scripts/block_count.py types $A` (and `$B`) | the table, answers, keys, inner types, `scheduleCancel` texts |
| C2 | `python3 -I scripts/block_count.py firings $A $B` | firings per file, and how later cancels were answered |
| C3 | `python3 -I scripts/block_count.py count $A --meta M` (and `$B`) | the headline, the blockers, the step table; `M` as in `docs/MARGIN_AND_LIMITS.md` |
| T | `python3 -I scripts/test_block_count.py` | the script's tests, made-up blocks only |

The 54 ms and "no other action of that user in B" come from a one-time script that is not in the repo.
