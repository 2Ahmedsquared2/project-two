//! Answers to actions that are not orders and do not touch the book: leverage,
//! isolated margin, referrer, account mode, votes of validators and prices.
//!
//! The rules were read from mainnet blocks 1232430001..=1232434000 and native's
//! state at 1232430000, then checked once on 1232434001..=1232440000. The
//! counts below are "blocks read, blocks checked". What was not recorded, or
//! needs margin or balances, has no answer.
//!
//! State changes with our own answers; `System::learn` puts it right from
//! native's after a correction. An answer never uses native's answer to the
//! same action.

use std::collections::{BTreeMap, HashMap, HashSet};

use hl_exec::{Asset, User};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auction::{Auction, AuctionSeed, Bid};
use crate::engine::UserAction;
use crate::hl_exec_engine::parse_user;

/// Native's state behind these answers, addresses as text.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SystemSeed {
    /// Leverage limits of the perps.
    pub assets: Vec<LeverageLimit>,
    /// `(user, coin, is cross, leverage)`; a pair that is missing has the default.
    pub leverage: Vec<(String, String, bool, u64)>,
    /// `(user, account mode)`: `u` unified, `i` and `p` as native names them.
    pub modes: Vec<(String, String)>,
    /// Users with a referrer.
    pub referred: Vec<String>,
    /// Users who can have none any more (`"n"` in the state).
    pub referral_closed: Vec<String>,
    /// Every referral code there is.
    pub referral_codes: Vec<String>,
    /// The signers of the first staking contract: they send `SetGlobalAction`
    /// and vote on Ethereum deposits.
    pub bridge_signers: Vec<String>,
    /// All validators.
    pub validators: Vec<Validator>,
    /// Builder dexes.
    pub oracle_dexes: Vec<OracleDex>,
    /// `(account, its signers, signatures needed)` of the updaters above.
    pub multisigs: Vec<(String, Vec<String>, usize)>,
    /// The auctions of `gossipPriorityBid`, by slot.
    pub gossip: Vec<AuctionSeed>,
}

/// Leverage limits of one perp.
#[derive(Clone, Debug, Deserialize)]
pub struct LeverageLimit {
    /// Coin.
    pub coin: String,
    /// The most for a small position.
    pub max: u64,
    /// The most for a position of any size.
    pub last_tier: u64,
    /// Whether cross margin is allowed.
    pub cross: bool,
}

/// One validator.
#[derive(Clone, Debug, Deserialize)]
pub struct Validator {
    /// Its address.
    pub validator: String,
    /// The address that signs for it.
    pub signer: String,
    /// Whether it is in the voting set (`hv` in the state).
    pub votes: bool,
}

/// One builder dex.
#[derive(Clone, Debug, Deserialize)]
pub struct OracleDex {
    /// Name, the part of its coins before the colon.
    pub dex: String,
    /// Who may send its prices.
    pub updaters: Vec<String>,
    /// When the last ones came, ms.
    pub last_ms: u64,
}

/// What an answer may ask the engine of the account, by asset.
pub(crate) struct Holdings<'a> {
    /// The position at the action's place; `None` when that is not known.
    pub(crate) position: &'a dyn Fn(Asset) -> Option<i64>,
    /// Whether it has, or had in this block, an order on the book.
    pub(crate) resting: &'a dyn Fn(Asset) -> bool,
    /// The free margin that a lower cross leverage would leave, at the
    /// action's place, when that is known.
    pub(crate) room: Option<i128>,
}

/// Best bid and ask by coin, in [`SCALE`] parts.
pub(crate) type Quotes = HashMap<String, (Option<u128>, Option<u128>)>;

/// 75 of 75 with less than nothing free at the new leverage.
const NO_ROOM: &str = "Cross position does not have sufficient margin available to decrease leverage. To decrease leverage, deposit more collateral.";
/// Decimals prices are compared at.
pub(crate) const SCALE: u32 = 12;
/// Cross leverage of a pair that was never set, if the asset allows it: 26 of
/// 26 pairs set back to it are gone from native's state at 1232440000.
const DEFAULT_LEVERAGE: u64 = 20;
/// Least time between two price updates of a dex, ms. The closest two recorded
/// are 2,697 ms apart; that native refuses under 2.5 s is from memory of the
/// docs, not read again. It only ever withholds an answer.
const ORACLE_GAP_MS: u64 = 2_500;
/// Native's answer to a bid after the round was won.
const ROUND_WON: &str = "Gas auction completed. Try again later.";
/// Heights whose votes are kept.
const VOTE_HEIGHTS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Leverage {
    cross: bool,
    value: u64,
}

