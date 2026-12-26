//! Platform-independent decisions. Host backends own process handles, clocks,
//! resource probes, queue synchronization and all filesystem mutations.
#![forbid(unsafe_code)]
pub mod policy;
pub mod prediction;
pub mod retention;
pub mod scheduler;
pub mod stats;
