use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Methods share a dispatcher across plain HTTP and persistent connections.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Live,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Envelope {
    pub id: i64,
    pub msg: Message,
}

/// Compatible with the existing Neorest browser client's JSON protocol.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Message {
    #[serde(rename = "route")]
    Route {
        verb: String,
        route: String,
        #[serde(default)]
        data: Value,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    #[serde(rename = "on")]
    Subscribe { route: String },
    #[serde(rename = "off")]
    Unsubscribe { route: String },
    #[serde(rename = "set")]
    Set { key: String, value: Value },
    #[serde(rename = "ping")]
    Ping,
    #[serde(rename = "res")]
    Response {
        target: i64,
        status: u16,
        #[serde(default)]
        data: Value,
    },
}

impl Envelope {
    pub(crate) fn response(target: i64, result: crate::Result<crate::Reply>) -> Self {
        let (status, data) = match result {
            Ok(reply) => (reply.status.as_u16(), reply.data),
            Err(error) => (
                error.response_status().as_u16(),
                Value::String(error.message),
            ),
        };
        Self {
            id: -1,
            msg: Message::Response {
                target,
                status,
                data,
            },
        }
    }

    pub(crate) fn event(route: &str, action: &str, data: Value) -> Self {
        Self {
            id: -1,
            msg: Message::Route {
                verb: action.into(),
                route: route.into(),
                data,
                headers: BTreeMap::new(),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub route: String,
    pub action: String,
    pub data: Value,
}