#[derive(Clone, Copy, Debug)]
struct Limit {
    max: u64,
    last_tier: u64,
    cross: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Referrer {
    Set,
    Closed,
}

/// The votes on one digest.
#[derive(Debug, Default)]
struct Votes {
    digest: String,
    bridge: HashSet<User>,
    validators: HashSet<User>,
    /// Whose vote made the quorum.
    made_by: Option<User>,
}

#[derive(Debug, Default)]
struct Dex {
    updaters: HashSet<User>,
    last_ms: u64,
    /// The lowest and highest its mark prices can be since the last update.
    /// Empty: not known.
    marks: HashMap<String, (u128, u128)>,
}

/// State and rules of these answers. Empty, it answers nothing.
#[derive(Debug, Default)]
pub(crate) struct System {
    limits: HashMap<Asset, Limit>,
    /// Users whose leverage is known, set or not.
    users: HashSet<User>,
    leverage: HashMap<(User, Asset), Leverage>,
    /// What this block's answers replaced, oldest first.
    replaced: Vec<((User, Asset), Option<Leverage>)>,
    modes: HashMap<User, String>,
    referrers: HashMap<User, Referrer>,
    codes: HashSet<String>,
    bridge: HashSet<User>,
    /// Signers of the voting set.
    voting: HashSet<User>,
    /// The voting set and its signers.
    streaming: HashSet<User>,
    /// Signers of the other validators, and whether native took their last vote.
    outside: HashMap<User, Option<bool>>,
    votes: BTreeMap<(u64, String), Votes>,
    /// Votes below this height are not all known.
    votes_from: u64,
    /// Deposit votes seen. Never pruned: about 230 in 10,000 blocks.
    deposits: HashSet<(User, String)>,
    dexes: HashMap<String, Dex>,
    multisigs: HashMap<User, (HashSet<User>, usize)>,
    gossip: Vec<Auction>,
    /// The block's time.
    now_ns: u64,
}

/// The types answered here. `SetGlobalAction` is too, but the book needs its
/// prices, so the engine reads it first.
pub(crate) fn handles(action_type: &str) -> bool {
    matches!(
        action_type,
        "updateLeverage"
            | "updateIsolatedMargin"
            | "setReferrer"
            | "userSetAbstraction"
            | "agentSetAbstraction"
            | "voteAbciDigest"
            | "voteL1Hash"
            | "l1ValidatorVoteBridgeDeposit"
            | "VoteEthDepositAction"
            | "validatorL1Status"
            | "validatorL1UpdateReferenceOracle"
            | "NetChildVaultPositionsAction"
            | "perpDeploy"
            | "multiSig"
            | "gossipPriorityBid"
    )
}

/// The `setOracle` in a `perpDeploy`, by itself or inside a `multiSig`.
pub(crate) fn set_oracle(action: &Value) -> Option<&Value> {
    inner(action).get("setOracle")
}

/// The action a `multiSig` carries, else the action itself.
fn inner(action: &Value) -> &Value {
    let carried = action.pointer("/payload/action");
    carried
        .filter(|_| action["type"] == "multiSig")
        .unwrap_or(action)
}

impl System {
    /// `users`: whose leverage is all in the seed. `asset_of`: a perp's id.
    pub(crate) fn seed(
        s: &SystemSeed,
        users: &[String],
        height: u64,
        asset_of: impl Fn(&str) -> Option<Asset>,
    ) -> Result<Self, String> {
        let asset = |coin: &str| asset_of(coin).ok_or_else(|| format!("no perp {coin}"));
        let mut y = Self {
            users: addresses(users)?,
            codes: s.referral_codes.iter().cloned().collect(),
            bridge: addresses(&s.bridge_signers)?,
            votes_from: height,
            ..Self::default()
        };
        for l in &s.assets {
            let limit = Limit {
                max: l.max,
                last_tier: l.last_tier,
                cross: l.cross,
            };
            y.limits.insert(asset(&l.coin)?, limit);
        }
        for (user, coin, cross, value) in &s.leverage {
            let of = Leverage {
                cross: *cross,
                value: *value,
            };
            y.leverage.insert((address(user)?, asset(coin)?), of);
        }
        for (user, mode) in &s.modes {
            y.modes.insert(address(user)?, mode.clone());
        }
        for (list, is) in [
            (&s.referred, Referrer::Set),
            (&s.referral_closed, Referrer::Closed),
        ] {
            y.referrers
                .extend(addresses(list)?.into_iter().map(|u| (u, is)));
        }
        for v in &s.validators {
            let signer = address(&v.signer)?;
            if v.votes {
                y.voting.insert(signer);
                y.streaming.extend([signer, address(&v.validator)?]);
            } else {
                y.outside.insert(signer, None);
            }
        }
        for d in &s.oracle_dexes {
            let of = Dex {
                updaters: addresses(&d.updaters)?,
                last_ms: d.last_ms,
                marks: HashMap::new(),
            };
            y.dexes.insert(d.dex.clone(), of);
        }
        for (user, signers, needed) in &s.multisigs {
            y.multisigs
                .insert(address(user)?, (addresses(signers)?, *needed));
        }
        for g in &s.gossip {
            let a = Auction::seed(g).ok_or("an auction's numbers contradict each other")?;
            y.gossip.push(a);
        }
        Ok(y)
    }

