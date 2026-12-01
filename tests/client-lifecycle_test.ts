import { Connection } from "../src/Connection.ts";
import { new_MsgRoute, new_MsgWrapper, new_MsgResponseOK, new_RouteResponse } from "../src/types.ts";
import { Client } from "../src/Client.ts";
import { WebSocketStrategy } from "../src/communicationStrategies/WebSocketStrategy.ts";

function equal<T>(actual: T, expected: T) {
  if (actual !== expected) throw new Error(`Expected ${expected}, got ${actual}`);
}

async function rejects(promise: Promise<unknown>, pattern?: RegExp) {
  try {
    await promise;
  } catch (error) {
    if (pattern && !pattern.test(String(error))) throw error;
    return;
  }
  throw new Error("Expected rejection");
}

class TestSocket {
  static OPEN = 1;
  readyState = 0;
  onopen?: () => void;
  onclose?: () => void;
  onmessage?: (event: { data: string }) => void;
  sent: string[] = [];

  constructor(readonly url: string) {}

  open() { this.readyState = 1; this.onopen?.(); }
  close() { this.readyState = 3; this.onclose?.(); }
  send(text: string) { this.sent.push(text); }
}

function sockets() {
  const instances: TestSocket[] = [];
  const original = globalThis.WebSocket;
  class Socket extends TestSocket {
    constructor(url: string) { super(url); instances.push(this); }
  }
  globalThis.WebSocket = Socket as unknown as typeof WebSocket;
  return {
    instances,
    restore() {
      globalThis.WebSocket = original;
    },
  };
}

Deno.test("WebSocket callbacks registered before connect survive opening, cancellation and retry", async () => {
  const mock = sockets();
  const strategy = new WebSocketStrategy("ws://example.invalid");
  const events: string[] = [];
  strategy.onOpen(() => events.push("open"));
  strategy.onClose(() => events.push("close"));
  strategy.onMessage(() => events.push("message"));
  try {
    const opening = strategy.connect();
    const duplicate = strategy.connect();
    const first = mock.instances[0];
    equal(mock.instances.length, 1);
    strategy.disconnect();
    await Promise.all([rejects(opening), rejects(duplicate)]);

    const retry = strategy.connect();
    const second = mock.instances[1];
    second.open();
    await retry;
    first.open();
    first.onmessage?.({ data: "{}" });
    first.close();
    equal(strategy.isConnected(), true);
    second.onmessage?.({ data: "{}" });
    equal(events.join(" "), "close open message");
  } finally {
    strategy.disconnect();
    mock.restore();
  }
});

Deno.test("URL replacement and intentional close retire the old connection and its reconnect timer", async () => {
  const mock = sockets();
  const client = new Client("ws://one.invalid");
  try {
    const old = client.setUrl("ws://one.invalid");
    const latest = client.setUrl("ws://two.invalid");
    await rejects(old);
    equal(new URL(mock.instances[2].url).searchParams.has("secret"), false);
    mock.instances[2].open();
    await latest;
    mock.instances[0].close();
    equal(client.getURL(), "ws://two.invalid");
    // A transport opening by itself does not complete the client handshake.
    equal(client.isConnected(), false);
    mock.instances[2].close();
    const pending = client.on("/items", () => {});
    client.close();
    await rejects(pending, /closed/);
    await new Promise((resolve) => setTimeout(resolve, 550));
    equal(mock.instances.length, 3);
  } finally {
    client.close();
    mock.restore();
  }
});

Deno.test("unexpected closure reconnects once and preserves queued route requests", async () => {
  const mock = sockets();
  const client = new Client("ws://one.invalid");
  try {
    const first = mock.instances[0];
    first.open();
    first.close();
    const request = client.get("/items");
    await new Promise((resolve) => setTimeout(resolve, 550));
    equal(mock.instances.length, 2);
    const second = mock.instances[1];
    second.open();
    await new Promise((resolve) => setTimeout(resolve, 0));
    const queued = second.sent.map((raw) => JSON.parse(raw)).find(({ msg }) => msg.route === "/items");
    if (!queued) throw new Error("Queued route request was not delivered");
    const reply = { id: -1, msg: { type: "res", target: queued.id, status: 200, data: "items" } };
    second.onmessage?.({ data: JSON.stringify(reply) });
    equal((await request).data, "items");
  } finally {
    client.close();
    mock.restore();
  }
});


