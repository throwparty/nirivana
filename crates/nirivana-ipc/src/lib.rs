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

use std::time::Duration;

use niri_ipc::{Event, Request, Response};

/// The result of a time-bounded [`IpcClient::poll_event`].
#[derive(Debug)]
pub enum PollEvent {
    /// A full event line was read.
    Event(Event),
    /// The stream ended (niri exited or the socket closed).
    Eof,
    /// No event arrived within the requested timeout.
    TimedOut,
}

/// A client that can issue requests to a niri IPC endpoint.
///
/// Implementations may back onto a live socket or a scripted mock.
pub trait IpcClient {
    /// Send a request and return the corresponding response.
    fn request(&mut self, request: Request) -> Result<Response, Error>;

    /// Request the event stream and enter event mode.
    ///
    /// After this succeeds the connection is dedicated to reading events; further
    /// [`Self::request`] calls fail.
    fn subscribe(&mut self) -> Result<(), Error>;

    /// Read the next event from the stream, blocking.
    ///
    /// Returns `None` when the stream ends (e.g. niri exited or the socket closed).
    /// Must be called only after [`Self::subscribe`] succeeded.
    fn next_event(&mut self) -> Result<Option<Event>, Error>;

    /// Read the next event, waiting at most `timeout`.
    ///
    /// Must be called only after [`Self::subscribe`] succeeded.
    fn poll_event(&mut self, timeout: Duration) -> Result<PollEvent, Error>;
}
