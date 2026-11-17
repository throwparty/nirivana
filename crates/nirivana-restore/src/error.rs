//! Errors from restore and preset application.

use std::fmt;

/// A restore or preset failure.
#[derive(Debug)]
pub enum Error {
    /// The Niri IPC transport failed.
    Ipc(nirivana_ipc::Error),
    /// A command could not be launched.
    Launch(String),
}

impl From<nirivana_ipc::Error> for Error {
    fn from(e: nirivana_ipc::Error) -> Self {
        Error::Ipc(e)
    }
}

impl From<nirivana_config::SubstitutionError> for Error {
    fn from(e: nirivana_config::SubstitutionError) -> Self {
        Error::Launch(e.to_string())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Ipc(e) => write!(f, "{e}"),
            Error::Launch(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Ipc(e) => Some(e),
            Error::Launch(_) => None,
        }
    }
}