    /// Before a block at `now_ns`.
    pub(crate) fn begin(&mut self, now_ns: u64) {
        self.replaced.clear();
        self.now_ns = now_ns;
        self.gossip.iter_mut().for_each(Auction::begin);
    }

    fn slot(&mut self, v: &Value) -> Option<&mut Auction> {
        let slot = usize::try_from(v["slotId"].as_u64()?).ok()?;
        self.gossip.get_mut(slot)
    }

    /// Native's answer to `a`, sent for `user`; `None` when it is not known.
    /// Call it once per action, in the order the block has them.
    pub(crate) fn answer(
        &mut self,
        a: &UserAction<'_>,
        user: User,
        now_ms: u64,
        quotes: &Quotes,
        held: &Holdings<'_>,
    ) -> Option<Value> {
        let v = a.action;
        match a.action_type {
            "updateLeverage" => return self.update_leverage(user, v, held),
            "updateIsolatedMargin" => return self.isolated_margin(user, v, held),
            // Only ever sent with a vault: 26 and 39 answers, none refused.
            // The docs do not know the action.
            "NetChildVaultPositionsAction" => return a.vault_address.map(|_| ok()),
            _ if a.vault_address.is_some() => return None,
            _ => {}
        }
        match a.action_type {
            "setReferrer" => self.set_referrer(user, v),
            // To the mode it has: 305 and 128 answers, none refused.
            "userSetAbstraction" => {
                let own = v["user"].as_str().and_then(parse_user) == Some(user);
                (own && self.mode(user) == Some("u") && v["abstraction"] == "u").then(ok)
            }
            // An agent cannot make a set mode unified, nor set it again: 67 and
            // 116 refusals. It can where none was set (2 and 2), but whether
            // always is not known.
            "agentSetAbstraction" => {
                let set = matches!(self.mode(user), Some("u" | "i"));
                (set && v["abstraction"] == "u")
                    .then(|| refused("Abstraction transition not allowed"))
            }
            "voteAbciDigest" | "voteL1Hash" => self.vote(user, a.action_type, v),
            // None of the four below was ever refused (1,841 and 2,612 answers
            // with the prices), and the docs do not know them. That the sender
            // must be in the voting set, or a bridge signer, is ours: no other
            // was recorded, and native refuses votes of unknown validators.
            "l1ValidatorVoteBridgeDeposit" => {
                let of = v.get("action")?;
                (self.streaming.contains(&user) && self.first_deposit_vote(user, of)).then(ok)
            }
            "VoteEthDepositAction" => {
                (self.bridge.contains(&user) && self.first_deposit_vote(user, v)).then(ok)
            }
            "validatorL1Status" => self.streaming.contains(&user).then(ok),
            "validatorL1UpdateReferenceOracle" => {
                (self.streaming.contains(&user) && is_reference_update(v)).then(set_global)
            }
            // 89 and 134 answers, none refused, of one bridge signer.
            "SetGlobalAction" => (self.bridge.contains(&user) && is_set_global(v)).then(set_global),
            "gossipPriorityBid" => {
                let (max, now) = (v["maxGas"].as_u64()?, self.now_ns);
                self.slot(v)?.answer(max, now).map(|b| {
                    refused(match b {
                        Bid::Low => "Gas fee is greater than the maximum fee set by user",
                        Bid::Late => ROUND_WON,
                    })
                })
            }
            "perpDeploy" => {
                let known = self.dex_prices(user, v, now_ms, quotes);
                known.then(set_global)
            }
            "multiSig" => {
                let p = v.get("payload")?;
                let known = self.dex_prices(user, p.get("action")?, now_ms, quotes);
                (known && self.signed_by_enough(user, v)).then(set_global)
            }
            _ => None,
        }
    }

