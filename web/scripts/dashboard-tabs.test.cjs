// Regression checks for Dashboard.tsx shared tab rendering helpers:
// ComponentHealthList, CostRollupList, TabLoadingState, and TabErrorState.
const assert = require('node:assert/strict');
const { test, after } = require('node:test');
const React = require('react');
const { act } = React;
const { dom, createRoot, jiti } = require('./dom-harness.cjs')('<div id="root"></div>');
const { MemoryRouter, Routes, Route, useLocation } = require('react-router-dom');
const Dashboard = jiti('../src/pages/Dashboard.tsx').default;
const { ConfigDraftProvider } = jiti('../src/lib/draftStore.tsx');

// Stub intervals so usePolling doesn't keep the event loop open.
const origSetInterval = window.setInterval;
const origClearInterval = window.clearInterval;
window.setInterval = () => 1;
window.clearInterval = () => {};

// Stub EventSource for useSSE inside ChannelsTab.
class StubEventSource {
  constructor() { this.readyState = 1; }
  addEventListener() {}
  removeEventListener() {}
  close() {}
}
globalThis.EventSource = StubEventSource;
window.EventSource = StubEventSource;

const LONG_ENTITY_ERROR =
  'agents.cronos.model_provider failed to resolve provider configuration: ' +
  'x'.repeat(80);
const PLAIN_LONG_ERROR = 'socket timeout while polling upstream health endpoint: ' + 'y'.repeat(90);

function makeStatus(components) {
  return {
    version: '0.9.0',
    model_provider: 'openai.main',
    model: 'gpt-4o',
    temperature: 0.7,
    uptime_seconds: 3660,
    gateway_port: 8080,
    locale: 'en',
    memory_backend: 'sqlite',
    paired: true,
    channels: { 'telegram.main': true },
    health: {
      pid: 1234,
      updated_at: '2026-01-01T10:00:00Z',
      uptime_seconds: 3660,
      components,
    },
  };
}

function makeCost() {
  return {
    session_cost_usd: 0.1234,
    daily_cost_usd: 1.5,
    monthly_cost_usd: 10.0,
    total_tokens: 15000,
    request_count: 12,
    by_agent: {
      low: {
        agent_alias: 'low',
        cost_usd: 0.25,
        total_tokens: 3000,
        input_tokens: 2000,
        output_tokens: 1000,
        cached_input_tokens: 0,
        request_count: 2,
      },
      high: {
        agent_alias: 'high',
        cost_usd: 1.25,
        total_tokens: 12000,
        input_tokens: 8000,
        output_tokens: 4000,
        cached_input_tokens: 1500,
        request_count: 10,
      },
    },
    by_model: {
      'gpt-4o-mini': {
        model: 'gpt-4o-mini',
        cost_usd: 0.15,
        total_tokens: 4000,
        input_tokens: 2500,
        output_tokens: 1500,
        cached_input_tokens: 0,
        request_count: 4,
      },
      'claude-sonnet': {
        model: 'claude-sonnet',
        cost_usd: 1.35,
        total_tokens: 11000,
        input_tokens: 7500,
        output_tokens: 3500,
        cached_input_tokens: 2200,
        request_count: 8,
      },
    },
  };
}

let currentLocation = '';
function LocationSpy() {
  const loc = useLocation();
  currentLocation = `${loc.pathname}${loc.search}`;
  return null;
}

async function flush() {
  await act(async () => {
    await new Promise((r) => setImmediate(r));
    await new Promise((r) => setImmediate(r));
  });
}

async function mountDashboard(initialEntry, fetchHandler) {
  globalThis.fetch = async (raw, init) => {
    const url = new URL(String(raw), window.location.origin);
    return fetchHandler(url, init);
  };
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  await act(async () => {
    root.render(
      React.createElement(
        ConfigDraftProvider,
        null,
        React.createElement(
          MemoryRouter,
          { initialEntries: [initialEntry] },
          React.createElement(LocationSpy),
          React.createElement(
            Routes,
            null,
            React.createElement(Route, { path: '*', element: React.createElement(Dashboard) }),
          ),
        ),
      ),
    );
  });
  await flush();
  return {
    host,
    async unmount() {
      await act(async () => root.unmount());
      host.remove();
    },
  };
}

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

