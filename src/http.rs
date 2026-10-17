use crate::session::{Lease, Transport};
use crate::{Envelope, Error, Result, Server, Value, json};
use axum::{
    body::{Body, to_bytes},
    extract::{
        Query, Request, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::any,
};
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use tokio::time::{Instant, timeout};

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (
            self.response_status(),
            axum::Json(json!({"error":self.message})),
        )
            .into_response()
    }
}

impl Server {
    /// Merge into an Axum application, or pass directly to axum::serve.
    /// TLS, compression, tracing and IP rate limits belong to the host's normal Tower layers.
    pub fn axum(&self) -> axum::Router {
        let mut router = axum::Router::new().route("/.neorest", any(transport));
        if self.config().plain_http {
            router = router.fallback(plain);
        }
        router
            .layer(middleware::from_fn_with_state(self.clone(), origin))
            .with_state(self.clone())
    }
}

async fn origin(State(server): State<Server>, request: Request, next: Next) -> Response {
    if server.0.shutdown.is_cancelled() {
        return Error::unavailable().into_response();
    }
    let origin = request.headers().get("origin").cloned();
    if let Some(ref value) = origin {
        let value = value.to_str().unwrap_or("");
        let configured = server
            .config()
            .allowed_origins
            .iter()
            .any(|allowed| allowed == value);
        let same_origin = server.config().allowed_origins.is_empty()
            && url::Url::parse(value).is_ok_and(|url| {
                ["http", "https"].contains(&url.scheme())
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.path() == "/"
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && request.headers().get("host").and_then(|h| h.to_str().ok())
                        == Some(&url[url::Position::BeforeHost..url::Position::AfterPort])
            });
        if !configured && !same_origin {
            return Error::forbidden().into_response();
        }
    }
    let requested_headers = request
        .headers()
        .get("access-control-request-headers")
        .cloned();
    let mut response = if request.method() == Method::OPTIONS && origin.is_some() {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(request).await
    };
    if let Some(origin) = origin {
        let headers = response.headers_mut();
        headers.insert("access-control-allow-origin", origin);
        headers.insert(
            "access-control-allow-credentials",
            HeaderValue::from_static("true"),
        );
        headers.insert(
            "access-control-allow-methods",
            HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
        );
        if let Some(requested) = requested_headers {
            headers.insert("access-control-allow-headers", requested);
        }
        headers.append(
            "vary",
            HeaderValue::from_static("Origin, Access-Control-Request-Headers"),
        );
    }
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
}

async fn read_body(server: &Server, body: Body) -> Result<Vec<u8>> {
    timeout(
        server.config().request_timeout,
        to_bytes(body, server.config().max_message_bytes),
    )
    .await
    .map_err(|_| Error::new(408, "Request body timed out"))?
    .map(|bytes| bytes.to_vec())
    .map_err(|_| Error::new(413, "Request body too large or unreadable"))
}

async fn plain(State(server): State<Server>, request: Request) -> Result<Response> {
    let (parts, body) = request.into_parts();
    let method = serde_json::from_value(json!(parts.method.as_str()))
        .map_err(|_| Error::new(405, "Method not allowed"))?;
    let identity = server.authenticate(parts.headers.clone()).await?;
    let bytes = read_body(&server, body).await?;
    let data = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).map_err(|_| Error::bad_request("Invalid JSON"))?
    };
    let data = server
        .dispatch(
            method,
            parts
                .uri
                .path_and_query()
                .map_or("/", |p| p.as_str())
                .into(),
            data,
            parts.headers,
            identity,
            None,
        )
        .await?;
    if data.status == StatusCode::NO_CONTENT {
        Ok(data.status.into_response())
    } else {
        Ok((data.status, axum::Json(data.data)).into_response())
    }
}

fn secret(query: &HashMap<String, String>) -> Result<String> {
    match query.get("secret") {
        Some(value) if (32..=256).contains(&value.len()) => Ok(value.clone()),
        Some(_) => Err(Error::bad_request(
            "Connection secret must have 32 to 256 bytes",
        )),
        None => Ok(format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        )),
    }
}

