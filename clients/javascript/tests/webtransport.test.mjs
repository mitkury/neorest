import assert from 'node:assert/strict';
import { test } from 'node:test';
import { WebTransportTransport } from 'neorest';

function frame(message) {
  const body = new TextEncoder().encode(JSON.stringify(message));
  const bytes = new Uint8Array(body.length + 4);
  new DataView(bytes.buffer).setUint32(0, body.length, false);
  bytes.set(body, 4);
  return bytes;
}

function sessionFixture(t, createStream) {
  const original = globalThis.WebTransport;
  let incoming;
  let openedUrl;
  const writes = [];
  const session = {
    ready: Promise.resolve(), closed: new Promise(() => {}), close() {},
    createBidirectionalStream: createStream ?? (async () => ({
      readable: new ReadableStream({ start(controller) { incoming = controller; } }),
      writable: new WritableStream({ write(bytes) { writes.push(bytes); } }),
    })),
  };
  globalThis.WebTransport = class { constructor(url) { openedUrl = new URL(url); return session; } };
  t.after(() => { globalThis.WebTransport = original; });
  return { session, writes, incoming: () => incoming, url: () => openedUrl };
}

test('browser WebTransport exchanges a ticket and handles fragmented/coalesced frames', { timeout: 5000 }, async t => {
  const fixture = sessionFixture(t);
  let handshake;
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    handshake = { url, options };
    return Response.json({ clientId: 'client-1', upgradeToken: 'ticket-1', webTransportUrl: 'https://api.example.com:4443/.neorest' });
  });
  const transport = new WebTransportTransport('https://api.example.com');
  t.after(() => transport.disconnect());
  transport.setConnectionSecret('secret-1');
  transport.setAuthentication({ 'X-Session': 'cookie-bridge' });
  const messages = [];
  const received = new Promise(resolve => transport.onMessage(message => {
    messages.push(message);
    if (messages.length === 2) resolve();
  }));
  await transport.connect();
  assert.equal(fixture.url().searchParams.get('upgradeToken'), 'ticket-1');
  assert.equal(fixture.url().searchParams.get('clientId'), 'client-1');
  assert.equal(fixture.url().searchParams.get('secret'), 'secret-1');
  assert.equal(handshake.options.credentials, 'same-origin');
  assert.equal(handshake.options.headers['X-Session'], 'cookie-bridge');
  const a = { id: 1, msg: { type: 'ping' } };
  const b = { id: 2, msg: { type: 'res', target: 1, status: 200, data: 'pong' } };
  const bytes = Buffer.concat([frame(a), frame(b)]);
  fixture.incoming().enqueue(bytes.subarray(0, 3));
  fixture.incoming().enqueue(bytes.subarray(3));
  await received;
  assert.deepEqual(messages, [a, b]);
  transport.send(a);
  await new Promise(setImmediate);
  assert.deepEqual(fixture.writes[0], frame(a));
});

test('browser WebTransport rejects oversized frames and closes on an oversized incoming header', { timeout: 5000 }, async t => {
  const fixture = sessionFixture(t);
  const transport = new WebTransportTransport('https://api.example.com', { maxFrameBytes: 64 });
  transport.setUpgradeInfo({ clientId: 'client', token: 'ticket', webTransportUrl: 'https://api.example.com' });
  t.after(() => transport.disconnect());
  const closed = new Promise(resolve => transport.onClose(resolve));
  await transport.connect();
  assert.throws(() => transport.send({ id: 1, msg: { type: 'route', data: 'x'.repeat(100) } }), /exceeds/);
  const header = new Uint8Array(4);
  new DataView(header.buffer).setUint32(0, 65, false);
  fixture.incoming().enqueue(header);
  await closed;
  assert.equal(transport.isConnected(), false);
});

test('browser WebTransport times out if its outgoing stream never opens', { timeout: 5000 }, async t => {
  sessionFixture(t, () => new Promise(() => {}));
  const transport = new WebTransportTransport('https://api.example.com', { streamTimeoutMs: 20 });
  transport.setUpgradeInfo({ clientId: 'client', token: 'ticket', webTransportUrl: 'https://api.example.com' });
  t.after(() => transport.disconnect());
  await assert.rejects(transport.connect(), /timed out/);
  assert.equal(transport.isConnected(), false);
});
