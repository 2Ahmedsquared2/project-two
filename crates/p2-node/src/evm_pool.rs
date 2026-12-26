//! Native's answers to `evmRawTx`: a pool of waiting `HyperEVM` transactions.
//!
//! No EVM runs here. Which transactions a block of the EVM took is therefore
//! only known where bounds decide it; where they do not, there is no answer.
//!
//! **Published rules**
//! - The first L1 block of each second makes a small EVM block of 3M gas; the
//!   pool takes only the next 8 nonces of an address (Hyperliquid docs, "Dual-
//!   block architecture"). A transaction sent in that L1 block is in time.
//! - A waiting transaction gives way to one with the same nonce when the cap
//!   and the tip are each 10 % higher (reth, `is_underpriced`; go-ethereum has
//!   the same bump, and the recorded answers do not tell them apart).
//! - A block fills by effective tip; one fits while the gas used so far plus
//!   its own limit is within the block's. Gas used is at most the limits.
//! - The base fee moves by at most an eighth per block (EIP-1559). We carry an
//!   upper bound of it, from the state file and from what was in a block.
//!
//! **Read from the data, no published rule** (mainnet blocks 1232430001 to
//! 1232434000; then checked once on the next 6,000):
//! - an account's `t` in the state file is never below its nonce, so a nonce
//!   at or above it is not too low;
//! - an address of which nothing is known sends a usable nonce, and its lowest
//!   transaction is next in line (553 of 553 were accepted). A stale
//!   transaction from such an address would get a wrong answer here;
//! - the `L1` before every refusal is part of the text (all 7,557).
//!
//! Not modelled, so without an answer: nonces past the next 8, transactions of
//! accounts that use big blocks once a second has passed, other chains.

use crate::accounts::EvmSeed;
use crate::engine::UserAction;
use hl_order::EvmTx;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Gas limit of a small block.
const BLOCK_GAS: u64 = 3_000_000;
/// The lowest base fee, in wei.
const MIN_BASE_FEE: u128 = 100_000_000;
/// How many nonces the pool takes from one address.
const WINDOW: u64 = 8;
/// `HyperEVM`.
const CHAIN_ID: u64 = 999;
/// EVM blocks a fee cap may lie back and still bound today's base fee.
const LOOK_BACK: usize = 200;

type Address = [u8; 20];

/// One answer to an `evmRawTx`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Accepted,
    Known,
    Underpriced,
    /// With the account's nonce.
    TooLow(u64),
}

impl Answer {
    fn json(self, nonce: u64) -> Value {
        let why = match self {
            Answer::Accepted => return json!({"status": "ok", "response": {"type": "default"}}),
            Answer::Known => "already known".to_owned(),
            Answer::Underpriced => "replacement transaction underpriced".to_owned(),
            Answer::TooLow(next) => {
                format!("nonce too low: next nonce {next}, tx nonce {nonce}")
            }
        };
        json!({"status": "err", "response": format!("L1 eth api error: {why}")})
    }

    /// `None` for an answer that is not one of the four.
    fn read(native: &Value) -> Option<Self> {
        if native["status"] == "ok" {
            return Some(Answer::Accepted);
        }
        let text = native["response"].as_str()?;
        match text.strip_prefix("L1 eth api error: ")? {
            "already known" => Some(Answer::Known),
            "replacement transaction underpriced" => Some(Answer::Underpriced),
            low => {
                let rest = low.strip_prefix("nonce too low: next nonce ")?;
                rest.split(',').next()?.parse().ok().map(Answer::TooLow)
            }
        }
    }
}

/// One nonce of one address in the pool.
#[derive(Clone, Copy, Debug)]
struct Waiting {
    /// `None`: something waits, it is not known what.
    tx: Option<EvmTx>,
    /// An EVM block may have taken it.
    maybe_mined: bool,
    /// EVM blocks made before it came in.
    since: usize,
}

#[derive(Debug, Default)]
struct Sender {
    /// The account's nonce, if known, but for `maybe_mined` ones from it on.
    nonce: Option<u64>,
    /// It is at least this.
    at_least: u64,
    waiting: BTreeMap<u64, Waiting>,
}

