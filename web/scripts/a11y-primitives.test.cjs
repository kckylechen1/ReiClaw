// Accessibility regressions for Button/IconButton/ButtonLink primitives,
// unnested row/tab actions, icon-button accessible names, and disclosures.
const assert = require('node:assert/strict');
const { afterEach, test } = require('node:test');
const React = require('react');
const { act } = React;
const { MemoryRouter } = require('react-router-dom');
const { createRoot, jiti } = require('./dom-harness.cjs')();

const { IconButton, ButtonLink } = jiti('../src/components/ui/Button.tsx');
const { ChatTabBar } = jiti('../src/components/ChatTabBar.tsx');
const AgentCard = jiti('../src/components/AgentCard.tsx').default;
const AgentsList = jiti('../src/pages/AgentsList.tsx').default;
const Cron = jiti('../src/pages/Cron.tsx').default;
const Logs = jiti('../src/pages/Logs.tsx').default;

let root;
let host;
afterEach(async () => {
  await act(async () => root?.unmount());
  host?.remove();
  root = undefined;
  host = undefined;
});

async function render(element) {
  host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
  await act(async () => root.render(element));
  return host;
}

function assertNoNestedInteractive(container) {
  const interactiveSelector = 'button, a[href], [role="button"], [role="tab"]';
  for (const el of container.querySelectorAll(interactiveSelector)) {
    const nested = el.querySelector(interactiveSelector);
    assert.equal(
      nested,
      null,
      `Found nested interactive control <${nested?.tagName?.toLowerCase()}> inside <${el.tagName.toLowerCase()}>`,
    );
  }
}

test('IconButton sets aria-label, title, and marks decorative icons aria-hidden', async () => {
  const el = await render(
    React.createElement(
      IconButton,
      { label: 'Close dialog' },
      React.createElement('svg', { 'data-testid': 'icon' }),
    ),
  );
  const btn = el.querySelector('button');
  assert.ok(btn);
  assert.equal(btn.getAttribute('type'), 'button');
  assert.equal(btn.getAttribute('aria-label'), 'Close dialog');
  assert.equal(btn.getAttribute('title'), 'Close dialog');
  const icon = btn.querySelector('[data-testid="icon"]');
  assert.ok(icon.closest('[aria-hidden="true"]'));
});

test('ButtonLink renders a single anchor without nested buttons', async () => {
  const el = await render(
    React.createElement(
      MemoryRouter,
      null,
      React.createElement(ButtonLink, { to: '/config/agents' }, 'New agent'),
    ),
  );
  const link = el.querySelector('a');
  assert.ok(link);
  assert.equal(link.getAttribute('href'), '/config/agents');
  assert.equal(el.querySelector('button'), null);
});

test('ChatTabBar unnests close IconButton from role=tab and supports Delete/Backspace', async () => {
  const closed = [];
  const selected = [];
  const indicators = {
    alpha: { streaming: false, unread: false, connected: true, waitingForApproval: false, stopping: false },
    beta: { streaming: false, unread: false, connected: true, waitingForApproval: false, stopping: false },
  };
  const el = await render(
    React.createElement(ChatTabBar, {
      openChats: ['alpha', 'beta'],
      activeAlias: 'alpha',
      indicators,
      phone: false,
      layout: 'tabs',
      splitDisabled: false,
      onSelect: (a) => selected.push(a),
      onClose: (a) => closed.push(a),
      onOpen: () => {},
      onToggleLayout: () => {},
    }),
  );

  assertNoNestedInteractive(el);

  const tabs = [...el.querySelectorAll('[role="tab"]')];
  assert.equal(tabs.length, 2);
  assert.equal(tabs[0].id, 'chat-tab-alpha');

  const closeButtons = [...el.querySelectorAll('button[aria-label*="alpha"], button[aria-label*="beta"]')];
  assert.equal(closeButtons.length, 2);
  for (const btn of closeButtons) {
    assert.equal(btn.disabled, false);
    assert.notEqual(btn.getAttribute('tabindex'), '-1');
    assert.equal(btn.closest('[role="tab"]'), null);
  }

  await act(async () => closeButtons[1].click());
  assert.deepEqual(closed, ['beta']);

  await act(async () => {
    tabs[0].dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Delete', bubbles: true }));
  });
  assert.deepEqual(closed, ['beta', 'alpha']);

  await act(async () => {
    tabs[0].dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Backspace', bubbles: true }));
  });
  assert.deepEqual(closed, ['beta', 'alpha', 'alpha']);
});

