// The settings list opens on the common sections; the rest is one click away.
const assert = require('node:assert/strict');
const { test } = require('node:test');
const React = require('react');
const { act } = React;
const { createRoot, jiti } = require('./dom-harness.cjs')();
const SectionNavigator = jiti('../src/components/sections/SectionNavigator.tsx').default;

const section = (key, label, group) => ({ key, label, group, shape: 'direct_form' });
const sections = [
  section('agents', 'Agents', 'Foundation'),
  section('proxy', 'Proxy', 'Network'),
  section('tasks', 'Tasks', 'Operations'),
];

async function render(props = {}) {
  const host = document.body.appendChild(document.createElement('div'));
  const opened = [];
  await act(async () => createRoot(host).render(React.createElement(SectionNavigator, {
    sections, groupOrder: ['Foundation', 'Network', 'Operations'], commonKeys: ['tasks', 'agents'],
    activeSectionKey: null, selectedPath: '/config', onNavigate() {}, onAddToSection() {},
    onSelectSection: key => opened.push(key), refreshKey: 0, ...props,
  })));
  const buttons = () => [...host.querySelectorAll('button')].map(b => b.textContent.trim()).filter(Boolean);
  const click = text => act(async () => [...host.querySelectorAll('button')].find(b => b.textContent.trim() === text).click());
  return { host, buttons, click, opened };
}

test('common sections come first and the rest opens on request', async () => {
  const nav = await render();
  assert.deepEqual(nav.buttons(), ['Tasks', 'Agents', 'Advanced']);
  await nav.click('Advanced');
  assert.deepEqual(nav.buttons(), ['Tasks', 'Agents', 'Advanced', 'Proxy']);
  await nav.click('Proxy');
  assert.deepEqual(nav.opened, ['proxy']);
  await nav.click('Advanced');
  assert.deepEqual(nav.buttons(), ['Tasks', 'Agents', 'Advanced']);
});

test('a link to an advanced section shows it in the list', async () => {
  const nav = await render({ activeSectionKey: 'proxy', selectedPath: '/config/proxy' });
  assert.ok(nav.buttons().includes('Proxy'));
});

test('search reaches advanced sections', async () => {
  const nav = await render();
  const input = nav.host.querySelector('input');
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value').set.call(input, 'proxy');
    input.dispatchEvent(new window.Event('input', { bubbles: true }));
  });
  assert.ok(nav.buttons().some(text => text.startsWith('Proxy')));
});
