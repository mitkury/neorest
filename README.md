# Neorest (Work in Progress)

REST APIs with WebSockets. Do regular REST operations (GET, POST, DELETE) on routes, and subscribe to them.

The npm package contains a placeholder. The prototype lives in `src/`, and
the router accepts upgraded WebSockets. The HTTP polling strategy is client-only. The
[architecture spec](docs/architecture-spec.md) describes the planned design.

Run the type checks and tests with Deno. The integration test opens two connections
on a temporary loopback port.

```sh
deno check src/Client.ts src/Router.ts
deno test tests/*_test.ts
deno test --allow-net=127.0.0.1 tests/router-websocket.integration.ts
```

Creating a client starts the connection. Subscriptions wait for the server's
handshake acknowledgement. A reconnect to the same origin retries outstanding
requests in order. Changing origin starts a fresh session and clears previous
subscriptions. Call `close()` to cancel reconnects and settle pending requests.

Pass the upgraded socket and the URL's `secret` query parameter to
`router.addSocket(socket, reconnectSecret)`. Its promise resolves to the
server connection when the socket opens. Register request handlers with
`onGet`, `onPost`, and `onDelete`. Register a broadcast validator with
`onValidateBroadcast` before subscribing clients. Each subscription names a
concrete path. Unsubscribing from one room keeps the other rooms subscribed.

The server keeps disconnected sessions in memory for five seconds. Requests
replayed within that window share the original result. After the window
expires or the server restarts, a retried write can run again.

## Why?

Other libraries treat real-time channels as separate from REST APIs. That's unnecessary. When you create an API, you create structure already:

- `/users/{id}`
- `/posts/{id}`
- `/posts/{id}/comments`
- `/chat/threads/{id}`

If you can POST and GET to these endpoints, why not SUBSCRIBE to them too?

## Intended usage

```typescript
// Post a message
client.post('/direct-message/edoardo', { message });

// Listen for new messages
client.on('/direct-message/edoardo', (res) => { 
    console.log(res.data);
});
```
