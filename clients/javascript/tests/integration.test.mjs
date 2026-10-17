// Run with npm test from clients/javascript.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { fileURLToPath } from 'node:url';
import { setTimeout as delay } from 'node:timers/promises';
import { Client } from 'neorest';
import WebSocket from 'ws';
globalThis.WebSocket = WebSocket;

import { server, until, examplePath } from './helpers.mjs';

for (const mode of ['http', 'websocket', 'auto']) {
  test(`JavaScript client → Rust (${mode})`, { timeout: 15000 }, async () => {
    const rust = await server();
    const a = new Client(rust.url, mode, { reconnect: false });
    const b = new Client(rust.url, mode, { reconnect: false });
    try {
      await Promise.all([a.connect(), b.connect()]);
      assert.equal((await a.get('/ping')).data, 'pong');
      assert.deepEqual((await a.post('/echo', { nested: ['✓', 7] })).data, { nested: ['✓', 7] });
      assert.deepEqual((await a.delete('/messages/4')).data, { deleted: '4' });
      const received = [];
      await a.subscribe('/messages', event => received.push(event));
      await b.post('/messages', { text: 'works' });
      await until(() => received.length === 1);
      assert.deepEqual(received[0].data, { text: 'works' });
      if (mode === 'auto') { await delay(150); assert.equal((await a.get('/ping')).data, 'pong'); }
    } finally { a.close(); b.close(); await rust.close(); }
  });
}

test('JavaScript auto client keeps HTTP fallback and handshake identity', { timeout: 15000 }, async () => {
  const rust = await server({ HTTP_ONLY: '1', REQUIRE_AUTH: '1' });
  const client = new Client(rust.url, 'auto', { reconnect: false, headers: { 'x-user': 'alice' } });
  client.conn.transport.setAuthentication({ Cookie: 'alice' });
  try {
    await client.connect();
    assert.deepEqual((await client.get('/users/alice')).data.identity, { id: 'alice' });
    await client.subscribe('/users/alice/events', () => {});
    await assert.rejects(() => client.subscribe('/users/bob/events', () => {}));
  } finally { client.close(); await rust.close(); }
});

test('JavaScript live client exchanges real WebRTC data and audio with Rust', { timeout: 30000 }, async () => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('./live-worker.mjs', import.meta.url))], { stdio: ['ignore', 'pipe', 'pipe'] });
  let output = ''; child.stdout.on('data', chunk => { output += chunk; }); child.stderr.on('data', chunk => { output += chunk; });
  const [code, signal] = await once(child, 'exit');
  assert.equal(code, 0, `WebRTC worker failed (${signal}): ${output}`);
});

test('native Rust example exchanges requests and events with the Rust server', { timeout: 15000 }, async () => {
  const rust = await server();
  const child = spawn(examplePath('client'), [], { env: { ...process.env, NEOREST_URL: rust.url }, stdio: ['ignore', 'pipe', 'pipe'] });
  let output = '';
  child.stdout.on('data', chunk => { output += chunk; });
  child.stderr.on('data', chunk => { output += chunk; });
  try {
    const [code] = await once(child, 'exit');
    assert.equal(code, 0, output);
    assert.match(output, /pong/);
    assert.match(output, /hello from Rust/);
  } finally { child.kill(); await rust.close(); }
});

for (const mode of ['http', 'websocket']) {
  test(`client timeout and queued mutation handling (${mode})`, { timeout: 15000 }, async () => {
    const rust = await server();
    const client = new Client(rust.url, mode, { reconnect: false, timeout: 50 });
    const states = [];
    const removeListener = client.onConnectionChange(state => states.push(state));
    try {
      // A write that expires before connect must never reach the server.
      assert.equal((await client.post('/counter')).status, 408);
      await client.connect();
      assert.equal((await client.post('/counter')).data, 1);
      const slow = await client.get('/slow');
      assert.equal(slow.status, 408);
      assert.match(slow.error, /timed out/);
      await delay(200); // Allow the server's in-flight handler to finish.
      assert.equal((await client.get('/ping')).data, 'pong');
      client.close();
      assert.deepEqual(states, [true, false]);
    } finally { removeListener(); client.close(); await rust.close(); }
  });
}

test('auto client keeps subscriptions when an upgraded socket falls back to HTTP', { timeout: 15000 }, async () => {
  const rust = await server();
  const client = new Client(rust.url, 'auto', { reconnect: false, timeout: 2000 });
  const publisher = new Client(rust.url, 'http', { reconnect: false });
  const received = [];
  try {
    await Promise.all([client.connect(), publisher.connect()]);
    await client.subscribe('/messages', event => received.push(event.data));
    const transport = client.conn.transport;
    await until(() => transport.getConnectionInfo().type === 'websocket');
    transport.ws.socket.close();
    await until(() => transport.getConnectionInfo().type === 'http');
    assert.equal((await client.get('/ping')).data, 'pong');
    await publisher.post('/messages', 'after fallback');
    await until(() => received.length === 1);
    assert.deepEqual(received, ['after fallback']);
    client.unsubscribe('/messages');
    // HTTP requests are ordered, so this response follows the unsubscribe.
    await client.get('/ping');
    await publisher.post('/messages', 'after unsubscribe');
    await delay(150);
    assert.deepEqual(received, ['after fallback']);
  } finally { client.close(); publisher.close(); await rust.close(); }
});