/// An `evmRawTx` of the last block with its answer, `None` when not known.
type Row = (Option<EvmTx>, Option<Answer>);

/// The pool, as far as it is known. See the module's text.
#[derive(Debug, Default)]
pub(crate) struct EvmPool {
    seeded: bool,
    counts: HashMap<Address, u64>,
    big: HashSet<Address>,
    senders: HashMap<Address, Sender>,
    /// Addresses that sent something which may still wait.
    live: HashSet<Address>,
    /// Upper bound of the next small block's base fee.
    base_fee: u128,
    /// Upper bound of the gas each small block used.
    used: Vec<u64>,
    last_second: u64,
    /// The last block: its second, and a row or `None` per action. It counts
    /// from the next block on, so that a correction can still replace it.
    last: Option<(u64, Vec<Option<Row>>)>,
}

/// The largest base fee after a block of base fee `fee` that used `gas`.
fn next_base_fee(fee: u128, gas: u64) -> u128 {
    let target = u128::from(BLOCK_GAS / 2);
    let gas = u128::from(gas);
    let step = |over: u128| fee.saturating_mul(over) / target / 8;
    let next = if gas > target {
        fee.saturating_add(step(gas - target).max(1))
    } else {
        fee - step(target - gas)
    };
    next.max(MIN_BASE_FEE)
}

/// Whether `new` may take the place of `old`.
fn outbids(new: &EvmTx, old: &EvmTx) -> bool {
    let bumped = |x: u128| x.saturating_mul(110) / 100;
    new.max_fee >= bumped(old.max_fee)
        && (old.max_tip == 0 || new.max_tip == 0 || new.max_tip >= bumped(old.max_tip))
}

