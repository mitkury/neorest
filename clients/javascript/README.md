# Neorest JavaScript client

Browser SDK for the Neorest Rust server. This package includes requests,
subscriptions, transport upgrades and browser WebRTC sessions. Server handlers,
authentication policies and media processing are implemented in Rust.

This is the unpublished 0.2.0 client. To use this checkout in another app:

```sh
npm ci --prefix clients/javascript
(cd clients/javascript && npm pack)
# In the consuming app, install the generated neorest-0.2.0.tgz.
```

## Requests and subscriptions

```ts
import { Client } from 'neorest';

const client = new Client('http://localhost:8080', 'auto');
await client.connect();
const pong = await client.get<string>('/ping');
console.log(pong.data);

await client.subscribe('/messages', event => console.log(event.data));
const response = await client.post('/messages', { text: 'hello' });
if (response.error) console.error(response.status, response.error);

client.unsubscribe('/messages');
client.close();
```

Requests resolve to `{ data, status?, error? }`; subscription failures reject.
`get`, `post`, and `delete` use the same handlers as ordinary HTTP. Subscribe to
concrete paths such as `/users/alice/events`, not route patterns.

`auto` starts with HTTP and prefers advertised WebTransport, then WebSocket.
You can select `http`, `websocket`, or `webtransport` explicitly. WebTransport
requires browser support and the server's optional HTTP/3 listener. `neorest/browser`
provides an explicit browser entrypoint; the main export selects it through the
bundler's browser condition. Node applications may also use the client with a
global WebSocket implementation, or use the native Rust client instead.

## Identity and reconnect

Use same-origin cookies for browser session authentication. Configure cross-origin
access on the Rust host when needed. `options.headers` and `setAuthToken()` add
**route-message headers**; they do not authenticate the browser WebSocket handshake
or replace the server's trusted connection identity.

```ts
const client = new Client(location.origin, 'auto', {
  timeout: 5000,
  reconnect: { maxAttempts: 10, initialDelay: 500, maxDelay: 30000 },
});
client.onConnectionChange(connected => {
  if (connected) {
    // Refresh application snapshots after reconnect; events are ephemeral.
  }
});
await client.connect();
```

Set `reconnect: false` to disable automatic reconnect. An interrupted or timed-out
mutation may already have executed; use application idempotency keys when retrying.
Explicitly close the client when its owner is disposed.

## Live audio, video and data

The Rust host registers a `live` route or a two-peer `live_room`. The browser
captures media and owns playback:

```ts
const session = await client.live('/live/echo', {
  audio: true,
  receive: { audio: true },
  data: { events: { ordered: true } },
});
session.onRemoteStream(stream => { audioElement.srcObject = stream; });
// Wait for the channel to open before sending.
const channel = session.getDataChannel('events');
await session.leave();
```

Microphone access requires a secure context and user permission. The Rust server
[guide](../../docs/guide.md#live-media) describes native peers, authorization,
ICE and lifecycle. The [architecture](../../docs/architecture.md) states delivery
guarantees. `neorest/node`, `neorest/core`, and the former server types are removed;
see the [migration guide](../../docs/migration.md).

## Develop

From this directory:

```sh
npm ci
npm test                 # builds the SDK and Rust examples, then runs integration tests
npm run bench            # release Rust measurements
```

Tests cover HTTP, WebSocket, automatic fallback, subscriptions, authentication,
timeouts, reconnect and real WebRTC data/audio echo. The native WebRTC test runs
in a separate process to avoid a known native destructor race during teardown.
No JavaScript server is started. The client has no runtime npm dependencies;
Node WebSocket and WebRTC providers are development dependencies for the tests.
