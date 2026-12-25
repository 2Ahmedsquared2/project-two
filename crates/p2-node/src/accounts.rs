//! What the answers need to know of an account beyond its orders: traded
//! volume, for `scheduleCancel`. Read from native's state once, then kept up
//! to date from fills. What is not certain is unknown and gives no answer.
//!
//! The rules were read from the 31,489 `scheduleCancel` answers of mainnet
//! blocks 1232430001..=1232440000 and Hyperliquid's published API docs.

use hl_exec::User;
use serde::Deserialize;
use std::collections::HashMap;

use crate::system::SystemSeed;

/// Account facts of one height, addresses as text.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct AccountSeed {
    /// Height these facts are of.
    pub height: u64,
    /// `(user, builder, highest fee)` in the unit of an order's `builder.f`.
    #[serde(default)]
    pub approvals: Vec<(String, String, u64)>,
    /// `(user, all-time traded volume in cents)`: perps of every dex and spot.
    #[serde(default)]
    pub volume_cents: Vec<(String, u64)>,
    /// Users whose perp positions are all in `positions`.
    #[serde(default)]
    pub users: Vec<String>,
    /// `(user, coin, lots)`, long above 0.
    #[serde(default)]
    pub positions: Vec<(String, String, i64)>,
    /// `(sub-account, master)`.
    #[serde(default)]
    pub masters: Vec<(String, String)>,
    /// The child vaults of each parent vault: they do not trade with each
    /// other.
    #[serde(default)]
    pub siblings: Vec<Vec<String>>,
    /// API wallets; without them no `approveAgent` gets an answer.
    #[serde(default)]
    pub agents: Option<crate::agents::AgentSeed>,
    /// `(builder, value of its perp account in millionths)`, of builders
    /// someone approved and that have no position.
    #[serde(default)]
    pub builders: Vec<(String, i64)>,
    /// Running TWAPs.
    #[serde(default)]
    pub twaps: Vec<crate::twap::TwapSeed>,
    /// The `HyperEVM` side; without it no `evmRawTx` gets an answer.
    #[serde(default)]
    pub evm: Option<EvmSeed>,
    /// What the answers to actions that are not orders need.
    #[serde(default)]
    pub system: SystemSeed,
    /// Margin facts; without them no leg is checked for margin and the node
    /// answers as it did before.
    #[serde(default)]
    pub margin: Option<MarginSeed>,
    /// What three refusals need: open orders, open interest cap, spot
    /// balance. Without it none of them is given.
    #[serde(default)]
    pub checks: Option<crate::checks::ChecksSeed>,
    /// What the waiting trigger orders of the snapshot do; without it none
    /// fires, and the block in which native's do is a miss.
    #[serde(default)]
    pub triggers: Option<TriggersSeed>,
}

/// The waiting trigger orders of native's state, and all that their owners hold.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct TriggersSeed {
    /// The orders. A trailing stop is left out: its price moves.
    pub orders: Vec<TriggerSeed>,
    /// Owners whose perp positions are all in `positions`.
    pub users: Vec<String>,
    /// `(user, coin, lots)`, long above 0.
    pub positions: Vec<(String, String, i64)>,
}

/// One waiting trigger order; prices and sizes in the asset's integer units.
#[derive(Clone, Debug, Deserialize)]
pub struct TriggerSeed {
    /// Its order id.
    pub oid: u64,
    /// The trigger price.
    pub px: u64,
    /// `sl` or `tp`.
    pub tpsl: String,
    /// It buys.
    pub buy: bool,
    /// Its limit price once fired.
    pub limit: u64,
    /// Its size; none: the whole position.
    pub sz: Option<u64>,
    /// Sent as reduce-only.
    pub reduce_only: bool,
    /// What does not match rests.
    pub rests: bool,
    /// The resting order it is attached to.
    pub parent: Option<u64>,
    /// The other order of a pair.
    pub pair: Option<u64>,
}

/// What native's state says of the margin of the accounts we follow. Prices
/// are integers on the asset's price grid, sizes lots, money millionths of a
/// dollar, spot balances 1e-8.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct MarginSeed {
    /// Collateral token of each perp dex, by dex index.
    pub dexes: Vec<u32>,
    /// `(coin, mark, last trade price, default leverage, isolated only)`.
    pub assets: Vec<(String, u64, u64, u32, bool)>,
    /// `(user, mode)`: `i` standard, `u` unified, `p` portfolio margin.
    pub users: Vec<(String, String)>,
    /// `(user, dex, balance)`.
    pub cash: Vec<(String, u32, i64)>,
    /// `(user, coin, lots, leverage, isolated, isolated margin)`, also for
    /// a leverage setting without a position.
    pub positions: Vec<(String, String, i64, u32, bool, i64)>,
    /// `(user, coin, bid notional, ask notional, bid lots, ask lots,
    /// reserved)`: native's totals of the account's open orders.
    pub tracker: Vec<(String, String, i64, i64, i64, i64, i64)>,
    /// `(oid, lots)` of the resting orders the totals count with another
    /// size than the one they rest with.
    pub tracked: Vec<(u64, i64)>,
    /// `(user, token, total, held)` of the collateral tokens.
    pub spot: Vec<(String, u32, i64, i64)>,
    /// What main-dex marks are made of; without it they are close, not equal.
    #[serde(default)]
    pub votes: Option<VotesSeed>,
}

