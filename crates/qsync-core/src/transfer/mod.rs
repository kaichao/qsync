//! Production transfer engine shared by the server and the client.
//!
//! The engine is deliberately transport-concrete: v0.1 has only TCP. Control
//! messages and SSH live in the `qsync` binary; this module owns the data plane.

pub mod receiver;
pub mod sender;

pub use receiver::{Receiver, ReceiverConfig, ReceiverOptions, ReceiverStats};
pub use sender::{Progress, SenderOptions, SenderStats, send};
