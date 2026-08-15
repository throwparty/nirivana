//! Real [`IpcClient`] backed by a live niri socket.
//!
//! A connection starts in request mode and, after [`IpcClient::subscribe`], is
//! dedicated to reading events (niri stops reading further requests on it).

use std::env;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use niri_ipc::{Event, Reply, Request, Response};

use crate::error::Error;
use crate::{IpcClient, PollEvent};

/// Name of the environment variable containing the niri IPC socket path.
pub const SOCKET_PATH_ENV: &str = "NIRI_SOCKET";

/// A client connected to a live niri compositor over `$NIRI_SOCKET`.
pub struct SocketClient {
    reader: BufReader<UnixStream>,
    subscribed: bool,
}

impl SocketClient {
    /// Connect to the default niri IPC socket, from `$NIRI_SOCKET`.
    pub fn connect() -> Result<Self, Error> {
        let path = env::var_os(SOCKET_PATH_ENV)
            .ok_or_else(|| Error::Socket("$NIRI_SOCKET is not set".into()))?;
        Self::connect_to(path)
    }

    /// Connect to the niri IPC socket at the given path.
    pub fn connect_to(path: impl AsRef<Path>) -> Result<Self, Error> {
        let stream = UnixStream::connect(path.as_ref()).map_err(Error::Io)?;
        Ok(Self {
            reader: BufReader::new(stream),
            subscribed: false,
        })
    }
}

impl IpcClient for SocketClient {
    fn request(&mut self, request: Request) -> Result<Response, Error> {
        if self.subscribed {
            return Err(Error::Socket(
                "cannot send requests after subscribing to the event stream".into(),
            ));
        }

        let mut buf = serde_json::to_string(&request)?;
        buf.push('\n');
        self.reader.get_mut().write_all(buf.as_bytes())?;

        buf.clear();
        self.reader.read_line(&mut buf)?;

        let reply: Reply = serde_json::from_str(&buf)?;
        match reply {
            Ok(response) => Ok(response),
            Err(message) => Err(Error::Niri(message)),
        }
    }

    fn subscribe(&mut self) -> Result<(), Error> {
        match self.request(Request::EventStream)? {
            Response::Handled => {
                self.reader
                    .get_mut()
                    .shutdown(Shutdown::Write)
                    .map_err(Error::Io)?;
                self.subscribed = true;
                Ok(())
            }
            other => Err(Error::Niri(format!(
                "unexpected reply to EventStream: {other:?}"
            ))),
        }
    }

    fn next_event(&mut self) -> Result<Option<Event>, Error> {
        if !self.subscribed {
            return Err(Error::Socket("not subscribed to the event stream".into()));
        }

        let mut buf = String::new();
        let n = self.reader.read_line(&mut buf)?;
        if n == 0 {
            return Ok(None);
        }
        let event = serde_json::from_str(&buf)?;
        Ok(Some(event))
    }

    fn poll_event(&mut self, timeout: Duration) -> Result<PollEvent, Error> {
        if !self.subscribed {
            return Err(Error::Socket("not subscribed to the event stream".into()));
        }

        let deadline = Instant::now() + timeout;
        loop {
            self.reader
                .get_mut()
                .set_read_timeout(Some(timeout))
                .map_err(Error::Io)?;
            let mut buf = String::new();
            match self.reader.read_line(&mut buf) {
                Ok(0) => return Ok(PollEvent::Eof),
                Ok(_) => {
                    let event = serde_json::from_str(&buf)?;
                    return Ok(PollEvent::Event(event));
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if Instant::now() >= deadline {
                        return Ok(PollEvent::TimedOut);
                    }
                }
                Err(e) => return Err(Error::Io(e)),
            }
        }
    }
}
