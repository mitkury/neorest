import { spawn, execFileSync } from 'node:child_process';
import { once } from 'node:events';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { join } from 'node:path';
const root = fileURLToPath(new URL('../../../', import.meta.url));
const { target_directory } = JSON.parse(execFileSync('cargo', ['metadata', '--no-deps', '--format-version=1'], { cwd: root, encoding: 'utf8' }));
export const examplePath = name => join(target_directory, 'debug/examples', name + (process.platform === 'win32' ? '.exe' : ''));
export async function server(env = {}) {
  const child = spawn(examplePath('server'), [], { env: { ...process.env, PORT: '0', ...env }, stdio: ['ignore', 'pipe', 'pipe'] });
  let errors = ''; child.stderr.on('data', chunk => { errors += chunk; });
  const url = await Promise.race([
    once(child.stdout, 'data').then(([chunk]) => `http://${chunk.toString().trim()}`),
    once(child, 'exit').then(([code]) => { throw new Error(`Rust exited ${code}: ${errors}`); }),
    delay(10000, null, { ref: false }).then(() => { throw new Error('Server startup timeout'); }),
  ]);
  return { url, async close() { child.kill('SIGINT'); await once(child, 'exit'); } };
}
export async function until(predicate, ms = 10000) {
  const end = Date.now() + ms;
  while (!predicate()) { if (Date.now() > end) throw new Error('Condition timed out'); await delay(10); }
}