    fn mode(&self, user: User) -> Option<&str> {
        self.modes.get(&user).map(String::as_str)
    }

    /// 1,322 and 1,979 answers. Without one: what lowers a leverage that an
    /// isolated position or its order needs margin for, or a cross account
    /// whose free margin is not known.
    fn update_leverage(&mut self, user: User, v: &Value, held: &Holdings<'_>) -> Option<Value> {
        let (asset, new) = leverage_of(v)?;
        let limit = *self.limits.get(&asset)?;
        if new.value == 0 || !self.users.contains(&user) || self.mode(user) == Some("p") {
            return None;
        }
        let position = (held.position)(asset);
        let empty = position == Some(0);
        let free = || empty && !(held.resting)(asset);
        // Two faults, or one with a position: which text comes first was not recorded.
        match (new.cross && !limit.cross, new.value > limit.max) {
            (true, true) => return None,
            (true, false) => {
                return empty.then(|| refused("Cross margin is not allowed for this asset."))
            }
            (false, true) => return empty.then(|| refused("Invalid leverage value")),
            (false, false) => {}
        }
        let unset = limit.cross.then(|| Leverage {
            cross: true,
            value: DEFAULT_LEVERAGE.min(limit.max),
        });
        let old = self.leverage.get(&(user, asset)).copied().or(unset);
        let accepted = match old {
            Some(old) if old == new => true,
            Some(old) if old.cross != new.cross => {
                if position.is_some_and(|p| p != 0) {
                    return Some(refused("Cannot switch leverage type with open position."));
                }
                (!new.cross || new.value >= old.value) && free()
            }
            Some(old) if new.value > old.value => new.value <= limit.last_tier || empty,
            Some(_) if new.cross => match held.room {
                Some(room) if room < 0 => return Some(refused(NO_ROOM)),
                room => room.is_some(),
            },
            _ => free(),
        };
        accepted.then(|| {
            let before = self.leverage.insert((user, asset), new);
            self.replaced.push(((user, asset), before));
            ok()
        })
    }

    /// 4 and 6 refusals; with a position the answer needs margin.
    fn isolated_margin(&self, user: User, v: &Value, held: &Holdings<'_>) -> Option<Value> {
        let asset = u32::try_from(v.get("asset")?.as_u64()?).ok()?;
        let isolated = self.leverage.get(&(user, asset)).is_some_and(|l| !l.cross);
        (isolated && (held.position)(asset) == Some(0))
            .then(|| refused("Cannot update margin for empty position."))
    }

    /// 365 and 517 refusals; 10 and 14 accepted of users who can have none any
    /// more, who stay as they are. Of a user without one 4 and 14 were
    /// accepted, but no refusal was recorded, so what it depends on is not known.
    fn set_referrer(&self, user: User, v: &Value) -> Option<Value> {
        match self.referrers.get(&user)? {
            Referrer::Set => Some(refused("Referrer already set")),
            Referrer::Closed => self.codes.contains(v.get("code")?.as_str()?).then(ok),
        }
    }

