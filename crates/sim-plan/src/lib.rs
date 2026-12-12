//! Spec documents, above `sim-core`: AutoMobile's plan format and its mapping to API calls, the agent
//! gym's task files, and differential testing (the matrix spec, tree and pixel diffs, the report).
//! Nothing else in the workspace uses them yet, so `sim-core` and its dependents don't build them.

pub mod coordination;
pub mod diff;
// The gym's task format and checks live in `sim_core::gym` (`sim-api` evaluates checks with them too).
pub use sim_core::gym;
pub mod plan;
