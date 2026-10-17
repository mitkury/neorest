# Testing

The Rust suite tests the server and native client. The JavaScript suite starts
Rust example servers and tests the browser SDK's protocol and media behavior.

| Area | Cases | Tests |
| --- | --- | --- |
| Routes | Method dispatch, conflicting patterns, static precedence, decoded parameters, invalid UTF-8, custom status codes and Axum composition | [boundaries](../tests/boundaries.rs), [routes](../tests/routes.rs) |
| Failure isolation | Panics before and during callbacks, authentication timeout, invalid error statuses, malformed JSON/envelopes/IDs/headers, fire-and-forget writes and shutdown during a handler | [boundaries](../tests/boundaries.rs) |
| Identity | Missing credentials, immutable identity, forged connection secrets, revoked topic access and cookie-authenticated fallback | [routes](../tests/routes.rs), [client integration](../clients/javascript/tests/integration.test.mjs) |
| Resource bounds | Oversized messages, metadata rollback, subscription capacity, slow consumers, idle-session expiry and message rate limits | [boundaries](../tests/boundaries.rs), [routes](../tests/routes.rs) |
| Connection lifecycle | Concurrent polls, duplicate mutations, cancellation, reconnect, single-use and expired tickets, credential replacement and upgrade while requests are pending | [routes](../tests/routes.rs), [boundaries](../tests/boundaries.rs), [router unit tests](../src/router.rs) |
| Native transports | HTTP, WebSocket and real certificate-verified QUIC; fragmented/coalesced frames and oversized frame headers | [routes](../tests/routes.rs), [WebTransport](../tests/webtransport.rs) |
| Browser SDK | HTTP/WS/auto, fallback without losing subscriptions, timeout without later sending a queued write, package exports and WebTransport framing | [client tests](../clients/javascript/tests) |
| Live sessions | Native data-channel negotiation, ownership, two-peer room capacity and signal ordering, plus real JavaScript-to-Rust data and audio echo | [live](../tests/live.rs), [rooms](../tests/rooms.rs), [audio worker](../clients/javascript/tests/live-worker.mjs) |

```sh
cargo test --all-features --locked
cargo test --no-default-features --locked
npm ci --prefix clients/javascript
npm test --prefix clients/javascript
```

The server boundary tests also run without optional features. Use the npm test
command for client integration: it builds the Rust examples with WebRTC enabled
before starting them. Cargo builds with other feature sets can replace those
example binaries.

CI runs Rust formatting, Clippy, both feature configurations, the Rust 1.89
minimum-version check, and client tests on Node 20, 22 and 24. Pushes to
`feat/native` and `main`, and pull requests, trigger the workflow.

Application integration still needs real browser/device, TURN, impaired-network
media and multi-instance routing tests. Local echo tests establish interoperability;
they do not measure those deployment conditions. Performance measurements are
separate from correctness tests; see [benchmarks](benchmarks.md).
