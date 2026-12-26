//! The engine contract the replay driver needs.
//!
//! Defined here, in lane 3, until lane 1's `hl-exec` publishes its own types;
//! the adapter is then one `impl Engine for hl_exec::...`. The engine sees
//! what a block carries (signed action, nonce, signer) and never native's
//! answer.

use hl_node_convert::node::BookDiff;
use serde_json::Value;

/// One action as the block carries it, plus the signer native resolved
/// (recovering it from the signature is engine work this contract does not
/// require yet).
#[derive(Clone, Copy, Debug)]
pub struct UserAction<'a> {
    /// `action.type`.
    pub action_type: &'a str,
    /// The whole action object.
    pub action: &'a Value,
    /// Action nonce.
    pub nonce: u64,
    /// Signer address (lowercase hex); `None` when native resolved none.
    pub user: Option<&'a str>,
    /// `vaultAddress`, when present.
    pub vault_address: Option<&'a str>,
    /// `expiresAfter`, ms, when present.
    pub expires_after: Option<u64>,
    /// The action's signature, to name a signer native does not know.
    pub signature: Option<&'a hl_block::Signature>,
}

impl<'a> UserAction<'a> {
    /// The engine input for one decoded action.
    #[must_use]
    pub fn from_signed(a: &'a hl_block::SignedAction) -> Self {
        UserAction {
            action_type: &a.action_type,
            action: &a.action,
            nonce: a.nonce,
            user: a.user.as_deref(),
            vault_address: a.vault_address.as_deref(),
            expires_after: a.expires_after,
            signature: Some(&a.signature),
        }
    }
}

/// What the engine produced for one action.
#[derive(Clone, Debug, PartialEq)]
pub enum ActionResult {
    /// The `res` object, in native's JSON shape:
    /// `{"status":"ok","response":{..}}` or `{"status":"err","response":".."}`.
    Response(Value),
    /// The engine does not execute this action type. Never counts as reproduced.
    Unsupported,
}

/// What the engine produced for one block.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BlockOutcome {
    /// One per input action, in order.
    pub results: Vec<ActionResult>,
    /// Book changes in application order, in native's raw book diff schema.
    pub book_diffs: Vec<BookDiff>,
}

/// The number of actions in each signed-action bundle of `block`, in block
/// order: the `bundle_lens` of [`Engine::execute_block_bundled`].
#[must_use]
pub fn bundle_lens(block: &hl_block::Block) -> Vec<u32> {
    block
        .bundles
        .iter()
        .map(|b| u32::try_from(b.actions.len()).unwrap_or(u32::MAX))
        .collect()
}

/// An execution engine under test.
pub trait Engine {
    /// Executes one block's actions at `block_time_ns`, in the order given.
    fn execute_block(&mut self, block_time_ns: u64, actions: &[UserAction<'_>]) -> BlockOutcome;
    /// Executes one block the way native does: `bundle_lens[j]` is the number
    /// of actions in the block's `j`-th signed-action bundle (see
    /// [`bundle_lens`]; actions past the sum form one last bundle, empty means
    /// one bundle). Native runs each bundle in three passes, not in file
    /// order, so the replay driver calls this one. `results` stay in input
    /// order. The default ignores the bundles, for an engine that has no
    /// in-block order of its own.
    fn execute_block_bundled(
        &mut self,
        block_time_ns: u64,
        actions: &[UserAction<'_>],
        bundle_lens: &[u32],
    ) -> BlockOutcome {
        let _ = bundle_lens;
        self.execute_block(block_time_ns, actions)
    }
    /// Called after a mismatch at `height`: bring the book in line with
    /// native's diffs for that block so later blocks are compared from
    /// native's state.
    fn resync(&mut self, height: u64, native_diffs: &[BookDiff]);
    /// [`Engine::resync`] with the whole block and what this engine answered
    /// to it: native's responses say more than its diffs (cloids, oids of
    /// orders that did not rest). The default uses the diffs only.
    fn resync_block(&mut self, b: &crate::replay::ReplayBlock, out: &BlockOutcome) {
        let _ = out;
        self.resync(b.height(), b.native_diffs());
    }
    /// Blocks whose native diffs `resync` could not apply so far (0 if it
    /// never fails).
    fn resync_errors(&self) -> u64 {
        0
    }
}
