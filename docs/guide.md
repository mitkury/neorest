# Neorest in Rust

One JSON route table for request/response and subscribed updates. Axum owns
HTTP/WebSocket; Tokio runs the work. No Node process is needed.

The crate is under development on `feat/native`. The JavaScript package contains
only the browser client. Use a local path dependency or pin a reviewed Git revision. The
`0.2.0` Cargo version is not a crates.io release.

## Routes and events

```rust
use neorest::{Router, Error, Reply, json};
use axum::http::StatusCode;

# async fn example() {
let server = Router::new()
    .get("/users/{id}", |r| async move {
        Ok(json!({"id": r.params["id"], "query": r.query}))
    })
    .post("/messages", |r| async move {
        r.server.broadcast("/messages", "POST", r.data.clone(), r.connection.as_ref()).await?;
        Ok(Reply { status: StatusCode::CREATED, data: r.data })
    })
    .delete("/messages/{id}", |_| async {
        Err::<serde_json::Value, _>(Error::new(403, "Deletion disabled"))
    })
    .build();
# server.shutdown(); }
```

Return `Ok(Value)` for 200, `Ok(Reply)` for another status, or `Err(Error)` for
a failure. `route(Method::Put, ...)` and `route(Method::Patch, ...)` work too.
`Request` contains decoded parameters, query, JSON data, headers, authenticated
identity, the server, and an optional persistent connection. Static routes
win over parameters. Duplicate or conflicting route definitions fail at startup.

Subscriptions always name concrete paths, such as `/users/alice/events`.
`broadcast(path, action, data, except)` returns the number of deliveries queued;
it does not acknowledge receipt. The payload is serialized once and shared
across subscribers. `Connection::send` addresses one connection, including
while it waits to reconnect. Neither method provides durable delivery.

For file uploads, streaming responses, custom HTTP headers, SSE, or existing
application endpoints, compose ordinary Axum routes with `server.axum()`.
Those endpoints retain their normal HTTP behavior. The realtime route table
handles JSON; it does not pretend that binary streams are JSON messages.

## Authentication and authorization

```rust
use neorest::{Router, Error, json};

# async fn example() {
let server = Router::new()
    .authenticate(|headers| async move {
        // Replace this sample token lookup with your session store.
        match headers.get("authorization").and_then(|v| v.to_str().ok()) {
            Some("demo-token") => Ok(json!({"id":"alice"})),
            _ => Err(Error::new(401, "Login required")),
        }
    })
    .topic("/users/{id}/events", |ctx| async move {
        if ctx.connection.identity().and_then(|v| v["id"].as_str())
            == Some(ctx.params["id"].as_str()) {
            Ok(())
        } else {
            Err(Error::forbidden())
        }
    })
    .build();
# server.shutdown(); }
```

The authentication closure sees real HTTP headers, including cookies. It runs
on a new handshake and on every plain HTTP request. The bootstrap identity is
immutable for that connection. Client message headers and `set` metadata are
untrusted and cannot replace it. A transport upgrade uses the bootstrap's
single-use bearer ticket; it does not reinterpret message headers as credentials.
A reconnect with a retained secret must reproduce the full original identity.

A topic policy runs at subscription registration and again before each broadcast.
Use it to check membership that can be revoked. The most specific policy wins.
Without a matching policy, a topic is public. Authorize ordinary route operations
inside their handler, or through shared application functions. Live routes have
their own join authorization; applications decide when to terminate ongoing media.

Origin checking defaults to the request Host; configure `Config.allowed_origins`
explicitly behind a reverse proxy or for cross-origin browsers. Missing Origin
is allowed for native clients. TLS, trusted proxy handling, IP rate limits,
compression and tracing use the host's normal Axum/Tower or ingress configuration.
There is no second implementation of these facilities inside Neorest.

## Lifecycle and limits

Call `build()` inside a Tokio runtime. Keep a `Server` handle and call
`shutdown()` when the host stops. It closes connections, cancels in-flight
application callbacks and wakes held polls.
The host owns the TCP listener. One maintenance task expires idle sessions.
The example server wires Ctrl-C to graceful shutdown.

Defaults: 1 MiB message/body, 10,000 logical connections, 100 incoming messages
per second per connection, 128 subscriptions, 32 pending requests, and an
outbound queue bounded by both 256 messages and 4 MiB. Metadata is limited to
64 keys and 1 MiB. The response cache holds at most 256 replies and 4 MiB.
Limits are configurable through `Config`; zero capacities are rejected.

