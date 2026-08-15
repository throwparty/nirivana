//! Real [`IpcClient`] backed by a live niri socket.

use niri_ipc::socket::Socket;
use niri_ipc::{Request, Response};

use crate::error::Error;
use crate::IpcClient;

/// A client connected to a live niri compositor over `$NIRI_SOCKET`.
pub struct SocketClient {
    socket: Socket,
}

impl SocketClient {
    /// Connect to the default niri IPC socket, from `$NIRI_SOCKET`.
    pub fn connect() -> Result<Self, Error> {
        let socket = Socket::connect().map_err(Error::Io)?;
        Ok(Self { socket })
    }
}

impl IpcClient for SocketClient {
    fn request(&mut self, request: Request) -> Result<Response, Error> {
        match self.socket.send(request)? {
            Ok(response) => Ok(response),
            Err(message) => Err(Error::Niri(message)),
        }
    }
}
