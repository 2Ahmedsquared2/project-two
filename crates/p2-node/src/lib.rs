//! Block replay: feed real `replica_cmds` blocks to an execution [`engine`],
//! compare every block with what native `hl-node` produced, and time
//! `execute_block` behind the warm gate ([`timing`]).
//!
//! A block counts as reproduced only when the engine's per-action responses
//! AND its book diffs equal native's exactly. Timing is reported over
//! reproduced blocks only; everything else is coverage.

pub mod accounts;
pub mod agents;
pub mod auction;
pub mod bins;
pub mod checks;
pub mod engine;
pub mod engines;
mod evm_pool;
pub mod gen;
pub mod grids;
pub mod hl_exec_engine;
pub mod native_times;
pub mod replay;
pub mod signer;
pub mod source;
pub mod state_file;
pub mod stats;
pub mod system;
pub mod timing;
pub mod twap;
pub mod warmbench;