Deno.test("the installed server transport can reopen during grace without delivering an obsolete response", async () => {
  const mock = sockets();
  const strategy = new WebSocketStrategy("ws://unused.invalid");
  const connection = Connection.newServer(strategy, () => {});
  const previousReply = Promise.withResolvers<void>();
  let opens = 0;
  let closes = 0;
  connection.onOpen = () => { opens++; };
  connection.onClose = () => { closes++; };
  connection.onRouteMessage = async () => {
    await previousReply.promise;
    return new_RouteResponse("previous session");
  };

  try {
    const initial = connection.connect();
    const first = mock.instances[0];
    first.open();
    await initial;
    first.onmessage?.({ data: JSON.stringify(new_MsgWrapper(22, new_MsgRoute("/old", "GET", ""))) });
    first.close();
    equal(closes, 0);

    // The installed strategy reopens on its own without a Connection.connect()/setStrategy() call.
    const reopening = strategy.connect();
    const second = mock.instances[1];
    second.open();
    await reopening;
    equal(opens, 2);
    previousReply.resolve();
    await new Promise((resolve) => setTimeout(resolve, 0));
    equal(second.sent.length, 1); // Only the new session's ping.
    const ping = JSON.parse(second.sent[0]);
    second.onmessage?.({ data: JSON.stringify(new_MsgWrapper(-1, new_MsgResponseOK(ping.id, "pong"))) });
    await new Promise((resolve) => setTimeout(resolve, 5100));
    equal(closes, 0);

    second.close();
    connection.close();
    connection.close();
    equal(closes, 1);
    const lateReopen = strategy.connect();
    mock.instances[2].open();
    await lateReopen;
    equal(opens, 2);
  } finally {
    connection.close();
    strategy.disconnect();
    mock.restore();
  }
});

Deno.test("constructor connects, preserves payloads, and subscribes after the handshake", async () => {
  const mock = sockets();
  const client = new Client("ws://one.invalid");
  try {
    const socket = mock.instances[0];
    const sent = () => socket.sent.map(raw => JSON.parse(raw));
    const reply = (id: number, value: unknown) => socket.onmessage?.({
      data: JSON.stringify({ id: -1, msg: { type: "res", target: id, status: 200, data: value } }),
    });
    const subscription = client.on("/items", () => {});
    const pending = [false, 0, null, undefined].map(value => client.post("/items", value));
    socket.open();
    equal(client.isConnected(), false);
    equal(sent().some(({ msg }) => msg.type === "on"), false);
    const handshake = sent().find(({ msg }) => msg.type === "set");
    reply(handshake.id, ["secret", handshake.msg.value]);
    equal(client.isConnected(), true);
    const on = sent().find(({ msg }) => msg.type === "on");
    reply(on.id, "OK");
    await subscription;
    const routes = sent().filter(({ msg }) => msg.type === "route");
    equal(JSON.stringify(routes.map(({ msg }) => msg.data)), '[false,0,null,""]');
    for (const { id, msg } of routes) reply(id, msg.data);
    equal(JSON.stringify((await Promise.all(pending)).map(res => res.data)), '[false,0,null,""]');
  } finally {
    client.close();
    mock.restore();
  }
});

Deno.test("a rate-limited request never reaches the wire and close settles outstanding requests", async () => {
  const mock = sockets();
  const client = new Client("ws://one.invalid");
  try {
    const socket = mock.instances[0];
    socket.open();
    const requests = Array.from({ length: 100 }, () => client.get("/items"));
    const limited = await client.get("/items");
    equal(limited.error?.includes("Rate limit"), true);
    equal(socket.sent.filter(raw => JSON.parse(raw).msg.route === "/items").length, 100);
    client.close();
    for (const response of await Promise.all(requests)) equal(response.error, "Connection closed");
    equal((await client.get("/items")).error, "Client closed");
  } finally {
    client.close();
    mock.restore();
  }
});

Deno.test("reconnect replays unacknowledged writes before writes queued offline", async () => {
  const mock = sockets();
  const client = new Client("ws://one.invalid");
  try {
    const first = mock.instances[0];
    first.open();
    const write = client.post("/items", 1);
    first.close();
    const remove = client.delete("/items");
    const connecting = client.setUrl(client.getURL());
    const second = mock.instances[1];
    second.open();
    await connecting;
    const routes = second.sent.map(raw => JSON.parse(raw)).filter(({ msg }) => msg.route === "/items");
    equal(routes.map(({ msg }) => msg.verb).join(" "), "POST DELETE");
    client.close();
    await Promise.all([write, remove]);
  } finally {
    client.close();
    mock.restore();
  }
});

