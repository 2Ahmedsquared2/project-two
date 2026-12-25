//! Funds moved between spot balances, from the seed to the answer: what an
//! account got or gave decides its next order. All accounts are made up.
#![allow(clippy::unwrap_used)]

use hl_block::decode_block;
use hl_node_convert::snapshot::L4Snapshot;
use p2_node::accounts::AccountSeed;
use p2_node::checks::FillAmounts;
use p2_node::engine::{ActionResult, Engine};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine, NextOid};
use p2_node::replay::ReplayBlock;
use serde_json::{json, Value};

const A: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
/// Not in the state file.
const NEW: &str = "0xcccccccccccccccccccccccccccccccccccccccc";
const SYSTEM: &str = "0x2000000000000000000000000000000000000000";
/// Dollars in the token's wei, 8 decimals.
const DOLLAR: u64 = 100_000_000;

/// Both have 100 dollars. The market's price has 6 decimals and its size 2.
fn engine() -> HlExecEngine {
    let grid: AssetGrid = serde_json::from_value(json!({
        "asset": 10_000, "coin": "@1", "szDecimals": 2, "pxDecimals": 6,
    }))
    .unwrap();
    let snap = L4Snapshot::from_json(r#"[10,[["@1",[[],[]]]]]"#).unwrap();
    let (mut e, _) = HlExecEngine::from_snapshot(&[grid], &snap, 10, &NextOid::given(1)).unwrap();
    let hundred = 100 * DOLLAR;
    let spot = json!({"tokens": [[0, "USDC", 8], [7, "TOK", 8]], "collateral": [0],
        "markets": [["@1", 7, 0, 1_000_000, false]],
        "balances": [[A, 0, hundred, 0], [B, 0, hundred, 0]], "modes": [], "perp_exposed": []});
    let seed: AccountSeed = serde_json::from_value(json!({"height": 10,
        "checks": {"users": [A, B], "spot": spot}}))
    .unwrap();
    e.seed_accounts(&seed).unwrap();
    e
}

fn block(h: u64, user: &str, act: &Value, native: &Value) -> ReplayBlock {
    let addr = format!("0x{}", "07".repeat(20));
    let signed = json!({"signature": {"r": "0x1", "s": "0x1", "v": 27}, "action": act, "nonce": 1});
    let line = json!({
        "abci_block": {"time": "2023-11-14T22:13:20", "round": h, "parent_round": h - 1,
            "proposer": addr, "hardfork": {"version": 57, "round": 1},
            "signed_action_bundles": [["0xb1", {"signed_actions": [signed],
                "broadcaster": addr, "broadcaster_nonce": 1}]]},
        "resps": {"Full": [["0xb1", [{"user": user, "res": native}]]]}});
    ReplayBlock::new(h, decode_block(&line.to_string()).unwrap(), None).unwrap()
}

/// Native lets `act` through and its block corrects ours.
fn corrected(e: &mut HlExecEngine, user: &str, act: &Value, ok: bool, fills: &[FillAmounts]) {
    let native = if ok {
        json!({"status": "ok", "response": {"type": "default"}})
    } else {
        json!({"status": "err", "response": "refused"})
    };
    let b = block(11, user, act, &native);
    let out = e.execute_block(b.block().time_ns, &b.user_actions());
    e.resync_block(&b, &out);
    e.learn_fills(&[]);
    e.learn_amounts(fills);
}

#[derive(Debug, PartialEq)]
enum Says {
    Rests,
    Short,
    Nothing,
}

/// What we say of a buy for so many dollars.
fn buy(e: &mut HlExecEngine, user: &str, dollars: &str) -> Says {
    let order = json!({"type": "order", "grouping": "na", "orders": [{"a": 10_000, "b": true,
        "p": "1", "s": dollars, "r": false, "t": {"limit": {"tif": "Alo"}}}]});
    let b = block(12, user, &order, &json!({"status": "err", "response": "x"}));
    let out = e.execute_block(b.block().time_ns, &b.user_actions());
    match &out.results[0] {
        ActionResult::Unsupported => Says::Nothing,
        ActionResult::Response(r) => {
            let s = &r["response"]["data"]["statuses"][0];
            if s.get("resting").is_some() {
                return Says::Rests;
            }
            assert_eq!(s["error"], "Insufficient spot balance asset=10000");
            Says::Short
        }
    }
}

fn send(to: &str, from_dex: &str, to_dex: &str, dollars: &str) -> Value {
    json!({"type": "sendAsset", "destination": to, "sourceDex": from_dex, "destinationDex": to_dex,
        "token": "USDC:0x6d", "amount": dollars, "fromSubAccount": "", "nonce": 1})
}

/// Sends once and asks one account for one order.
fn after(act: &Value, user: &str, dollars: &str) -> Says {
    let e = &mut engine();
    corrected(e, A, act, true, &[]);
    buy(e, user, dollars)
}

#[test]
fn a_send_between_known_accounts_moves_the_balance_of_both() {
    let plain = json!({"type": "spotSend", "destination": B[2..], "token": "USDC:0x6d",
        "amount": "30.5", "time": 1});
    for act in [send(B, "spot", "spot", "30.5"), plain] {
        assert_eq!(after(&act, B, "130.5"), Says::Rests);
        assert_eq!(after(&act, B, "130.51"), Says::Short);
        assert_eq!(after(&act, A, "69.5"), Says::Rests);
        assert_eq!(after(&act, A, "69.51"), Says::Short);
    }
}

/// A block that came out equal is not corrected: what it moved counts too.
#[test]
fn a_send_in_an_equal_block_moves_the_balance_of_both() {
    for (user, dollars, want) in [
        (B, "130", Says::Rests),
        (B, "130.01", Says::Short),
        (A, "70", Says::Rests),
        (A, "70.01", Says::Short),
    ] {
        let e = &mut engine();
        let act = send(B, "spot", "spot", "30");
        let ok = json!({"status": "ok", "response": {"type": "default"}});
        let b = block(11, A, &act, &ok);
        e.execute_block(b.block().time_ns, &b.user_actions());
        e.learn_fees(&[], true);
        e.learn_block(&b, Some(&[]), false);
        assert_eq!(buy(e, user, dollars), want, "{dollars}");
    }
}

#[test]
fn a_send_native_refused_moves_nothing() {
    let e = &mut engine();
    corrected(e, A, &send(B, "spot", "spot", "30"), false, &[]);
    assert_eq!(buy(e, B, "100"), Says::Rests);
    let e = &mut engine();
    corrected(e, A, &send(B, "spot", "spot", "30"), false, &[]);
    assert_eq!(buy(e, B, "100.01"), Says::Short);
}

/// A new account costs the sender a dollar; whether this one is new is not known.
#[test]
fn a_send_to_an_account_we_do_not_know_leaves_a_dollar_open() {
    let act = send(NEW, "spot", "spot", "30");
    assert_eq!(after(&act, A, "69"), Says::Rests);
    assert_eq!(after(&act, A, "69.5"), Says::Nothing);
    assert_eq!(after(&act, A, "70.01"), Says::Short);
}

/// 500 requests cost a quarter; which side pays is not known.
#[test]
fn reserved_requests_leave_their_price_open() {
    let act = json!({"type": "reserveRequestWeight", "weight": 500});
    assert_eq!(after(&act, A, "99.75"), Says::Rests);
    assert_eq!(after(&act, A, "99.76"), Says::Nothing);
    assert_eq!(after(&act, A, "100.01"), Says::Short);
}

/// What comes back from the EVM side is in no action.
#[test]
fn after_a_send_to_the_evm_side_only_the_least_is_known() {
    let act = send(SYSTEM, "spot", "spot", "30");
    assert_eq!(after(&act, A, "70"), Says::Rests);
    assert_eq!(after(&act, A, "70.01"), Says::Nothing);
}

/// The perp side of a unified account is its spot balance.
#[test]
fn a_send_on_the_perp_side_leaves_open_what_it_may_have_moved() {
    let act = send(B, "", "", "30");
    assert_eq!(after(&act, A, "70"), Says::Rests);
    assert_eq!(after(&act, A, "70.01"), Says::Nothing);
    assert_eq!(after(&act, A, "100.01"), Says::Short);
    assert_eq!(after(&act, B, "100"), Says::Rests);
    assert_eq!(after(&act, B, "100.01"), Says::Nothing);
}

#[test]
fn a_move_with_no_known_effect_ends_the_answers() {
    for act in [
        json!({"type": "vaultTransfer", "vaultAddress": B, "isDeposit": true, "usd": 1}),
        json!({"type": "sendAsset", "destination": B}),
    ] {
        assert_eq!(after(&act, A, "1"), Says::Nothing);
        assert_eq!(after(&act, B, "1"), Says::Nothing);
    }
}

/// Native records a merge as two sales; its price may be off the grid.
#[test]
fn a_merge_pays_what_its_fills_say() {
    let fill = |px: &str| -> FillAmounts {
        let mut f: FillAmounts = serde_json::from_value(json!({"coin": "@1", "side": "A",
            "px": px, "sz": "30", "fee": "0", "feeToken": "USDC"}))
        .unwrap();
        f.user = A.into();
        f
    };
    let act = json!({"type": "userOutcome", "mergeOutcome": {"outcome": 1, "amount": "30"}});
    for (px, rests, short) in [
        ("0.5", "114.99", "115.01"),
        ("0.33333333", "109.99", "110.01"),
    ] {
        for (dollars, want) in [(rests, Says::Rests), (short, Says::Nothing)] {
            let e = &mut engine();
            corrected(e, A, &act, true, &[fill(px)]);
            assert_eq!(buy(e, A, dollars), want, "{px} {dollars}");
        }
    }
}

/// `A` is unified and all it has is 100 dollars of spot; a perp at 1 dollar
/// with 10x leverage.
fn unified() -> HlExecEngine {
    shared("u", 100, &json!([]))
}

/// [`unified`], with a mode, dollars of spot and what the lending pool has.
fn shared(mode: &str, dollars: u64, supplied: &Value) -> HlExecEngine {
    let grids: Vec<AssetGrid> = serde_json::from_value(json!([
        {"asset": 0, "coin": "P", "szDecimals": 2, "pxDecimals": 4},
        {"asset": 10_000, "coin": "@1", "szDecimals": 2, "pxDecimals": 6},
    ]))
    .unwrap();
    let snap = L4Snapshot::from_json(r#"[10,[["P",[[],[]]],["@1",[[],[]]]]]"#).unwrap();
    let (mut e, _) = HlExecEngine::from_snapshot(&grids, &snap, 10, &NextOid::given(1)).unwrap();
    let hundred = 100 * DOLLAR;
    let spot = json!({"tokens": [[0, "USDC", 8], [7, "TOK", 8]], "collateral": [0],
        "markets": [["@1", 7, 0, 1_000_000, false]],
        "balances": [[A, 0, dollars * DOLLAR, 0], [B, 0, hundred, 0]], "modes": [[A, mode]],
        "supplied": supplied, "perp_exposed": []});
    let margin = json!({"dexes": [0], "assets": [["P", 10_000, 10_000, 10, false]],
        "users": [[A, mode], [B, "i"]], "cash": [], "positions": [], "tracker": [],
        "tracked": [], "spot": [[A, 0, dollars * DOLLAR, 0]]});
    let seed: AccountSeed = serde_json::from_value(json!({"height": 10, "margin": margin,
        "checks": {"users": [A, B], "spot": spot}}))
    .unwrap();
    e.seed_accounts(&seed).unwrap();
    e
}

/// A portfolio-margin account's dollars are in the lending pool. More than
/// it has it may borrow, which has no answer.
#[test]
fn a_portfolio_account_pays_from_the_lending_pool() {
    let in_pool = |wei: i64| shared("p", 10, &json!([[A, 0, wei]]));
    let ninety = 90 * i64::try_from(DOLLAR).unwrap();
    for (wei, spot, perp) in [(ninety, "100", "1000"), (0, "10", "100")] {
        assert_eq!(buy(&mut in_pool(wei), A, spot), Says::Rests, "{spot}");
        assert_eq!(perp_buy(&mut in_pool(wei), perp), Says::Rests, "{perp}");
        let (spot, perp) = (format!("{spot}.01"), format!("{perp}.1"));
        assert_eq!(buy(&mut in_pool(wei), A, &spot), Says::Nothing, "{spot}");
        assert_eq!(perp_buy(&mut in_pool(wei), &perp), Says::Nothing, "{perp}");
    }
    // 30 with 10 borrowed: 20 are left to spend on spot. The collateral behind
    // the debt is not known, so margin does not count the debt either.
    let owes = -10 * i64::try_from(DOLLAR).unwrap();
    let debtor = || shared("p", 30, &json!([[A, 0, owes]]));
    assert_eq!(buy(&mut debtor(), A, "20"), Says::Rests);
    assert_eq!(buy(&mut debtor(), A, "20.01"), Says::Nothing);
    assert_eq!(perp_buy(&mut debtor(), "300"), Says::Rests);
    assert_eq!(perp_buy(&mut debtor(), "300.1"), Says::Nothing);
}

/// What we say of `A`'s order for a perp position of so many dollars, after
/// native's block with `act`.
fn perp_after(act: &Value, dollars: &str) -> Says {
    let e = &mut unified();
    let ok = json!({"status": "ok", "response": {"type": "default"}});
    let b = block(11, A, act, &ok);
    let out = e.execute_block(b.block().time_ns, &b.user_actions());
    e.resync_block(&b, &out);
    e.learn_fills(&[]);
    e.learn_amounts(&[]);
    e.learn_block(&b, Some(&[]), true);
    perp_buy(e, dollars)
}

fn perp_buy(e: &mut HlExecEngine, dollars: &str) -> Says {
    let order = json!({"type": "order", "grouping": "na", "orders": [{"a": 0, "b": true,
        "p": "1", "s": dollars, "r": false, "t": {"limit": {"tif": "Alo"}}}]});
    let b = block(12, A, &order, &json!({"status": "err", "response": "x"}));
    let out = e.execute_block(b.block().time_ns, &b.user_actions());
    let ActionResult::Response(r) = &out.results[0] else {
        return Says::Nothing;
    };
    let s = &r["response"]["data"]["statuses"][0];
    if s.get("resting").is_some() {
        return Says::Rests;
    }
    assert_eq!(s["error"], "Insufficient margin to place order. asset=0");
    Says::Short
}

#[test]
fn a_unified_accounts_margin_follows_its_spot_balance() {
    let act = send(B, "spot", "spot", "30.5");
    assert_eq!(perp_after(&act, "695"), Says::Rests);
    assert_eq!(perp_after(&act, "695.1"), Says::Short);
}

/// 431 of the 454 mode changes native accepted in blocks
/// 1232430001..=1232440000 set the mode the account had.
#[test]
fn a_vote_and_the_mode_an_account_has_change_nothing() {
    let set = |m| json!({"type": "userSetAbstraction", "user": A, "abstraction": m});
    let votes = ["voteL1Hash", "voteAbciDigest"].map(|t| json!({"type": t}));
    for act in votes.iter().chain([&set("u")]) {
        assert_eq!(perp_after(act, "1000"), Says::Rests, "{act}");
        assert_eq!(perp_after(act, "1000.1"), Says::Short, "{act}");
    }
    assert_eq!(perp_after(&set("i"), "10"), Says::Nothing);
}

/// An approval accepted in a block that came out equal counts in the next.
#[test]
fn an_approval_in_an_equal_block_counts() {
    let e = &mut engine();
    let act = json!({"type": "approveBuilderFee", "builder": B, "maxFeeRate": "0.05%", "nonce": 1});
    let ok = json!({"status": "ok", "response": {"type": "default"}});
    let b = block(11, A, &act, &ok);
    e.execute_block(b.block().time_ns, &b.user_actions());
    e.learn_block(&b, Some(&[]), false);
    let order = json!({"type": "order", "grouping": "na", "builder": {"b": B, "f": 50},
        "orders": [{"a": 10_000, "b": true, "p": "1", "s": "20", "r": false,
            "t": {"limit": {"tif": "Alo"}}}]});
    let b = block(12, A, &order, &ok);
    let out = e.execute_block(b.block().time_ns, &b.user_actions());
    assert!(matches!(&out.results[0], ActionResult::Response(_)));
}
