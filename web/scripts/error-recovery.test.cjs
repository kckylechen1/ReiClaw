const assert = require('node:assert/strict');
const { beforeEach, test } = require('node:test');
const React = require('react');
const { dom, createRoot, jiti } = require('./dom-harness.cjs')();

// Provide matchMedia + sessionStorage for components that inspect them.
if (!dom.window.matchMedia) {
  dom.window.matchMedia = () => ({
    matches: false,
    media: '',
    addEventListener() {},
    removeEventListener() {},
  });
}
Object.assign(globalThis, {
  sessionStorage: dom.window.sessionStorage,
});

const { MemoryRouter } = require('react-router-dom');
const { ErrorState } = jiti('../src/components/ui/ErrorState.tsx');
const { ErrorBoundary } = jiti('../src/App.tsx');
const { AuthProvider, useAuth } = jiti('../src/hooks/useAuth.ts');
const auth = jiti('../src/lib/auth.ts');
const AgentsList = jiti('../src/pages/AgentsList.tsx').default;
const Pairing = jiti('../src/pages/Pairing.tsx').default;
const Cron = jiti('../src/pages/Cron.tsx').default;

const act = (action) =>
  React.act(async () => {
    await action();
    await new Promise((resolve) => setImmediate(resolve));
  });

async function mount(element, run) {
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(() => {
    root.render(element);
  });
  try {
    await run(container);
  } finally {
    await act(() => {
      root.unmount();
    });
    container.remove();
  }
}

beforeEach(() => {
  auth.clearToken();
  dom.window.sessionStorage.clear();
});

test('ErrorState renders accessible banner and panel variants with Retry and Dismiss', async () => {
  let retried = 0;
  let dismissed = 0;
  await mount(
    React.createElement(ErrorState, {
      variant: 'banner',
      title: 'Gateway warning',
      message: 'Failed to refresh status',
      onRetry: () => { retried += 1; },
      retryLabel: 'Retry now',
      onDismiss: () => { dismissed += 1; },
    }),
    async (container) => {
      const alert = container.querySelector('[role="alert"]');
      assert.ok(alert, 'banner should have role=alert');
      assert.match(alert.textContent, /Gateway warning/);
      assert.match(alert.textContent, /Failed to refresh status/);

      const retryBtn = [...alert.querySelectorAll('button')].find((b) =>
        b.textContent.includes('Retry now'),
      );
      assert.ok(retryBtn, 'Retry button should render');
      await act(() => retryBtn.click());
      assert.equal(retried, 1);

      const dismissBtn = alert.querySelector('button[aria-label]');
      assert.ok(dismissBtn, 'Dismiss button should render');
      await act(() => dismissBtn.click());
      assert.equal(dismissed, 1);
    },
  );

  await mount(
    React.createElement(ErrorState, {
      variant: 'panel',
      title: 'Load failed',
      message: 'Connection refused',
      onRetry: () => { retried += 1; },
      retrying: true,
    }),
    async (container) => {
      const alert = container.querySelector('[role="alert"]');
      assert.ok(alert, 'panel should have role=alert');
      const retryBtn = alert.querySelector('button');
      assert.ok(retryBtn.disabled, 'Retry button should be disabled while retrying');
    },
  );
});

test('ErrorBoundary shows operator recovery card with collapsed details and recovers on Try again', async () => {
  let shouldThrow = true;
  function FlakyShell() {
    if (shouldThrow) throw new Error('Simulated shell render crash');
    return React.createElement('div', { 'data-testid': 'recovered' }, 'Shell OK');
  }

  const origError = console.error;
  console.error = () => {};
  try {
    await mount(
      React.createElement(
        ErrorBoundary,
        { level: 'root' },
        React.createElement(FlakyShell),
      ),
      async (container) => {
        const alert = container.querySelector('[role="alert"]');
        assert.ok(alert, 'ErrorBoundary fallback should have role=alert');
        assert.match(alert.textContent, /ReiClaw ran into an unexpected problem/);
        assert.doesNotMatch(alert.textContent, /Check the browser console/);

        const buttons = [...alert.querySelectorAll('button')].map((b) =>
          b.textContent.trim(),
        );
        assert.ok(buttons.includes('Try again'));
        assert.ok(buttons.includes('Reload page'));
        assert.ok(buttons.includes('Go to Dashboard'));

        const details = alert.querySelector('details');
        assert.ok(details, 'technical details should be in a details block');
        assert.equal(details.open, false, 'technical details should be collapsed by default');
        assert.match(details.textContent, /Simulated shell render crash/);

        shouldThrow = false;
        const tryAgainBtn = [...alert.querySelectorAll('button')].find(
          (b) => b.textContent.trim() === 'Try again',
        );
        await act(() => tryAgainBtn.click());
        assert.ok(container.querySelector('[data-testid="recovered"]'));
      },
    );
  } finally {
    console.error = origError;
  }
});

