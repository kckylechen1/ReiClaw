// Component & route tests for the Quickstart wizard and empty-state CTAs.
const assert = require('node:assert/strict');
const { afterEach, test } = require('node:test');
const React = require('react');
const { act } = React;
const { MemoryRouter, Route, Routes, useParams } = require('react-router-dom');
const { createRoot, jiti } = require('./dom-harness.cjs')();
globalThis.Event = window.Event;

const Quickstart = jiti('../src/pages/Quickstart.tsx').default;
const AgentsList = jiti('../src/pages/AgentsList.tsx').default;

let root;
afterEach(() => act(async () => {
  root?.unmount();
  document.body.innerHTML = '';
}));

function AgentLanded() {
  const { alias } = useParams();
  return React.createElement('div', { 'data-testid': 'agent-chat-landed' }, `Chat:${alias}`);
}

function makeMockFetch({
  existingProviders = [],
  existingRiskProfiles = [],
  existingRuntimeProfiles = [],
  existingAgents = [],
  unauthorized = false,
  failReload = false,
} = {}) {
  const requests = [];
  const fn = async (url, init = {}) => {
    const parsed = new URL(url, 'https://reiclaw.test');
    const method = (init.method || 'GET').toUpperCase();
    const body = init.body ? JSON.parse(init.body) : undefined;
    requests.push({ method, pathname: parsed.pathname, search: parsed.search, body });

    const reply = (payload, status = 200) =>
      new Response(JSON.stringify(payload), {
        status,
        headers: { 'content-type': 'application/json' },
      });

    if (unauthorized) {
      return reply({ error: 'unauthorized' }, 401);
    }

    if (parsed.pathname === '/health') {
      return reply({ status: 'ok' });
    }
    if (parsed.pathname.endsWith('/api/config/catalog')) {
      return reply({
        providers: [
          { name: 'openai', display_name: 'OpenAI', local: false, aliases: [] },
          { name: 'anthropic', display_name: 'Anthropic', local: false, aliases: [] },
          { name: 'ollama', display_name: 'Ollama', local: true, aliases: [] },
        ],
      });
    }
    if (parsed.pathname.endsWith('/api/config/catalog/models')) {
      const provider = parsed.searchParams.get('provider');
      const models =
        provider === 'ollama'
          ? ['llama3.2:latest', 'qwen2.5-coder:14b']
          : provider === 'anthropic'
            ? ['claude-3-7-sonnet-latest']
            : ['gpt-4o', 'gpt-4o-mini'];
      return reply({
        model_provider: provider,
        models,
        local: provider === 'ollama',
        live: true,
      });
    }
    if (parsed.pathname.endsWith('/api/config/agent-options')) {
      return reply({
        channels: [],
        channel_types: [],
        model_providers: existingProviders,
        risk_profiles: existingRiskProfiles,
        runtime_profiles: existingRuntimeProfiles,
        skill_bundles: [],
        mcp_bundles: [],
        agents: existingAgents,
      });
    }
    if (parsed.pathname.endsWith('/api/config/sections/memory')) {
      return reply({
        section: 'memory',
        help: '',
        items: [
          { key: 'markdown', label: 'Markdown' },
          { key: 'none', label: 'None' },
        ],
      });
    }
    if (parsed.pathname.includes('/api/config/sections/') && method === 'POST') {
      return reply({ fields_prefix: 'ok', created: true });
    }
    if (parsed.pathname.endsWith('/api/config') && method === 'PATCH') {
      return reply({ saved: true, results: [], warnings: [] });
    }
    if (parsed.pathname.endsWith('/admin/reload') && method === 'POST') {
      if (failReload) {
        return reply({ code: 'reload_failed', message: 'reload blocked' }, 403);
      }
      return reply({ success: true, message: 'reloading' });
    }
    if (parsed.pathname.endsWith('/api/config/map-keys')) {
      return reply({ path: 'agents', keys: [] });
    }
    return reply({});
  };
  return { fn, requests };
}

function setInputValue(el, value) {
  const proto =
    el.tagName === 'TEXTAREA'
      ? window.HTMLTextAreaElement.prototype
      : el.tagName === 'SELECT'
        ? window.HTMLSelectElement.prototype
        : window.HTMLInputElement.prototype;
  Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, value);
  el.dispatchEvent(new window.Event(el.tagName === 'SELECT' ? 'change' : 'input', { bubbles: true }));
}

async function flush(ms = 30) {
  await act(async () => new Promise((r) => setTimeout(r, ms)));
}

test('AgentsList empty state exposes Start Quickstart link to /quickstart alongside config link', async () => {
  const { fn } = makeMockFetch();
  globalThis.fetch = window.fetch = fn;

  const host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
  await act(async () => {
    root.render(
      React.createElement(
        MemoryRouter,
        { initialEntries: ['/agents'] },
        React.createElement(AgentsList),
      ),
    );
  });
  await flush(40);

  const links = [...host.querySelectorAll('a')].map((a) => ({
    href: a.getAttribute('href'),
    text: a.textContent.trim(),
  }));
  assert.ok(
    links.some((l) => l.href === '/quickstart' && /Start Quickstart/i.test(l.text)),
    `Expected /quickstart CTA link, got: ${JSON.stringify(links)}`,
  );
  assert.ok(
    links.some((l) => l.href === '/config/agents'),
    'Expected manual /config/agents link alongside Quickstart',
  );
});

