// The settings form shows a fixed list of fields and saves them in one PATCH.
const assert = require('node:assert/strict');
const { afterEach, test } = require('node:test');
const React = require('react');
const { act } = React;
const { MemoryRouter } = require('react-router-dom');
const { createRoot, jiti } = require('./dom-harness.cjs')();
const FieldForm = jiti('../src/components/sections/FieldForm.tsx').default;
const { ConfigDraftProvider } = jiti('../src/lib/draftStore.tsx');
const { MANAGED_SECTIONS, managedFields } = jiti(
  '../src/lib/managedSections.ts',
);

const entry = (path, value, extra = {}) => ({
  path,
  value,
  category: '',
  kind: 'string',
  type_hint: 'String',
  populated: value !== undefined,
  is_secret: false,
  ...extra,
});

let root;
afterEach(() => act(async () => root?.unmount()));

async function open(prefix, entries, refuse, drifted) {
  const patches = [];
  const asked = [];
  globalThis.fetch = window.fetch = async (url, init = {}) => {
    const { pathname, searchParams } = new URL(url, 'https://reiclaw.test');
    const reply = (body, status = 200) =>
      new Response(JSON.stringify(body), {
        status,
        headers: { 'content-type': 'application/json' },
      });
    if (init.method === 'PATCH') {
      const ops = JSON.parse(init.body);
      patches.push(ops);
      return refuse
        ? reply(refuse, 400)
        : reply({ saved: true, results: ops, warnings: [] });
    }
    if (pathname.endsWith('/config/list')) {
      return reply({ entries, drifted: patches.length ? [] : drifted });
    }
    assert.ok(
      !pathname.endsWith('/config/drift'),
      'form uses the drift from its list response',
    );
    if (pathname.endsWith('/resolve-alias-source')) {
      asked.push(searchParams.get('source'));
      return reply({ source: '', values: ['one', 'two'] });
    }
    return reply({});
  };
  const host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
  await act(async () =>
    root.render(
      React.createElement(
        MemoryRouter,
        null,
        React.createElement(
          ConfigDraftProvider,
          null,
          React.createElement(FieldForm, {
            prefix,
            showDrift: drifted !== undefined,
          }),
        ),
      ),
    ),
  );
  await act(async () => new Promise((done) => setTimeout(done, 20)));
  const input = (path) => host.querySelector(`[id="${path}"]`);
  return {
    host,
    patches,
    asked,
    input,
    labels: () =>
      [...host.querySelectorAll('label')].map((l) => l.getAttribute('for')),
    type: (path, text) =>
      act(async () => {
        Object.getOwnPropertyDescriptor(
          window.HTMLInputElement.prototype,
          'value',
        ).set.call(input(path), text);
        input(path).dispatchEvent(new window.Event('input', { bubbles: true }));
      }),
    save: () =>
      act(async () => {
        [...host.querySelectorAll('button')]
          .find((b) => b.textContent.trim() === 'Save')
          .click();
        await new Promise((done) => setTimeout(done, 20));
      }),
  };
}

test('every managed section has a form', () => {
  for (const section of MANAGED_SECTIONS)
    assert.ok(managedFields(section).length > 0, section);
  assert.deepEqual(managedFields('gateway'), []);
  assert.deepEqual(managedFields('agents_other.main'), []);
});

test('only the listed fields are shown, in form order', async () => {
  const form = await open('agents.main', [
    entry('agents.main.identity.aieos_inline', 'x'),
    entry('agents.main.risk_profile', 'one', { kind: 'alias-ref' }),
    entry('agents.main.model_provider', 'two', { kind: 'alias-ref' }),
  ]);
  assert.deepEqual(form.labels(), [
    'agents.main.model_provider',
    'agents.main.risk_profile',
  ]);
  assert.deepEqual(form.asked.sort(), ['model_providers', 'risk_profiles']);
});

test('an unset notice destination is offered and saved in one request', async () => {
  const form = await open('tasks', []);
  assert.deepEqual(form.labels(), [
    'tasks.reminder_target.bridge',
    'tasks.reminder_target.recipient',
    'tasks.reminder_target.thread_id',
  ]);
  await form.type('tasks.reminder_target.bridge', 'tg');
  await form.type('tasks.reminder_target.recipient', 'chat-1');
  await form.save();
  assert.deepEqual(form.patches, [
    [
      { op: 'replace', path: 'tasks.reminder_target.bridge', value: 'tg' },
      {
        op: 'replace',
        path: 'tasks.reminder_target.recipient',
        value: 'chat-1',
      },
    ],
  ]);
});

test('an untouched secret is not sent and never shown', async () => {
  const form = await open('providers.models.openai.main', [
    entry('providers.models.openai.main.api_key', undefined, {
      is_secret: true,
      populated: true,
    }),
    entry('providers.models.openai.main.uri', 'https://old.test'),
  ]);
  assert.equal(form.input('providers.models.openai.main.api_key'), null);
  await form.type('providers.models.openai.main.uri', 'https://new.test');
  await form.save();
  assert.deepEqual(form.patches, [
    [
      {
        op: 'replace',
        path: 'providers.models.openai.main.uri',
        value: 'https://new.test',
      },
    ],
  ]);
});

test('a managed form shows list drift and refreshes it after saving', async ({
  mock,
}) => {
  mock.property(globalThis, 'Event', window.Event);
  const path = 'skill_bundles.docs.directory';
  const form = await open(
    'skill_bundles.docs',
    [entry(path, 'running-docs')],
    undefined,
    [
      {
        path,
        drifted: true,
        in_memory_value: 'running-docs',
        on_disk_value: 'disk-docs',
      },
    ],
  );
  assert.match(form.host.textContent, /disk-docs/);
  await form.type(path, 'new-docs');
  await form.save();
  assert.doesNotMatch(form.host.textContent, /disk-docs/);
});

test('a refused save keeps the edit and names the field', async () => {
  const path = 'skill_bundles.docs.directory';
  const form = await open('skill_bundles.docs', [entry(path, 'a')], {
    code: 'validation_failed',
    message: 'not allowed',
    path,
  });
  await form.type(path, 'b');
  await form.save();
  assert.equal(form.input(path).value, 'b');
  assert.match(form.host.textContent, /validation_failed: not allowed/);
});
