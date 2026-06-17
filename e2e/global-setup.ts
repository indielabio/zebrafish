// Spawn one zebrafish binary against an ephemeral world on a random port, wait
// for its `listening on http://…` line (the same contract as
// `crates/test-support/src/spawn.rs`), and record the resolved URL for the test
// workers. The returned function is Playwright's teardown — it kills the child.

import { spawn } from 'node:child_process';
import { rmSync, writeFileSync } from 'node:fs';

import { binPath, stateFile } from './lib/server';

export default async function globalSetup() {
  const bin = binPath();
  const child = spawn(bin, ['--ephemeral', '--port', '0', '--host', '127.0.0.1'], {
    env: { ...process.env, ZEBRAFISH_SEED: '42' },
    stdio: ['ignore', 'ignore', 'pipe'],
  });

  const url = await new Promise<string>((resolvePromise, rejectPromise) => {
    const timeout = setTimeout(
      () => rejectPromise(new Error('zebrafish did not print its address within 30s')),
      30_000,
    );
    let buffer = '';
    child.stderr!.on('data', (chunk: Buffer) => {
      buffer += chunk.toString();
      const match = buffer.match(/listening on (http:\/\/\S+)/);
      if (match) {
        clearTimeout(timeout);
        resolvePromise(match[1]);
      }
    });
    child.on('exit', (code) => {
      clearTimeout(timeout);
      rejectPromise(new Error(`zebrafish exited before listening (code ${code})`));
    });
    child.on('error', (err) => {
      clearTimeout(timeout);
      rejectPromise(new Error(`failed to spawn ${bin}: ${err.message}`));
    });
  });

  writeFileSync(stateFile, JSON.stringify({ url, pid: child.pid }));

  return async () => {
    child.kill('SIGTERM');
    rmSync(stateFile, { force: true });
  };
}
