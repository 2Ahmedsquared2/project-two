//! Answers to transfers and approvals, from the seed on. All accounts are
//! made up.
#![allow(clippy::unwrap_used)]

use hl_node_convert::snapshot::L4Snapshot;
use p2_node::engine::{ActionResult, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine, NextOid};
use p2_node::replay::ReplayBlock;
use serde_json::{json, Value};

const T: u64 = 1_700_000_000_000;
/// Dollars in USDC's wei and in millionths.
const WEI: u64 = 100_000_000;
const MICRO: u64 = 1_000_000;

/// The `n`-th made-up address.
fn u(n: u8) -> String {
    format!("0x{}", format!("{n:02x}").repeat(20))
}

/// User 1 is standard with $50 of perp and $20 of spot funds, user 2 unified
/// with $30, user 3 portfolio margin. 11 is user 1's agent, 21 a builder with
/// $100 and 22 one with a cent less.
fn engine() -> HlExecEngine {
    let grid = AssetGrid {
        usdc_quote: false,
        asset: 0,
        coin: "P".into(),
        px_decimals: 1,
        sz_decimals: 1,
    };
    let snap = L4Snapshot::from_json(r#"[10,[["P",[[],[]]]]]"#).unwrap();
    let (mut e, _) = HlExecEngine::from_snapshot(&[grid], &snap, 10, &NextOid::given(1)).unwrap();
    let users = [u(1), u(2), u(3)];
    let modes = json!([[u(1), "i"], [u(2), "u"], [u(3), "p"]]);
    let full: Vec<_> = (100..111).map(|b| json!([u(2), u(b), 10])).collect();
    let seed = json!({"height": 10, "masters": [[u(2), u(3)]], "users": users, "approvals": full,
        "builders": [[u(21), 100 * MICRO], [u(22), 100 * MICRO - 10_000], [u(100), 100 * MICRO]],
        "agents": {"main": [[u(1), u(11)]], "extra": []},
        "margin": {"dexes": [0], "assets": [["P", 100, 100, 10, false]], "users": modes,
            "cash": [[u(1), 0, 50 * MICRO]], "positions": [], "tracker": [], "tracked": [],
            "spot": [[u(1), 0, 20 * WEI, 0], [u(2), 0, 30 * WEI, 0]]},
        "checks": {"users": users, "spot": {"tokens": [[0, "USDC", 8], [7, "TOK", 8]],
            "collateral": [0], "markets": [], "perp_exposed": [],
            "balances": [[u(1), 0, 20 * WEI, 0], [u(2), 0, 30 * WEI, 0], [u(2), 7, WEI, 0]],
            "modes": [[u(2), "u"], [u(3), "p"]]}}});
    e.seed_accounts(&serde_json::from_value(seed).unwrap())
        .unwrap();
    e
}

fn ask_at(e: &mut HlExecEngine, ms: u64, user: u8, actions: &[Value]) -> Vec<Option<Value>> {
    let user = u(user);
    let acts: Vec<_> = actions
        .iter()
        .map(|action| UserAction {
            action_type: action["type"].as_str().unwrap(),
            action,
            nonce: 1,
            user: Some(&user),
            vault_address: None,
            expires_after: None,
            signature: None,
        })
        .collect();
    let read = |r| match r {
        ActionResult::Response(v) => Some(v),
        ActionResult::Unsupported => None,
    };
    let out = e.execute_block(ms * 1_000_000, &acts);
    out.results.into_iter().map(read).collect()
}

fn ask(user: u8, action: Value) -> Option<Value> {
    ask_at(&mut engine(), T, user, &[action]).remove(0)
}

#[allow(clippy::unnecessary_wraps)]
fn ok() -> Option<Value> {
    Some(json!({"status": "ok", "response": {"type": "default"}}))
}

#[allow(clippy::unnecessary_wraps)]
fn err(text: &str) -> Option<Value> {
    Some(json!({"status": "err", "response": text}))
}

fn send(from: &str, to: u8, amount: &str) -> Value {
    json!({"type": "sendAsset", "destination": u(to), "sourceDex": from, "destinationDex": "",
        "token": "USDC:0x6d", "amount": amount, "fromSubAccount": "", "nonce": 1})
}

#[test]
fn a_transfer_needs_what_it_sends() {
    let perp = "Insufficient balance for withdrawal.";
    let spot = "Insufficient balance for token transfer";
    for (user, from, amount, want) in [
        (1, "", "50", ok()),
        (1, "", "50.000001", err(perp)),
        (1, "spot", "20", ok()),
        (1, "spot", "20.00000001", err(spot)),
        (2, "spot", "30", ok()),
        (2, "spot", "30.000001", err(spot)),
        // Not recorded.
        (2, "", "1", None),
        (3, "spot", "1", None),
    ] {
        let got = ask(user, send(from, 1 + user % 2, amount));
        assert_eq!(got, want, "{user} {from} {amount}");
    }
}

/// A new account costs a dollar on top; short of that native's text differs.
#[test]
fn a_transfer_to_a_new_account_leaves_a_dollar() {
    assert_eq!(ask(1, send("", 99, "49")), ok());
    assert_eq!(ask(1, send("", 99, "49.01")), None);
    assert_eq!(ask(2, send("spot", 99, "29")), ok());
    assert_eq!(ask(2, send("spot", 99, "29.01")), None);
    assert_eq!(ask(1, send("spot", 99, "1")), None);
}

#[test]
fn the_second_transfer_of_a_block_has_what_the_first_left() {
    let two = [send("", 2, "30"), send("", 2, "20.01")];
    let got = ask_at(&mut engine(), T, 1, &two);
    assert_eq!(got, [ok(), err("Insufficient balance for withdrawal.")]);
    // One that is refused takes nothing.
    let three = [send("", 2, "51"), send("", 2, "50")];
    let got = ask_at(&mut engine(), T, 1, &three);
    assert_eq!(got, [err("Insufficient balance for withdrawal."), ok()]);
}

#[test]
fn a_unified_account_has_no_old_transfers() {
    let usd = json!({"type": "usdSend", "destination": u(1), "amount": "1", "time": 1});
    let class = json!({"type": "usdClassTransfer", "amount": "1", "toPerp": false, "nonce": 1});
    let spot = json!({"type": "spotSend", "destination": u(2), "token": "USDC:0x6d",
        "amount": "1", "time": 1});
    for action in [usd, class, spot] {
        let no = err("Action disabled when unified account is active");
        assert_eq!(ask(2, action.clone()), no, "{action}");
        assert_eq!(ask(1, action.clone()), ok(), "{action}");
        assert_eq!(ask(3, action.clone()), None, "{action}");
    }
}

#[test]
fn an_agent_follows_another_only_after_the_list_was_read() {
    let approve = |agent: u8| json!({"type": "approveAgent", "agentAddress": u(agent), "agentName": null, "nonce": 1});
    let mut e = engine();
    let pending = err("User has pending agent removal");
    for (ms, agent, want) in [
        (T + 100, 12, ok()),
        (T + 6_999, 13, pending),
        (T + 7_000, 13, ok()),
    ] {
        assert_eq!(ask_at(&mut e, ms, 1, &[approve(agent)]), [want]);
    }
}

#[test]
fn a_builder_needs_a_hundred_dollars() {
    let approve = |builder: u8| json!({"type": "approveBuilderFee", "builder": u(builder), "maxFeeRate": "0.05%", "nonce": 1});
    assert_eq!(ask(1, approve(21)), ok());
    assert_eq!(ask(1, approve(22)), None);
    assert_eq!(ask(1, approve(23)), None);
    // Eleven are approved: one of them may change, a twelfth may not come.
    assert_eq!(ask(2, approve(100)), ok());
    assert_eq!(ask(2, approve(21)), None);
}

/// What the block does to a balance beside a transfer is not followed.
#[test]
fn a_spot_transfer_beside_another_move_has_no_answer() {
    let class = |to_perp: bool| json!({"type": "usdClassTransfer", "amount": "20", "toPerp": to_perp, "nonce": 1});
    for (first, amount) in [(class(false), "30"), (class(true), "20")] {
        let got = ask_at(&mut engine(), T, 1, &[first, send("spot", 2, amount)]);
        assert_eq!(got[1], None, "{amount}");
    }
}

#[test]
fn only_a_master_sends_for_its_sub_account() {
    let from = |sub: u8| {
        let mut x = send("spot", 1, "1");
        x["fromSubAccount"] = u(sub).into();
        x
    };
    assert_eq!(ask(3, from(2)), ok());
    assert_eq!(ask(1, from(2)), None);
    let sub =
        json!({"type": "subAccountTransfer", "subAccountUser": u(2), "isDeposit": true, "usd": 1});
    assert_eq!(ask(1, sub), None);
}

/// Measured to the micro-dollar for 11 new accounts of one sender.
#[test]
fn the_dollar_for_a_new_account_is_gone_and_paid_once() {
    let short = err("Insufficient balance for withdrawal.");
    let two = [send("", 99, "49"), send("", 2, "0.01")];
    let got = ask_at(&mut engine(), T, 1, &two);
    assert_eq!(got, [ok(), short.clone()]);
    // 50 less 10 and the dollar; the account is there now.
    let after = |act: Value| {
        let mut e = engine();
        corrected(&mut e, 1, &send("", 99, "10"), &ok().unwrap());
        ask_at(&mut e, T, 1, &[act]).remove(0)
    };
    assert_eq!(after(send("", 99, "39")), ok());
    assert_eq!(after(send("", 99, "39.01")), short);
}

#[test]
fn an_amount_is_not_cut_before_it_is_compared() {
    for (user, from, amount, want) in [
        (2, "spot", "30.0000001", None),
        (2, "spot", "29.0000001", ok()),
        (1, "", "50.0000001", None),
        (1, "", "50.000000", ok()),
        (1, "spot", "20.000000001", None),
        (1, "", "0", None),
        (1, "spot", "0", None),
    ] {
        let got = ask(user, send(from, 1 + user % 2, amount));
        assert_eq!(got, want, "{user} {from} {amount}");
    }
}

/// Recorded: 0% to 1%.
#[test]
fn a_builder_fee_above_one_percent_or_a_second_approval_has_no_answer() {
    let approve = |rate: &str, builder: u8| json!({"type": "approveBuilderFee", "builder": u(builder), "maxFeeRate": rate, "nonce": 1});
    assert_eq!(ask(1, approve("1%", 21)), ok());
    assert_eq!(ask(1, approve("1.001%", 21)), None);
    let two = [approve("1%", 21), approve("1%", 100)];
    assert_eq!(ask_at(&mut engine(), T, 1, &two), [None, None]);
}

#[test]
fn an_agent_that_is_an_account_has_no_answer() {
    let approve = |agent: u8, name: &str| json!({"type": "approveAgent", "agentAddress": u(agent), "agentName": name, "nonce": 1});
    assert_eq!(ask(1, approve(1, "a")), None);
    assert_eq!(ask(1, approve(2, "a")), None);
    assert_eq!(ask(1, approve(50, "sixteen letters!")), ok());
    assert_eq!(ask(1, approve(50, "seventeen letters")), None);
}

/// Native answers `act` with `native`, and its block corrects ours; at [`T`].
fn corrected(e: &mut HlExecEngine, user: u8, act: &Value, native: &Value) {
    let addr = u(7);
    let signed = json!({"signature": {"r": "0x1", "s": "0x1", "v": 27}, "action": act, "nonce": 1});
    let line = json!({
        "abci_block": {"time": "2023-11-14T22:13:20", "round": 11, "parent_round": 10,
            "proposer": addr, "hardfork": {"version": 57, "round": 1},
            "signed_action_bundles": [["0xb1", {"signed_actions": [signed],
                "broadcaster": addr, "broadcaster_nonce": 1}]]},
        "resps": {"Full": [["0xb1", [{"user": u(user), "res": native}]]]}});
    let b = ReplayBlock::new(11, hl_block::decode_block(&line.to_string()).unwrap(), None).unwrap();
    let out = e.execute_block(b.block().time_ns, &b.user_actions());
    e.resync_block(&b, &out);
    e.learn_fills(&[]);
    e.learn_amounts(&[]);
    e.learn_block(&b, Some(&[]), true);
}

/// Our own answer is taken back where native's block says otherwise.
#[test]
fn the_agents_are_native_s_after_a_correction() {
    let approve = |agent: u8| json!({"type": "approveAgent", "agentAddress": u(agent), "agentName": null, "nonce": 1});
    let no = err("Some other reason").unwrap();
    // Native refused what we accepted: something about them is not known.
    let mut e = engine();
    corrected(&mut e, 1, &approve(12), &no);
    assert_eq!(ask_at(&mut e, T + 9_000, 1, &[approve(13)]), [None]);
    // Native accepted what had no answer: 2's agent is 1 now.
    let mut e = engine();
    corrected(&mut e, 2, &approve(1), &ok().unwrap());
    assert_eq!(ask_at(&mut e, T + 100, 2, &[approve(13)]), [ok()]);
    let mut e = engine();
    corrected(&mut e, 1, &approve(2), &ok().unwrap());
    let pending = err("User has pending agent removal");
    assert_eq!(ask_at(&mut e, T + 100, 1, &[approve(13)]), [pending]);
}
