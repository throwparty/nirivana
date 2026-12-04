//! Communicate with the Niri compositor over IPC.
//!
//! The rest of the codebase depends on [`IpcClient`]. Unit tests use a scripted
//! mock, while [`SocketClient`] communicates with a running Niri instance over
//! `$NIRI_SOCKET`.

pub mod error;
pub mod socket;

pub use error::Error;
pub use socket::SocketClient;

/// Re-export the Niri protocol types used by the workspace.
pub use niri_ipc;

use std::time::Duration;

use niri_ipc::{Event, Request, Response};

/// Return the result of a time-bounded [`IpcClient::poll_event`].
#[derive(Debug)]
pub enum PollEvent {
    /// A full event line arrived.
    Event(Event),
    /// The stream ended because Niri exited or the socket closed.
    Eof,
    /// No event arrived within the requested timeout.
    TimedOut,
}

/// Issue requests to a Niri IPC endpoint.
///
/// Implementations connect to a running compositor or replay a scripted mock.
pub trait IpcClient {
    /// Send a request and return the corresponding response.
    fn request(&mut self, request: Request) -> Result<Response, Error>;

    /// Request the event stream and enter event mode.
    ///
    /// After this succeeds, the connection only reads events. Further
    /// [`Self::request`] calls fail.
    fn subscribe(&mut self) -> Result<(), Error>;

    /// Read the next event from the stream and block until one arrives.
    ///
    /// Return `None` when Niri exits or the socket closes. Call this method only
    /// after [`Self::subscribe`] succeeds.
    fn next_event(&mut self) -> Result<Option<Event>, Error>;

    /// Read the next event, waiting at most `timeout`.
    ///
    /// Call this method only after [`Self::subscribe`] succeeds.
    fn poll_event(&mut self, timeout: Duration) -> Result<PollEvent, Error>;
}
