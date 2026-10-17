//! Typed RPC definitions for the Hotki protocol.
//!
//! This module defines the request types, response structures, and
//! notification types used by the Hotki server and client.

use std::fmt;

use mrpc::{RpcError, ServiceError, Value};
use serde::{Deserialize, Serialize};

use crate::{DisplaysSnapshot, FocusSnapshot};

/// Stable error codes returned by Hotki RPC methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RpcErrorCode {
    /// Server is shutting down and cannot accept the request.
    ShuttingDown,
    /// Required request parameters were missing.
    MissingParams,
    /// Request parameter or payload type was invalid.
    InvalidType,
    /// Requested config update was invalid.
    InvalidConfig,
    /// Requested RPC method is unknown.
    MethodNotFound,
    /// Engine rejected a config update.
    EngineSetConfig,
    /// Requested key identifier is not currently bound.
    KeyNotBound,
    /// Engine dispatch failed while handling a key injection.
    EngineDispatch,
}

impl RpcErrorCode {
    /// Stable service-error name used on the MRPC wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ShuttingDown => "ShuttingDown",
            Self::MissingParams => "MissingParams",
            Self::InvalidType => "InvalidType",
            Self::InvalidConfig => "InvalidConfig",
            Self::MethodNotFound => "MethodNotFound",
            Self::EngineSetConfig => "EngineSetConfig",
            Self::KeyNotBound => "KeyNotBound",
            Self::EngineDispatch => "EngineDispatch",
        }
    }

    /// Parse a stable MRPC service-error name.
    pub fn from_service_name(name: &str) -> Option<Self> {
        Some(match name {
            "ShuttingDown" => Self::ShuttingDown,
            "MissingParams" => Self::MissingParams,
            "InvalidType" => Self::InvalidType,
            "InvalidConfig" => Self::InvalidConfig,
            "MethodNotFound" => Self::MethodNotFound,
            "EngineSetConfig" => Self::EngineSetConfig,
            "KeyNotBound" => Self::KeyNotBound,
            "EngineDispatch" => Self::EngineDispatch,
            _ => return None,
        })
    }
}

impl fmt::Display for RpcErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Complete typed RPC failure reconstructed from an MRPC service error.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcFailure {
    /// Stable failure code.
    pub code: RpcErrorCode,
    /// Human-readable failure message.
    pub message: String,
}

impl fmt::Display for RpcFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "service error {}: {}", self.code, self.message)
    }
}

impl RpcFailure {
    /// Construct a message-only typed failure.
    pub fn new(code: RpcErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Encode a protocol-owned failure into the MRPC service-error envelope.
pub fn encode_rpc_failure(failure: RpcFailure) -> RpcError {
    RpcError::Service(ServiceError {
        name: failure.code.as_str().to_string(),
        value: Value::String(failure.message.into()),
    })
}

/// Decode a Hotki failure from an MRPC service-error envelope.
pub fn decode_rpc_failure(service: &ServiceError) -> RpcFailure {
    let code = RpcErrorCode::from_service_name(&service.name).unwrap_or(RpcErrorCode::InvalidType);
    let message = match &service.value {
        Value::String(raw) => raw.as_str().unwrap_or_default().to_string(),
        other => match mrpc::deserialize_response::<String>(other) {
            Ok(msg) => msg,
            Err(_) => format!("{other:?}"),
        },
    };
    RpcFailure { code, message }
}

/// Typed request payload supported by the Hotki server.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyRequest {
    /// Request a clean server shutdown.
    Shutdown,
    /// Set configuration file path.
    SetConfigPath(String),
    /// Inject a synthetic key event.
    InjectKey(InjectKeyReq),
    /// Retrieve currently bound chord identifiers.
    GetBindings,
    /// Retrieve active mode stack depth.
    GetDepth,
    /// Retrieve world status diagnostics.
    GetWorldStatus,
    /// Retrieve world snapshot (windows + focus + displays).
    GetWorldSnapshot,
    /// Retrieve server status diagnostics.
    GetServerStatus,
}

/// One-way server→client notification channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyNotification {
    /// Generic notification channel.
    Notify,
}

impl HotkeyNotification {
    /// Stable string name for the notification channel.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Notify => "notify",
        }
    }
}

/// Lightweight server status snapshot surfaced for smoketest diagnostics.
///
/// Field names use `#[serde(rename)]` to emit compact diagnostics while keeping
/// descriptive Rust identifiers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerStatusLite {
    /// Idle timeout configured on the server, in seconds.
    #[serde(rename = "timeout_secs")]
    pub idle_timeout_secs: u64,
    /// True when the idle timer is currently armed.
    #[serde(rename = "armed")]
    pub idle_timer_armed: bool,
    /// Optional wall-clock deadline in milliseconds since the Unix epoch.
    #[serde(rename = "deadline_ms")]
    pub idle_deadline_ms: Option<u64>,
    /// Count of connected clients observed by the server.
    pub clients_connected: usize,
    /// Latest cached physical-input health from the heartbeat sampler.
    pub input: crate::InputHealth,
}

/// Lightweight snapshot payload for `get_world_snapshot` method (focus +
/// displays only).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct WorldSnapshotLite {
    /// Focused context, if any.
    pub focused: Option<FocusSnapshot>,
    /// Display snapshot for placement decisions.
    pub displays: DisplaysSnapshot,
}

/// Inject key request: encoded as msgpack in a single Binary param.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InjectKeyReq {
    /// The key chord identifier (e.g., "cmd+c").
    pub ident: String,
    /// The action to perform (up/down).
    pub kind: InjectKind,
    /// Whether to simulate a key repeat.
    #[serde(default)]
    pub repeat: bool,
}

/// The kind of key injection to perform.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum InjectKind {
    /// Key down event.
    Down,
    /// Key up event.
    Up,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_error_codes_round_trip_stable_names() {
        for code in [
            RpcErrorCode::ShuttingDown,
            RpcErrorCode::MissingParams,
            RpcErrorCode::InvalidType,
            RpcErrorCode::InvalidConfig,
            RpcErrorCode::MethodNotFound,
            RpcErrorCode::EngineSetConfig,
            RpcErrorCode::KeyNotBound,
            RpcErrorCode::EngineDispatch,
        ] {
            assert_eq!(RpcErrorCode::from_service_name(code.as_str()), Some(code));
        }
        assert_eq!(RpcErrorCode::from_service_name("Other"), None);
    }

    #[test]
    fn rpc_failures_round_trip() {
        let failure = RpcFailure::new(RpcErrorCode::KeyNotBound, "key is not bound: cmd+k");
        let RpcError::Service(encoded) = encode_rpc_failure(failure.clone()) else {
            panic!("expected service error");
        };
        assert_eq!(decode_rpc_failure(&encoded), failure);
    }

    #[test]
    fn hotkey_request_round_trips() {
        let requests = vec![
            HotkeyRequest::Shutdown,
            HotkeyRequest::SetConfigPath("/path/to/config.luau".to_string()),
            HotkeyRequest::InjectKey(InjectKeyReq {
                ident: "cmd+c".to_string(),
                kind: InjectKind::Down,
                repeat: false,
            }),
            HotkeyRequest::GetBindings,
            HotkeyRequest::GetDepth,
            HotkeyRequest::GetWorldStatus,
            HotkeyRequest::GetWorldSnapshot,
            HotkeyRequest::GetServerStatus,
        ];

        for req in requests {
            let (method, params) = mrpc::encode_request(&req).expect("encode request");
            let decoded: HotkeyRequest =
                mrpc::decode_request(&method, &params).expect("decode request");
            assert_eq!(req, decoded);
        }
    }
}