test('ChatTabBar disables close and ignores Delete/Backspace when only one tab is open', async () => {
  const closed = [];
  const el = await render(
    React.createElement(ChatTabBar, {
      openChats: ['alpha'],
      activeAlias: 'alpha',
      indicators: {
        alpha: { streaming: false, unread: false, connected: true, waitingForApproval: false, stopping: false },
      },
      phone: false,
      layout: 'tabs',
      splitDisabled: true,
      onSelect: () => {},
      onClose: (a) => closed.push(a),
      onOpen: () => {},
      onToggleLayout: () => {},
    }),
  );

  assertNoNestedInteractive(el);
  const tab = el.querySelector('#chat-tab-alpha');
  const closeBtn = el.querySelector('button[aria-label*="alpha"]');
  assert.equal(closeBtn.disabled, true);

  await act(async () => {
    tab.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Delete', bubbles: true }));
    tab.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Backspace', bubbles: true }));
  });
  assert.deepEqual(closed, []);
});

test('AgentCard renders sibling detail button and chat link with zero nested interactive elements', async () => {
  let opened = false;
  const el = await render(
    React.createElement(
      MemoryRouter,
      null,
      React.createElement(AgentCard, {
        agent: {
          alias: 'assistant',
          enabled: true,
          modelProvider: 'openai',
          channels: ['web'],
          sessionCount: 2,
          memoryCount: 5,
          monthCostUsd: 1.25,
        },
        onSelect: () => { opened = true; },
      }),
    ),
  );

  assertNoNestedInteractive(el);
  const detailBtn = el.querySelector('button[aria-haspopup="dialog"]');
  const chatLink = el.querySelector('a[href="/agent/assistant"]');
  assert.ok(detailBtn);
  assert.ok(chatLink);
  assert.ok((detailBtn.getAttribute('aria-label') || '').includes('assistant'));
  assert.ok((chatLink.getAttribute('aria-label') || '').includes('assistant'));

  await act(async () => detailBtn.click());
  assert.equal(opened, true);
});

test('AgentsList uses ButtonLink without nested Link>Button on header and empty-state CTAs', async () => {
  globalThis.fetch = window.fetch = async () =>
    new Response(JSON.stringify({ keys: [], entries: [], sessions: [], items: [] }), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    });

  const el = await render(
    React.createElement(MemoryRouter, null, React.createElement(AgentsList)),
  );
  await act(async () => new Promise((r) => setTimeout(r, 20)));

  assertNoNestedInteractive(el);
  const configLinks = [...el.querySelectorAll('a[href="/config/agents"]')];
  assert.ok(configLinks.length >= 2, 'Expected header and empty-state CTAs to be links');
  for (const link of configLinks) {
    assert.equal(link.querySelector('button'), null);
  }
});

test('Cron catch-up toggle exposes accessible name via aria-labelledby', async () => {
  globalThis.fetch = window.fetch = async (url) => {
    const pathname = new URL(url, 'https://reiclaw.test').pathname;
    if (pathname.endsWith('/cron/settings')) {
      return new Response(JSON.stringify({ catch_up_on_startup: true }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      });
    }
    return new Response(JSON.stringify({ jobs: [], keys: [], entries: [] }), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    });
  };

  const el = await render(
    React.createElement(MemoryRouter, null, React.createElement(Cron)),
  );
  await act(async () => new Promise((r) => setTimeout(r, 20)));

  const toggle = el.querySelector('button[aria-pressed]');
  assert.ok(toggle, 'Expected catch-up toggle button with aria-pressed');
  const labelledBy = toggle.getAttribute('aria-labelledby');
  assert.ok(labelledBy, 'Expected aria-labelledby on catch-up toggle');
  const labelEl = el.querySelector(`#${labelledBy}`);
  assert.ok(labelEl && labelEl.textContent.trim().length > 0);
});

test('Logs filtersOpen toggle exposes accurate aria-expanded state', async () => {
  globalThis.fetch = window.fetch = async () =>
    new Response(JSON.stringify({ events: [], next_cursor: null }), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    });

  const el = await render(
    React.createElement(MemoryRouter, null, React.createElement(Logs)),
  );
  await act(async () => new Promise((r) => setTimeout(r, 20)));

  const toggle = [...el.querySelectorAll('button')].find((b) =>
    b.textContent.includes('zeroclaw.*'),
  );
  assert.ok(toggle);
  assert.equal(toggle.getAttribute('aria-expanded'), 'false');

  await act(async () => toggle.click());
  assert.equal(toggle.getAttribute('aria-expanded'), 'true');
});
