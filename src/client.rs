//! Native client. Requests are never automatically replayed after an ambiguous disconnect.
use crate::{Envelope, Error, Event, HeaderMap, Message, Method, Result, Value};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::{Message as WsMessage, client::IntoClientRequest};
use tokio_util::sync::CancellationToken;
use url::Url;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Transport {
    Auto,
    WebSocket,
    Http,
}

#[derive(Clone)]
pub struct Options {
    pub transport: Transport,
    pub headers: HeaderMap,
    pub timeout: Duration,
    pub event_capacity: usize,
    pub max_message_bytes: usize,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            transport: Transport::Auto,
            headers: HeaderMap::new(),
            timeout: Duration::from_secs(30),
            event_capacity: 256,
            max_message_bytes: 1024 * 1024,
        }
    }
}

pub struct Client {
    base: Url,
    secret: String,
    options: Options,
    http: reqwest::Client,
    client_id: String,
    socket: Option<mpsc::Sender<Envelope>>,
    pending: Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value>>>>>,
    events: broadcast::Sender<Event>,
    stop: CancellationToken,
    next: AtomicI64,
    subscriptions: std::collections::BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bootstrap {
    client_id: String,
    upgrade_token: String,
}

impl Client {
    pub async fn connect(base: &str, options: Options) -> Result<Self> {
        if options.event_capacity == 0
            || options.timeout.is_zero()
            || options.max_message_bytes < 128
        {
            return Err(Error::bad_request("Invalid client options"));
        }
        let mut base = Url::parse(base).map_err(|_| Error::bad_request("Invalid URL"))?;
        if !["http", "https"].contains(&base.scheme()) {
            return Err(Error::bad_request("Expected HTTP(S) URL"));
        }
        base.set_path("/.neorest");
        base.set_query(None);
        base.set_fragment(None);
        let http = reqwest::Client::builder()
            .default_headers(options.headers.clone())
            .connect_timeout(options.timeout)
            .build()
            .map_err(network_error)?;
        let (events, _) = broadcast::channel(options.event_capacity);
        let mut client = Self {
            base,
            secret: format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            ),
            options,
            http,
            client_id: String::new(),
            socket: None,
            pending: Arc::new(Mutex::new(HashMap::new())),
            events,
            stop: CancellationToken::new(),
            next: AtomicI64::new(0),
            subscriptions: Default::default(),
        };
        client.open().await?;
        Ok(client)
    }

    fn url(&self) -> Url {
        let mut url = self.base.clone();
        url.query_pairs_mut().append_pair("secret", &self.secret);
        if !self.client_id.is_empty() {
            url.query_pairs_mut()
                .append_pair("clientId", &self.client_id);
        }
        url
    }

