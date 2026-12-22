//! Changes worlds. Nothing outside of this module can.
//!
//! Every change follows the same order: lock the server, make two backups, prepare the new files
//! next to the world, swap them in by renaming, check the result, and unlock the server.

pub mod backup;
pub mod operation;
pub mod plan;
pub mod run;
pub mod writer;
