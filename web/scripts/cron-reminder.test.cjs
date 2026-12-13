const assert = require('node:assert/strict');
const { test } = require('node:test');
const path = require('node:path');
const { JSDOM } = require('jsdom');
const { createJiti } = require('jiti');
const React = require('react');
const dom = new JSDOM('<body></body>', { url: 'https://reiclaw.test', pretendToBeVisual: true });
Object.assign(globalThis, {
  window: dom.window, document: dom.window.document,
  localStorage: dom.window.localStorage, IS_REACT_ACT_ENVIRONMENT: true,
});
const { createRoot } = require('react-dom/client');
const jiti = createJiti(__filename, {
  jsx: { runtime: 'automatic' }, alias: { '@': path.resolve(__dirname, '../src') },
});
const Reminder = jiti('../src/components/CronReminder.tsx').default;
const scope = { bridge: 'local', recipient: 'phone', jobId: 'first' };
const item = {
  seq: 1, id: 'notice', recipient: 'phone', source_kind: 'cron', source_id: 'first',
  delivery_state: 'accepted', expires_at: Math.floor(Date.now() / 1000) + 3600, muted: false,
};
const visible = value => {
  Object.defineProperty(document, 'hidden', { value: !value, configurable: true });
  document.dispatchEvent(new window.Event('visibilitychange'));
};
const update = action => React.act(async () => {
  action();
  await new Promise(resolve => setImmediate(resolve));
});
const click = label => update(() => {
  const button = [...document.querySelectorAll('button')].find(node => node.textContent === label);
  assert.ok(button && !button.disabled, label);
  button.click();
});

test('only an open, visible job checks reminders and a denied replacement cannot display stale data', async () => {
  const calls = [];
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  const render = jobId => root.render(React.createElement(Reminder, { key: jobId, scope: { ...scope, jobId } }));
  localStorage.setItem('reiclaw_token', 'paired');
  let finish;
  globalThis.fetch = async (url, options) => {
    calls.push({ url, options });
    if (calls.length === 1) return new Promise(resolve => { finish = resolve; });
    return new Response(null, { status: 403 });
  };
  try {
    visible(false);
    await update(() => render('first'));
    assert.equal(calls.length, 0);
    await update(() => visible(true));
    assert.equal(calls.length, 1);
    await update(() => render('second'));
    assert.equal(calls[0].options.signal.aborted, true);
    await update(() => finish(Response.json({ items: [item], mutes: [] })));
    assert.match(container.textContent, /operator credential/);
    assert.doesNotMatch(container.textContent, /Snooze|Dismiss/);
    assert.equal(localStorage.getItem('reiclaw_token'), 'paired');
    await update(() => visible(true));
    assert.equal(calls.length, 2);
  } finally {
    await update(() => root.unmount());
    container.remove();
  }
});

test('dismiss requires confirmation and a lost response is retried with the same request', async () => {
  const writes = [];
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  localStorage.setItem('reiclaw_token', 'paired');
  globalThis.fetch = async (url, options) => {
    if (options.method === 'POST') {
      writes.push([url, options.body]);
      if (writes.length === 1) throw new TypeError('Lost receipt');
      return new Response(null, { status: 204 });
    }
    if (url.endsWith('/notice')) return Response.json({ ...item, delivery_state: 'dismissed' });
    return Response.json({ items: [item], mutes: [] });
  };
  try {
    await update(() => root.render(React.createElement(Reminder, { scope })));
    await click('Dismiss reminder');
    await click('Cancel');
    assert.equal(writes.length, 0);
    await click('Dismiss reminder');
    await click('Dismiss');
    assert.equal(writes.length, 1);
    await click('Retry action');
    assert.equal(writes.length, 2);
    assert.deepEqual(writes[0], writes[1]);
    assert.equal(JSON.parse(writes[0][1]).action, 'dismiss');
    assert.match(container.textContent, /Dismissed/);
    assert.doesNotMatch(container.textContent, /Snooze|Retry action/);
  } finally {
    await update(() => root.unmount());
    container.remove();
  }
});

for (const [action, label, status] of [
  ['mute', 'Mute job reminders', 400], // An older gateway rejects replay_only.
  ['unmute', 'Unmute job reminders', 409],
  ['snooze', 'Snooze 15 min', 204],
]) {
  test(`${action} retries only confirm the original receipt and refresh the current state (${status})`, async () => {
    const writes = [];
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    localStorage.setItem('reiclaw_token', 'paired');
    const initial = { ...item, muted: action === 'unmute' };
    const newer = { ...item, id: 'newer', seq: 2, muted: true };
    globalThis.fetch = async (url, options) => {
      if (options.method === 'POST') {
        writes.push({ url, body: JSON.parse(options.body) });
        if (writes.length === 1) throw new TypeError('Uncertain outcome');
        if (writes.length === 2) return new Response(null, { status: 503 });
        return new Response(null, { status: writes.length === 3 ? status : 204 });
      }
      if (url.endsWith('/newer')) return Response.json({ ...newer, muted: false });
      const receipt = writes.length ? newer : initial;
      return Response.json({ items: [receipt], mutes: receipt.muted ? [receipt] : [] });
    };
    try {
      await update(() => root.render(React.createElement(Reminder, { scope })));
      await click(label);
      await click('Retry action');
      await click('Retry action');
      assert.equal(writes.length, 3);
      const [original, retry, again] = writes;
      assert.equal(original.body.action, action);
      assert.equal('replay_only' in original.body, false);
      assert.deepEqual(retry, { url: original.url, body: { ...original.body, replay_only: true } });
      assert.deepEqual(again, retry);
      assert.doesNotMatch(container.textContent, /Retry action/);
      assert.match(container.textContent, /Job reminders are muted/);
      if (status !== 204) assert.doesNotMatch(container.textContent, /Reminder updated/);
      // Only a fresh decision may apply a change, using the current mute's candidate.
      await click('Unmute job reminders');
      assert.match(writes[3].url, /\/newer$/);
      assert.notEqual(writes[3].body.request_id, original.body.request_id);
      assert.equal('replay_only' in writes[3].body, false);
      assert.doesNotMatch(container.textContent, /Job reminders are muted|Could not check/);
    } finally {
      await update(() => root.unmount());
      container.remove();
    }
  });
}
