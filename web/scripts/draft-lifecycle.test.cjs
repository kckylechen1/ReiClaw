// Tests for the unified ConfigDraftProvider, UnsavedChangesBanner, FieldForm
// revision sync, and SectionTabs dirty indicators.
const assert = require('node:assert/strict');
const { afterEach, test } = require('node:test');
const React = require('react');
const { act } = React;
const { MemoryRouter } = require('react-router-dom');
const { createRoot, jiti } = require('./dom-harness.cjs')();

// Polyfills needed by api.ts and ThemeProvider in JSDOM.
Object.assign(globalThis, {
  Window: window.Window,
  Event: window.Event,
  CustomEvent: window.CustomEvent,
  MutationObserver: window.MutationObserver,
  Node: window.Node,
  HTMLElement: window.HTMLElement,
  getComputedStyle: window.getComputedStyle.bind(window),
});
if (!window.matchMedia) {
  window.matchMedia = () => ({
    matches: false,
    media: '',
    onchange: null,
    addListener: () => {},
    removeListener: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    dispatchEvent: () => false,
  });
}

const { ThemeProvider } = jiti('../src/contexts/ThemeContext.tsx');
const {
  ConfigDraftProvider,
  hasConfigPrefixDraft,
  useConfigDraft,
} = jiti('../src/lib/draftStore.tsx');
const FieldForm = jiti('../src/components/sections/FieldForm.tsx').default;
const UnsavedChangesBanner = jiti('../src/components/layout/UnsavedChangesBanner.tsx').default;
const SectionTabs = jiti('../src/components/sections/SectionTabs.tsx').default;

const entry = (path, value, extra = {}) => ({
  path, value, category: '', kind: 'string', type_hint: 'String',
  populated: value !== undefined, is_secret: false, ...extra,
});

const reply = (body, status = 200) => new Response(JSON.stringify(body), {
  status, headers: { 'content-type': 'application/json' },
});

const flush = (ms = 25) => act(async () => new Promise((done) => setTimeout(done, ms)));

let root;
let host;
afterEach(async () => {
  await act(async () => root?.unmount());
  host?.remove();
  root = null;
  host = null;
});

function mount(element, initialEntries = ['/config']) {
  host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
  return act(async () => {
    root.render(
      React.createElement(
        MemoryRouter,
        { initialEntries },
        React.createElement(
          ThemeProvider,
          null,
          React.createElement(ConfigDraftProvider, null, element),
        ),
      ),
    );
  });
}

function fireBeforeUnload() {
  const ev = new window.Event('beforeunload', { cancelable: true });
  window.dispatchEvent(ev);
  return ev.defaultPrevented;
}

function setInputValue(el, text) {
  const proto = el.tagName === 'TEXTAREA'
    ? window.HTMLTextAreaElement.prototype
    : window.HTMLInputElement.prototype;
  Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, text);
  el.dispatchEvent(new window.Event('input', { bubbles: true }));
}

test('draftStore tracks revision/lastAction and guards beforeunload across drafts and tombstones', async () => {
  let ctx;
  function Probe() {
    ctx = useConfigDraft();
    return null;
  }

  globalThis.fetch = window.fetch = async (_url, init = {}) => {
    if (init.method === 'PATCH') {
      const ops = JSON.parse(init.body);
      return reply({ saved: true, results: ops, warnings: [] });
    }
    return reply({});
  };

  await mount(React.createElement(Probe));
  assert.equal(ctx.revision, 0);
  assert.equal(ctx.lastAction, null);
  assert.equal(fireBeforeUnload(), false);
  assert.equal(hasConfigPrefixDraft(ctx.drafts, ctx.tombstones, 'tasks'), false);

  // Config draft activates beforeunload and matches prefix helper.
  await act(async () => ctx.setDraft('tasks.reminder_target.bridge', 'tg', 'tg'));
  assert.equal(fireBeforeUnload(), true);
  assert.equal(hasConfigPrefixDraft(ctx.drafts, ctx.tombstones, 'tasks'), true);
  assert.equal(hasConfigPrefixDraft(ctx.drafts, ctx.tombstones, 'agents'), false);

  // discardAll increments revision with lastAction='discard' and clears beforeunload.
  await act(async () => ctx.discardAll());
  assert.equal(ctx.revision, 1);
  assert.equal(ctx.lastAction, 'discard');
  assert.equal(fireBeforeUnload(), false);
  assert.equal(hasConfigPrefixDraft(ctx.drafts, ctx.tombstones, 'tasks'), false);

  // Tombstone activates beforeunload, and saveAll increments revision with lastAction='save'.
  await act(async () => ctx.stageTombstone('tasks.reminder_target.bridge'));
  assert.equal(fireBeforeUnload(), true);
  assert.equal(hasConfigPrefixDraft(ctx.drafts, ctx.tombstones, 'tasks'), true);
  await act(async () => {
    await ctx.saveAll();
  });
  assert.equal(ctx.revision, 2);
  assert.equal(ctx.lastAction, 'save');
  assert.equal(fireBeforeUnload(), false);
  assert.equal(hasConfigPrefixDraft(ctx.drafts, ctx.tombstones, 'tasks'), false);
});