    /// `data` is whether this vote made the quorum: more than two thirds of the
    /// bridge signers and more than half of the voting set, by head (5 and 6
    /// quorums, 134 and 168 other votes). Of the other validators native takes
    /// some votes, without counting them, and calls some validators unknown.
    /// Its state does not say which, but each got the same answer every time.
    fn vote(&mut self, user: User, kind: &str, v: &Value) -> Option<Value> {
        let (height, digest) = vote_of(kind, v)?;
        if height < self.votes_from {
            return None;
        }
        if let Some(taken) = self.outside.get(&user) {
            return taken.map(|t| {
                if t {
                    vote_answer(false)
                } else {
                    refused("Unknown validator")
                }
            });
        }
        let (n_bridge, n_voting) = (self.bridge.len(), self.voting.len());
        let is_bridge = self.bridge.contains(&user);
        if !is_bridge && !self.voting.contains(&user) {
            return None;
        }
        let of = self.votes_on(height, kind, digest)?;
        if !of.add(user, is_bridge) {
            return None;
        }
        let made = of.made_by.is_none()
            && of.bridge.len() * 3 > n_bridge * 2
            && of.validators.len() * 2 > n_voting;
        if made {
            of.made_by = Some(user);
        }
        Some(vote_answer(made))
    }

    /// The count for a digest. `None` when another digest of that height has
    /// votes, or when the height is one of those let go here.
    fn votes_on(&mut self, height: u64, kind: &str, digest: &str) -> Option<&mut Votes> {
        let key = (height, kind.to_owned());
        self.votes.entry(key.clone()).or_insert_with(|| Votes {
            digest: digest.to_owned(),
            ..Votes::default()
        });
        while self.votes.len() > VOTE_HEIGHTS {
            let ((gone, _), _) = self.votes.pop_first()?;
            self.votes_from = self.votes_from.max(gone.saturating_add(1));
        }
        self.votes.get_mut(&key).filter(|v| v.digest == digest)
    }

    fn first_deposit_vote(&mut self, user: User, deposit: &Value) -> bool {
        let id = deposit.get("ethId").map(Value::to_string);
        id.is_some_and(|id| self.deposits.insert((user, id)))
    }

    /// Takes the prices of a `setOracle` and says whether native's answer is
    /// the plain one (331 and 497 of 829; the other had a clamped price). The
    /// mark is the middle one of the two prices sent and our own book's, which
    /// lies from its bid to its ask. Native clamps a mark 1% from the one
    /// before and lists it: then, or when it may be so, there is no answer.
    /// This was added after the check had found that one block (1232439534), so
    /// it has no check of its own. Native has other limits (a day's range),
    /// never recorded.
    fn dex_prices(&mut self, user: User, action: &Value, now_ms: u64, quotes: &Quotes) -> bool {
        let Some(set) = action.get("setOracle") else {
            return false;
        };
        let name = set.get("dex").and_then(Value::as_str);
        let Some(dex) = name.and_then(|n| self.dexes.get_mut(n)) else {
            return false;
        };
        let new = mark_ranges(set, quotes).unwrap_or_default();
        let near = |coin: &String, &(low, high): &(u128, u128)| {
            dex.marks.get(coin).is_some_and(|&(low0, high0)| {
                high.saturating_mul(100) < low0.saturating_mul(101)
                    && low.saturating_mul(100) > high0.saturating_mul(99)
            })
        };
        let known = has_keys(action, &["type", "setOracle"])
            && dex.updaters.contains(&user)
            && now_ms.saturating_sub(dex.last_ms) >= ORACLE_GAP_MS
            && !new.is_empty()
            && new.iter().all(|(coin, range)| near(coin, range));
        dex.last_ms = now_ms;
        if new.is_empty() {
            dex.marks.clear();
        }
        dex.marks.extend(new);
        known
    }

    /// The signatures are not checked: none of 493 recorded was refused.
    fn signed_by_enough(&self, user: User, v: &Value) -> bool {
        let address = |k: &str| v["payload"][k].as_str().and_then(parse_user);
        let given = v["signatures"].as_array().map_or(0, Vec::len);
        address("multiSigUser") == Some(user)
            && self.multisigs.get(&user).is_some_and(|(signers, needed)| {
                given == *needed && address("outerSigner").is_some_and(|o| signers.contains(&o))
            })
    }

