//! Tolerant IPC client for the niri compositor.
//!
//! The [`IpcClient`] trait is the boundary the rest of the codebase depends on:
//! unit tests drive a scripted mock, while the real [`SocketClient`] talks to a
//! live niri instance over `$NIRI_SOCKET`.

pub mod error;
pub mod socket;

pub use error::Error;
pub use socket::SocketClient;

/// Re-export of the niri protocol types the rest of the workspace uses.
pub use niri_ipc;

use niri_ipc::{Request, Response};

/// A client that can issue requests to a niri IPC endpoint.
///
/// Implementations may back onto a live socket or a scripted mock.
pub trait IpcClient {
    /// Send a request and return the corresponding response.
    fn request(&mut self, request: Request) -> Result<Response, Error>;
}
