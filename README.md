# Neorest (Work in Progress)

REST APIs with WebSockets. Do regular REST operations (GET, POST, DELETE) on routes, and subscribe to them.

The npm package contains a placeholder. The prototype lives in `src/`, and
the router's transport integration is still in progress. The
[architecture spec](docs/architecture-spec.md) describes the planned design.

To type-check the client prototype with Deno, run `deno check src/Client.ts`.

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
