//! cs-fuzz: the deterministic fuzzer (item A2 of the audit).
//!
//! Inputs come from grammar generators and byte mutators, and every input
//! is a pure function of (seed, target, index), so the same seed gives the
//! same log. Each input runs in a worker process; findings are minimised
//! and the fixed ones live on as a regression corpus.

pub mod campaign;
pub mod corpus;
pub mod exec;
pub mod gen;
mod gl;
pub mod minimize;
pub mod mutate;
pub mod net;
pub mod pool;
#[cfg(target_os = "linux")]
mod remote;
pub mod rng;
pub mod targets;
