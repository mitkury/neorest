import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createRequire } from 'node:module';

test('ESM, CommonJS and browser entrypoints expose the client without a server runtime', async () => {
  const require = createRequire(import.meta.url);
  for (const sdk of [await import('neorest'), await import('neorest/browser'), require('neorest'), require('neorest/browser')]) {
    assert.equal(typeof sdk.Client, 'function');
    assert.equal(typeof sdk.LiveSession, 'function');
    assert.equal(typeof sdk.WebTransportTransport, 'function');
    assert.equal(sdk.Router, undefined);
    assert.equal(sdk.NodeRouter, undefined);
  }
  for (const path of ['neorest/node', 'neorest/core']) {
    await assert.rejects(import(path), { code: 'ERR_PACKAGE_PATH_NOT_EXPORTED' });
    assert.throws(() => require(path), { code: 'ERR_PACKAGE_PATH_NOT_EXPORTED' });
  }
});
