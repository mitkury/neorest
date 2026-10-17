This is a context for AI editor/agent about the project. It's generated with a tool Airul (https://github.com/mitkury/airul) out of 3 sources. Edit .airul.json to change sources or enabled outputs. After any change to sources or .airul.json, run `airul gen` to regenerate the context.

# From README.md:

# Neorest

REST routes you can subscribe to. A Rust server and native client, with a
JavaScript SDK for browsers.

The server is entirely Rust. Axum handles HTTP and WebSocket; Tokio runs the
async work. Optional features add WebTransport and WebRTC.

This is the unpublished `feat/native` rewrite. No consuming application has
been switched. The former JavaScript server has been removed.

## Server

Use the local crate while the Rust API settles:

```toml
[dependencies]
neorest = { path = "../neorest", default-features = false }
axum = "0.8"
tokio = { version = "1", features = ["macros", "rt-multi-thread", "net"] }
```

```rust
use neorest::{Router, json};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = Router::new()
        .get("/ping", |_| async { Ok(json!("pong")) })
        .post("/messages", |request| async move {
            request.server.broadcast(
                "/messages", "POST", request.data.clone(),
                request.connection.as_ref(), // exclude the sender
            ).await?;
            Ok(request.data)
        })
        .build();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:8080").await?;
    axum::serve(listener, server.axum()).await?;
    server.shutdown();
    Ok(())
}
```

The same handlers serve ordinary HTTP, WebSocket, held HTTP polling, and
optional WebTransport. `server.axum()` composes with other Axum routes and
Tower middleware. Parameters use `/users/{id}`; catch-alls use `/files/{*path}`.

## Clients

Native Rust, with the default `client` feature:

```rust
use neorest::client::{Client, Options};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = Client::connect("http://127.0.0.1:8080", Options::default()).await?;
    let mut events = client.events();
    client.subscribe("/messages").await?;
    println!("{}", client.get("/ping").await?);
    println!("{:?}", events.recv().await?);
    Ok(())
}
```

Browser applications use the JavaScript client in `clients/javascript`:

```ts
import { Client } from 'neorest';

const client = new Client('http://localhost:8080', 'auto');
await client.connect();
await client.subscribe('/messages', event => console.log(event.data));
await client.post('/messages', { text: 'hello' });
```

The native Rust client supports HTTP and WebSocket selection; the optional
WebTransport module exposes a framed native stream. The JavaScript package
contains only client code. There is no Rust/Wasm browser SDK.

## More

- [Rust API, authentication, transports and live media](docs/guide.md)
- [Architecture and delivery guarantees](docs/architecture.md)
- [Test coverage and commands](docs/testing.md)
- [Migration choices and WorldAgents fit](docs/migration.md)
- [Measured performance and reproduction](docs/benchmarks.md)
- [Browser client](clients/javascript/README.md)

## Repository

```text
src/                  Rust library: routes, sessions, transports and native client
examples/             Runnable Rust server and client
tests/                Rust integration tests
clients/javascript/   Browser SDK, client tests and benchmark driver
docs/                 API guide, architecture, migration and measurements
benchmarks/           Saved measurements
```

## Develop

Rust 1.89 or newer. Building and testing the Rust library requires no Node.js.

```sh
cargo run --example server
cargo run --example client                    # in another terminal
cargo test --all-features --locked            # includes real QUIC and WebRTC
cargo test --no-default-features --locked     # server without optional features
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo fmt --all --check
```

Enable `webtransport` or `webrtc` only when used. The default `client` feature
adds the native HTTP/WebSocket client.

Browser SDK development requires Node 20 or newer:

```sh
npm ci --prefix clients/javascript
npm test --prefix clients/javascript         # builds Rust examples; includes audio echo
npm run bench --prefix clients/javascript    # release Rust; saves measurements
```
---

# From docs/architecture.md:

# Architecture

Neorest has one route table and one logical connection per client. The Rust
implementation is in `src/`. The browser SDK lives in `clients/javascript/`;
there is no JavaScript server runtime.

## Request path

HTTP, WebSocket and WebTransport decode a request, select a registered method
and path, await the handler, and encode its reply. Plain HTTP authenticates each
request. Persistent transports authenticate once and carry the immutable identity
through their logical connection. Callback execution shares one timeout, shutdown
and panic boundary. Unwinding application panics return a generic 500 response.

