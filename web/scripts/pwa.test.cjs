const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { test } = require('node:test');
const { runInNewContext } = require('node:vm');

const asset = (name) => readFileSync(join(__dirname, '..', 'public', name));
const manifest = JSON.parse(asset('manifest.webmanifest'));
const origin = 'https://gateway.example';

test('installed launch stays inside both root and prefixed deployments', () => {
  assert.equal(manifest.display, 'standalone');
  for (const root of [origin + '/', origin + '/controller/']) {
    const url = root + '_app/manifest.webmanifest';
    assert.equal(new URL(manifest.start_url, url).href, root + 'agent');
    assert.equal(new URL(manifest.scope, url).href, root);
    for (const size of [192, 512]) {
      const icon = manifest.icons.find(
        (i) => i.sizes === size + 'x' + size && !i.purpose,
      );
      assert.ok(new URL(icon.src, url).href.startsWith(root + '_app/'));
      const png = asset(icon.src);
      assert.equal(png.toString('ascii', 1, 4), 'PNG');
      assert.equal(png.readUInt32BE(16), size);
      assert.equal(png.readUInt32BE(20), size);
    }
  }
});

function worker(fetch) {
  const scope = origin + '/controller/';
  let listener;
  const self = {
    registration: { scope },
    addEventListener(event, fn) {
      assert.equal(event, 'fetch');
      listener = fn;
    },
  };
  runInNewContext(asset('sw.js').toString(), { self, URL, Response, fetch });
  return (path, overrides = {}) => {
    let response;
    listener({
      request: {
        url: new URL(path, scope).href,
        method: 'GET',
        mode: 'navigate',
        ...overrides,
      },
      respondWith(value) {
        response = value;
      },
    });
    return response;
  };
}

test('the offline screen never handles APIs, writes, other origins or other apps', () => {
  const request = worker(() => assert.fail('unexpected intercepted fetch'));
  for (const path of [
    'api/events',
    'api/pair',
    'api/sessions',
    'pair/code',
    'health',
    'ws/chat',
    '_app/asset.js',
    'review',
    '/controller2/agent',
    'https://other.example/controller/agent',
  ]) {
    assert.equal(request(path), undefined);
  }
  assert.equal(request('agent', { method: 'POST' }), undefined);
  assert.equal(request('agent', { mode: 'cors' }), undefined);
});

test('navigation preserves HTTP errors and reveals no chat data when offline', async () => {
  for (const status of [200, 401, 403, 503]) {
    const live = new Response('server', { status });
    assert.equal(await worker(async () => live)('agent/rei'), live);
  }
  const offline = worker(async () => {
    throw new Error('network unavailable');
  });
  for (const path of [
    '',
    'agent',
    'agents',
    'pairing',
    'agent/private-name?draft=private-text',
  ]) {
    const response = await offline(path);
    assert.equal(response.status, 503);
    assert.equal(response.headers.get('cache-control'), 'no-store');
    const html = await response.text();
    assert.match(html, /Try again/);
    assert.doesNotMatch(html, /private-name|private-text/);
  }
});
