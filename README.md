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
