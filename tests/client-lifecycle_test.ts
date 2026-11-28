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

  open() { this.readyState = 1; this.onopen?.(); }
  close() { this.readyState = 3; this.onclose?.(); }
  send(text: string) { this.sent.push(text); }
}

function sockets() {
  const instances: TestSocket[] = [];
  const original = globalThis.WebSocket;
  const windowDescriptor = Object.getOwnPropertyDescriptor(globalThis, "window");
  if (!windowDescriptor) Object.defineProperty(globalThis, "window", { value: globalThis, configurable: true });
  class Socket extends TestSocket {
    constructor() { super(); instances.push(this); }
  }
  globalThis.WebSocket = Socket as unknown as typeof WebSocket;
  return {
    instances,
    restore() {
      globalThis.WebSocket = original;
      if (!windowDescriptor) Reflect.deleteProperty(globalThis, "window");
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
    mock.instances[1].open();
    await latest;
    mock.instances[0].close();
    equal(client.getURL(), "ws://two.invalid");
    // A transport opening by itself does not complete the client handshake.
    equal(client.isConnected(), false);
    mock.instances[1].close();
    const pending = client.on("/items", () => {});
    client.close();
    await rejects(pending, /closed/);
    await new Promise((resolve) => setTimeout(resolve, 550));
    equal(mock.instances.length, 2);
  } finally {
    client.close();
    mock.restore();
  }
});

Deno.test("unexpected closure reconnects once and preserves queued route requests", async () => {
  const mock = sockets();
  const client = new Client("ws://one.invalid");
  try {
    const connecting = client.setUrl("ws://one.invalid");
    const first = mock.instances[0];
    first.open();
    await connecting;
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
