//! Host-side two-player networking over UDP.
//!
//! - [`endpoint`]: packet acks, a reliable-ordered and an unreliable
//!   channel over lossy datagrams.
//! - [`session`]: handshake, one host and one client, timeouts.
//! - [`transport`]: the UDP socket (and, in tests, a simulated network).
//!
//! The title's own sockets are untouched: this runs on the host side, in
//! the process's own sockets, direct UDP only (LAN, VPN or a forwarded
//! port; no relay).

pub mod coop;
pub mod endpoint;
pub mod game;
pub mod session;
pub mod transport;
mod wire;

pub use coop::{Coop, Status};
pub use endpoint::{Endpoint, SendError};
pub use game::{Game, GameError, Value};
pub use session::{CloseReason, Config, Event, RejectReason, Session, SessionError, State};pub use transport::{Transport, UdpTransport};
pub use wire::{MAX_PAYLOAD, hash32};