    async fn open(&mut self) -> Result<()> {
        self.stop = CancellationToken::new();
        self.client_id.clear();
        let response = self
            .http
            .get(self.url())
            .timeout(self.options.timeout)
            .send()
            .await
            .map_err(network_error)?;
        let bootstrap: Bootstrap =
            serde_json::from_slice(&bounded_body(response, 64 * 1024).await?)
                .map_err(|_| Error::new(502, "Invalid handshake response"))?;
        self.client_id = bootstrap.client_id;
        if self.options.transport != Transport::Http {
            let mut url = self.url();
            let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
            url.set_scheme(scheme).unwrap();
            url.query_pairs_mut()
                .append_pair("upgradeToken", &bootstrap.upgrade_token);
            let mut request = url.as_str().into_client_request().map_err(network_error)?;
            request.headers_mut().extend(self.options.headers.clone());
            let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
                .read_buffer_size(4096)
                .write_buffer_size(4096)
                .max_write_buffer_size(self.options.max_message_bytes + 4096)
                .max_message_size(Some(self.options.max_message_bytes))
                .max_frame_size(Some(self.options.max_message_bytes));
            let socket = tokio::time::timeout(
                self.options.timeout,
                tokio_tungstenite::connect_async_with_config(request, Some(config), false),
            )
            .await;
            match socket {
                Ok(Ok((mut socket, _))) => {
                    let (tx, mut rx) = mpsc::channel::<Envelope>(32);
                    self.socket = Some(tx);
                    let pending = self.pending.clone();
                    let events = self.events.clone();
                    let stop = self.stop.clone();
                    let send_timeout = self.options.timeout;
                    tokio::spawn(async move {
                        loop {
                            tokio::select! {
                                _ = stop.cancelled() => break,
                                message = rx.recv() => match message {
                                    Some(message) => {
                                        let text = serde_json::to_string(&message).unwrap();
                                        if !matches!(tokio::time::timeout(send_timeout, socket.send(WsMessage::Text(text.into()))).await, Ok(Ok(()))) { break; }
                                    }
                                    None => break,
                                },
                                message = socket.next() => match message {
                                    Some(Ok(WsMessage::Text(text))) => if dispatch(text.as_bytes(), &pending, &events).is_err() { break; },
                                    Some(Ok(WsMessage::Binary(bytes))) => if dispatch(&bytes, &pending, &events).is_err() { break; },
                                    Some(Ok(WsMessage::Ping(_))) => {
                                        if !matches!(tokio::time::timeout(send_timeout, socket.flush()).await, Ok(Ok(()))) { break; }
                                    },
                                    Some(Ok(WsMessage::Pong(_))) => {},
                                    _ => break,
                                }
                            }
                        }
                        stop.cancel();
                        fail_pending(&pending);
                    });
                    return Ok(());
                }
                _ if self.options.transport == Transport::WebSocket => {
                    return Err(Error::new(503, "WebSocket connection failed"));
                }
                _ => {}
            }
        }
        self.socket = None;
        let mut url = self.url();
        url.query_pairs_mut().append_pair("poll", "true");
        let http = self.http.clone();
        let stop = self.stop.clone();
        let pending = self.pending.clone();
        let events = self.events.clone();
        let max_bytes = self.options.max_message_bytes * 2 + 1024;
        tokio::spawn(async move {
            loop {
                let poll = async {
                    let response = http
                        .get(url.clone())
                        .timeout(Duration::from_secs(90))
                        .send()
                        .await
                        .map_err(network_error)?;
                    if response.status().as_u16() == 204 {
                        return Ok(());
                    }
                    let bytes = bounded_body(response, max_bytes).await?;
                    dispatch(&bytes, &pending, &events)
                };
                tokio::select! {
                    _ = stop.cancelled() => break,
                    result = poll => if result.is_err() { break; }
                }
            }
            stop.cancel();
            fail_pending(&pending);
        });
        Ok(())
    }

