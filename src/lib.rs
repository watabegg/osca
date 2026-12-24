//! Platform-independent decisions. Host backends own process handles, clocks,
//! resource probes, queue synchronization and all filesystem mutations.
#![forbid(unsafe_code)]
pub mod admission;
pub mod limits;
pub mod policy;
pub mod pressure;
pub mod retention;
pub mod stats;
