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