test('useAuth sets connectionError when /health fails on standard web client and recovers on retry', async () => {
  let failHealth = true;
  globalThis.fetch = async (url) => {
    if (String(url).endsWith('/health')) {
      if (failHealth) throw new Error('Network down');
      return Response.json({ status: 'ok', require_pairing: false });
    }
    return new Response(null, { status: 404 });
  };

  let latestAuth;
  function Probe() {
    latestAuth = useAuth();
    return React.createElement(
      'div',
      null,
      latestAuth.connectionError ? `ERR:${latestAuth.connectionError}` : 'OK',
    );
  }

  await mount(
    React.createElement(AuthProvider, null, React.createElement(Probe)),
    async () => {
      assert.equal(latestAuth.loading, false);
      assert.ok(
        latestAuth.connectionError,
        'standard web client must set connectionError when /health fails',
      );
      assert.match(latestAuth.connectionError, /Cannot reach/);

      failHealth = false;
      await act(() => {
        latestAuth.retryConnection();
      });
      assert.equal(latestAuth.connectionError, null);
      assert.equal(latestAuth.isAuthenticated, true);
      assert.equal(latestAuth.requiresPairing, false);
    },
  );
});

test('AgentsList shows ErrorState with Retry instead of EmptyState when initial load fails', async () => {
  let fail = true;
  globalThis.fetch = async (url) => {
    if (fail) return new Response('gateway down', { status: 503 });
    if (String(url).includes('/api/config/map-keys')) {
      return Response.json({ keys: [] });
    }
    return Response.json([]);
  };

  await mount(
    React.createElement(MemoryRouter, null, React.createElement(AgentsList)),
    async (container) => {
      const alert = container.querySelector('[role="alert"]');
      assert.ok(alert, 'should render ErrorState alert on initial load failure');
      const retryBtn = alert.querySelector('button');
      assert.ok(retryBtn, 'should render Retry button');
      assert.doesNotMatch(
        container.textContent,
        /No agents yet|Create your first agent/i,
        'must not fall through to EmptyState on load failure',
      );

      fail = false;
      await act(() => retryBtn.click());
      assert.equal(container.querySelector('[role="alert"]'), null);
    },
  );
});

test('Pairing shows ErrorState with Retry instead of no_devices when initial load fails', async () => {
  let fail = true;
  globalThis.fetch = async (url) => {
    if (String(url).includes('/api/devices')) {
      if (fail) return new Response('gateway down', { status: 503 });
      return Response.json({ devices: [], current_device_id: null });
    }
    return new Response(null, { status: 404 });
  };

  await mount(React.createElement(Pairing), async (container) => {
    const alert = container.querySelector('[role="alert"]');
    assert.ok(alert, 'should render ErrorState alert on initial load failure');
    const retryBtn = alert.querySelector('button');
    assert.ok(retryBtn, 'should render Retry button');
    assert.doesNotMatch(container.textContent, /No paired devices/i);
    assert.doesNotMatch(container.textContent, /\(0\)/);

    fail = false;
    await act(() => retryBtn.click());
    assert.equal(container.querySelector('[role="alert"]'), null);
  });
});

test('Cron preserves loaded job list and shows dismissible banner when delete fails', async () => {
  globalThis.fetch = async (url, options = {}) => {
    const u = String(url);
    if (u.endsWith('/api/cron') && (!options.method || options.method === 'GET')) {
      return Response.json({
        jobs: [
          {
            id: 'job-1',
            name: 'Nightly backup',
            command: 'echo backup',
            expression: '0 2 * * *',
            schedule: { kind: 'cron', expr: '0 2 * * *' },
            enabled: true,
            next_run: '2026-12-31T02:00:00Z',
            last_run: null,
            last_status: null,
            job_type: 'shell',
          },
        ],
      });
    }
    if (u.endsWith('/api/cron/job-1') && options.method === 'DELETE') {
      return Response.json({ error: 'Delete rejected by daemon' }, { status: 500 });
    }
    if (u.endsWith('/api/cron/settings')) {
      return Response.json({ catch_up_on_startup: false });
    }
    return Response.json({ keys: [] });
  };

  await mount(React.createElement(Cron), async (container) => {
    assert.match(container.textContent, /Nightly backup/);

    // Click the delete trash button for job-1
    const deleteButtons = [...container.querySelectorAll('button')].filter(
      (b) => /delete/i.test(b.getAttribute('aria-label') || b.getAttribute('title') || b.textContent || ''),
    );
    assert.ok(deleteButtons.length > 0, 'should find delete button');
    await act(() => deleteButtons[0].click());

    // Confirm delete
    const confirmBtn = [...container.querySelectorAll('button')].find(
      (b) => /^(yes|confirm|delete)$/i.test(b.textContent.trim()),
    );
    assert.ok(confirmBtn, 'should find confirm delete button');
    await act(() => confirmBtn.click());

    // Loaded job list must remain visible, and an inline dismissible error banner must appear
    assert.match(container.textContent, /Nightly backup/);
    const alert = container.querySelector('[role="alert"]');
    assert.ok(alert, 'should render inline action error banner');
    const dismissBtn = alert.querySelector('button[aria-label]');
    assert.ok(dismissBtn, 'action error banner should be dismissible');
    await act(() => dismissBtn.click());
    assert.equal(container.querySelector('[role="alert"]'), null);
  });
});