    /// After a miss: what native's answers to the block say of the state.
    pub(crate) fn learn<'a>(&mut self, block: impl Iterator<Item = (User, &'a Value, &'a Value)>) {
        while let Some((key, before)) = self.replaced.pop() {
            match before {
                Some(l) => self.leverage.insert(key, l),
                None => self.leverage.remove(&key),
            };
        }
        for (user, action, native) in block {
            let v = inner(action);
            let user = action
                .pointer("/payload/multiSigUser")
                .and_then(Value::as_str)
                .and_then(parse_user)
                .unwrap_or(user);
            self.learn_one(user, v, native);
        }
    }

    fn learn_one(&mut self, user: User, v: &Value, native: &Value) {
        let accepted = native["status"] == "ok";
        let kind = v["type"].as_str().unwrap_or_default();
        match kind {
            "updateLeverage" if accepted => {
                if let Some((asset, new)) = leverage_of(v) {
                    self.leverage.insert((user, asset), new);
                }
            }
            "userSetAbstraction" | "agentSetAbstraction" if accepted => {
                match v["abstraction"].as_str() {
                    Some(mode) => self.modes.insert(user, mode.to_owned()),
                    None => self.modes.remove(&user),
                };
            }
            "setReferrer" if native["response"] == "Referrer already set" => {
                self.referrers.insert(user, Referrer::Set);
            }
            "gossipPriorityBid" if accepted || native["response"] == ROUND_WON => {
                let now = self.now_ns;
                if let Some(a) = self.slot(v) {
                    a.learn(accepted, now);
                }
            }
            "voteAbciDigest" | "voteL1Hash" => self.learn_vote(user, kind, v, native),
            "perpDeploy" if v.get("setOracle").is_some() => {
                let name = v["setOracle"]["dex"].as_str();
                if let Some(d) = name.and_then(|n| self.dexes.get_mut(n)) {
                    if *native != set_global() {
                        d.marks.clear();
                    }
                }
            }
            // It may change limits, updaters or assets of a dex. Funding does not.
            "perpDeploy" if accepted && v.get("setFundingInterestRates").is_none() => {
                self.limits.retain(|&asset, _| asset < 10_000);
                self.dexes.clear();
            }
            "convertToMultiSigUser" if accepted => drop(self.multisigs.remove(&user)),
            // They change signers and validators.
            "CSignerAction" | "CValidatorAction" if accepted => {
                self.voting.clear();
                self.streaming.clear();
                self.outside.clear();
                self.bridge.clear();
            }
            _ => {}
        }
    }

    fn learn_vote(&mut self, user: User, kind: &str, v: &Value, native: &Value) {
        let accepted = native["status"] == "ok";
        if let Some(taken) = self.outside.get_mut(&user) {
            if accepted || native["response"] == "Unknown validator" {
                *taken = Some(accepted);
            }
            return;
        }
        let is_bridge = self.bridge.contains(&user);
        let vote = vote_of(kind, v).filter(|(height, _)| *height >= self.votes_from);
        let of = vote.and_then(|(height, digest)| self.votes_on(height, kind, digest));
        let Some(of) = of else { return };
        if accepted {
            of.add(user, is_bridge);
        } else {
            of.bridge.remove(&user);
            of.validators.remove(&user);
        }
        if native["response"]["data"] == true {
            of.made_by = Some(user);
        } else if of.made_by == Some(user) {
            of.made_by = None;
        }
    }
}

impl Votes {
    /// `false` when it has voted.
    fn add(&mut self, user: User, is_bridge: bool) -> bool {
        if is_bridge {
            self.bridge.insert(user)
        } else {
            self.validators.insert(user)
        }
    }
}

fn address(s: &str) -> Result<User, String> {
    parse_user(s).ok_or_else(|| "an address of the system seed does not parse".into())
}

fn addresses(l: &[String]) -> Result<HashSet<User>, String> {
    l.iter().map(|s| address(s)).collect()
}

fn ok() -> Value {
    json!({"status": "ok", "response": {"type": "default"}})
}

fn set_global() -> Value {
    json!({"status": "ok", "response": {"type": "setGlobal", "data": []}})
}

fn vote_answer(quorum: bool) -> Value {
    json!({"status": "ok", "response": {"type": "validatorVote", "data": quorum}})
}

