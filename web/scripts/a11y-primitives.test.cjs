// Accessibility regressions for Button/IconButton/ButtonLink primitives
// and unnested ChatTabBar actions.
const assert = require('node:assert/strict');
const { afterEach, test } = require('node:test');
const React = require('react');
const { act } = React;
const { MemoryRouter } = require('react-router-dom');
const { createRoot, jiti } = require('./dom-harness.cjs')();

const { IconButton, ButtonLink } = jiti('../src/components/ui/Button.tsx');
const { ChatTabBar } = jiti('../src/components/ChatTabBar.tsx');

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
