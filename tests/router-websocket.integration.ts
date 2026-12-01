import { Client } from "../src/Client.ts";
import { Router } from "../src/Router.ts";
import type { Connection } from "../src/Connection.ts";

function equal(actual: unknown, expected: unknown) {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    throw new Error(`Expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
  }
}

Deno.test("WebSocket router preserves route and subscriber identity across reconnect", async () => {
  const router = new Router();
  const sessions = new Set<Connection>();
  const server = Deno.serve({ hostname: "127.0.0.1", port: 0, onListen() {} }, (request) => {
    const { socket, response } = Deno.upgradeWebSocket(request);
    const { pathname, searchParams } = new URL(request.url);
    const accept = () =>
      router.addSocket(socket, searchParams.get("secret")).then((conn) => sessions.add(conn));
    if (pathname === "/opened") socket.onopen = accept;
    else void accept();
    return response;
  });
  const url = `ws://127.0.0.1:${server.addr.port}`;
  const first = new Client(url + "/opened");
  const second = new Client(url);
  const gate = Promise.withResolvers<boolean>();
  const checking = Promise.withResolvers<void>();
  let delay = false;
  const writing = Promise.withResolvers<void>();
  const written = Promise.withResolvers<void>();
  let writes = 0;
  router
    .onPost("/save", async (ctx) => {
      writes++;
      writing.resolve();
      await written.promise;
      ctx.response = writes;
    })
    .onGet("/rooms/:name", (ctx) => {
      ctx.response = ctx.params.name;
    })
    .onPost("/rooms/:id", (ctx) => {
      ctx.response = [ctx.params.id, ctx.data, ctx.headers.tag];
    })
    .onValidateBroadcast("/rooms/:room", (_conn, params) => {
      if (delay) {
        checking.resolve();
        return gate.promise;
      }
      return params.room !== "hidden";
    });
  const firstEvents: string[] = [];
  const secondEvents: string[] = [];
  const watcher = (events: string[]) => ({ action, data }: { action: string; data: unknown }) => {
    events.push(`${action} ${data}`);
  };
  // A same-connection request/response is a barrier after on/off events.
  const barrier = () => Promise.all([first.get("/rooms/barrier"), second.get("/rooms/barrier")]);
  try {
    await Promise.all([
      first.on("/rooms/a", watcher(firstEvents)),
      first.on("/rooms/b", watcher(firstEvents)),
      second.on("/rooms/a", watcher(secondEvents)),
      second.on("/rooms/hidden", watcher(secondEvents)),
    ]);
    equal((await first.get("/rooms/alpha")).data, "alpha");
    equal((await first.post("/rooms/beta", 0, { tag: "example" })).data, ["beta", 0, "example"]);
    equal(Boolean((await first.get("/missing")).error), true);
    equal(Boolean((await first.delete("/rooms/a")).error), true);

    first.off("/rooms/a");
    await barrier();
    router.broadcastUpdate("/rooms/a", "one");
    router.broadcastDeletion("/rooms/b", "two");
    router.broadcastPost("/rooms/hidden", "invisible");
    await barrier();
    equal(firstEvents, ["DELETE two"]);
    equal(secondEvents, ["UPDATE one"]);

    const saving = second.post("/save");
    await writing.promise;
    await second.setUrl(url);
    // on() waits for the reconnect handshake and existing subscriptions to be queued.
    await second.on("/rooms/probe", watcher(secondEvents));
    written.resolve();
    equal((await saving).data, 1);
    equal(writes, 1);
    router.broadcastPost("/rooms/a", "three");
    await barrier();
    equal(secondEvents, ["UPDATE one", "POST three"]);

    delay = true;
    router.broadcastPost("/rooms/a", "stale");
    await checking.promise;
    second.off("/rooms/a");
    await second.on("/rooms/a", watcher(secondEvents));
    gate.resolve(true);
    await barrier();
    equal(secondEvents, ["UPDATE one", "POST three"]);
  } finally {
    gate.resolve(false);
    written.resolve();
    first.close();
    second.close();
    for (const session of sessions) session.close();
    await server.shutdown();
  }
});