test('UnsavedChangesBanner gates Discard all behind ConfirmDialog and resets mounted FieldForm', async () => {
  globalThis.fetch = window.fetch = async (url) => {
    const { pathname } = new URL(url, 'https://reiclaw.test');
    if (pathname.endsWith('/config/sections')) {
      return reply({ sections: [{ key: 'tasks', label: 'Tasks' }] });
    }
    if (pathname.endsWith('/config/list')) {
      return reply({ entries: [entry('tasks.reminder_target.bridge', 'slack')] });
    }
    return reply({});
  };

  await mount(
    React.createElement(
      React.Fragment,
      null,
      React.createElement(UnsavedChangesBanner),
      React.createElement(FieldForm, { prefix: 'tasks' }),
    ),
  );
  await flush();

  const bridgeInput = () => host.querySelector('[id="tasks.reminder_target.bridge"]');
  assert.equal(bridgeInput().value, 'slack');

  await act(async () => setInputValue(bridgeInput(), 'telegram'));
  assert.match(host.textContent, /1 unsaved change/);
  assert.equal(fireBeforeUnload(), true);

  // Click Discard all — ConfirmDialog opens and nothing is discarded yet.
  const discardAllBtn = () =>
    [...host.querySelectorAll('button')].find((b) => b.textContent.trim() === 'Discard all');
  await act(async () => discardAllBtn().click());

  const dialog = host.querySelector('[role="dialog"]');
  assert.ok(dialog, 'ConfirmDialog should open on Discard all');
  assert.match(dialog.textContent, /1 unsaved change/);
  assert.match(dialog.textContent, /1 section/);
  assert.equal(bridgeInput().value, 'telegram');

  // Cancel keeps the draft intact.
  const cancelBtn = [...dialog.querySelectorAll('button')].find((b) => b.textContent.trim() === 'Cancel');
  await act(async () => cancelBtn.click());
  assert.equal(host.querySelector('[role="dialog"]'), null);
  assert.equal(bridgeInput().value, 'telegram');

  // Re-open and confirm discard.
  await act(async () => discardAllBtn().click());
  const openDialog = host.querySelector('[role="dialog"]');
  const confirmBtn = [...openDialog.querySelectorAll('button')].find(
    (b) => b.textContent.trim() === 'Discard all',
  );
  await act(async () => confirmBtn.click());

  assert.equal(host.querySelector('[role="dialog"]'), null);
  assert.equal(bridgeInput().value, 'slack');
  assert.match(host.textContent, /No unsaved changes/);
  assert.equal(fireBeforeUnload(), false);
});

