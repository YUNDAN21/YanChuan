//! Parameter lookup and type checks that preserve Python's application errors.

use lc_service::{Result, ServiceError};
use serde_json::{Map, Value};

/// A present null is a value. Only an absent key yields the KeyError message.
pub fn required_param<'a>(params: &'a Map<String, Value>, key: &str) -> Result<&'a Value> {
    params
        .get(key)
        .ok_or_else(|| ServiceError::request_failed(format!("'{key}'")))
}

/// The router supplies the reader and the exact error message from the contract.
pub fn read_param<'a, T>(
    value: &'a Value,
    read: impl FnOnce(&'a Value) -> Option<T>,
    message: &str,
) -> Result<T> {
    read(value).ok_or_else(|| ServiceError::request_failed(message))
}

/// The absent key is None. The reader decides whether an explicit null is valid.
pub fn optional_param<'a, T>(
    params: &'a Map<String, Value>,
    key: &str,
    read: impl FnOnce(&'a Value) -> Option<T>,
    message: &str,
) -> Result<Option<T>> {
    params
        .get(key)
        .map(|value| read_param(value, read, message))
        .transpose()
}
