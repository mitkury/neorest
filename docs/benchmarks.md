# Performance measurements

Measured on 2026-10-16. [Raw observations](../benchmarks/results.json) include
every repetition from the comparison made before removing the JavaScript server.
That server and comparison harness are no longer part of the repository. These
are historical local measurements of the two implementations,
not a guaranteed language speedup or a production capacity estimate.

## Result

The clearest improvement is lower process memory. WebSocket median throughput
was 1.28–1.48 times Node in this run. Plain HTTP was mixed: 1.31 times at one
connection and 0.90 times at 32 when comparing independent medians. The latter
does not establish an HTTP regression: Rust was faster in two of the three
paired repetitions, as detailed below. Fan-out was 1.11 times. There is no basis for
claiming that every endpoint becomes dramatically faster just by using Rust.

Throughput below is operations/second: median of three repetitions, with the
observed minimum–maximum in parentheses. Broadcast operations are publications,
each delivered to all 32 listeners.

| Workload | Node median (range) | Rust median (range) | Ratio of medians |
| --- | ---: | ---: | ---: |
| Plain HTTP, 1 connection | 13,510 (5,046–14,606) | 17,762 (6,267–18,090) | 1.31× |
| Plain HTTP, 32 connections | 31,655 (7,133–33,153) | 28,601 (8,573–37,106) | 0.90× |
| WebSocket, 1 connection | 17,196 (5,418–18,115) | 25,388 (5,885–25,650) | 1.48× |
| WebSocket, 32 connections | 48,228 (39,202–48,769) | 61,534 (24,471–72,238) | 1.28× |
| Broadcast to 32 subscribers | 3,210 (541–3,298) | 3,564 (685–3,642) | 1.11× |
| Existing JS HTTP client, 1 connection | 925 (506–1,112) | 9,820 (1,123–9,998) | 10.61× |

For plain HTTP at 32 connections, the Rust/Node throughput ratios within each
repetition were **1.12×, 1.20×, and 0.90×**. At one connection they were
**1.34×, 1.24×, and 1.22×**. Independent medians summarize each runtime separately
and can hide this variation; neither aggregation establishes a stable effect at
32 connections. These sequential pairs also do not control for changing host load.
No profiling has established a cause for the slower third repetition.

The host was busy: a late-run observation showed a one-minute load average of
7.23 and five-minute average of 10.59 on eight logical cores. No builds or tests
from this task ran during measurement. The broad ranges show substantial shared-host
noise; the ratios are provisional. Repeat on an idle deployment-sized machine
before choosing capacity targets. Three short samples are not confidence intervals.

## Latency and memory

Median of each repetition’s p95 latency and final server RSS:

| Workload | Node p95 (ms) | Rust p95 (ms) | Node RSS (MiB) | Rust RSS (MiB) |
| --- | ---: | ---: | ---: | ---: |
| Plain HTTP, 1 connection | 0.082 | 0.061 | 76.3 | 3.2 |
| Plain HTTP, 32 connections | 1.145 | 1.704 | 77.5 | 4.3 |
| WebSocket, 1 connection | 0.062 | 0.045 | 101.3 | 3.5 |
| WebSocket, 32 connections | 1.211 | 0.970 | 252.4 | 15.6 |
| Broadcast to 32 subscribers | 0.383 | 0.369 | 75.9 | 4.1 |
| Existing JS HTTP client, 1 connection | 2.124 | 0.121 | 86.1 | 3.7 |

At 500 idle WebSocket connections, median RSS was **76.0 MiB for Node** and
**10.3 MiB for Rust**. Before those connections it was 68.2 MiB and 2.4 MiB.
Thus most of the idle-memory advantage is process baseline; the added memory
for 500 idle connections was similar, about 7.7–7.9 MiB. Rust uses 4 KiB initial
WebSocket read buffers, which grow for larger messages, instead of the underlying
library’s eagerly allocated 128 KiB default.

RSS is a process snapshot, not peak usage or a heap profile. No garbage collection
was forced. Active-request memory also reflects different reply caches: Rust
retains up to 256 responses/4 MiB per connection, while JavaScript retains up to
1,000 received-message entries. These are implementation and policy differences,
not a pure measurement of language overhead.

## The HTTP fallback improvement

The real existing JavaScript HTTP client, including its held poll, had a median
of 925 operations/s against Node and 9,820 against Rust. This includes client
scheduling and transport design, not just server execution. Rust can return a
protocol response directly in the POST response without waiting for a poll.

A separate diagnostic sends protocol POSTs **without a concurrent poll**.
Node then takes about 53 ms p50 because its adapter waits a fixed 50 ms before
draining responses; Rust takes about 0.058 ms p50. That diagnostic is not the
normal client path and its roughly 520× throughput ratio is not a Rust speedup.
An existing Node client can receive a response through its poll before that POST
completes. Both measurements remain in the raw data so the distinction is visible.

## Method and reproduction

- Apple M2, eight logical cores, macOS/Darwin 25.5.0, arm64.
- Node v22.23.3; rustc 1.96.1 (31fca3adb 2026-06-26); Rust release build with thin LTO.
- One Rust Tokio worker and one Node process. No advantage from extra Rust workers.
- 1,019-byte JSON payload, fully parsed and checked on every response.
- Persistent HTTP connections; one outstanding request per connection.
- 400 ms warm-up then two seconds measured, three repetitions, runtime order alternated.
- Fresh server process per sample. Application/server protocol limits disabled.
- The JS-client workload resets its hard-coded 100/s outbound throttle for both backends.
- Broadcast latency includes receiving and validating every subscriber delivery, with
  event-driven completion rather than timer polling. No dropped events are counted as success.
- Raw WebSocket/HTTP workloads use the same Node driver for both servers. That driver
  and loopback networking may become the bottleneck.
- Core transports only: no TLS, database, authorization store, WAN, compression, or live media.

### Measuring the current Rust server

```sh
npm ci --prefix clients/javascript
npm run bench --prefix clients/javascript
# Optional longer samples after building:
BENCH_MS=10000 BENCH_RUNS=5 node clients/javascript/benchmarks/native.mjs
```

The client package contains the load generator; the measured server is Rust.
The runner writes `benchmarks/artifacts/native.json` and leaves the historical
comparison in `benchmarks/results.json` unchanged. Current runs measure only
Rust, using the same workloads, payload and validation. They cannot reproduce
the removed Node implementation's results. Do not compare new runs to that old
baseline as though they were measured under the same conditions.

The Rust library does not require Node at runtime or to run its Cargo tests.

Functional validation separately covers Rust HTTP/WS/QUIC, authentication and
revocation, duplicates, limits, cancellation, reconnect and shutdown; native WebRTC
data channels; two-peer room signaling; native and JavaScript clients against Rust;
and a real audio echo through the existing JS client. It does not establish
TURN interoperability, mobile/browser-device behavior, impaired-network audio quality,
or end-to-end WorldAgents performance.
