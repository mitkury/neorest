# Moving to Rust

The `feat/native` branch replaces the JavaScript backend with Rust. The root
Cargo package contains the server and native client. The JavaScript SDK remains
in `clients/javascript` for browsers and speaks the same JSON envelopes directly.

`neorest/node`, `neorest/core`, `NodeRouter`, and the JavaScript server types
are removed. Port server handlers to Rust; browser imports from `neorest` and
`neorest/browser` stay available. The package versions are unpublished 0.2.0.

## Decisions

Axum and Tokio provide HTTP, WebSocket, routing composition and async execution.
`matchit` handles parameter precedence without a custom regex engine. Optional
`wtransport` provides HTTP/3; optional `webrtc-rs` 0.14 provides native media peers.
That WebRTC version is deliberately pinned to its established async peer API;
upgrading to the newer API needs another interoperability run. Cargo.lock pins
the evaluated dependency set. Dependency documentation:
[Axum](https://docs.rs/axum/0.8.9/axum/),
[wtransport](https://docs.rs/wtransport/0.7.2/wtransport/),
[webrtc-rs](https://docs.rs/webrtc/0.14.0/webrtc/).

The Rust API keeps one request type and one result type. Authentication returns
immutable JSON identity. One topic policy handles subscribe and broadcast checks.
The host uses ordinary Tower middleware for concerns that are already solved there.
Browser media capture remains in the browser client; there is no benefit in
reimplementing capture inside a server library.

The old Node adapters, server router, server connection manager, and server media
managers are removed, along with their tests and Node-hosted playgrounds. Rust
integration tests exercise server behavior; the browser SDK tests run against
the Rust example server, including real WebRTC audio and data.

## Application checks

The local WorldAgents checkout on 2026-10-16 has an in-progress Rust runtime in
`apps/runtime`, already using Axum 0.8 and Tokio. Its model execution is moving
to native AIWrapper while public HTTP/SSE, persistence, permissions and media
remain separate migration work. Its existing `sie-server` is also Axum-based.

Neorest can compose into that server, giving a future session or workspace API
one request/subscription model. Organization authorization remains in application
handlers and topic policies. Live media can attach to `live::Context.peer`, but
WorldAgents' audio pacing, recording, interruption, tools, provider ownership,
history and credentials still belong to WorldAgents/AIWrapper. This branch does
not alter those repositories or claim that their migration is complete.

The existing `/runtime` worker already has its own streaming protocol and a
bounded WebSocket host. Keep that boundary unless product requirements justify
changing it; Neorest fits the future product API without being required for
native AIWrapper model I/O.

The local Sila `heswe` checkout did not contain Neorest or a Rust crate. After
checking this with the user, Sila integration was set aside. No assumptions from
another Sila branch are required by the implementation.

## Compatibility and intentional changes

| Existing behavior | Rust |
| --- | --- |
| JSON route envelopes, `on`/`off`, `set`, `ping`, `res` | Preserved; real JS-client tests cover HTTP, WS and auto |
| Parameter routes `/users/:id` | Rust registration uses `/users/{id}`; client URLs are unchanged |
| Per-route subscription and delivery callbacks | One topic policy, called for both operations |
| HTTP-first browser upgrade | Preserved, with a single-use ticket and shared session |
| Node adapter/composable handlers | Normal `axum::Router` composition |
| Plain HTTP authentication separate from transport auth | Rust authentication applies to both; public HTTP routes can be composed separately |
| Global arbitrary transport adapter interfaces | Removed; small concrete transport modules |
| Server-generated trickle candidates | Complete SDP answer; browser trickle and ICE restart retained |
| Native automatic reconnect | Explicit `reconnect()` restores subscriptions; application chooses retry policy |
| JavaScript browser SDK | Client-only package retained; Rust/Wasm SDK not implemented |
| Built-in HTTP IP throttling | Use the host's Tower/ingress limiter; protocol limits remain in Neorest |
| `set` arbitrary connection headers | Bounded untrusted metadata; identity and secret cannot be changed |

Default queue and cache limits are different from JavaScript. Invalid or ambiguous
configuration fails early. HTTP transport requests return when the handler finishes,
removing the Node adapter's fixed 50 ms delay.

## Switching an application

1. Keep the browser client and mount the Rust Axum router at the same host.
2. Port route handlers and session authentication; write application authorization
   tests before changing traffic. Do not put trusted identity in message headers.
3. Test reconnect and snapshot refresh, uploads and custom HTTP endpoints, cookie
   origins, and instance routing. Use application idempotency keys for mutations.
4. For live media, validate real devices, codecs, TURN, interruption and degraded
   networks. Local echo tests prove transport interoperability, not production QoS.
5. Switch deployment only after the application's own tests pass. Remove its Node
   backend dependency then; retain the browser client or replace it deliberately.

No consuming application or deployment was changed, and no package was published.