Deno.test("a new origin receives a fresh handshake and no former-origin subscriptions", async () => {
  const mock = sockets();
  const client = new Client("ws://one.invalid");
  function completeHandshake(socket: TestSocket) {
    const handshake = socket.sent.map(raw => JSON.parse(raw)).find(({ msg }) => msg.type === "set");
    socket.onmessage?.({ data: JSON.stringify(new_MsgWrapper(-1,
      new_MsgResponseOK(handshake.id, ["secret", handshake.msg.value]))) });
    return handshake.msg.value;
  }
  try {
    const first = mock.instances[0];
    first.open();
    const originalSecret = completeHandshake(first);
    const subscribed = client.on("/items", () => {});
    const sub = first.sent.map(raw => JSON.parse(raw)).find(({ msg }) => msg.type === "on");
    first.onmessage?.({ data: JSON.stringify(new_MsgWrapper(-1, new_MsgResponseOK(sub.id))) });
    await subscribed;
    const pending = client.get("/private");
    const switching = client.setUrl("ws://two.invalid");
    const second = mock.instances[1];
    second.open();
    await switching;
    equal(completeHandshake(second) === originalSecret, false);
    equal(second.sent.some(raw => JSON.parse(raw).msg.route), false);
    equal((await pending).error, "Connection closed");
  } finally {
    client.close();
    mock.restore();
  }
});

Deno.test("explicit server shutdown immediately releases an open transport", async () => {
  const mock = sockets();
  const conn = Connection.newServer(new WebSocketStrategy("ws://one.invalid"), () => {});
  let closed = 0;
  conn.onClose = () => { closed++; };
  try {
    const opening = conn.connect();
    mock.instances[0].open();
    await opening;
    conn.close();
    equal(closed, 1);
    conn.close();
    equal(closed, 1);
  } finally {
    conn.close();
    mock.restore();
  }
});

Deno.test("a rejected route handler returns the same error on retry without running twice", async () => {
  const mock = sockets();
  const conn = Connection.newServer(new WebSocketStrategy("ws://one.invalid"), () => {});
  let calls = 0;
  conn.onRouteMessage = async () => {
    calls++;
    throw new Error("handler rejected");
  };
  try {
    const opening = conn.connect();
    const socket = mock.instances[0];
    socket.open();
    await opening;
    const request = JSON.stringify(new_MsgWrapper(42, new_MsgRoute("/items", "POST", "sample")));
    for (let attempt = 0; attempt < 2; attempt++) {
      socket.onmessage?.({ data: request });
      await new Promise(resolve => setTimeout(resolve, 0));
    }
    const replies = socket.sent.map(raw => JSON.parse(raw).msg).filter(msg => msg.target === 42);
    equal(replies.map(msg => msg.status).join(","), "500,500");
    equal(calls, 1);
  } finally {
    conn.close();
    mock.restore();
  }
});

Deno.test("replaying an in-flight request receives its result on the replacement transport", async () => {
  const mock = sockets();
  const connection = Connection.newServer(new WebSocketStrategy("ws://one.invalid"), () => {});
  const completion = Promise.withResolvers<void>();
  let calls = 0;
  connection.onRouteMessage = async () => {
    calls++;
    await completion.promise;
    return new_RouteResponse("saved");
  };
  const request = JSON.stringify(new_MsgWrapper(42, new_MsgRoute("/items", "POST", "item")));
  try {
    const opening = connection.connect();
    const first = mock.instances[0];
    first.open();
    await opening;
    first.onmessage?.({ data: request });
    const reopening = connection.setStrategy(new WebSocketStrategy("ws://one.invalid"));
    const second = mock.instances[1];
    second.open();
    await reopening;
    second.onmessage?.({ data: request });
    second.onmessage?.({ data: request });
    completion.resolve();
    await new Promise(resolve => setTimeout(resolve, 0));
    const replies = second.sent.map(raw => JSON.parse(raw).msg).filter(msg => msg.target === 42);
    equal(replies.filter(msg => msg.status === 200).length, 1);
    equal(replies.find(msg => msg.status === 200).data, "saved");
    equal(calls, 1);
  } finally {
    completion.resolve();
    connection.close();
    mock.restore();
  }
});