async fn transport(
    State(server): State<Server>,
    Query(query): Query<HashMap<String, String>>,
    ws: std::result::Result<
        WebSocketUpgrade,
        axum::extract::ws::rejection::WebSocketUpgradeRejection,
    >,
    request: Request,
) -> Result<Response> {
    if let Ok(ws) = ws {
        if !server.config().websocket {
            return Err(Error::new(404, "WebSocket disabled"));
        }
        let secret = secret(&query)?;
        let (connection, generation) = if let Some(token) = query.get("upgradeToken") {
            server.upgrade(
                &secret,
                query
                    .get("clientId")
                    .ok_or_else(|| Error::bad_request("Missing clientId"))?,
                token,
            )?
        } else {
            let identity = server.authenticate(request.headers().clone()).await?;
            server.attach(secret, identity, Transport::Socket)?
        };
        let lease = Lease(connection, generation);
        return Ok(ws
            .read_buffer_size(4096)
            .write_buffer_size(4096)
            .max_write_buffer_size(server.config().max_message_bytes + 4096)
            .max_message_size(server.config().max_message_bytes)
            .max_frame_size(server.config().max_message_bytes)
            .on_upgrade(move |socket| socket_loop(server, lease, socket))
            .into_response());
    }
    let Some(client_id) = query.get("clientId") else {
        if request.method() != Method::GET || query.contains_key("poll") {
            return Err(Error::new(405, "Handshake requires GET"));
        }
        let identity = server.authenticate(request.headers().clone()).await?;
        return Ok(axum::Json(server.bootstrap(secret(&query)?, identity)?).into_response());
    };
    let secret = query
        .get("secret")
        .ok_or_else(|| Error::new(401, "Missing connection secret"))?;
    let (connection, generation) = server.http_connection(client_id, secret)?;
    if query.get("poll").is_some_and(|v| v == "true") {
        if request.method() != Method::GET {
            return Err(Error::new(405, "Poll requires GET"));
        }
        let _poll = connection
            .0
            .poll
            .try_lock()
            .map_err(|_| Error::new(409, "A poll is already active"))?;
        let deadline = Instant::now() + server.config().long_poll_timeout;
        loop {
            // Register before checking the queue: an event between check and await must wake us.
            let notified = connection.0.ready.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !connection.current(generation) {
                return Ok(StatusCode::NO_CONTENT.into_response());
            }
            let mut batch = Vec::new();
            let mut size = 0;
            while let Some(text) = connection.take(generation) {
                size += text.len();
                batch.push(text);
                if size >= server.config().max_message_bytes {
                    break;
                }
            }
            if !batch.is_empty() {
                return Ok((
                    [("content-type", "application/json")],
                    format!(
                        "[{}]",
                        batch
                            .iter()
                            .map(|s| s.as_ref())
                            .collect::<Vec<_>>()
                            .join(",")
                    ),
                )
                    .into_response());
            }
            tokio::select! {
                _ = connection.closed() => return Err(Error::unavailable()),
                _ = tokio::time::sleep_until(deadline) => return Ok(StatusCode::NO_CONTENT.into_response()),
                _ = notified => {}
            }
        }
    }
    if request.method() != Method::POST {
        return Err(Error::new(405, "Send requires POST"));
    }
    let bytes = read_body(&server, request.into_body()).await?;
    let envelope = serde_json::from_slice(&bytes)
        .map_err(|_| Error::bad_request("Invalid protocol envelope"))?;
    match server.process(&connection, generation, envelope).await? {
        Some(text) => {
            Ok(([("content-type", "application/json")], text.to_string()).into_response())
        }
        None => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

async fn socket_loop(server: Server, lease: Lease, socket: WebSocket) {
    let connection = &lease.0;
    let generation = lease.1;
    let (mut output, mut input) = socket.split();
    let (sender, mut incoming) = tokio::sync::mpsc::channel(server.config().max_pending_requests);
    // Keep reading while a handler runs: a close frame cancels the handler and releases the lease.
    let reader = async {
        loop {
            let message = timeout(server.config().idle_timeout, input.next()).await;
            let bytes = match message {
                Ok(Some(Ok(Message::Text(text)))) => text.as_bytes().to_vec(),
                Ok(Some(Ok(Message::Binary(bytes)))) => bytes.to_vec(),
                Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
                _ => return,
            };
            let envelope: Envelope = match serde_json::from_slice(&bytes) {
                Ok(value) => value,
                Err(_) => return,
            };
            if sender.try_send(envelope).is_err() {
                return;
            }
        }
    };
    let processor = async {
        while let Some(envelope) = incoming.recv().await {
            match server.process(connection, generation, envelope).await {
                Ok(Some(text)) => {
                    if connection.enqueue(text).is_err() {
                        return;
                    }
                }
                Ok(None) => {}
                Err(_) => return,
            }
        }
    };
    let writer = async {
        let mut heartbeat = tokio::time::interval(server.config().idle_timeout / 2);
        loop {
            if !connection.current(generation) {
                return;
            }
            let notified = connection.0.ready.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            while let Some(text) = connection.take(generation) {
                if !matches!(
                    timeout(
                        server.config().request_timeout,
                        output.send(Message::Text(text.to_string().into()))
                    )
                    .await,
                    Ok(Ok(()))
                ) {
                    return;
                }
            }
            tokio::select! {
                _ = notified => {},
                _ = heartbeat.tick() => {
                    if !matches!(timeout(server.config().request_timeout,
                        output.send(Message::Ping(Vec::new().into()))).await, Ok(Ok(()))) { return; }
                }
            }
        }
    };
    tokio::select! {
        _ = reader => {},
        _ = processor => {},
        _ = writer => {},
        _ = connection.closed() => {},
    }
}