fn read_tx(action: &Value) -> Option<EvmTx> {
    let hex = action.get("data")?.as_str()?;
    let hex = hex.strip_prefix("0x").unwrap_or(hex).as_bytes();
    let digit = |b: u8| {
        char::from(b)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    let raw: Option<Vec<u8>> = hex
        .chunks(2)
        .map(|p| Some(digit(p[0])? << 4 | digit(*p.get(1)?)?))
        .collect();
    hl_order::decode_evm_tx(&raw?).filter(|t| t.chain_id == Some(CHAIN_ID))
}

impl EvmPool {
    /// # Errors
    /// An address that does not parse; then part of `seed` was taken.
    pub(crate) fn seed(
        &mut self,
        seed: &EvmSeed,
        parse: impl Fn(&str) -> Option<Address>,
    ) -> Result<(), String> {
        let parse = |s: &String| parse(s).ok_or("an EVM address does not parse");
        *self = Self {
            base_fee: u128::from(seed.base_fee).max(MIN_BASE_FEE),
            last_second: seed.last_second,
            ..Self::default()
        };
        for (a, t) in &seed.counts {
            self.counts.insert(parse(a)?, *t);
        }
        for a in &seed.big {
            self.big.insert(parse(a)?);
        }
        for (a, nonce) in &seed.pending {
            self.put_unknown(parse(a)?, *nonce);
        }
        self.seeded = true;
        Ok(())
    }

    fn put_unknown(&mut self, a: Address, nonce: u64) {
        let of = Waiting {
            tx: None,
            maybe_mined: true,
            since: 0,
        };
        self.senders.entry(a).or_default().waiting.insert(nonce, of);
    }

    /// Runs one L1 block. `actions` come with whether they had expired. One
    /// answer per action, `None` also for every other kind of action.
    pub(crate) fn run<'a>(
        &mut self,
        now_ms: u64,
        actions: impl Iterator<Item = (&'a UserAction<'a>, bool)>,
        parse: impl Fn(&str) -> Option<Address>,
    ) -> Vec<Option<Value>> {
        self.settle();
        let mut rows = Vec::new();
        for (a, expired) in actions {
            if a.action_type == "evmUserModify" || a.action_type == "multiSig" {
                self.may_change_blocks(a, &parse);
            }
            let ours = self.seeded && a.action_type == "evmRawTx" && !expired;
            rows.push(ours.then(|| (read_tx(a.action), None)));
        }
        self.answer(&mut rows);
        let texts = rows.iter().map(|r| {
            let (tx, answer) = (*r)?;
            Some(answer?.json(tx?.nonce))
        });
        let texts = texts.collect();
        if self.seeded {
            self.last = Some((now_ms / 1000, rows));
        }
        texts
    }

    /// `evmUserModify` sends an account's transactions to big blocks or back:
    /// from then on it is not said which block takes them.
    fn may_change_blocks(&mut self, a: &UserAction<'_>, parse: impl Fn(&str) -> Option<Address>) {
        let inner = a.action.pointer("/payload/action/type");
        if a.action_type == "multiSig" && inner.is_some_and(|t| t != "evmUserModify") {
            return;
        }
        let of = a.action.pointer("/payload/multiSigUser");
        let who = [a.user, of.and_then(Value::as_str)];
        self.big.extend(who.into_iter().flatten().filter_map(parse));
    }

    /// Native's own answers to the last block's actions, in place of ours. One
    /// that is missing leaves its transaction in doubt.
    pub(crate) fn correct(&mut self, native: &[Value]) {
        let rows = self.last.iter_mut().flat_map(|(_, r)| r).enumerate();
        for (i, row) in rows {
            if let Some((_, answer)) = row {
                *answer = native.get(i).and_then(Answer::read);
            }
        }
    }

    /// Answers a block's transactions in order, from what was known before it.
    fn answer(&self, rows: &mut [Option<Row>]) {
        let mut new = HashMap::new();
        for (tx, answer) in rows.iter_mut().flatten() {
            *answer = tx.and_then(|t| self.predict(&t, &mut new));
        }
    }

    /// `new`: what this block put in the pool, `None` where that is not known.
    fn predict(
        &self,
        tx: &EvmTx,
        new: &mut HashMap<(Address, u64), Option<EvmTx>>,
    ) -> Option<Answer> {
        let (a, n) = (tx.sender, tx.nonce);
        let none = Sender::default();
        let s = self.senders.get(&a).unwrap_or(&none);
        if n < s.at_least.max(s.nonce.unwrap_or(0)) {
            // Too low; native prints the next nonce, so that one must be sure.
            let next = s.nonce?;
            let sure = s.waiting.get(&next).is_none_or(|w| !w.maybe_mined);
            return sure.then_some(Answer::TooLow(next));
        }
        let waiting = match (new.get(&(a, n)), s.waiting.get(&n)) {
            (Some(None), _) => return None,
            (Some(Some(t)), _) => Some(*t),
            (None, Some(w)) if w.maybe_mined || w.tx.is_none() => {
                new.insert((a, n), None);
                return None;
            }
            (None, w) => w.and_then(|w| w.tx),
        };
        let answer = match waiting {
            Some(old) if old.hash == tx.hash => Some(Answer::Known),
            Some(old) if !outbids(tx, &old) => Some(Answer::Underpriced),
            Some(_) => Some(Answer::Accepted),
            None => self.takes(tx, s, new).then_some(Answer::Accepted),
        };
        match answer {
            Some(Answer::Accepted) => drop(new.insert((a, n), Some(*tx))),
            None => drop(new.insert((a, n), None)),
            Some(_) => {}
        }
        answer
    }

    /// Whether the pool surely takes a transaction whose nonce is free and not
    /// below one we know the account to have passed.
    fn takes(&self, tx: &EvmTx, s: &Sender, new: &HashMap<(Address, u64), Option<EvmTx>>) -> bool {
        let mine = new
            .iter()
            .filter(|((a, _), t)| *a == tx.sender && t.is_some());
        let lowest = mine
            .map(|((_, n), _)| *n)
            .chain(s.waiting.keys().next().copied())
            .min();
        let known = s.nonce.is_some() || lowest.is_some() || s.at_least > 0;
        let from = s.nonce.unwrap_or(s.at_least.max(lowest.unwrap_or(0)));
        if known && tx.nonce >= from.saturating_add(WINDOW) {
            return false;
        }
        // Past one it had already, or at least its count; or an address of
        // which nothing is known, see the module's text.
        s.nonce.is_some()
            || lowest.is_none_or(|l| tx.nonce > l)
            || tx.nonce >= self.counts.get(&tx.sender).copied().unwrap_or(0)
    }

    /// Brings the last block in, then the EVM block it made, if any.
    fn settle(&mut self) {
        let Some((second, rows)) = self.last.take() else {
            return;
        };
        for (tx, answer) in rows.into_iter().flatten() {
            if let Some(tx) = tx {
                self.learn(&tx, answer);
            }
        }
        if second != self.last_second {
            self.last_second = second;
            self.make_block();
        }
    }

    fn learn(&mut self, tx: &EvmTx, answer: Option<Answer>) {
        let (a, n, since) = (tx.sender, tx.nonce, self.used.len());
        let s = self.senders.entry(a).or_default();
        let old = s.waiting.get(&n).copied();
        let at_least = match answer {
            Some(Answer::Accepted | Answer::Known) => {
                let same = old.filter(|w| w.tx.is_some_and(|t| t.hash == tx.hash));
                let of = Waiting {
                    tx: Some(*tx),
                    maybe_mined: false,
                    since: same.map_or(since, |w| w.since),
                };
                s.waiting.insert(n, of);
                self.live.insert(a);
                // Its nonce was one of the next 8.
                n.saturating_sub(WINDOW - 1)
            }
            Some(Answer::TooLow(next)) => {
                s.nonce = Some(next);
                next
            }
            Some(Answer::Underpriced) => {
                if let Some(w) = s.waiting.get_mut(&n) {
                    w.maybe_mined = false;
                }
                0
            }
            None => {
                if n >= s.at_least {
                    self.put_unknown(a, n);
                }
                return;
            }
        };
        s.at_least = s.at_least.max(at_least);
        if s.nonce.is_some_and(|x| x < s.at_least) {
            s.nonce = None;
        }
        let still = s.waiting.split_off(&s.at_least);
        let mined = std::mem::replace(&mut s.waiting, still);
        if !self.big.contains(&a) {
            for w in mined.values() {
                self.bound_base_fee(w);
            }
        }
    }

    /// `w` was in one of the blocks made since it came: the base fee was at
    /// most its cap there.
    fn bound_base_fee(&mut self, w: &Waiting) {
        let Some(tx) = w.tx else { return };
        let since = self.used.get(w.since..).unwrap_or_default();
        if since.is_empty() || since.len() > LOOK_BACK {
            return;
        }
        let bound = since
            .iter()
            .fold(0, |fee, &gas| next_base_fee(tx.max_fee.max(fee), gas));
        self.base_fee = self.base_fee.min(bound);
    }

    /// A small EVM block: takes out what it took for certain, and leaves the
    /// rest as maybe taken.
    fn make_block(&mut self) {
        /// A transaction that can run now or after others of its sender.
        struct Ready {
            sender: Address,
            nonce: u64,
            gas: u64,
            /// Effective tip at the lowest and at the highest base fee, or the
            /// one of an earlier nonce if that is less.
            tips: (u128, u128),
            /// It pays the highest base fee and goes to a small block.
            pays: bool,
        }
        let mut ready: Vec<Ready> = Vec::new();
        for a in &self.live {
            let Some(s) = self.senders.get(a) else {
                continue;
            };
            let mut next = s.nonce;
            let mut tips = (u128::MAX, u128::MAX);
            let mut pays = !self.big.contains(a);
            for (&nonce, w) in &s.waiting {
                let Some(tx) = w.tx else { break };
                let runs = next.is_none_or(|n| n == nonce);
                if !runs || tx.gas > BLOCK_GAS || tx.max_fee < MIN_BASE_FEE {
                    break;
                }
                next = nonce.checked_add(1);
                let tip = |fee: u128| tx.max_tip.min(tx.max_fee.saturating_sub(fee));
                tips = (
                    tips.0.min(tip(MIN_BASE_FEE)),
                    tips.1.min(tip(self.base_fee)),
                );
                pays &= tx.max_fee >= self.base_fee;
                ready.push(Ready {
                    sender: *a,
                    nonce,
                    gas: tx.gas,
                    tips,
                    pays,
                });
            }
        }
        // By the most it may tip: all from a place on may go first.
        let mut order: Vec<(u128, u64)> = ready.iter().map(|r| (r.tips.0, r.gas)).collect();
        order.sort_unstable();
        let mut gas_from: Vec<u64> = vec![0; order.len() + 1];
        for (i, (_, gas)) in order.iter().enumerate().rev() {
            gas_from[i] = gas_from[i + 1].saturating_add(*gas);
        }
        let mut taken: HashMap<Address, u64> = HashMap::new();
        for r in &ready {
            let first = order.partition_point(|&(tip, _)| tip < r.tips.1);
            // In nonce order: only behind the ones before it.
            let in_line = taken.get(&r.sender).map_or_else(
                || self.senders[&r.sender].waiting.keys().next() == Some(&r.nonce),
                |&last| last.checked_add(1) == Some(r.nonce),
            );
            if r.pays && in_line && gas_from[first] <= BLOCK_GAS {
                taken.insert(r.sender, r.nonce);
            }
        }
        let senders = &mut self.senders;
        self.live.retain(|a| {
            let Some(s) = senders.get_mut(a) else {
                return false;
            };
            if let Some(next) = taken.get(a).map(|last| last.saturating_add(1)) {
                s.waiting = s.waiting.split_off(&next);
                s.nonce = Some(next);
                s.at_least = next;
            }
            s.waiting.values_mut().for_each(|w| w.maybe_mined = true);
            !s.waiting.is_empty()
        });
        let used = gas_from[0].min(BLOCK_GAS);
        self.used.push(used);
        self.base_fee = next_base_fee(self.base_fee, used);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// A made-up address.
    const A: u8 = 0xaa;
    const B: u8 = 0xbb;

    /// The hash follows from what differs, as a real one does.
    fn tx(sender: u8, nonce: u8, max_fee: u128, max_tip: u128, gas: u64) -> EvmTx {
        let mut hash = [0; 32];
        hash[..2].copy_from_slice(&[sender, nonce]);
        hash[2..18].copy_from_slice(&max_fee.to_be_bytes());
        hash[18..26].copy_from_slice(&gas.to_be_bytes());
        EvmTx {
            sender: [sender; 20],
            hash,
            chain_id: Some(CHAIN_ID),
            nonce: nonce.into(),
            gas,
            max_fee,
            max_tip,
        }
    }

    /// Cap 1 gwei, tip 0.1 gwei, 21,000 gas.
    fn plain(sender: u8, nonce: u8) -> EvmTx {
        tx(sender, nonce, 1_000_000_000, 100_000_000, 21_000)
    }

    fn pool() -> EvmPool {
        EvmPool {
            seeded: true,
            base_fee: MIN_BASE_FEE,
            last_second: 100,
            ..EvmPool::default()
        }
    }

    /// One L1 block of second `second`; our answers stand.
    fn block(p: &mut EvmPool, second: u64, txs: &[EvmTx]) -> Vec<Option<Answer>> {
        p.settle();
        let mut rows: Vec<Option<Row>> = txs.iter().map(|t| Some((Some(*t), None))).collect();
        p.answer(&mut rows);
        let answers = rows.iter().map(|r| r.unwrap().1).collect();
        p.last = Some((second, rows));
        answers
    }

    /// The same with native's answers afterwards.
    fn corrected(p: &mut EvmPool, second: u64, txs: &[(EvmTx, &Value)]) {
        block(p, second, &txs.iter().map(|t| t.0).collect::<Vec<_>>());
        let native: Vec<Value> = txs.iter().map(|t| t.1.clone()).collect();
        p.correct(&native);
    }

    /// What waits at the nonce is known to be there and not known itself.
    #[test]
    fn a_slot_of_unknown_content_keeps_having_no_answer() {
        let mut p = pool();
        p.put_unknown([A; 20], 0);
        corrected(&mut p, 100, &[(plain(A, 0), &Answer::Underpriced.json(0))]);
        assert_eq!(block(&mut p, 100, &[plain(A, 0)]), [None]);
    }

    fn ok() -> Value {
        Answer::Accepted.json(0)
    }

    use Answer::{Accepted, Known, TooLow, Underpriced};

    #[test]
    fn a_replacement_needs_ten_percent_more_of_both() {
        let mut p = pool();
        let old = tx(A, 0, 1_000_000_000, 100_000_000, 21_000);
        let cap_short = tx(A, 0, 1_099_999_999, 200_000_000, 21_000);
        let tip_short = tx(A, 0, 2_000_000_000, 109_999_999, 21_000);
        let enough = tx(A, 0, 1_100_000_000, 110_000_000, 21_000);
        let got = block(&mut p, 100, &[old, cap_short, tip_short, enough, old]);
        let want = [Accepted, Underpriced, Underpriced, Accepted, Underpriced];
        assert_eq!(got, want.map(Some));
    }

    #[test]
    fn the_first_l1_block_of_a_second_is_in_time_for_its_evm_block() {
        let mut p = pool();
        assert_eq!(block(&mut p, 101, &[plain(A, 5)]), [Some(Accepted)]);
        assert_eq!(block(&mut p, 101, &[plain(A, 5)]), [Some(TooLow(6))]);
        assert_eq!(block(&mut p, 101, &[plain(A, 6)]), [Some(Accepted)]);
        // No EVM block since.
        assert_eq!(block(&mut p, 101, &[plain(A, 6)]), [Some(Known)]);
        // Two seconds on: 6 went into the block of 103, after this one ran.
        assert_eq!(block(&mut p, 103, &[plain(A, 6)]), [Some(Known)]);
        assert_eq!(block(&mut p, 103, &[plain(A, 6)]), [Some(TooLow(7))]);
    }

    #[test]
    fn a_cap_under_the_highest_base_fee_leaves_it_in_doubt() {
        let mut p = pool();
        p.base_fee = 1_000_000_001;
        block(
            &mut p,
            101,
            &[plain(A, 0), tx(B, 0, 2_000_000_000, 1, 21_000)],
        );
        assert_eq!(
            block(&mut p, 101, &[plain(A, 0), plain(A, 1), plain(B, 0)]),
            [None, Some(Accepted), Some(TooLow(1))]
        );
    }

    #[test]
    fn a_full_block_takes_for_certain_only_what_tips_most() {
        let mut p = pool();
        let first = tx(A, 0, 9_000_000_000, 2_000, 2_000_000);
        let second = tx(B, 0, 9_000_000_000, 1_000, 2_000_000);
        block(&mut p, 101, &[second, first]);
        assert_eq!(
            block(&mut p, 101, &[first, second]),
            [Some(TooLow(1)), None]
        );
    }

    #[test]
    fn what_a_full_block_left_goes_into_the_next() {
        let mut p = pool();
        let first = tx(A, 0, 9_000_000_000, 2_000, 2_000_000);
        let second = tx(B, 0, 9_000_000_000, 1_000, 2_000_000);
        block(&mut p, 101, &[second, first]);
        block(&mut p, 102, &[]);
        assert_eq!(block(&mut p, 102, &[second]), [Some(TooLow(1))]);
    }

    #[test]
    fn a_later_nonce_waits_for_an_earlier_one_that_tips_less() {
        let mut p = pool();
        let low = tx(A, 0, 9_000_000_000, 1, 2_000_000);
        let high = tx(A, 1, 9_000_000_000, 5_000, 21_000);
        let other = tx(B, 0, 9_000_000_000, 1_000, 2_000_000);
        block(&mut p, 101, &[low, high, other]);
        assert_eq!(
            block(&mut p, 101, &[low, high, other]),
            [None, None, Some(TooLow(1))]
        );
    }

    #[test]
    fn too_much_gas_or_a_big_block_account_is_never_taken_for_certain() {
        let mut p = pool();
        p.big.insert([B; 20]);
        let large = tx(A, 0, 9_000_000_000, 1_000, BLOCK_GAS + 1);
        block(&mut p, 101, &[large, plain(B, 0)]);
        assert_eq!(block(&mut p, 101, &[large, plain(B, 0)]), [None, None]);
    }

    #[test]
    fn past_the_next_eight_nonces_there_is_no_answer() {
        let mut p = pool();
        let all: Vec<EvmTx> = (0..9).map(|n| plain(A, n)).collect();
        let got = block(&mut p, 100, &all);
        assert_eq!(got[..8], [Some(Accepted); 8]);
        assert_eq!(got[8], None);
    }

    #[test]
    fn a_nonce_under_the_lowest_known_needs_the_account_count() {
        let mut p = pool();
        p.counts.insert([A; 20], 4);
        p.counts.insert([B; 20], 5);
        let got = block(
            &mut p,
            100,
            &[plain(A, 5), plain(A, 4), plain(B, 5), plain(B, 4)],
        );
        assert_eq!(got, [Some(Accepted), Some(Accepted), Some(Accepted), None]);
    }

    #[test]
    fn after_a_transaction_without_an_answer_its_nonce_has_none() {
        let mut p = pool();
        p.put_unknown([A; 20], 3);
        assert_eq!(
            block(&mut p, 100, &[plain(A, 3), plain(A, 3)]),
            [None, None]
        );
        // And also in the next block, when nobody corrects us.
        assert_eq!(block(&mut p, 100, &[plain(A, 3)]), [None]);
    }

    #[test]
    fn a_correction_counts_only_from_the_next_block_on() {
        let mut p = pool();
        p.put_unknown([A; 20], 3);
        corrected(&mut p, 100, &[(plain(A, 3), &TooLow(9).json(3))]);
        assert_eq!(
            block(&mut p, 100, &[plain(A, 3), plain(A, 9), plain(A, 9)]),
            [Some(TooLow(9)), Some(Accepted), Some(Known)]
        );
    }

    #[test]
    fn an_accepted_nonce_proves_the_ones_eight_back_mined() {
        let mut p = pool();
        p.base_fee = 50_000_000_000;
        block(&mut p, 101, &[plain(A, 0)]);
        corrected(&mut p, 101, &[(plain(A, 8), &ok())]);
        p.settle();
        // It was in the one block since, so the base fee was at most its cap.
        assert_eq!(
            p.base_fee,
            1_000_000_000 - 1_000_000_000 * 1_479 / 1_500 / 8
        );
        assert!(!p.senders[&[A; 20]].waiting.contains_key(&0));
    }

    #[test]
    fn the_base_fee_moves_by_an_eighth_at_most_and_has_a_floor() {
        assert_eq!(next_base_fee(800_000_000, BLOCK_GAS), 900_000_000);
        assert_eq!(next_base_fee(800_000_000, 0), 700_000_000);
        assert_eq!(next_base_fee(800_000_000, BLOCK_GAS / 2), 800_000_000);
        assert_eq!(next_base_fee(MIN_BASE_FEE, 0), MIN_BASE_FEE);
        assert_eq!(next_base_fee(u128::MAX, BLOCK_GAS), u128::MAX);
    }

    #[test]
    fn evm_user_modify_puts_the_account_in_doubt() {
        let mut p = pool();
        let name = |s: &str| (s == "a").then_some([A; 20]);
        let action = json!({"type": "evmUserModify", "usingBigBlocks": true});
        let a = UserAction {
            action_type: "evmUserModify",
            action: &action,
            nonce: 1,
            user: Some("a"),
            vault_address: None,
            expires_after: None,
            signature: None,
        };
        assert_eq!(p.run(100_000, [(&a, false)].into_iter(), name), [None]);
        block(&mut p, 101, &[plain(A, 0)]);
        assert_eq!(block(&mut p, 101, &[plain(A, 0)]), [None]);
    }

    #[test]
    fn answers_read_back_and_other_texts_do_not() {
        for a in [Accepted, Known, Underpriced, TooLow(12)] {
            assert_eq!(Answer::read(&a.json(3)), Some(a));
        }
        let other = json!({"status": "err", "response": "Action already expired"});
        assert_eq!(Answer::read(&other), None);
    }
}
