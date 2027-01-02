const assert = require('node:assert/strict');
const { beforeEach, test } = require('node:test');
const React = require('react');
const { dom, createRoot, jiti } = require('./dom-harness.cjs')();
const Dialog = jiti('../src/components/OwnerKeyDialog.tsx').default;
const auth = jiti('../src/lib/auth.ts');
const { apiFetch, getMapKeys } = jiti('../src/lib/api.ts');
const { reviewFetch } = jiti('../src/lib/review.ts');

// jsdom has no modal support.
dom.window.HTMLDialogElement.prototype.showModal = function showModal() {
  this.open = true;
};

const refusal = () =>
  Response.json(
    { code: 'owner_key_required', message: 'Needs the key.' },
    { status: 403 },
  );
const act = (action) =>
  React.act(async () => {
    action();
    await new Promise((resolve) => setImmediate(resolve));
  });
const type = (value) =>
  act(() => {
    const input = document.querySelector('dialog input');
    Object.getOwnPropertyDescriptor(
      window.HTMLInputElement.prototype,
      'value',
    ).set.call(input, value);
    input.dispatchEvent(new window.Event('input', { bubbles: true }));
  });
const click = (label) =>
  act(() => {
    const button = [...document.querySelectorAll('dialog button')].find(
      (node) => node.textContent === label,
    );
    assert.ok(button && !button.disabled, label);
    button.click();
  });
const save = () =>
  apiFetch('/api/config/prop', { method: 'PUT', body: '{"value":1}' });

let calls;
let signedOut;
window.addEventListener('reiclaw-unauthorized', () => {
  signedOut = true;
});
beforeEach(() => {
  calls = [];
  signedOut = false;
  auth.clearToken();
  auth.setToken('login');
  // The gateway knows two credentials: `login` and `owner`.
  globalThis.fetch = async (_url, options) => {
    const token = new Headers(options.headers)
      .get('Authorization')
      .replace('Bearer ', '');
    calls.push({ token, body: options.body });
    if (token === 'owner') return Response.json({ saved: true });
    if (token !== 'login') return new Response(null, { status: 401 });
    return refusal();
  };
});

async function mounted(run) {
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(() => root.render(React.createElement(Dialog)));
  try {
    await run();
  } finally {
    await act(() => root.unmount());
    container.remove();
  }
}

test('a change asks once, sends the same request with the key and never stores it', () =>
  mounted(async () => {
    let saves;
    await act(() => {
      saves = Promise.all([save(), save()]);
    });
    assert.equal(document.querySelectorAll('dialog').length, 1);
    await type('owner');
    await click('Continue');
    assert.deepEqual(await saves, [{ saved: true }, { saved: true }]);
    assert.deepEqual(
      calls.map((call) => call.token),
      ['login', 'login', 'owner', 'owner'],
    );
    assert.ok(calls.every((call) => call.body === '{"value":1}'));
    assert.equal(document.querySelector('dialog'), null);

    await save();
    assert.equal(document.querySelector('dialog'), null);
    assert.doesNotMatch(
      JSON.stringify([{ ...localStorage }, { ...dom.window.sessionStorage }]),
      /owner/,
    );
    auth.clearToken();
    assert.equal(auth.getOwnerKey(), null);
  }));

test('a wrong key is asked for again and does not sign the login out', () =>
  mounted(async () => {
    let saved;
    await act(() => {
      saved = save();
    });
    // An unknown key, then the ordinary login typed by mistake.
    for (const wrong of ['typo', 'login']) {
      await type(wrong);
      await click('Continue');
      assert.match(
        document.querySelector('dialog [role=alert]').textContent,
        /not accepted/,
      );
      assert.equal(document.querySelector('dialog input').value, '');
    }
    await type('owner');
    await click('Continue');
    assert.deepEqual(await saved, { saved: true });
    assert.equal(signedOut, false);
    assert.equal(auth.getToken(), 'login');
  }));

test('backing out changes nothing and says so', () =>
  mounted(async () => {
    let failure;
    await act(() => {
      save().catch((error) => {
        failure = error;
      });
    });
    await click('Cancel');
    assert.match(failure.message, /nothing was changed/);
    assert.deepEqual(
      calls.map((call) => call.token),
      ['login'],
    );
  }));

test('owner records use the key, and a stale key falls back to asking', async () => {
  auth.setOwnerKey('owner');
  assert.deepEqual(await reviewFetch('/api/review/inbox'), { saved: true });
  await assert.rejects(getMapKeys('agents', reviewFetch), { status: 403 });
  assert.deepEqual(
    calls.map((call) => call.token),
    ['owner', 'login'],
  );
  auth.setOwnerKey('stale');
  await assert.rejects(reviewFetch('/api/review/inbox'), { status: 403 });
  assert.equal(auth.getOwnerKey(), null);
  assert.equal(auth.getToken(), 'login');
});

test('Review uses the paired login for aliases and the owner key for the main inbox', async () => {
  const { MemoryRouter } = require('react-router-dom');
  const { AuthProvider } = jiti('../src/hooks/useAuth.ts');
  const Review = jiti('../src/pages/Review.tsx').default;
  auth.setOwnerKey('owner');
  globalThis.fetch = async (path, options) => {
    const url = new URL(path, window.location.origin);
    const token = new Headers(options.headers).get('Authorization');
    calls.push({ path, token });
    if (url.pathname === '/api/config/map-keys')
      return Response.json({ path: 'agents', keys: ['nova', 'main'] });
    if (url.pathname === '/api/review/inbox')
      return Response.json({ items: [], next_offset: null });
    if (url.pathname === '/api/user-model/heads')
      return Response.json({ heads: [] });
    return Response.json({});
  };
  const container = document.createElement('div');
  const root = createRoot(container);
  try {
    await act(() =>
      root.render(
        React.createElement(
          MemoryRouter,
          { initialEntries: ['/review'] },
          React.createElement(AuthProvider, null, React.createElement(Review)),
        ),
      ),
    );
    assert.equal(container.querySelector('select').value, 'main');
    assert.ok(
      calls.some((call) => call.path === '/api/config/map-keys?path=agents'),
    );
    assert.ok(
      calls.some(
        (call) =>
          call.path.startsWith('/api/review/inbox?') &&
          call.path.includes('agent=main'),
      ),
    );
    for (const { path, token } of calls) {
      assert.equal(
        token,
        path.startsWith('/api/config/') ? 'Bearer login' : 'Bearer owner',
        path,
      );
    }
  } finally {
    await act(() => root.unmount());
  }
});
