//! Answers to the actions that move money or grant rights. The rules were
//! read from mainnet blocks 1232430001..=1232440000; a case not seen there
//! gets no answer.

use std::collections::{HashMap, HashSet};

use hl_exec::account::UserId;
use hl_exec::checks::spot::{Cell, Mode as SpotMode};
use hl_exec::margin::{Change, Mode, Purse};
use hl_exec::User;
use serde_json::{json, Value};

use super::margin::{scaled, text};
use super::{parse_fixed, parse_user, HlExecEngine};
use crate::agents::AgentAnswer;
use crate::engine::UserAction;

/// What a builder needs in its perp account: the least of the 16 approved had
/// $100.00.
const BUILDER_MICRO: u64 = 100_000_000;
/// No account in native's state has approved more; the one approval beyond it
/// was refused.
const BUILDERS: usize = 11;
/// What a transfer to a new account costs on top, in millionths.
const NEW_ACCOUNT: i128 = 1_000_000;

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

fn done() -> Value {
    json!({"status": "ok", "response": {"type": "default"}})
}

fn refused(why: &str) -> Value {
    json!({"status": "err", "response": why})
}

impl HlExecEngine {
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
        Some(match self.agents.approve(user, name, agent, ms)? {
            AgentAnswer::Ok => done(),
            AgentAnswer::Pending => refused("User has pending agent removal"),
            AgentAnswer::Used => refused("Extra agent already used."),
        })
    }

    fn builder_answer(&self, x: &Value, user: User) -> Option<Value> {
        let builder = parse_user(x.get("builder")?.as_str()?)?;
        let rate = x.get("maxFeeRate")?.as_str()?.strip_suffix('%')?;
        parse_fixed(rate, 3)?;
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
        let source = match text(x, "fromSubAccount") {
            None => user,
            Some(sub) => parse_user(sub)?,
        };
        let uid = self.inner.accounts().lookup(&source)?.0;
        let mode = self.inner.hook().margin()?.mode(uid)?;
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
        // A new account costs its first sender a dollar.
        let new = text(x, "destination").is_some_and(|d| !self.has_account(d));
        let fee = if new { NEW_ACCOUNT } else { 0 };
        let me = self.inner.accounts().lookup(&user)?.0;
        let sent = match self.transfer(ty, x, me).as_deref() {
            Some([Change::Send(Some((u, purse)), _, micro)]) => Some((*u, *purse, *micro)),
            _ => None,
        };
        let from_perp = matches!(sent, Some((_, Purse::Dex(_), _)));
        if from_perp || (mode == Mode::Unified && sent.is_some()) {
            let (u, purse, micro) = sent?;
            let margin = self.inner.hook_mut().margin_mut()?;
            let left = margin.sent(u, purse, micro)?.checked_sub(micro)?;
            if left < 0 {
                return Some(refused(if from_perp {
                    "Insufficient balance for withdrawal."
                } else {
                    "Insufficient balance for token transfer"
                }));
            }
            return (left >= fee).then(done);
        }
        self.spot_answer(i, new)
    }

    /// Reads what the senders of `actions` have, for the transfers out of a
    /// balance that is no margin. None for one who sends twice.
    pub(super) fn read_funds(&mut self, actions: &[UserAction<'_>]) -> HashMap<usize, Funds> {
        let mut out: HashMap<usize, Funds> = HashMap::new();
        let mut seen = HashSet::new();
        for (i, a) in actions.iter().enumerate() {
            if !matches!(a.action_type, "sendAsset" | "agentSendAsset" | "spotSend") {
                continue;
            }
            let Some(f) = self.funds_of(a) else {
                continue;
            };
            if !seen.insert(f.uid) {
                out.retain(|_, x| x.uid != f.uid);
                continue;
            }
            out.insert(i, f);
        }
        out
    }

    fn funds_of(&mut self, a: &UserAction<'_>) -> Option<Funds> {
        let x = a.action;
        if text(x, "sourceDex").is_some_and(|d| d != "spot") {
            return None;
        }
        let source = match text(x, "fromSubAccount") {
            None => Self::owner(a)?,
            Some(sub) => parse_user(sub)?,
        };
        let uid = self.inner.accounts().lookup(&source)?;
        let name = text(x, "token")?.split(':').next()?;
        let (token, wei) = self.checks.token(name)?;
        let amount = scaled(text(x, "amount")?, wei).filter(|a| *a > 0)?;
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
            enough: !spot.is_moved(uid) && amount <= least,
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

    /// Whether native's state had the address as an account.
    fn has_account(&mut self, addr: &str) -> bool {
        let Some(user) = parse_user(addr) else {
            return false;
        };
        if self.known.as_ref().is_some_and(|k| k.seeded(&user.0)) {
            return true;
        }
        let Some(uid) = self.inner.accounts().lookup(&user) else {
            return false;
        };
        self.inner.accounts_mut().checks_mut().spot.is_tracked(uid)
    }
}
