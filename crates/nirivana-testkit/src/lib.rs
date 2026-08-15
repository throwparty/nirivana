//! Scripted IPC mock and fixture builders for unit tests.
//!
//! Implements [`IpcClient`] over recorded replies and events so core logic can
//! be exercised with no live niri session.

pub mod fixtures;
pub mod mock;

pub use mock::MockIpc;

/// Serialize a value to its JSON form for structural, field-order-independent
/// comparison.
///
/// The niri protocol types do not implement `PartialEq` (and `Request`/`Action`
/// hold fields where equality is irrelevant), so tests compare whole request
/// sequences via their JSON values instead of indexing individual entries.
pub fn json_value<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

/// Serialize a slice of values to a JSON array, depth-one.
pub fn json_values<T: serde::Serialize>(values: &[T]) -> Vec<serde_json::Value> {
    values.iter().map(json_value).collect()
}

/// Assert that `actual` equals `expected` structurally (JSON), reporting both.
pub fn assert_json_eq<T: serde::Serialize, U: serde::Serialize>(actual: &T, expected: &U) {
    assert_eq!(
        json_value(actual),
        json_value(expected),
        "values differ structurally"
    );
}