A handler has 30 seconds; a poll waits 25 seconds. HTTP sessions expire after
60 seconds without activity; disconnected sockets have a 15-second reconnect
grace. Idle sockets send pings and close when their peer stops responding.
An HTTP transport left without polling expires rather than retaining resources
forever. A slow consumer is closed when its queue fills.

Requests execute in order within one connection. Different connections execute
concurrently. Do long-running jobs outside the request, return a job ID, and
publish progress. A timeout cancels the handler future but cannot undo a database
write or independently spawned work. Unwinding callback panics return a generic
500 response; a build configured with `panic = "abort"` still terminates on panic.
Neither client automatically retries mutations.
Duplicate IDs return cached replies only within the bounded current session cache;
use application idempotency keys for durable exactly-once business operations.

Events are ephemeral. Subscribe before fetching a snapshot when possible, and
refetch after every restored connection. The native client's `reconnect()`
creates a fresh connection and restores subscriptions; the caller controls
backoff; create a new client with updated `Options.headers` when credentials
change. These headers also become default route-message headers, remaining
separate from trusted identity. `events().recv()` reports lag explicitly if
the local event buffer overflows. Existing JavaScript clients keep their own
automatic reconnect policy.

## WebTransport

Enable `webtransport`. Configure an ordinary `wtransport::Endpoint` with a
certificate and UDP address, set `Config.webtransport_url` to the public
`https://.../.neorest` URL, then run `server.serve_webtransport(endpoint)`.
Do not advertise that URL unless the listener is running. TCP TLS termination
and HTTP/3 UDP ingress must both be configured by the host.

The client first authenticates over HTTP. The resulting ticket is valid for
30 seconds, is bound to the connection and secret, and can be consumed once.
No cookies are needed on the HTTP/3 connection. One bidirectional stream carries
four-byte big-endian lengths followed by JSON. Lengths are checked before allocation.

The existing JS client's `auto` mode can choose this listener. For native Rust,
`neorest::webtransport::Client` accepts a caller-configured endpoint and the
complete ticket URL, and exposes `send`/`recv` envelopes. This lower-level client
leaves response correlation and reconnect policy to its caller; the high-level
`client::Client` selects WebSocket or HTTP. Production endpoints must verify
certificates. Tests pin the generated test certificate hash rather than disabling
verification. Never log connection secrets or ticket URLs.

## Live media

Enable `webrtc` to host a browser-to-server WebRTC session:

```rust
# #[cfg(feature = "webrtc")]
# async fn example() {
use neorest::{Router, live::LiveRoute};

let server = Router::new()
    .live("/sessions/{id}/realtime", LiveRoute::new()
        .authorize(|connection, path| async move {
            // Check application access to path using connection.identity().
            let _ = (connection, path);
            Ok(())
        })
        .open(|ctx| async move {
            // Native webrtc-rs RTCPeerConnection: add tracks, register
            // on_track/on_data_channel callbacks, read stats, attach a runtime.
            // Stop your media tasks when ctx.closed is cancelled.
            let _ = ctx.peer;
            Ok(())
        }))
    .build();
# server.shutdown(); }
```

The browser uses the existing `client.live(path, options)`. Join authorization
happens before browser capture. One connection owns a concrete live route. The
browser offers; Rust returns a complete SDP answer and accepts trickled browser
candidates. This trades some setup latency for much less signaling state. ICE
restarts use a new attempt ID. Offer, negotiation, recovery, signal-count and
session-count limits bound abandoned sessions. Explicit leave, expired logical
connection, or shutdown closes the native peer and cancels `ctx.closed`.
The application owns codecs, capture, playback, recording, and provider integration.
`LiveRoute.rtc` configures ICE/STUN/TURN servers for the route.

`Router::live_room(path, LiveRoom::new())` relays signaling for exactly two peers;
no WebRTC dependency is needed for this topology. Room authorization and ICE
servers are configurable. Media goes directly between peers. Group calls and
SFUs are outside this crate.

The runnable server example echoes data channels and audio RTP. Automated tests
negotiate a native Rust data channel and use the existing JS client with a real
WebRTC runtime to send audio and verify non-silent decoded audio returns.
These are local connectivity tests, not browser-device, TURN or WAN quality tests.
