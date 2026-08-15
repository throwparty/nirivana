use std::fmt;

/// Errors that can occur when talking to a niri IPC endpoint.
#[derive(Debug)]
pub enum Error {
    /// Transport-level failure reading from or writing to the socket.
    Io(std::io::Error),
    /// The socket path is not set or is unusable.
    Socket(String),
    /// niri rejected the request and returned an error message.
    Niri(String),
    /// The response could not be deserialized into the expected type.
    Json(serde_json::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "IPC transport error: {e}"),
            Error::Socket(path) => write!(f, "niri IPC socket unavailable: {path}"),
            Error::Niri(message) => write!(f, "niri returned an error: {message}"),
            Error::Json(e) => write!(f, "IPC message parse error: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            Error::Json(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}
