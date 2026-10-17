#![doc = include_str!("../docs/guide.md")]
//! REST-shaped requests and subscriptions on one Axum/Tokio server.
//! See the guide and the runnable examples for the public API.
mod http;
mod protocol;
mod rooms;
mod router;
mod session;
pub use rooms::LiveRoom;
#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "webrtc")]
pub mod live;
#[cfg(feature = "webtransport")]
pub mod webtransport;

pub use axum::http::HeaderMap;
pub use protocol::{Envelope, Event, Message, Method};
pub use router::{Access, AccessContext, Config, Request, Router, Server};
pub use serde_json::{Value, json};
pub use session::Connection;

pub type Result<T> = std::result::Result<T, Error>;

/// JSON response with an HTTP status. Returning a Value directly means 200.
pub struct Reply {
    pub status: axum::http::StatusCode,
    pub data: Value,
}
impl From<Value> for Reply {
    fn from(data: Value) -> Self {
        Self {
            status: axum::http::StatusCode::OK,
            data,
        }
    }
}

#[derive(Clone, Debug, thiserror::Error)]
#[error("{status}: {message}")]
pub struct Error {
    pub status: u16,
    pub message: String,
}

impl Error {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status: if (400..=599).contains(&status) {
                status
            } else {
                500
            },
            message: message.into(),
        }
    }
    pub(crate) fn response_status(&self) -> axum::http::StatusCode {
        axum::http::StatusCode::from_u16(self.status)
            .ok()
            .filter(|status| status.is_client_error() || status.is_server_error())
            .unwrap_or(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
    }
    pub fn forbidden() -> Self {
        Self::new(403, "Forbidden")
    }
    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }
    pub(crate) fn unavailable() -> Self {
        Self::new(503, "Connection closed")
    }
}
