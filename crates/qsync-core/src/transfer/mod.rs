//! Production transfer engine shared by the server and the client.
//!
//! The engine works on blocking [`DataStream`] transports. The TCP adapter
//! preserves the v0.1 behavior; control messages and SSH live in the `qsync`
//! binary, which owns the data-plane setup.

mod rate_limit;
pub mod receiver;
pub mod sender;
pub mod stream;

pub use receiver::{Receiver, ReceiverConfig, ReceiverOptions, ReceiverStats, ReceiverWriteMode};
pub use sender::{Progress, SenderOptions, SenderStats, send, send_streams};
pub use stream::{DataStream, StreamWrite};
