//! Provide a scripted IPC mock and fixture builders for unit tests.
//!
//! [`MockIpc`] implements [`nirivana_ipc::IpcClient`] by replaying recorded
//! replies and events so tests can run without a Niri session.

pub mod fixtures;
pub mod mock;

pub use mock::MockIpc;

/// Serialize a value to JSON so tests can compare structures independent of
/// field order.
///
/// The Niri protocol types do not implement `PartialEq`. Some `Request` and
/// `Action` fields also have irrelevant equality semantics. Tests compare whole
/// request sequences as JSON values instead of indexing individual entries.
pub fn json_value<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

/// Serialize each value in a slice to JSON.
pub fn json_values<T: serde::Serialize>(values: &[T]) -> Vec<serde_json::Value> {
    values.iter().map(json_value).collect()
}

/// Compare `actual` and `expected` as JSON and report both values on failure.
pub fn assert_json_eq<T: serde::Serialize, U: serde::Serialize>(actual: &T, expected: &U) {
    assert_eq!(
        json_value(actual),
        json_value(expected),
        "values differ structurally"
    );
}