fn refused(text: &str) -> Value {
    json!({"status": "err", "response": text})
}

fn leverage_of(v: &Value) -> Option<(Asset, Leverage)> {
    let new = Leverage {
        cross: v.get("isCross")?.as_bool()?,
        value: v.get("leverage")?.as_u64()?,
    };
    Some((u32::try_from(v.get("asset")?.as_u64()?).ok()?, new))
}

fn vote_of<'a>(kind: &str, v: &'a Value) -> Option<(u64, &'a str)> {
    let digest = if kind == "voteL1Hash" {
        "l1Hash"
    } else {
        "abciDigest"
    };
    Some((v.get("height")?.as_u64()?, v.get(digest)?.as_str()?))
}

/// Exactly these keys.
fn has_keys(v: &Value, keys: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|m| m.len() == keys.len() && keys.iter().all(|k| m.contains_key(*k)))
}

/// A plain decimal in [`SCALE`] parts, cut there.
fn decimal(v: &Value) -> Option<u128> {
    let s = v.as_str()?;
    let (whole, part) = s.split_once('.').unwrap_or((s, "0"));
    if whole.is_empty() || part.is_empty() {
        return None;
    }
    if !whole
        .bytes()
        .chain(part.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let width = usize::try_from(SCALE).ok()?;
    let part = part.get(..width).unwrap_or(part);
    format!("{whole}{part:0<width$}").parse().ok()
}

/// `[[coin, price], ..]`; `None` for any other form.
fn price_list(v: &Value) -> Option<HashMap<&str, u128>> {
    let pair = |p: &'_ Value| -> Option<u128> {
        let l = p.as_array().filter(|l| l.len() == 2)?;
        decimal(&l[1])
    };
    let l = v.as_array()?;
    l.iter().map(|p| Some((p[0].as_str()?, pair(p)?))).collect()
}

fn is_set_global(v: &Value) -> bool {
    let keys = ["type", "pxs", "externalPerpPxs", "usdtUsdcPx", "nativePx"];
    let pair = |p: &Value| match p.as_array().map(Vec::as_slice) {
        Some([Value::Null, Value::Null]) => true,
        Some([x, y]) => decimal(x).and(decimal(y)).is_some(),
        _ => false,
    };
    has_keys(v, &keys)
        && v["pxs"].as_array().is_some_and(|l| l.iter().all(pair))
        && price_list(&v["externalPerpPxs"]).is_some()
        && decimal(&v["usdtUsdcPx"])
            .and(decimal(&v["nativePx"]))
            .is_some()
}

fn is_reference_update(v: &Value) -> bool {
    let scalars = &v["scalarUpdates"];
    has_keys(
        v,
        &["type", "oraclePxs", "externalPerpPxs", "scalarUpdates"],
    ) && has_keys(scalars, &["usdtUsdcPx", "nativePx"])
        && price_list(&v["oraclePxs"]).is_some()
        && price_list(&v["externalPerpPxs"]).is_some()
        && decimal(&scalars["usdtUsdcPx"])
            .and(decimal(&scalars["nativePx"]))
            .is_some()
}

/// From where to where each mark price can be after a `setOracle` with two
/// price lists, the only form recorded.
fn mark_ranges(set: &Value, quotes: &Quotes) -> Option<HashMap<String, (u128, u128)>> {
    let shape = ["dex", "externalPerpPxs", "markPxs", "oraclePxs"];
    if !has_keys(set, &shape) {
        return None;
    }
    price_list(&set["oraclePxs"])?;
    price_list(&set["externalPerpPxs"])?;
    let [a, b] = set["markPxs"].as_array()?.as_slice() else {
        return None;
    };
    let (a, b) = (price_list(a)?, price_list(b)?);
    if a.len() != b.len() {
        return None;
    }
    let range = |(coin, &x): (&&str, &u128)| {
        let y = *b.get(coin)?;
        let (low, high) = (x.min(y), x.max(y));
        let (bid, ask) = quotes.get(*coin).copied().unwrap_or_default();
        let low = bid.map_or(low, |p| p.clamp(low, high));
        let high = ask.map_or(high, |p| p.clamp(low, high));
        Some(((*coin).to_owned(), (low, high)))
    };
    a.iter().map(range).collect()
}
