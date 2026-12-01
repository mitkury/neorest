import { HttpStrategy } from "../src/communicationStrategies/HttpStrategy.ts";

for (const result of ["message", "failure"]) {
  Deno.test(`a late poll ${result} belongs to its original connection`, async () => {
    const strategy = new HttpStrategy("https://unused.invalid");
    const started = Promise.withResolvers<void>();
    const pending = Promise.withResolvers<Response>();
    const originalFetch = globalThis.fetch;
    globalThis.fetch = () => {
      started.resolve();
      return pending.promise;
    };
    let opens = 0;
    let closes = 0;
    let messages = 0;
    strategy.onOpen(() => opens++);
    strategy.onClose(() => closes++);
    strategy.onMessage(() => messages++);
    try {
      await strategy.connect();
      await strategy.connect();
      await started.promise;
      strategy.disconnect();
      await strategy.connect();
      if (result === "message") pending.resolve(Response.json({}));
      else pending.reject(new Error("old request failed"));
      await new Promise((resolve) => setTimeout(resolve, 0));
      if (!strategy.isConnected() || messages !== 0 || opens !== 2 || closes !== 1) {
        throw new Error(`Unexpected poll lifecycle: connected=${strategy.isConnected()}, messages=${messages}, opens=${opens}, closes=${closes}`);
      }
    } finally {
      strategy.disconnect();
      globalThis.fetch = originalFetch;
    }
  });
}

Deno.test("a slow poll stays single-flight and disconnect aborts it", async () => {
  const strategy = new HttpStrategy("https://unused.invalid");
  const originalFetch = globalThis.fetch;
  const started = Promise.withResolvers<AbortSignal>();
  let requests = 0;
  globalThis.fetch = (_url, options) => {
    requests++;
    const signal = options!.signal!;
    started.resolve(signal);
    return new Promise((_resolve, reject) => {
      signal.addEventListener("abort", () => reject(signal.reason), { once: true });
    });
  };
  try {
    await strategy.connect();
    const signal = await started.promise;
    await new Promise(resolve => setTimeout(resolve, 1100));
    if (requests !== 1) throw new Error(`Started ${requests} overlapping polls`);
    strategy.disconnect();
    if (!signal.aborted) throw new Error("Poll survived disconnect");
  } finally {
    strategy.disconnect();
    globalThis.fetch = originalFetch;
  }
});

Deno.test("HTTP waits for an earlier write before sending the next one", async () => {
  const strategy = new HttpStrategy("https://unused.invalid");
  const originalFetch = globalThis.fetch;
  const firstResponse = Promise.withResolvers<Response>();
  const sent: number[] = [];
  globalThis.fetch = (_url, options) => {
    sent.push(JSON.parse(String(options?.body)).id);
    return sent.length === 1 ? firstResponse.promise : Promise.resolve(new Response());
  };
  try {
    await strategy.connect();
    const first = strategy.send({ id: 1, msg: { type: "route" } });
    const next = strategy.send({ id: 2, msg: { type: "route" } });
    await Promise.resolve();
    if (sent.join() !== "1") throw new Error(`Concurrent writes: ${sent}`);
    firstResponse.resolve(new Response());
    await Promise.all([first, next]);
    if (sent.join() !== "1,2") throw new Error(`Unexpected write order: ${sent}`);
  } finally {
    strategy.disconnect();
    globalThis.fetch = originalFetch;
  }
});