test('UnsavedChangesBanner Save all syncs mounted FieldForm and retains warnings until dismissed', async () => {
  let serverDir = 'old-dir';
  globalThis.fetch = window.fetch = async (url, init = {}) => {
    const { pathname } = new URL(url, 'https://reiclaw.test');
    if (pathname.endsWith('/config/sections')) {
      return reply({ sections: [{ key: 'skill_bundles', label: 'Skill bundles' }] });
    }
    if (pathname.endsWith('/config/list')) {
      return reply({ entries: [entry('skill_bundles.docs.directory', serverDir)] });
    }
    if (init.method === 'PATCH') {
      const ops = JSON.parse(init.body);
      serverDir = ops[0].value;
      return reply({
        saved: true,
        results: ops,
        warnings: [{ path: 'skill_bundles.docs.directory', message: 'directory does not exist yet' }],
      });
    }
    return reply({});
  };

  await mount(
    React.createElement(
      React.Fragment,
      null,
      React.createElement(UnsavedChangesBanner),
      React.createElement(FieldForm, { prefix: 'skill_bundles.docs' }),
    ),
  );
  await flush();

  const dirInput = () => host.querySelector('[id="skill_bundles.docs.directory"]');
  assert.equal(dirInput().value, 'old-dir');

  await act(async () => setInputValue(dirInput(), 'new-dir'));
  assert.match(host.textContent, /1 unsaved change/);

  const saveAllBtn = [...host.querySelectorAll('button')].find(
    (b) => b.textContent.trim() === 'Save all',
  );
  await act(async () => {
    saveAllBtn.click();
    await new Promise((done) => setTimeout(done, 40));
  });

  // Mounted FieldForm reloaded live value and reset its sticky bar unsavedCount.
  assert.equal(dirInput().value, 'new-dir');
  assert.match(host.textContent, /No unsaved changes/);
  assert.equal(fireBeforeUnload(), false);

  // Banner stays mounted to show post-save validation warning until dismissed.
  assert.match(host.textContent, /skill_bundles\.docs\.directory: directory does not exist yet/);
  const dismissBtn = host.querySelector('button[aria-label="Dismiss warnings"]');
  assert.ok(dismissBtn, 'expected Dismiss button for warnings');
  await act(async () => dismissBtn.click());
  assert.doesNotMatch(host.textContent, /directory does not exist yet/);
});

test('SectionTabs renders dirty indicator dot for tabs with unsaved changes', async () => {
  function TabsHarness() {
    const configDraft = useConfigDraft();
    return React.createElement(
      React.Fragment,
      null,
      React.createElement(
        'button',
        {
          type: 'button',
          onClick: () => configDraft.setDraft('agents.main.model', 'gpt-5', 'gpt-5'),
        },
        'Mark dirty',
      ),
      React.createElement(
        'button',
        {
          type: 'button',
          onClick: () => configDraft.discardAll(),
        },
        'Clear dirty',
      ),
      React.createElement(SectionTabs, {
        defaultKey: 'settings',
        tabs: [
          {
            key: 'settings',
            label: 'Settings',
            dirty: hasConfigPrefixDraft(configDraft.drafts, configDraft.tombstones, 'agents.main'),
            render: () => React.createElement('div', null, 'Settings pane'),
          },
          {
            key: 'costs',
            label: 'Costs',
            dirty: false,
            render: () => React.createElement('div', null, 'Costs pane'),
          },
        ],
      }),
    );
  }

  await mount(React.createElement(TabsHarness), ['/config/agents/main?tab=settings']);

  const tabByLabel = (label) =>
    [...host.querySelectorAll('[role="tab"]')].find((el) => el.textContent.trim() === label);
  const buttonByLabel = (label) =>
    [...host.querySelectorAll('button')].find((el) => el.textContent.trim() === label);

  assert.equal(tabByLabel('Settings').querySelector('[aria-label="Unsaved changes"]'), null);
  assert.equal(tabByLabel('Costs').querySelector('[aria-label="Unsaved changes"]'), null);

  await act(async () => buttonByLabel('Mark dirty').click());
  assert.ok(tabByLabel('Settings').querySelector('[aria-label="Unsaved changes"]'));
  assert.equal(tabByLabel('Costs').querySelector('[aria-label="Unsaved changes"]'), null);

  // Switch tab while Settings is dirty — indicator stays visible on Settings tab.
  await act(async () => tabByLabel('Costs').click());
  assert.match(host.textContent, /Costs pane/);
  assert.ok(tabByLabel('Settings').querySelector('[aria-label="Unsaved changes"]'));

  await act(async () => buttonByLabel('Clear dirty').click());
  assert.equal(tabByLabel('Settings').querySelector('[aria-label="Unsaved changes"]'), null);
});