function baseFetch(statusData, overrides = {}) {
  return async (url) => {
    if (overrides[url.pathname]) {
      return overrides[url.pathname](url);
    }
    switch (url.pathname) {
      case '/api/status':
        return jsonResponse(statusData);
      case '/api/cost':
        return jsonResponse({ cost: makeCost() });
      case '/api/config/list':
        return jsonResponse({ entries: [] });
      case '/api/config/map-keys':
        return jsonResponse({ keys: [] });
      case '/api/config/sections/agents':
        return jsonResponse({ items: [] });
      case '/api/events':
        return new Response('', { status: 200 });
      default:
        return jsonResponse({});
    }
  };
}

after(() => {
  window.setInterval = origSetInterval;
  window.clearInterval = origClearInterval;
  dom.window.close();
});

test('OverviewTab ComponentHealthList filters channels, sorts, truncates errors, and opens Fix modal', async () => {
  const status = makeStatus({
    'channel:telegram.main': {
      status: 'ok',
      updated_at: '2026-01-01T10:00:00Z',
      last_ok: '2026-01-01T10:00:00Z',
      last_error: null,
      restart_count: 0,
    },
    scheduler: {
      status: 'error',
      updated_at: '2026-01-01T10:00:00Z',
      last_ok: null,
      last_error: PLAIN_LONG_ERROR,
      restart_count: 2,
    },
    daemon: {
      status: 'error',
      updated_at: '2026-01-01T10:00:00Z',
      last_ok: '2026-01-01T09:59:00Z',
      last_error: LONG_ENTITY_ERROR,
      restart_count: 1,
    },
  });
  const app = await mountDashboard('/', baseFetch(status));
  try {
    const text = app.host.textContent;
    assert.equal(text.includes('channel:telegram.main'), false, 'channel:* rows are filtered out');
    assert.ok(text.indexOf('daemon') < text.indexOf('scheduler'), 'components are sorted alphabetically');

    // Truncated to 117 chars + ellipsis, full string preserved in title
    const errParagraphs = [...app.host.querySelectorAll('p[title]')];
    const daemonErr = errParagraphs.find((p) => p.getAttribute('title') === LONG_ENTITY_ERROR);
    assert.ok(daemonErr, 'daemon error paragraph has full text in title');
    assert.equal(
      daemonErr.textContent.trim(),
      `⚠ ${LONG_ENTITY_ERROR.slice(0, 117)}…`,
      'OverviewTab truncates errors over 120 chars',
    );

    // Fix button appears only for parseable config entity error
    const fixButtons = [...app.host.querySelectorAll('button')].filter(
      (b) => b.textContent.trim() === 'Fix',
    );
    assert.equal(fixButtons.length, 1, 'only the parseable entity error gets a Fix button');

    await act(async () => {
      fixButtons[0].click();
    });
    await flush();
    // DoctorFixModal renders with role="dialog" when opened
    assert.ok(
      app.host.querySelector('[role="dialog"]') || document.querySelector('[role="dialog"]'),
      'clicking Fix opens DoctorFixModal',
    );
  } finally {
    await app.unmount();
  }
});

test('HealthTab ComponentHealthList shows full errors without Fix button and handles channel-only empty state', async () => {
  const status = makeStatus({
    'channel:telegram.main': {
      status: 'ok',
      updated_at: '2026-01-01T10:00:00Z',
      last_ok: null,
      last_error: null,
      restart_count: 0,
    },
    daemon: {
      status: 'error',
      updated_at: '2026-01-01T10:00:00Z',
      last_ok: null,
      last_error: LONG_ENTITY_ERROR,
      restart_count: 0,
    },
  });
  const app = await mountDashboard('/?tab=health', baseFetch(status));
  try {
    const errParagraphs = [...app.host.querySelectorAll('p[title]')];
    const daemonErr = errParagraphs.find((p) => p.getAttribute('title') === LONG_ENTITY_ERROR);
    assert.ok(daemonErr, 'HealthTab renders error paragraph');
    assert.equal(
      daemonErr.textContent.trim(),
      `⚠ ${LONG_ENTITY_ERROR}`,
      'HealthTab renders full untruncated error text',
    );
    const fixButtons = [...app.host.querySelectorAll('button')].filter(
      (b) => b.textContent.trim() === 'Fix',
    );
    assert.equal(fixButtons.length, 0, 'HealthTab omits Fix button');
  } finally {
    await app.unmount();
  }

  // Empty state when only channel:* entries exist
  const emptyStatus = makeStatus({
    'channel:discord.ops': {
      status: 'ok',
      updated_at: '2026-01-01T10:00:00Z',
      last_ok: null,
      last_error: null,
      restart_count: 0,
    },
  });
  const emptyApp = await mountDashboard('/?tab=health', baseFetch(emptyStatus));
  try {
    assert.ok(
      emptyApp.host.textContent.includes('No components'),
      'HealthTab shows empty fallback when all entries start with channel:',
    );
  } finally {
    await emptyApp.unmount();
  }
});