test('Quickstart blocks advancement when required API key is missing and completes 4-step flow to /agent/:alias', async () => {
  const { fn, requests } = makeMockFetch();
  globalThis.fetch = window.fetch = fn;

  const host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
  await act(async () => {
    root.render(
      React.createElement(
        MemoryRouter,
        { initialEntries: ['/quickstart'] },
        React.createElement(
          Routes,
          null,
          React.createElement(Route, { path: '/quickstart', element: React.createElement(Quickstart) }),
          React.createElement(Route, { path: '/agent/:alias', element: React.createElement(AgentLanded) }),
        ),
      ),
    );
  });
  await flush(50);

  const clickButton = async (label) => {
    const btn = [...host.querySelectorAll('button')].find((b) =>
      b.textContent.trim().includes(label),
    );
    assert.ok(btn, `Expected button containing "${label}"`);
    await act(async () => {
      btn.click();
    });
    await flush(30);
  };

  // Step 1: Try continuing without API key -> should block with inline error
  await clickButton('Continue');
  assert.match(host.textContent, /API key is required/i);
  assert.match(host.textContent, /1\. Choose a Model Provider/);

  // Enter API key and advance to Step 2
  const apiKeyInput = host.querySelector('#qs-api-key');
  assert.ok(apiKeyInput);
  assert.equal(apiKeyInput.getAttribute('type'), 'password');
  await act(async () => {
    setInputValue(apiKeyInput, 'sk-secret-value');
  });
  await clickButton('Continue');
  assert.match(host.textContent, /2\. Safety & Memory/);

  // Step 2 -> Step 3
  await clickButton('Continue');
  assert.match(host.textContent, /3\. Agent Identity/);

  // Step 3: reserved 'default' alias must be rejected
  const aliasInput = host.querySelector('#qs-agent-alias');
  assert.ok(aliasInput);
  await act(async () => {
    setInputValue(aliasInput, 'default');
  });
  await clickButton('Continue');
  assert.match(host.textContent, /reserved/i);

  // Enter valid alias and advance to Step 4
  await act(async () => {
    setInputValue(aliasInput, 'personal');
  });
  await clickButton('Continue');
  assert.match(host.textContent, /4\. Review & Launch/);
  // Secret must never be rendered in plaintext in Review summary
  assert.ok(!host.textContent.includes('sk-secret-value'));
  assert.equal(window.localStorage.length, 0);

  // Launch -> saves config, reloads daemon, waits for /health, navigates to /agent/personal
  await clickButton('Save & Launch Agent');
  await flush(700);

  const landed = host.querySelector('[data-testid="agent-chat-landed"]');
  assert.ok(landed, `Expected navigation to /agent/personal, got: ${host.textContent}`);
  assert.equal(landed.textContent, 'Chat:personal');
  assert.ok(requests.some((r) => r.pathname === '/admin/reload' && r.method === 'POST'));
});

test('Quickstart supports Use Existing provider mode without re-entering credentials', async () => {
  const { fn, requests } = makeMockFetch({
    existingProviders: ['openai.default'],
    existingRiskProfiles: ['balanced'],
    existingRuntimeProfiles: ['unbounded'],
  });
  globalThis.fetch = window.fetch = fn;

  const host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
  await act(async () => {
    root.render(
      React.createElement(
        MemoryRouter,
        { initialEntries: ['/quickstart'] },
        React.createElement(
          Routes,
          null,
          React.createElement(Route, { path: '/quickstart', element: React.createElement(Quickstart) }),
          React.createElement(Route, { path: '/agent/:alias', element: React.createElement(AgentLanded) }),
        ),
      ),
    );
  });
  await flush(50);

  // Switch to Use Existing tab
  const existingTab = [...host.querySelectorAll('[role="tab"]')].find((b) =>
    /Use Existing/i.test(b.textContent),
  );
  assert.ok(existingTab);
  await act(async () => {
    existingTab.click();
  });
  await flush(20);
  assert.equal(host.querySelector('#qs-api-key'), null);

  // Advance straight through without entering any API key
  const clickButton = async (label) => {
    const btn = [...host.querySelectorAll('button')].find((b) =>
      b.textContent.trim().includes(label),
    );
    assert.ok(btn, `Expected button containing "${label}"`);
    await act(async () => {
      btn.click();
    });
    await flush(30);
  };

  await clickButton('Continue'); // -> Step 2
  assert.match(host.textContent, /2\. Safety & Memory/);
  await clickButton('Continue'); // -> Step 3
  await act(async () => {
    setInputValue(host.querySelector('#qs-agent-alias'), 'helper');
  });
  await clickButton('Continue'); // -> Step 4
  await clickButton('Save & Launch Agent');
  await flush(700);

  assert.equal(host.querySelector('[data-testid="agent-chat-landed"]')?.textContent, 'Chat:helper');
  // Must NOT have called providers.models creation
  assert.ok(
    !requests.some((r) => r.pathname.includes('/api/config/sections/providers.models')),
  );
});

test('Quickstart triggers standard reiclaw-unauthorized event when unauthenticated', async () => {
  const { fn } = makeMockFetch({ unauthorized: true });
  globalThis.fetch = window.fetch = fn;

  let unauthorizedCount = 0;
  const onUnauth = () => {
    unauthorizedCount += 1;
  };
  window.addEventListener('reiclaw-unauthorized', onUnauth);

  const host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
  await act(async () => {
    root.render(
      React.createElement(
        MemoryRouter,
        { initialEntries: ['/quickstart'] },
        React.createElement(Quickstart),
      ),
    );
  });
  await flush(50);
  window.removeEventListener('reiclaw-unauthorized', onUnauth);

  assert.ok(unauthorizedCount > 0, 'Expected reiclaw-unauthorized event on 401');
});