/// The validators' price votes in native's state.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct VotesSeed {
    /// When native last set prices, in milliseconds.
    pub last_ms: u64,
    /// Who votes; the votes below are in this order.
    pub voters: Vec<String>,
    /// By coin.
    pub assets: Vec<VotedSeed>,
}

/// One coin's votes. Prices are integers on its price grid; 0: none.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct VotedSeed {
    /// The coin.
    pub coin: String,
    /// Average distance of the book from spot: the sum, in 1e-12 seconds.
    pub sum: i64,
    /// Its weight, in milliseconds.
    pub weight: u32,
    /// The medians in use: spot, mark.
    pub taken: [u64; 2],
    /// Spot and mark of each voter.
    pub votes: Vec<[u64; 2]>,
}

/// What native's state says of the `HyperEVM` transaction pools.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvmSeed {
    /// Base fee of the next small block, in wei.
    pub base_fee: u64,
    /// The second of the last small block.
    pub last_second: u64,
    /// `(address, nonce)` of every waiting transaction, both pools.
    pub pending: Vec<(String, u64)>,
    /// Of `pending`, the raw transactions in hex that came in after their
    /// pool's last block. `None`: not said which did, so any may have.
    #[serde(default)]
    pub fresh: Option<Vec<String>>,
    /// `(address, t)` of every account with a `t` above 0: at least its nonce.
    pub counts: Vec<(String, u64)>,
    /// Accounts whose transactions go to big blocks.
    pub big: Vec<String>,
}

/// One side of a fill as native's fills file has it.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeFill {
    /// The account.
    #[serde(skip)]
    pub user: String,
    /// Coin.
    pub coin: String,
    /// `B` or `A`.
    pub side: String,
    /// Size.
    pub sz: String,
    /// Price.
    #[serde(default)]
    pub px: String,
    /// Fee, in the fee token.
    #[serde(default)]
    pub fee: Option<String>,
    /// Set on a liquidation's fills.
    #[serde(default)]
    pub liquidation: Option<serde_json::Value>,
    /// The position before it, signed.
    pub start_position: String,
    /// The TWAP whose slice it is.
    #[serde(default)]
    pub twap_id: Option<u64>,
    /// The account's own order.
    #[serde(default)]
    pub oid: Option<u64>,
}

/// Volume `scheduleCancel` asks for, in cents.
const TIMER_VOLUME: u64 = 100_000_000;
/// How far ahead a timer must be, in ms.
const TIMER_LEAD_MS: u64 = 5_000;

/// Traded volume of one account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Volume {
    cents: u64,
    /// `false` after a fill: the volume is then `cents` or more. How much a
    /// fill adds is not settled (a tenth on some dexes).
    exact: bool,
}

/// Account facts by user.
#[derive(Debug, Default)]
pub(crate) struct Accounts {
    volume: HashMap<User, Volume>,
    /// Native's fills of a corrected block are not known (yet).
    traders_unknown: bool,
}

/// Native's answer to a `scheduleCancel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimerAnswer {
    Set,
    TooEarly,
    /// The volume in cents that native prints.
    TooLittleVolume(u64),
    Unknown,
}

impl Accounts {
    pub(crate) fn set_volume(&mut self, user: User, cents: u64) {
        self.volume.insert(user, Volume { cents, exact: true });
    }

    /// `user` traded: its volume grew by an amount we do not know.
    pub(crate) fn traded(&mut self, user: User) {
        if let Some(v) = self.volume.get_mut(&user) {
            v.exact = false;
        }
    }

    /// A block was corrected: [`Accounts::traders`] has to say who traded.
    pub(crate) fn corrected(&mut self) {
        self.traders_unknown = true;
    }

    /// Who traded in the corrected block.
    pub(crate) fn traders(&mut self, users: impl IntoIterator<Item = User>) {
        self.traders_unknown = false;
        users.into_iter().for_each(|u| self.traded(u));
    }

    /// Before a block: if nobody said who traded, it may have been anyone.
    /// Returns whether that is so.
    pub(crate) fn begin(&mut self) -> bool {
        let unknown = std::mem::take(&mut self.traders_unknown);
        if unknown {
            self.volume.values_mut().for_each(|v| v.exact = false);
        }
        unknown
    }

    /// `time`: when the timer is due, `None` to remove it.
    pub(crate) fn timer(&self, user: User, time: Option<u64>, now_ms: u64) -> TimerAnswer {
        let early = time.is_some_and(|t| t < now_ms.saturating_add(TIMER_LEAD_MS));
        match self.volume.get(&user) {
            Some(v) if v.cents >= TIMER_VOLUME && early => TimerAnswer::TooEarly,
            Some(v) if v.cents >= TIMER_VOLUME => TimerAnswer::Set,
            // Too early as well: which of the two native says was not recorded.
            Some(v) if v.exact && !early => TimerAnswer::TooLittleVolume(v.cents),
            _ => TimerAnswer::Unknown,
        }
    }
}
