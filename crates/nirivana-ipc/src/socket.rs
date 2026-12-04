//! Implement [`IpcClient`] over a Niri socket.
//!
//! A connection starts in request mode. After [`IpcClient::subscribe`], the
//! connection only reads events because Niri stops reading requests on it.

use std::env;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use niri_ipc::{Event, Reply, Request, Response};
use serde_json::Value;

use crate::error::Error;
use crate::{IpcClient, PollEvent};

/// This constant names the environment variable that contains the Niri IPC
/// socket path.
pub const SOCKET_PATH_ENV: &str = "NIRI_SOCKET";

/// Connect to a running Niri compositor over `$NIRI_SOCKET`.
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

        loop {
            let mut buf = String::new();
            let n = self.reader.read_line(&mut buf)?;
            if n == 0 {
                return Ok(None);
            }
            match decode_event(&buf) {
                Decoded::Event(event) => return Ok(Some(event)),
                Decoded::Unsupported { name, reason } => warn_unsupported(name.as_deref(), &reason),
            }
        }
    }

    fn poll_event(&mut self, timeout: Duration) -> Result<PollEvent, Error> {
        if !self.subscribed {
            return Err(Error::Socket("not subscribed to the event stream".into()));
        }
        if timeout.is_zero() {
            return Ok(PollEvent::TimedOut);
        }

        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(PollEvent::TimedOut);
            }
            self.reader
                .get_mut()
                .set_read_timeout(Some(remaining))
                .map_err(Error::Io)?;
            let mut buf = String::new();
            match self.reader.read_line(&mut buf) {
                Ok(0) => return Ok(PollEvent::Eof),
                Ok(_) => match decode_event(&buf) {
                    Decoded::Event(event) => return Ok(PollEvent::Event(event)),
                    Decoded::Unsupported { name, reason } => {
                        warn_unsupported(name.as_deref(), &reason);
                    }
                },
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

#[cfg(test)]
impl SocketClient {
    /// A subscribed client over an already-open stream.
    fn from_stream(stream: UnixStream) -> Self {
        Self {
            reader: BufReader::new(stream),
            subscribed: true,
        }
    }
}

/// One decoded event line.
#[derive(Debug)]
enum Decoded {
    /// A known event.
    Event(Event),
    /// A valid JSON line that this client cannot decode into a known event.
    Unsupported {
        /// Store the single top-level key as the event name when present.
        name: Option<String>,
        /// The decode error.
        reason: String,
    },
}

/// Decode one event line, naming the event when the JSON line has one.
///
/// Niri adds new event variants between releases, so an unknown variant is a
/// normal condition rather than a fatal error. The caller warns and skips it.
fn decode_event(line: &str) -> Decoded {
    let value: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(e) => {
            return Decoded::Unsupported {
                name: None,
                reason: e.to_string(),
            }
        }
    };
    let name = value
        .as_object()
        .and_then(|object| object.keys().next())
        .cloned();

    match serde_json::from_value(value) {
        Ok(event) => Decoded::Event(event),
        Err(e) => Decoded::Unsupported {
            name,
            reason: e.to_string(),
        },
    }
}

/// Warn about an event we could not decode, and carry on.
fn warn_unsupported(name: Option<&str>, reason: &str) {
    match name {
        Some(name) => eprintln!("warning: ignoring unsupported niri event {name}: {reason}"),
        None => eprintln!("warning: ignoring malformed niri event: {reason}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_known_event() {
        match decode_event(r#"{"WindowClosed":{"id":7}}"#) {
            Decoded::Event(Event::WindowClosed { id }) => assert_eq!(id, 7),
            other => panic!("expected a WindowClosed event, got {other:?}"),
        }
    }

    #[test]
    fn decodes_touchpad_toggled() {
        match decode_event(r#"{"TouchpadToggled":{"on":true}}"#) {
            Decoded::Event(Event::TouchpadToggled { on }) => assert!(on),
            other => panic!("expected a TouchpadToggled event, got {other:?}"),
        }
    }

    #[test]
    fn reports_the_name_of_an_unknown_event() {
        match decode_event(r#"{"FutureEvent":{"value":1}}"#) {
            Decoded::Unsupported {
                name: Some(name),
                reason,
            } => {
                assert_eq!(name, "FutureEvent");
                assert!(reason.contains("unknown variant"), "{reason}");
            }
            other => panic!("expected an unsupported event, got {other:?}"),
        }
    }

    #[test]
    fn reports_a_malformed_line_without_a_name() {
        match decode_event(r#"{"WindowClosed":"#) {
            Decoded::Unsupported { name: None, .. } => {}
            other => panic!("expected an unnamed malformed event, got {other:?}"),
        }
    }

    #[test]
    fn reports_a_known_event_with_a_bad_payload() {
        match decode_event(r#"{"WindowClosed":{"id":"not-a-number"}}"#) {
            Decoded::Unsupported {
                name: Some(name), ..
            } => assert_eq!(name, "WindowClosed"),
            other => panic!("expected a named unsupported event, got {other:?}"),
        }
    }

    #[test]
    fn zero_timeout_is_an_immediate_timeout() {
        let (client, _server) = UnixStream::pair().unwrap();
        let mut client = SocketClient::from_stream(client);

        assert!(matches!(
            client.poll_event(Duration::ZERO).unwrap(),
            PollEvent::TimedOut
        ));
    }

    #[test]
    fn poll_reads_an_event_line() {
        use std::io::Write;

        let (client, mut server) = UnixStream::pair().unwrap();
        server
            .write_all(b"{\"WindowClosed\":{\"id\":7}}\n")
            .unwrap();
        let mut client = SocketClient::from_stream(client);

        match client.poll_event(Duration::from_secs(1)).unwrap() {
            PollEvent::Event(Event::WindowClosed { id }) => assert_eq!(id, 7),
            other => panic!("expected a WindowClosed event, got {other:?}"),
        }
    }
}
