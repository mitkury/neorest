import assert from 'node:assert/strict';
import { Client } from 'neorest';
import WebSocket from 'ws';
import { server, until } from './helpers.mjs';
globalThis.WebSocket = WebSocket;
async function smoke() {
  const { default: wrtc } = await import('@roamhq/wrtc');
  Object.assign(globalThis, { RTCPeerConnection: wrtc.RTCPeerConnection, RTCSessionDescription: wrtc.RTCSessionDescription,
    RTCIceCandidate: wrtc.RTCIceCandidate, MediaStream: wrtc.MediaStream });
  const rust = await server();
  const client = new Client(rust.url, 'websocket', { reconnect: false });
  const source = new wrtc.nonstandard.RTCAudioSource();
  const track = source.createTrack();
  let session; let timer; let sink; let samples = 0;
  try {
    await client.connect();
    session = await client.live('/live/echo', { stream: new wrtc.MediaStream([track]), receive: { audio: true }, data: { events: { ordered: true } } });
    session.onRemoteStream(stream => {
      if (sink) return;
      const audio = stream.getAudioTracks()[0];
      if (audio) { sink = new wrtc.nonstandard.RTCAudioSink(audio); sink.ondata = frame => { if (frame.samples.some(n => Math.abs(n) > 50)) samples += frame.samples.length; }; }
    });
    await until(() => session.state === 'connected', 15000);
    const channel = session.getDataChannel('events');
    await until(() => channel?.readyState === 'open');
    const echo = new Promise(resolve => channel.addEventListener('message', event => resolve(event.data), { once: true }));
    channel.send('hello through Rust WebRTC');
    assert.equal(Buffer.from(await echo).toString(), 'hello through Rust WebRTC');
    let offset = 0;
    timer = setInterval(() => {
      const pcm = Int16Array.from({ length: 480 }, () => Math.round(6000 * Math.sin(2 * Math.PI * 440 * offset++ / 48000)));
      source.onData({ samples: pcm, sampleRate: 48000, bitsPerSample: 16, channelCount: 1, numberOfFrames: 480 });
    }, 10);
    await until(() => samples > 4800, 10000);
    assert(samples > 4800, 'returned decoded audio must contain the tone');
    await session.leave();
    assert.equal(session.state, 'closed');
  } finally { clearInterval(timer); sink?.stop(); track.stop(); await session?.leave(); client.close(); await rust.close(); }
}
// wrtc can race native destructors during process teardown.
// Exit only after all assertions and cleanup complete; failures exit nonzero.
try { await smoke(); process.exit(0); } catch (error) { console.error(error); process.exit(1); }
