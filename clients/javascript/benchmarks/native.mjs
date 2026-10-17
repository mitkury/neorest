// Rust server measurements using a JavaScript load generator; see docs/benchmarks.md.
import { spawn, execFileSync } from 'node:child_process';
import { once } from 'node:events';
import { randomUUID } from 'node:crypto';
import { request, Agent } from 'node:http';
import { performance } from 'node:perf_hooks';
import { setTimeout as delay } from 'node:timers/promises';
import { mkdir, writeFile } from 'node:fs/promises';
import os from 'node:os';
import assert from 'node:assert/strict';
import WebSocket from 'ws';
import { Client } from 'neorest';
const duration = Number(process.env.BENCH_MS || 2000);
const repetitions = Number(process.env.BENCH_RUNS || 3);
const payload = { text: 'x'.repeat(1000), seq: 7 };
const body = JSON.stringify(payload);

import { fileURLToPath } from 'node:url';
import { join } from 'node:path';
const root = fileURLToPath(new URL('../../../', import.meta.url));
const { target_directory } = JSON.parse(execFileSync('cargo', ['metadata', '--no-deps', '--format-version=1'], { cwd: root, encoding: 'utf8' }));
async function start() {
  const child = spawn(join(target_directory, 'release/examples/server'), [], { env: { ...process.env, PORT: '0', BENCHMARK: '1', TOKIO_WORKER_THREADS: '1' }, stdio: ['ignore', 'pipe', 'inherit'] });
  const [chunk] = await Promise.race([once(child.stdout, 'data'), once(child, 'exit').then(() => { throw new Error('Server exited'); })]);
  const base = `http://${chunk.toString().trim().split('\n').at(-1)}`;
  return { child, base, async close() { child.kill('SIGINT'); await once(child, 'exit'); } };
}
function rss(pid) { return Number(execFileSync('ps', ['-o', 'rss=', '-p', String(pid)], { encoding: 'utf8' }).trim()) / 1024; }
function httpCall(base, path, data, agent) {
  return new Promise((resolve, reject) => {
    const req = request(new URL(path, base), { method: 'POST', agent, headers: { 'content-type': 'application/json', 'content-length': Buffer.byteLength(data) } }, res => {
      let body = ''; res.on('data', chunk => { body += chunk; }); res.on('end', () => {
        try { assert.equal(res.statusCode, 200); resolve(JSON.parse(body)); } catch (err) { reject(err); }
      });
    });
    req.setTimeout(10000, () => req.destroy(new Error('Request timed out'))); req.on('error', reject); req.end(data);
  });
}
async function wsClient(base) {
  const socket = new WebSocket(`${base.replace('http', 'ws')}/.neorest?secret=${randomUUID()}`);
  await once(socket, 'open');
  let next = 0; const waiting = new Map(); const events = []; const receivers = [];
  socket.on('message', text => {
    const { msg } = JSON.parse(text);
    if (msg.type === 'res') { const pending = waiting.get(msg.target); if (pending) { waiting.delete(msg.target); pending(msg); } }
    else { const receiver = receivers.shift(); if (receiver) receiver(msg); else events.push(msg); }
  });
  return { socket, events, receive() { return events.length ? Promise.resolve(events.shift()) : new Promise(resolve => receivers.push(resolve)); }, send(msg) { return new Promise(resolve => { const id = next++; waiting.set(id, resolve); socket.send(JSON.stringify({ id, msg })); }); } };
}
async function runWorkers(operations, ms) {
  const latencies = []; let count = 0; const started = performance.now();
  await Promise.all(operations.map(async operation => {
    while (performance.now() - started < ms) { const begin = performance.now(); await operation(); latencies.push(performance.now() - begin); count++; }
  }));
  const elapsed = performance.now() - started;
  latencies.sort((a, b) => a - b);
  return { operations: count, seconds: elapsed / 1000, perSecond: count / elapsed * 1000,
    p50Ms: latencies[Math.floor(latencies.length * .50)], p95Ms: latencies[Math.floor(latencies.length * .95)] };
}
async function measure(workload, concurrency) {
  const server = await start();
  const agent = new Agent({ keepAlive: true, maxSockets: concurrency });
  const sockets = [];
  let httpClient;
  const watchdog = setTimeout(() => { console.error('Benchmark workload timed out'); server.child.kill('SIGKILL'); process.exit(1); }, 60000);
  try {
    let operations;
    if (workload === 'http') {
      operations = Array.from({ length: concurrency }, () => async () => { assert.deepEqual(await httpCall(server.base, '/echo', body, agent), payload); });
    } else if (workload === 'websocket') {
      for (let i = 0; i < concurrency; i++) sockets.push(await wsClient(server.base));
      operations = sockets.map(client => async () => {
        const response = await client.send({ type: 'route', verb: 'POST', route: '/echo', data: payload });
        assert.equal(response.status, 200); assert.deepEqual(response.data, payload);
      });
    } else if (workload === 'http-fallback-client') {
      httpClient = new Client(server.base, 'http', { reconnect: false, timeout: 10000 });
      await httpClient.connect();
      // Reset the client's 100/s outbound throttle to measure server capacity.
      operations = [async () => { httpClient.conn.messagesSentInASecond = 0; const response = await httpClient.post('/echo', payload); assert.equal(response.error, undefined); assert.deepEqual(response.data, payload); }];
    } else if (workload === 'held-http-request') {
      const secret = randomUUID(); const bootstrap = await fetch(`${server.base}/.neorest?secret=${secret}`).then(r => r.json()); let id = 0;
      operations = [async () => {
        const result = await httpCall(server.base, `/.neorest?secret=${secret}&clientId=${bootstrap.clientId}`, JSON.stringify({ id: id++, msg: { type: 'route', verb: 'POST', route: '/echo', data: payload } }), agent);
        const response = Array.isArray(result) ? result.find(x => x.msg.type === 'res').msg : result.msg;
        assert.equal(response.status, 200); assert.deepEqual(response.data, payload);
      }];
    } else if (workload === 'fanout') {
      for (let i = 0; i < concurrency; i++) { const client = await wsClient(server.base); sockets.push(client); assert.equal((await client.send({ type: 'on', route: '/messages' })).status, 200); }
      operations = [async () => {
        const received = Promise.all(sockets.map(client => client.receive()));
        assert.deepEqual(await httpCall(server.base, '/messages', body, agent), payload);
        const messages = await received;
        for (const message of messages) assert.deepEqual(message.data, payload);
      }];
    } else if (workload === 'idle') {
      const beforeMiB = rss(server.child.pid);
      for (let i = 0; i < concurrency; i++) sockets.push(await wsClient(server.base));
      await delay(250);
      return { beforeMiB, afterMiB: rss(server.child.pid), connections: concurrency };
    }
    await runWorkers(operations, 400);
    const result = await runWorkers(operations, duration);
    return { ...result, rssMiB: rss(server.child.pid), ...(workload === 'fanout' ? { deliveriesPerSecond: result.perSecond * concurrency } : {}) };
  } finally { clearTimeout(watchdog); httpClient?.close(); sockets.forEach(c => c.socket.terminate()); agent.destroy(); await server.close(); }
}
const report = { measuredAt: new Date().toISOString(), node: process.version, rust: execFileSync('rustc', ['--version'], { encoding: 'utf8' }).trim(),
  platform: `${os.platform()} ${os.release()} ${os.arch()}`, cpu: os.cpus()[0].model, logicalCores: os.cpus().length,
  rustWorkers: 1, payloadBytes: Buffer.byteLength(body), durationMs: duration, repetitions, samples: [] };
const workloads = [['http', 1], ['http', 32], ['websocket', 1], ['websocket', 32], ['held-http-request', 1], ['http-fallback-client', 1], ['fanout', 32], ['idle', 500]];
for (let run = 0; run < repetitions; run++) {
  for (const [workload, concurrency] of workloads) {
    const sample = { run: run + 1, workload, concurrency, runtime: 'rust', ...await measure(workload, concurrency) };
    report.samples.push(sample); console.log(JSON.stringify(sample));
  }
}
const output = join(root, 'benchmarks/artifacts');
await mkdir(output, { recursive: true });
await writeFile(join(output, 'native.json'), `${JSON.stringify(report, null, 2)}\n`);
