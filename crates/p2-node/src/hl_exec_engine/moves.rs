//! Answers to the actions that move money or grant rights. The rules were
//! read from mainnet blocks 1232430001..=1232440000; a case not seen there
//! gets no answer.

use std::collections::{HashMap, HashSet};

use hl_exec::account::UserId;
use hl_exec::checks::spot::{Cell, Mode as SpotMode};
use hl_exec::margin::{Change, Mode, Purse, NEW_ACCOUNT};
use hl_exec::User;
use serde_json::{json, Value};

use super::margin::{scaled, text, MICRO};
use super::{parse_fixed, parse_user, HlExecEngine};
use crate::agents::AgentAnswer;
use crate::checks::destination;
use crate::engine::UserAction;
use crate::replay::ReplayBlock;
use crate::signer::KnownAddresses;

/// What a builder needs in its perp account: the least of the 16 approved had
/// $100.00.
const BUILDER_MICRO: u64 = 100_000_000;
/// No account in native's state has approved more; the one approval beyond it
/// was refused.
const BUILDERS: usize = 11;
/// The highest rate approved in the recording: 1%, in thousandths of a percent.
const RATE: u64 = 1_000;

/// Whether an address had an account as the block began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Account {
    There,
    /// Native's state did not have it and no action named it since. Of the 296
    /// addresses that came up in blocks 1232430001..=1232440000 no action we
    /// read names 152: those are taken as new too.
    New,
    Unsure,
}

/// What a sender had before the block of the token it sends.
#[derive(Debug)]
pub(super) struct Funds {
    uid: UserId,
    token: u16,
    cell: Cell,
    /// It has the amount for sure.
    enough: bool,
    /// It does not have it for sure.
    short: bool,
}

/// What the block's own actions make unknown for those after them.
#[derive(Debug, Default)]
pub(super) struct Rights {
    /// How many builders each user approves.
    approving: HashMap<User, u32>,
    /// The modes, before the block, of the accounts that send: one whose
    /// transfer is in doubt is not followed for the rest of it.
    modes: HashMap<u32, Mode>,
    /// Accounts that got a transfer since the seed; kept from block to block.
    pub(super) made: HashSet<User>,
    /// How many actions may move each account's funds.
    beside: HashMap<User, u32>,
    /// Who the block's transfers go to.
    to: HashMap<User, Account>,
    /// New accounts that more than one of them goes to.
    pub(super) twice: HashSet<User>,
    /// Addresses to approve as agents that are, or may be, accounts.
    no_agents: HashSet<User>,
}

/// The actions [`HlExecEngine::money_answer`] knows.
pub(super) fn handles(ty: &str) -> bool {
    matches!(
        ty,
        "approveAgent"
            | "approveBuilderFee"
            | "sendAsset"
            | "agentSendAsset"
            | "spotSend"
            | "usdSend"
            | "usdClassTransfer"
            | "subAccountTransfer"
    )
}

/// Whether a decimal number has digits past `dec` decimals; `None` for one that
/// is not above zero.
fn cut(amount: &str, dec: u32) -> Option<bool> {
    let some = |s: &str| s.bytes().any(|b| b != b'0' && b != b'.');
    let fraction = amount.split_once('.').map_or("", |x| x.1);
    let past = fraction.get(usize::try_from(dec).ok()?..).unwrap_or("");
    (some(amount) && !amount.starts_with('-')).then(|| some(past))
}

/// Whether a transfer's amount has digits past those we count, or is none.
pub(super) fn is_inexact(a: &UserAction<'_>) -> bool {
    let amount = text(a.action, "amount").filter(|_| handles(a.action_type));
    amount.is_some_and(|x| cut(x, MICRO) != Some(false))
}

fn done() -> Value {
    json!({"status": "ok", "response": {"type": "default"}})
}

fn refused(why: &str) -> Value {
    json!({"status": "err", "response": why})
}

/// The account a transfer takes from.
fn source_of(x: &Value, user: User) -> Option<User> {
    text(x, "fromSubAccount").map_or(Some(user), parse_user)
}

