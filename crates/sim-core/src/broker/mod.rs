//! The session broker's pure logic (docs/design/session-broker.md): receipts and their stats, the
//! requirement model (#3325), the release disposition ladder (#3326), crash-recovery decisions
//! (#3340), the emulator-loss incident record and store (#3570), the device pool policy (#3328),
//! device loss over sweeps (#3569), admission (#3329).

pub mod admission;
pub mod disposition;
pub mod incident;
pub mod loss;
pub mod pool;
pub mod pool_state;
pub mod receipt;
pub mod recovery;
pub mod requirement;
pub mod restart_budget;
pub mod verdict;
