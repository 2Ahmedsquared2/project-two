//! API wallets ("agents") of the accounts, for the answers to `approveAgent`.
//!
//! Read from the 129 answers of mainnet blocks 1232430001..=1232440000 and
//! native's state at both ends:
//!
//! - an account has one agent without a name and any number with one; a new
//!   agent takes the place of the one with its name, and the zero address
//!   only removes that one;
//! - the agent that goes stays on a list for six seconds, which is looked
//!   through once a second; until it is off the list, the account's next
//!   approval is refused (6 of 6, one 144 ms past its time but in the same
//!   second; none of the 11 that came later);
//! - an address that already is the account's named agent is refused (1).
//!
//! What was not recorded gets no answer: an address that is another account's
//! agent, and one name more for an account that has three.

use std::collections::{HashMap, HashSet};

use hl_exec::User;
use serde::Deserialize;

/// How long an agent that was replaced stays on the list.
const LISTED_MS: u64 = 6_000;
/// An account may have this many named agents; more depends on its
/// sub-accounts (Hyperliquid docs, API wallets).
const NAMED: usize = 3;

/// Native's agents, addresses as text.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct AgentSeed {
    /// `(account, agent)`: those without a name.
    pub main: Vec<(String, String)>,
    /// `(account, [(name, agent)])`.
    pub extra: Vec<(String, Vec<(String, String)>)>,
}

/// Native's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentAnswer {
    /// Done.
    Ok,
    /// An agent of the account is still on the list.
    Pending,
    /// The address is the account's named agent already.
    Used,
}

/// The agents of every account.
#[derive(Debug, Default)]
pub struct Agents {
    /// By account and name; the empty name is the agent without one.
    by_account: HashMap<User, Vec<(String, User)>>,
    used: HashSet<User>,
    /// When the account's last replaced agent has been listed long enough.
    listed: HashMap<User, u64>,
    on: bool,
}

impl Agents {
    /// # Errors
    /// An address that does not parse.
    pub fn seed(seed: &AgentSeed, address: fn(&str) -> Option<User>) -> Result<Self, String> {
        let read = |a: &str| address(a).ok_or("an agent's address does not parse");
        let mut out = Self {
            on: true,
            ..Self::default()
        };
        for (user, agent) in &seed.main {
            out.put(read(user)?, "", read(agent)?);
        }
        for (user, list) in &seed.extra {
            let user = read(user)?;
            for (name, agent) in list {
                out.put(user, name, read(agent)?);
            }
        }
        Ok(out)
    }

    fn put(&mut self, user: User, name: &str, agent: User) {
        self.used.insert(agent);
        let list = self.by_account.entry(user).or_default();
        list.push((name.to_owned(), agent));
    }

    /// `name` as sent, with the time it is valid until; the answer in a block
    /// at `now_ms`, which is then booked. `None`: not known.
    pub fn approve(
        &mut self,
        user: User,
        name: &str,
        agent: User,
        now_ms: u64,
    ) -> Option<AgentAnswer> {
        if !self.on {
            return None;
        }
        if let Some(&until) = self.listed.get(&user) {
            if now_ms - now_ms % 1_000 < until {
                return Some(AgentAnswer::Pending);
            }
            self.listed.remove(&user);
        }
        let name = name.split(" valid_until").next().unwrap_or(name);
        let list = self.by_account.get(&user).map_or(&[][..], Vec::as_slice);
        let old = list.iter().position(|x| x.0 == name);
        let same = old.is_some_and(|i| list[i].1 == agent);
        let named = list.iter().filter(|x| !x.0.is_empty()).count();
        let removes = agent.0 == [0; 20];
        if self.used.contains(&agent) {
            return match (same, name.is_empty()) {
                (true, true) => Some(AgentAnswer::Ok),
                (true, false) => Some(AgentAnswer::Used),
                _ => None,
            };
        }
        if old.is_none() && (removes || (!name.is_empty() && named >= NAMED)) {
            return None;
        }
        if let (Some(i), Some(list)) = (old, self.by_account.get_mut(&user)) {
            let (_, gone) = list.remove(i);
            self.used.remove(&gone);
            self.listed.insert(user, now_ms.saturating_add(LISTED_MS));
        }
        if !removes {
            self.put(user, name, agent);
        }
        Some(AgentAnswer::Ok)
    }
}

#[cfg(test)]
mod tests {
    use super::AgentAnswer::{Ok as Done, Pending, Used};
    use super::*;

    const U: User = User([1; 20]);
    const OTHER: User = User([2; 20]);
    const NONE: User = User([0; 20]);

    fn agent(n: u8) -> User {
        User([n; 20])
    }

    fn agents() -> Agents {
        let mut a = Agents {
            on: true,
            ..Agents::default()
        };
        a.put(U, "", agent(10));
        a.put(U, "bot", agent(11));
        a.put(OTHER, "", agent(20));
        a
    }

    #[test]
    fn a_replaced_agent_blocks_the_next_approval_until_the_seventh_second() {
        let mut a = agents();
        assert_eq!(a.approve(U, "bot", agent(12), 11_459), Some(Done));
        // Listed until 17.459; the list is looked through at 18.
        assert_eq!(a.approve(U, "x", agent(13), 17_999), Some(Pending));
        assert_eq!(a.approve(U, "x", agent(13), 18_000), Some(Done));
        // A new name takes nobody's place.
        assert_eq!(a.approve(U, "y", agent(14), 18_100), Some(Done));
    }

    #[test]
    fn the_zero_address_removes_and_the_address_is_free_again() {
        let mut a = agents();
        assert_eq!(a.approve(U, "bot", NONE, 0), Some(Done));
        let late = "bot valid_until 99";
        assert_eq!(a.approve(U, late, agent(11), 6_000), Some(Done));
        assert_eq!(a.approve(U, late, agent(11), 6_100), Some(Used));
        assert_eq!(a.approve(U, "nobody", NONE, 6_200), None);
    }

    #[test]
    fn the_same_agent_without_a_name_is_approved_again() {
        let mut a = agents();
        assert_eq!(a.approve(U, "", agent(10), 0), Some(Done));
        assert_eq!(a.approve(U, "", agent(15), 1), Some(Done));
        assert_eq!(a.approve(U, "", agent(16), 2), Some(Pending));
    }

    #[test]
    fn no_answer_where_none_was_recorded() {
        let mut a = agents();
        assert_eq!(a.approve(U, "new", agent(20), 0), None);
        for (i, name) in ["b", "c"].into_iter().enumerate() {
            let n = 30 + u8::try_from(i).unwrap_or(0);
            assert_eq!(a.approve(U, name, agent(n), 0), Some(Done));
        }
        assert_eq!(a.approve(U, "d", agent(40), 0), None);
        let mut unread = Agents::default();
        assert_eq!(unread.approve(U, "", agent(1), 0), None);
    }
}