impl HlExecEngine {
    pub(super) fn read_rights(&mut self, actions: &[UserAction<'_>]) {
        let mut out = Rights {
            made: std::mem::take(&mut self.rights.made),
            ..Rights::default()
        };
        for u in actions.iter().flat_map(crate::checks::who_may_move) {
            *out.beside.entry(u).or_default() += 1;
        }
        // Whose mode is another one from some action of the block on.
        let mut moded: Vec<u32> = Vec::new();
        for a in actions {
            let (who, x) = match a.action_type {
                "multiSig" => {
                    let p = &a.action["payload"];
                    (text(p, "multiSigUser"), &p["action"])
                }
                _ => (a.vault_address.or(a.user), a.action),
            };
            let me = who.and_then(|w| self.uid(w));
            let sets = matches!(
                text(x, "type").unwrap_or(a.action_type),
                "userSetAbstraction" | "agentSetAbstraction"
            );
            if sets && !self.keeps_mode(x, me) {
                moded.extend(me);
                moded.extend(text(x, "user").and_then(|w| self.uid(w)));
            }
        }
        for a in actions.iter().filter(|a| handles(a.action_type)) {
            if let Some(to) = text(a.action, "destination").and_then(destination) {
                let is = self.account_before(to, &out.made, actions);
                if out.to.insert(to, is) == Some(Account::New) {
                    out.twice.insert(to);
                }
            }
            if let Some(agent) = text(a.action, "agentAddress").and_then(parse_user) {
                let seeded = |k: &KnownAddresses| k.seeded(&agent.0);
                let there = out.made.contains(&agent) || self.known.as_ref().is_some_and(seeded);
                if there && !self.agents.was_agent(agent) {
                    out.no_agents.insert(agent);
                }
            }
            let Some(user) = Self::owner(a) else {
                continue;
            };
            if a.action_type == "approveBuilderFee" {
                *out.approving.entry(user).or_default() += 1;
            }
            let id = source_of(a.action, user).and_then(|u| self.inner.accounts().lookup(&u));
            let margin = self.inner.hook().margin();
            if let Some((uid, mode)) = id.and_then(|u| Some((u.0, margin?.mode(u.0)?))) {
                if !moded.contains(&uid) {
                    out.modes.insert(uid, mode);
                }
            }
        }
        self.rights = out;
    }

    pub(super) fn money_answer(&mut self, a: &UserAction<'_>, i: usize, ms: u64) -> Option<Value> {
        let user = Self::owner(a)?;
        match a.action_type {
            "approveAgent" => self.agent_answer(a, user, ms),
            "approveBuilderFee" => self.builder_answer(a.action, user),
            _ => self.transfer_answer(a, i, user),
        }
    }

    fn agent_answer(&mut self, a: &UserAction<'_>, user: User, ms: u64) -> Option<Value> {
        if a.vault_address.is_some() {
            return None;
        }
        let agent = parse_user(a.action.get("agentAddress")?.as_str()?)?;
        let name = match a.action.get("agentName") {
            None | Some(Value::Null) => "",
            Some(n) => n.as_str()?,
        };
        // An account as an agent was not recorded.
        let tracked = |uid| self.inner.accounts().checks().spot.is_tracked(uid);
        let paid = self.rights.to.contains_key(&agent);
        if paid || self.rights.no_agents.contains(&agent) {
            return None;
        }
        if agent == user || self.inner.accounts().lookup(&agent).is_some_and(tracked) {
            return None;
        }
        Some(match self.agents.approve(user, name, agent, ms)? {
            AgentAnswer::Ok => done(),
            AgentAnswer::Pending => refused("User has pending agent removal"),
            AgentAnswer::Used => refused("Extra agent already used."),
        })
    }

    fn builder_answer(&self, x: &Value, user: User) -> Option<Value> {
        let builder = parse_user(x.get("builder")?.as_str()?)?;
        let rate = x.get("maxFeeRate")?.as_str()?.strip_suffix('%')?;
        if parse_fixed(rate, 3)? > RATE || self.rights.approving.get(&user) != Some(&1) {
            return None;
        }
        if self.rights.beside.contains_key(&builder) {
            return None;
        }
        // The approvals of the users who approve in this block were put away.
        let before = self.forgotten.as_ref()?;
        let mine = before.iter().map(|x| x.0).filter(|p| p.0 == user);
        let had: Vec<User> = mine.map(|p| p.1).collect();
        if !had.contains(&builder) && had.len() >= BUILDERS {
            return None;
        }
        let has = *self.builders.get(&builder)?;
        (has >= BUILDER_MICRO).then(done)
    }

    fn transfer_answer(&mut self, a: &UserAction<'_>, i: usize, user: User) -> Option<Value> {
        let (ty, x) = (a.action_type, a.action);
        let source = source_of(x, user)?;
        if !self.owns_what_it_moves(x, user) {
            return None;
        }
        // Digits past the unit we count in; a transfer of nothing.
        let digits = |amount| cut(amount, MICRO);
        let cut = text(x, "amount").map_or(Some(false), digits)?;
        if x.get("usd").and_then(Value::as_u64) == Some(0) {
            return None;
        }
        let uid = self.inner.accounts().lookup(&source)?.0;
        let mode = *self.rights.modes.get(&uid)?;
        let by_dex = matches!(ty, "sendAsset" | "agentSendAsset");
        if !by_dex {
            match mode {
                Mode::Standard => {}
                Mode::Unified => {
                    return Some(refused("Action disabled when unified account is active"));
                }
                Mode::Portfolio => return None,
            }
        }
        let me = self.inner.accounts().lookup(&user)?.0;
        // With the dollar that a new account costs its first sender.
        let (sent, fee) = match self.transfer(ty, x, me).as_deref() {
            Some([Change::Send(Some((u, purse)), _, micro), ..]) => (Some((*u, *purse, *micro)), 0),
            Some([Change::Create(u, purse, micro), ..]) => {
                let all = micro.checked_add(NEW_ACCOUNT)?;
                (Some((*u, *purse, all)), NEW_ACCOUNT)
            }
            _ => (None, 0),
        };
        let from_perp = matches!(sent, Some((_, Purse::Dex(_), _)));
        if from_perp || (mode == Mode::Unified && sent.is_some()) {
            let (u, purse, micro) = sent?;
            let margin = self.inner.hook_mut().margin_mut()?;
            let (least, most) = margin.sent(u, purse, micro)?;
            // `micro` has the dollar in it.
            let left = least.checked_sub(micro)?;
            if most < micro - fee {
                return Some(refused(if from_perp {
                    "Insufficient balance for withdrawal."
                } else {
                    "Insufficient balance for token transfer"
                }));
            }
            return (left >= i128::from(cut)).then(done);
        }
        let there = text(x, "destination").map_or(Account::There, |d| self.account(d));
        self.spot_answer(i, there != Account::There)
    }

    /// Reads what the senders of `actions` have, for the transfers out of a
    /// balance that is no margin. None for one with another action in the block
    /// that may move it.
    pub(super) fn read_funds(&mut self, actions: &[UserAction<'_>]) -> HashMap<usize, Funds> {
        let mut out: HashMap<usize, Funds> = HashMap::new();
        for (i, a) in actions.iter().enumerate() {
            if !matches!(a.action_type, "sendAsset" | "agentSendAsset" | "spotSend") {
                continue;
            }
            let source =
                text(a.action, "fromSubAccount").map_or_else(|| Self::owner(a), parse_user);
            if source.is_some_and(|u| self.rights.beside.get(&u) == Some(&1)) {
                out.extend(self.funds_of(a).map(|f| (i, f)));
            }
        }
        out
    }

    fn funds_of(&mut self, a: &UserAction<'_>) -> Option<Funds> {
        let x = a.action;
        if text(x, "sourceDex").is_some_and(|d| d != "spot") {
            return None;
        }
        let source = source_of(x, Self::owner(a)?)?;
        let uid = self.inner.accounts().lookup(&source)?;
        let name = text(x, "token")?.split(':').next()?;
        let (token, wei) = self.checks.token(name)?;
        let amount = text(x, "amount").filter(|a| cut(a, wei) == Some(false))?;
        let amount = scaled(amount, wei)?;
        let spot = &self.inner.accounts_mut().checks_mut().spot;
        let mode = spot.mode(uid)?;
        // Then it is margin, or may be.
        if mode == SpotMode::Portfolio || (mode == SpotMode::Unified && name == "USDC") {
            return None;
        }
        let cell = spot.cell(uid, token);
        let least = cell.total.checked_sub(cell.hold)?.checked_sub(cell.owed)?;
        Some(Funds {
            uid,
            token,
            cell,
            enough: !spot.may_have_less(uid) && amount <= least,
            short: spot.exact(uid, token).is_some_and(|(t, h)| amount > t - h),
        })
    }

    fn spot_answer(&mut self, i: usize, new: bool) -> Option<Value> {
        let f = self.funds.remove(&i)?;
        let spot = &self.inner.accounts_mut().checks_mut().spot;
        // An order or a fill of the block changed it.
        if spot.cell(f.uid, f.token) != f.cell {
            return None;
        }
        match (f.enough, f.short) {
            (true, _) if !new => Some(done()),
            (_, true) => Some(refused("Insufficient balance for token transfer")),
            _ => None,
        }
    }

    /// What the block began with at an address a transfer of it goes to.
    pub(super) fn account(&self, addr: &str) -> Account {
        let to = destination(addr);
        let Some(user) = to.filter(|u| !self.rights.twice.contains(u)) else {
            return Account::Unsure;
        };
        if self.rights.made.contains(&user) {
            return Account::There;
        }
        let is = self.rights.to.get(&user).copied();
        is.unwrap_or(Account::Unsure)
    }

    fn account_before(
        &self,
        user: User,
        made: &HashSet<User>,
        actions: &[UserAction<'_>],
    ) -> Account {
        let accounts = self.inner.accounts();
        let tracked = |uid| accounts.checks().spot.is_tracked(uid);
        if made.contains(&user) || accounts.lookup(&user).is_some_and(tracked) {
            return Account::There;
        }
        let Some(known) = &self.known else {
            return Account::Unsure;
        };
        if known.seeded(&user.0) {
            // The table also has the agents, which are no accounts.
            return if self.agents.was_agent(user) {
                Account::Unsure
            } else {
                Account::There
            };
        }
        let other = |a: &UserAction<'_>| !handles(a.action_type) && crate::checks::names(a, user);
        if known.contains(&user.0) || actions.iter().any(other) {
            return Account::Unsure;
        }
        Account::New
    }

    /// Whether every sub-account the transfer names is known to be the
    /// user's. A stranger's was not recorded.
    pub(super) fn owns_what_it_moves(&self, x: &Value, user: User) -> bool {
        let named = ["fromSubAccount", "subAccountUser"];
        named.iter().filter_map(|k| text(x, k)).all(|sub| {
            let master = parse_user(sub).and_then(|s| self.masters.get(&s));
            master == Some(&user)
        })
    }

    /// What native's block did to agents and builders. `corrected`: our own
    /// answers were not native's.
    pub(super) fn learn_rights(&mut self, b: &ReplayBlock, corrected: bool) {
        if corrected {
            self.agents.undo();
        }
        let ms = b.block().time_ns / 1_000_000;
        for (a, answer) in b.user_actions().iter().zip(b.native_responses()) {
            let ok = answer["status"] == "ok";
            // What a builder had is known until it moves; what it loses in
            // trades is not followed.
            for u in crate::checks::who_may_move(a) {
                if ok {
                    self.builders.remove(&u);
                }
            }
            let inner = &a.action["payload"]["action"];
            if a.action_type == "multiSig" && ok && inner["type"] == "approveAgent" {
                let user = text(&a.action["payload"], "multiSigUser").and_then(parse_user);
                if let Some(u) = user {
                    self.agents.lose(u);
                }
                let agent = text(inner, "agentAddress").and_then(parse_user);
                if let Some(agent) = agent {
                    self.agents.take(agent);
                }
            }
            let agent = text(a.action, "agentAddress").and_then(parse_user);
            if !corrected || a.action_type != "approveAgent" || a.vault_address.is_some() {
                continue;
            }
            if let Some((user, agent)) = Self::owner(a).zip(agent) {
                let name = text(a.action, "agentName").unwrap_or("");
                self.agents.learn(user, name, agent, ms, ok);
            }
        }
    }
}
