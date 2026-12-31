// The settings page edits a short list of sections; the rest stays in config.toml.
const assert = require('node:assert/strict');
const { test } = require('node:test');
const React = require('react');
const { act } = React;
const { createRoot, jiti } = require('./dom-harness.cjs')();
const SectionNavigator = jiti(
  '../src/components/sections/SectionNavigator.tsx',
).default;
const { managedSections } = jiti('../src/lib/managedSections.ts');
const { entityConfigPath } = jiti('../src/lib/entityLinks.ts');

const section = (key, label, group) => ({
  key,
  label,
  group,
  shape: 'direct_form',
});
const sections = [
  section('agents', 'Agents', 'Foundation'),
  section('proxy', 'Proxy', 'Network'),
  section('tasks', 'Tasks', 'Operations'),
];

async function render(props = {}) {
  const host = document.body.appendChild(document.createElement('div'));
  const opened = [];
  await act(async () =>
    createRoot(host).render(
      React.createElement(SectionNavigator, {
        sections: managedSections(sections),
        activeSectionKey: null,
        selectedPath: '/config',
        onNavigate() {},
        onAddToSection() {},
        onSelectSection: (key) => opened.push(key),
        refreshKey: 0,
        ...props,
      }),
    ),
  );
  const buttons = () =>
    [...host.querySelectorAll('button')]
      .map((b) => b.textContent.trim())
      .filter(Boolean);
  const click = (text) =>
    act(async () =>
      [...host.querySelectorAll('button')]
        .find((b) => b.textContent.trim() === text)
        .click(),
    );
  return { host, buttons, click, opened };
}

test('only managed sections are listed, in the client order', async () => {
  const nav = await render();
  assert.deepEqual(nav.buttons(), ['Agents', 'Tasks']);
  await nav.click('Tasks');
  assert.deepEqual(nav.opened, ['tasks']);
});

test('search does not offer a section this client cannot open', async () => {
  const nav = await render();
  const input = nav.host.querySelector('input');
  await act(async () => {
    Object.getOwnPropertyDescriptor(
      window.HTMLInputElement.prototype,
      'value',
    ).set.call(input, 'proxy');
    input.dispatchEvent(new window.Event('input', { bubbles: true }));
  });
  assert.deepEqual(nav.buttons(), []);
});

test('entity links open managed sections only', () => {
  assert.equal(
    entityConfigPath('model-provider', 'openai.main'),
    '/config/providers.models/openai/main',
  );
  assert.equal(entityConfigPath('channel', 'telegram.default'), null);
});