    pub fn transport(&self) -> Transport {
        if self.socket.is_some() {
            Transport::WebSocket
        } else {
            Transport::Http
        }
    }
    pub fn is_connected(&self) -> bool {
        !self.stop.is_cancelled()
    }
    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }
    pub fn close(&self) {
        self.stop.cancel();
    }

    /// Explicit reconnect restores subscriptions. Refetch snapshots afterwards; events are not a durable log.
    /// The caller controls backoff and credentials, and pending mutations are never replayed.
    pub async fn reconnect(&mut self) -> Result<()> {
        self.close();
        // A fresh secret avoids races with teardown and provides an unambiguous new request-ID scope.
        self.secret = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        self.pending = Arc::new(Mutex::new(HashMap::new()));
        self.open().await?;
        for path in self.subscriptions.clone() {
            self.send(Message::Subscribe { route: path }).await?;
        }
        Ok(())
    }
    pub async fn subscribe(&mut self, path: &str) -> Result<()> {
        self.send(Message::Subscribe { route: path.into() }).await?;
        self.subscriptions.insert(path.into());
        Ok(())
    }
    pub async fn unsubscribe(&mut self, path: &str) -> Result<()> {
        self.send(Message::Unsubscribe { route: path.into() })
            .await?;
        self.subscriptions.remove(path);
        Ok(())
    }
    pub async fn request(&self, method: Method, path: &str, data: Value) -> Result<Value> {
        let verb = serde_json::to_value(method)
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned();
        self.send(Message::Route {
            verb,
            route: path.into(),
            data,
            headers: self
                .options
                .headers
                .iter()
                .filter_map(|(key, value)| {
                    value
                        .to_str()
                        .ok()
                        .map(|value| (key.to_string(), value.to_owned()))
                })
                .collect(),
        })
        .await
    }
    pub async fn get(&self, path: &str) -> Result<Value> {
        self.request(Method::Get, path, Value::Null).await
    }
    pub async fn post(&self, path: &str, data: Value) -> Result<Value> {
        self.request(Method::Post, path, data).await
    }
    pub async fn delete(&self, path: &str) -> Result<Value> {
        self.request(Method::Delete, path, Value::Null).await
    }

    async fn send(&self, msg: Message) -> Result<Value> {
        if !self.is_connected() {
            return Err(Error::unavailable());
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let envelope = Envelope { id, msg };
        if serde_json::to_vec(&envelope).unwrap().len() > self.options.max_message_bytes {
            return Err(Error::new(413, "Request too large"));
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().unwrap();
            if pending.len() >= 32 {
                return Err(Error::new(429, "Too many pending requests"));
            }
            pending.insert(id, tx);
        }
        // Drop cleanup also runs if the caller cancels its request future.
        let _pending = Pending {
            id,
            map: self.pending.clone(),
        };
        let operation = async {
            if let Some(socket) = &self.socket {
                socket
                    .send(envelope)
                    .await
                    .map_err(|_| Error::unavailable())?;
            } else {
                let response = self
                    .http
                    .post(self.url())
                    .json(&envelope)
                    .send()
                    .await
                    .map_err(network_error)?;
                if response.status().as_u16() != 204 {
                    let bytes = bounded_body(response, self.options.max_message_bytes).await?;
                    dispatch(&bytes, &self.pending, &self.events)?;
                }
            }
            rx.await.map_err(|_| Error::unavailable())?
        };
        tokio::time::timeout(self.options.timeout, operation)
            .await
            .map_err(|_| Error::new(408, "Request timed out; outcome may be unknown"))?
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.close();
    }
}

type PendingMap = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value>>>>>;
struct Pending {
    id: i64,
    map: PendingMap,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.map.lock().unwrap().remove(&self.id);
    }
}
fn fail_pending(pending: &PendingMap) {
    for (_, tx) in pending.lock().unwrap().drain() {
        let _ = tx.send(Err(Error::unavailable()));
    }
}
fn dispatch(bytes: &[u8], pending: &PendingMap, events: &broadcast::Sender<Event>) -> Result<()> {
    let messages: Vec<Envelope> = if bytes.first() == Some(&b'[') {
        serde_json::from_slice(bytes)
    } else {
        serde_json::from_slice(bytes).map(|m| vec![m])
    }
    .map_err(|_| Error::bad_request("Invalid server envelope"))?;
    for envelope in messages {
        match envelope.msg {
            Message::Response {
                target,
                status,
                data,
            } => {
                if let Some(tx) = pending.lock().unwrap().remove(&target) {
                    let _ = tx.send(if status < 400 {
                        Ok(data)
                    } else {
                        Err(Error::new(
                            status,
                            data.as_str().unwrap_or("Request failed"),
                        ))
                    });
                }
            }
            Message::Route {
                route, verb, data, ..
            } => {
                let _ = events.send(Event {
                    route,
                    action: verb,
                    data,
                });
            }
            _ => {}
        }
    }
    Ok(())
}
async fn bounded_body(response: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    if !response.status().is_success() {
        return Err(Error::new(
            response.status().as_u16(),
            "HTTP transport rejected request",
        ));
    }
    let mut response = response;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        if bytes.len() + chunk.len() > max {
            return Err(Error::new(413, "Server response too large"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
fn network_error(_: impl std::fmt::Display) -> Error {
    // Transport errors can contain ticket URLs; keep credentials out of public error text.
    Error::new(503, "Transport request failed")
}