`Router` builds an immutable matchit route table. `Server` shares it using `Arc`.
`Request` is an owned struct passed to an async closure. Handlers return JSON or
a status-bearing `Reply`. Existing Axum handlers continue to handle files, streams
and application-specific HTTP responses.

## State and ownership

`session.rs` contains connection identity, metadata, subscriptions, bounded
outbound messages, a bounded reply cache, and the current transport generation.
A generation prevents a replaced transport from consuming new messages or closing
its replacement. A WebTransport/WebSocket upgrade consumes a short-lived ticket
and preserves the logical session and subscriptions. Reconnect reauthenticates;
it cannot change the retained identity. The HTTP client ID and single-use upgrade
ticket live in that session; replacing its transport discards old credentials.

The server indexes concrete subscription paths to weak connection references.
Broadcast only visits listeners for that path. A matching topic policy checks
both subscription and delivery. Messages are serialized once and shared by
reference. Slow consumers are closed instead of growing a queue without a bound.

Short synchronous mutex sections protect maps and queues. They never span an
await. One async lock serializes incoming requests per connection; an admission
limit bounds its waiters. A single maintenance task expires idle HTTP sessions
and disconnected sessions. Socket tasks own their connection lease, so cancellation
also releases transport ownership.

## Modules

| Module | Responsibility |
| --- | --- |
| `router.rs` | Route dispatch, authorization, sessions, subscriptions and broadcasts |
| `session.rs` | Connection state, queue limits and transport ownership |
| `protocol.rs` | JSON envelopes compatible with the existing browser client |
| `http.rs` | Axum composition, HTTP polling, WebSocket and origins |
| `client.rs` | Native HTTP/WebSocket client, request correlation and explicit reconnect |
| `webtransport.rs` | Optional wtransport endpoint and framed stream |
| `rooms.rs` | Two-peer signaling relay, without a media engine |
| `live.rs` | Optional native WebRTC signaling and peer lifecycle |

There is no transport trait hierarchy, server-adapter framework, mutable route
middleware stack, callback registry, or duplicated path-matching engine. Standard
Axum/Tower features handle host-level concerns. WebRTC uses the native peer API
instead of another wrapper for tracks and data channels.

## Guarantees

Requests are sequential per connection and concurrent across connections.
Duplicate IDs reuse bounded cached replies; this is not durable idempotency.
Timeouts and disconnects can leave a mutation's outcome unknown. Clients do not
replay those mutations automatically.

Events have no persistence or acknowledgment. A retained connection can queue
events during its grace period, but transport failure can lose an event already
handed to the socket. Reconnect requires snapshot refresh. Separate concurrent
broadcast callers do not have a global ordering guarantee; applications should
publish durable sequence numbers when ordering matters.

Sessions and subscriptions belong to one process. Multi-instance deployments need
sticky routing and application-owned fan-out. Neorest does not add a broker,
durable event store, session scheduler, or distributed ownership protocol.
---

# From Cargo.toml:

[package]
name = "neorest"
version = "0.2.0"
edition = "2024"
rust-version = "1.89"
description = "REST routes and live subscriptions, in Rust"
license = "MIT"
repository = "https://github.com/mitkury/neorest"
readme = "README.md"
include = ["/src/**", "/examples/**", "/tests/**", "/docs/**", "/README.md", "/LICENSE", "/Cargo.toml", "/Cargo.lock"]

[features]
default = ["client"]
client = ["dep:reqwest", "dep:tokio-tungstenite"]
webtransport = ["dep:wtransport"]
webrtc = ["dep:webrtc"]

[dependencies]
axum = { version = "0.8", features = ["ws"] }
futures-util = { version = "0.3", features = ["sink"] }
matchit = "0.8"
percent-encoding = "2"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
thiserror = "2"
tokio = { version = "1", features = ["rt-multi-thread", "macros", "net", "sync", "time", "signal", "io-util"] }
tokio-util = { version = "0.7", features = ["rt"] }
url = "2"
uuid = { version = "1", features = ["v4"] }
reqwest = { version = "0.12", default-features = false, features = ["rustls-tls", "json", "stream"], optional = true }
tokio-tungstenite = { version = "0.29", features = ["rustls-tls-webpki-roots"], optional = true }
wtransport = { version = "0.7", optional = true }
webrtc = { version = "0.14", optional = true }

[dev-dependencies]
tower = { version = "0.5", features = ["util"] }

[[example]]
name = "server"

[[example]]
name = "client"
required-features = ["client"]

[profile.release]
lto = "thin"
codegen-units = 1