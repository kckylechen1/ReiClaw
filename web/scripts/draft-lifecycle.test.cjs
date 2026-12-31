// Tests for the unified ConfigDraftProvider, UnsavedChangesBanner, FieldForm
// revision sync, SectionTabs dirty dots, PersonalityEditor, and SkillsBundleEditor.
const assert = require('node:assert/strict');
const { afterEach, test } = require('node:test');
const React = require('react');
const { act } = React;
const { MemoryRouter } = require('react-router-dom');
const { dom, createRoot, jiti } = require('./dom-harness.cjs')();

// Polyfills needed by api.ts, ThemeProvider, and CodeMirror 6 in JSDOM.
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
if (!globalThis.ResizeObserver) {
  globalThis.ResizeObserver = class ResizeObserver {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
}
if (typeof window.Range !== 'undefined' && !window.Range.prototype.getClientRects) {
  window.Range.prototype.getClientRects = () => ({
    length: 0,
    item: () => null,
    [Symbol.iterator]: function* () {},
  });
  window.Range.prototype.getBoundingClientRect = () => ({
    x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON: () => ({}),
  });
}
if (!window.HTMLElement.prototype.getBoundingClientRect) {
  window.HTMLElement.prototype.getBoundingClientRect = () => ({
    x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON: () => ({}),
  });
}

const { EditorView } = require('@codemirror/view');
const { ThemeProvider } = jiti('../src/contexts/ThemeContext.tsx');
const {
  ConfigDraftProvider,
  hasConfigPrefixDraft,
  hasPersonalityAgentDraft,
  hasSkillBundleDraft,
  personalityDraftKey,
  skillDraftKey,
  useConfigDraft,
} = jiti('../src/lib/draftStore.tsx');
const FieldForm = jiti('../src/components/sections/FieldForm.tsx').default;
const UnsavedChangesBanner = jiti('../src/components/layout/UnsavedChangesBanner.tsx').default;
const SectionTabs = jiti('../src/components/sections/SectionTabs.tsx').default;
const PersonalityEditor = jiti('../src/components/sections/PersonalityEditor.tsx').default;
const SkillsBundleEditor = jiti('../src/components/sections/SkillsBundleEditor.tsx').default;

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

function setCodeMirrorText(container, text) {
  const cmEditor = container.querySelector('.cm-editor');
  assert.ok(cmEditor, 'expected CodeMirror .cm-editor to be mounted');
  const view = EditorView.findFromDOM(cmEditor);
  assert.ok(view, 'expected EditorView instance on .cm-editor');
  view.dispatch({
    changes: { from: 0, to: view.state.doc.length, insert: text },
  });
}

function getCodeMirrorText(container) {
  const cmEditor = container.querySelector('.cm-editor');
  assert.ok(cmEditor, 'expected CodeMirror .cm-editor to be mounted');
  const view = EditorView.findFromDOM(cmEditor);
  assert.ok(view, 'expected EditorView instance on .cm-editor');
  return view.state.doc.toString();
}

test('draftStore tracks revision/lastAction and guards beforeunload across all draft types', async () => {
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

  // Config draft activates beforeunload.
  await act(async () => ctx.setDraft('tasks.reminder_target.bridge', 'tg', 'tg'));
  assert.equal(fireBeforeUnload(), true);

  // discardAll increments revision with lastAction='discard' and clears beforeunload.
  await act(async () => ctx.discardAll());
  assert.equal(ctx.revision, 1);
  assert.equal(ctx.lastAction, 'discard');
  assert.equal(fireBeforeUnload(), false);

  // Tombstone activates beforeunload, and saveAll increments revision with lastAction='save'.
  await act(async () => ctx.stageTombstone('tasks.reminder_target.bridge'));
  assert.equal(fireBeforeUnload(), true);
  await act(async () => {
    await ctx.saveAll();
  });
  assert.equal(ctx.revision, 2);
  assert.equal(ctx.lastAction, 'save');
  assert.equal(fireBeforeUnload(), false);

  // Personality draft activates beforeunload from any route.
  const pKey = personalityDraftKey('main', 'SOUL.md');
  await act(async () => ctx.setPersonalityDraft(pKey, '# Draft soul'));
  assert.equal(fireBeforeUnload(), true);
  assert.equal(hasPersonalityAgentDraft(ctx.personalityDrafts, 'main'), true);
  await act(async () => ctx.clearPersonalityDraft(pKey));
  assert.equal(fireBeforeUnload(), false);

  // Skill draft activates beforeunload from any route.
  const sKey = skillDraftKey('docs', 'review');
  await act(async () => ctx.setSkillDraft(sKey, {
    frontmatter: { name: 'review', description: 'desc' },
    body: '# Body',
  }));
  assert.equal(fireBeforeUnload(), true);
  assert.equal(hasSkillBundleDraft(ctx.skillDrafts, 'docs'), true);
  await act(async () => ctx.clearSkillDraft(sKey));
  assert.equal(fireBeforeUnload(), false);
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

test('PersonalityEditor preserves unsaved drafts across SectionTabs switches and clears on save', async () => {
  const diskFiles = {
    'SOUL.md': '# Original soul',
    'IDENTITY.md': '# Original identity',
  };
  const putCalls = [];

  globalThis.fetch = window.fetch = async (url, init = {}) => {
    const { pathname } = new URL(url, 'https://reiclaw.test');
    if (pathname.endsWith('/personality')) {
      return reply({
        max_chars: 20000,
        files: [
          { filename: 'SOUL.md', exists: true, size_bytes: diskFiles['SOUL.md'].length },
          { filename: 'IDENTITY.md', exists: true, size_bytes: diskFiles['IDENTITY.md'].length },
        ],
      });
    }
    const match = pathname.match(/\/personality\/([^/]+)$/);
    if (match) {
      const filename = decodeURIComponent(match[1]);
      if (init.method === 'PUT') {
        const body = JSON.parse(init.body);
        putCalls.push({ filename, content: body.content });
        diskFiles[filename] = body.content;
        return reply({ filename, mtime_ms: 200, size_bytes: body.content.length });
      }
      return reply({
        filename,
        content: diskFiles[filename] ?? '',
        mtime_ms: 100,
        exists: true,
        truncated: false,
      });
    }
    return reply({});
  };

  function TabsHarness() {
    const configDraft = useConfigDraft();
    return React.createElement(SectionTabs, {
      defaultKey: 'personality',
      tabs: [
        {
          key: 'settings',
          label: 'Settings',
          dirty: hasConfigPrefixDraft(configDraft.drafts, configDraft.tombstones, 'agents.main'),
          render: () => React.createElement('div', null, 'Settings pane'),
        },
        {
          key: 'personality',
          label: 'Personality',
          dirty: hasPersonalityAgentDraft(configDraft.personalityDrafts, 'main'),
          render: () => React.createElement(PersonalityEditor, { agent: 'main' }),
        },
      ],
    });
  }

  await mount(React.createElement(TabsHarness), ['/config/agents/main?tab=personality']);
  await flush(40);

  assert.equal(getCodeMirrorText(host), '# Original soul');

  // Edit SOUL.md
  await act(async () => setCodeMirrorText(host, '# Unsaved soul edit'));
  assert.equal(fireBeforeUnload(), true);

  // Personality tab shows dirty dot.
  const tabByLabel = (label) =>
    [...host.querySelectorAll('[role="tab"]')].find((el) => el.textContent.trim() === label);
  assert.ok(tabByLabel('Personality').querySelector('[aria-label="Unsaved changes"]'));

  // Switch to Settings tab (unmounts PersonalityEditor).
  await act(async () => tabByLabel('Settings').click());
  assert.match(host.textContent, /Settings pane/);
  assert.ok(tabByLabel('Personality').querySelector('[aria-label="Unsaved changes"]'));
  assert.equal(fireBeforeUnload(), true);

  // Switch back to Personality tab (remounts PersonalityEditor) — exact draft restored!
  await act(async () => tabByLabel('Personality').click());
  await flush(40);
  assert.equal(getCodeMirrorText(host), '# Unsaved soul edit');

  // Save clears the draft from the store and removes the dirty indicator.
  const saveBtn = [...host.querySelectorAll('button')].find((b) => b.textContent.trim() === 'Save');
  await act(async () => {
    saveBtn.click();
    await new Promise((done) => setTimeout(done, 40));
  });
  assert.equal(putCalls.length, 1);
  assert.equal(putCalls[0].content, '# Unsaved soul edit');
  assert.equal(tabByLabel('Personality').querySelector('[aria-label="Unsaved changes"]'), null);
  assert.equal(fireBeforeUnload(), false);
});

test('SkillsBundleEditor keeps per-skill drafts across pill/tab switches, confirms Discard, and clears on save/archive', async () => {
  const skills = {
    alpha: {
      frontmatter: { name: 'alpha', description: 'Alpha loaded', version: '0.1.0', tags: [] },
      body: '# Alpha body',
    },
    beta: {
      frontmatter: { name: 'beta', description: 'Beta loaded', version: '0.1.0', tags: [] },
      body: '# Beta body',
    },
  };
  let readCounts = { alpha: 0, beta: 0 };

  globalThis.fetch = window.fetch = async (url, init = {}) => {
    const { pathname } = new URL(url, 'https://reiclaw.test');
    if (pathname.endsWith('/skills/bundles/docs/skills')) {
      return reply({
        skills: Object.keys(skills).map((name) => ({ name, description: skills[name].frontmatter.description })),
      });
    }
    const match = pathname.match(/\/skills\/bundles\/docs\/skills\/([^/]+)$/);
    if (match) {
      const name = decodeURIComponent(match[1]);
      if (init.method === 'PUT') {
        const body = JSON.parse(init.body);
        skills[name] = { frontmatter: body.frontmatter, body: body.body };
        return reply({ saved: true });
      }
      if (init.method === 'DELETE') {
        delete skills[name];
        return reply({ deleted: true });
      }
      readCounts[name] = (readCounts[name] ?? 0) + 1;
      return reply(skills[name]);
    }
    return reply({});
  };

  function TabsHarness() {
    const configDraft = useConfigDraft();
    return React.createElement(SectionTabs, {
      defaultKey: 'skills',
      tabs: [
        {
          key: 'settings',
          label: 'Settings',
          render: () => React.createElement('div', null, 'Bundle settings pane'),
        },
        {
          key: 'skills',
          label: 'Skills',
          dirty: hasSkillBundleDraft(configDraft.skillDrafts, 'docs'),
          render: () => React.createElement(SkillsBundleEditor, { bundle: 'docs' }),
        },
      ],
    });
  }

  await mount(React.createElement(TabsHarness), ['/config/skill_bundles/docs?tab=skills']);
  await flush(40);

  const pill = (name) =>
    [...host.querySelectorAll('button[aria-pressed]')].find((b) => b.textContent.trim() === name);
  const tabByLabel = (label) =>
    [...host.querySelectorAll('[role="tab"]')].find((el) => el.textContent.trim() === label);
  const descTextarea = () => host.querySelector('textarea');

  // Open alpha and edit its description.
  await act(async () => pill('alpha').click());
  await flush(40);
  assert.equal(descTextarea().value, 'Alpha loaded');
  await act(async () => setInputValue(descTextarea(), 'Alpha draft'));
  assert.ok(pill('alpha').querySelector('[aria-label="Unsaved changes"]'));
  assert.ok(tabByLabel('Skills').querySelector('[aria-label="Unsaved changes"]'));
  assert.equal(fireBeforeUnload(), true);

  // Switch to beta and edit its description too.
  await act(async () => pill('beta').click());
  await flush(40);
  assert.equal(descTextarea().value, 'Beta loaded');
  await act(async () => setInputValue(descTextarea(), 'Beta draft'));
  assert.ok(pill('alpha').querySelector('[aria-label="Unsaved changes"]'));
  assert.ok(pill('beta').querySelector('[aria-label="Unsaved changes"]'));

  // Switch back to alpha — restores draft without refetching!
  await act(async () => pill('alpha').click());
  await flush(20);
  assert.equal(descTextarea().value, 'Alpha draft');
  assert.equal(readCounts.alpha, 1);

  // Switch to Settings tab (unmounts SkillsBundleEditor) and back to Skills tab.
  await act(async () => tabByLabel('Settings').click());
  assert.match(host.textContent, /Bundle settings pane/);
  assert.ok(tabByLabel('Skills').querySelector('[aria-label="Unsaved changes"]'));
  await act(async () => tabByLabel('Skills').click());
  await flush(40);

  // Both pills show dirty dots immediately after remount.
  assert.ok(pill('alpha').querySelector('[aria-label="Unsaved changes"]'));
  assert.ok(pill('beta').querySelector('[aria-label="Unsaved changes"]'));

  // Clicking alpha hydrates its exact unsaved draft from the shared store.
  await act(async () => pill('alpha').click());
  await flush(40);
  assert.equal(descTextarea().value, 'Alpha draft');

  // Clicking Discard opens ConfirmDialog and does not revert until confirmed.
  const discardBtn = () =>
    [...host.querySelectorAll('button')].find((b) => b.textContent.trim() === 'Discard');
  await act(async () => discardBtn().click());
  const dialog = host.querySelector('[role="dialog"]');
  assert.ok(dialog, 'ConfirmDialog should open on Discard');
  assert.equal(descTextarea().value, 'Alpha draft');

  // Confirm discard reverts alpha only; beta remains dirty.
  const confirmDiscardBtn = [...dialog.querySelectorAll('button')].find(
    (b) => b.textContent.trim() === 'Discard',
  );
  await act(async () => confirmDiscardBtn.click());
  assert.equal(descTextarea().value, 'Alpha loaded');
  assert.equal(pill('alpha').querySelector('[aria-label="Unsaved changes"]'), null);
  assert.ok(pill('beta').querySelector('[aria-label="Unsaved changes"]'));

  // Switch to beta and save -> clears beta draft and removes Skills tab dirty dot.
  await act(async () => pill('beta').click());
  await flush(40);
  assert.equal(descTextarea().value, 'Beta draft');
  const saveBtn = [...host.querySelectorAll('button')].find((b) => b.textContent.trim() === 'Save');
  await act(async () => {
    saveBtn.click();
    await new Promise((done) => setTimeout(done, 40));
  });
  assert.equal(pill('beta').querySelector('[aria-label="Unsaved changes"]'), null);
  assert.equal(tabByLabel('Skills').querySelector('[aria-label="Unsaved changes"]'), null);
  assert.equal(fireBeforeUnload(), false);

  // Edit alpha and archive it -> clears alpha draft from shared store.
  await act(async () => pill('alpha').click());
  await flush(20);
  await act(async () => setInputValue(descTextarea(), 'Alpha before archive'));
  assert.equal(fireBeforeUnload(), true);
  const archiveBtn = [...host.querySelectorAll('button')].find(
    (b) => b.textContent.trim() === 'Archive skill',
  );
  await act(async () => archiveBtn.click());
  const confirmArchiveBtn = [...host.querySelectorAll('button')].find(
    (b) => b.textContent.trim() === 'Confirm archive',
  );
  await act(async () => {
    confirmArchiveBtn.click();
    await new Promise((done) => setTimeout(done, 40));
  });
  assert.equal(fireBeforeUnload(), false);
  assert.equal(tabByLabel('Skills').querySelector('[aria-label="Unsaved changes"]'), null);
});