test('CostTab CostRollupList sorts by cost descending, hides zero cached tokens, and wires agent/model actions', async () => {
  const status = makeStatus({});
  const app = await mountDashboard(
    '/?tab=cost',
    baseFetch(status, {
      '/api/config/templates': () =>
        jsonResponse({
          templates: [{ kind: 'map', path: 'providers.models.anthropic' }],
        }),
      '/api/config/map-keys': (url) =>
        jsonResponse({
          keys: url.searchParams.get('path') === 'providers.models.anthropic' ? ['main'] : [],
        }),
      '/api/config/prop': () =>
        jsonResponse({ value: 'claude-sonnet' }),
    }),
  );
  try {
    const lists = [...app.host.querySelectorAll('ul')];
    assert.equal(lists.length, 2, 'renders both byAgent and byModel CostRollupList');

    // byAgent list
    const agentItems = [...lists[0].querySelectorAll('li')];
    assert.equal(agentItems.length, 2);
    assert.ok(agentItems[0].textContent.includes('agents.high'), 'highest-cost agent is first');
    assert.ok(agentItems[0].textContent.includes('cached'), 'positive cached_input_tokens is shown');
    assert.ok(agentItems[1].textContent.includes('agents.low'), 'lower-cost agent is second');
    assert.equal(agentItems[1].textContent.includes('cached'), false, 'zero cached_input_tokens is hidden');
    const agentLink = agentItems[0].querySelector('a');
    assert.ok(agentLink, 'agent row renders EntityLink anchor');

    // byModel list
    const modelItems = [...lists[1].querySelectorAll('li')];
    assert.equal(modelItems.length, 2);
    assert.ok(modelItems[0].textContent.includes('claude-sonnet'), 'highest-cost model is first');
    assert.ok(modelItems[0].textContent.includes('cached'), 'positive cached_input_tokens is shown on model');
    assert.ok(modelItems[1].textContent.includes('gpt-4o-mini'), 'lower-cost model is second');
    assert.equal(modelItems[1].textContent.includes('cached'), false, 'zero cached_input_tokens is hidden on model');

    const modelButton = modelItems[0].querySelector('button');
    assert.ok(modelButton, 'model row renders rate-sheet button');
    await act(async () => {
      modelButton.click();
    });
    await flush();
    assert.equal(
      currentLocation,
      '/config/providers.models/anthropic?tab=costs',
      'clicking model button navigates to provider cost tab',
    );
  } finally {
    await app.unmount();
  }
});

test('SessionsTab, ChannelsTab, and MemoriesTab render TabLoadingState and TabErrorState', async () => {
  const cases = [
    {
      tab: 'sessions',
      endpoint: '/api/sessions',
      loadingText: 'Loading sessions',
      errorFragment: 'synthetic sessions failure',
    },
    {
      tab: 'channels',
      endpoint: '/api/channels',
      loadingText: 'Loading channels',
      errorFragment: 'synthetic channels failure',
    },
    {
      tab: 'memories',
      endpoint: '/api/memory',
      loadingText: 'Loading memories',
      errorFragment: 'synthetic memories failure',
    },
  ];

  for (const c of cases) {
    let release;
    const pending = new Promise((resolve) => {
      release = resolve;
    });
    const app = await mountDashboard(
      `/?tab=${c.tab}`,
      baseFetch(makeStatus({}), {
        [c.endpoint]: async () => {
          await pending;
          return jsonResponse({ error: c.errorFragment }, 500);
        },
      }),
    );
    try {
      assert.ok(
        app.host.querySelector('.h-6.w-6.animate-spin'),
        `${c.tab} renders h-6 w-6 TabLoadingState spinner while pending`,
      );
      assert.ok(
        app.host.textContent.includes(c.loadingText),
        `${c.tab} shows its loading message`,
      );

      release();
      await flush();

      assert.equal(
        app.host.querySelector('.h-6.w-6.animate-spin'),
        null,
        `${c.tab} clears loading spinner on error`,
      );
      const errBox = app.host.querySelector('.rounded-2xl.border.p-4');
      assert.ok(errBox, `${c.tab} renders TabErrorState container`);
      assert.ok(
        errBox.textContent.includes(c.errorFragment),
        `${c.tab} displays error message in TabErrorState`,
      );
    } finally {
      await app.unmount();
    }
  }
});
