# Neorest (Work in Progress)

REST APIs with WebSockets. Do regular REST operations (GET, POST, DELETE) on routes, and subscribe to them.

The npm package contains a placeholder. The prototype lives in `src/`, and
the router's transport integration is still in progress. The
[architecture spec](docs/architecture-spec.md) describes the planned design.

Run the client checks with Deno:

```sh
deno check src/Client.ts
deno test tests/*_test.ts
```

Creating a client starts the connection. Subscriptions wait for the server's
handshake acknowledgement. A reconnect to the same origin retries outstanding
requests in order. Changing origin starts a fresh session and clears previous
subscriptions. Call `close()` to cancel reconnects and settle pending requests.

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
