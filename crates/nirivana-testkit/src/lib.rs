//! Scripted IPC mock and fixture builders for unit tests.
//!
//! Implements [`IpcClient`] over recorded replies and events so core logic can
//! be exercised with no live niri session.

pub mod fixtures;
pub mod mock;

pub use mock::MockIpc;
