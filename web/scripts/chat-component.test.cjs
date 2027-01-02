// Exercise the production AgentProvider and WebSocketClient together. Only the
// network and timer clock are controlled; React hooks and event handlers run as-is.
const assert = require('node:assert/strict');
const { test, after } = require('node:test');
const React = require('react');
const { act } = React;
const { dom, createRoot, jiti } = require('./dom-harness.cjs')();
const { AgentProvider, useAgent } = jiti('../src/contexts/AgentContext.tsx');
const { ChatDrafts } = jiti('../src/lib/chatSessions.ts');
const { AgentChatInner } = jiti('../src/pages/AgentChat.tsx');
const { default: ChatWorkspace, launchAlias } = jiti(
  '../src/pages/ChatWorkspace.tsx',
);
const { MemoryRouter } = require('react-router-dom');

const sockets = [];
class Socket {
  static OPEN = 1;
  readyState = 0;
  sent = [];
  constructor(url) {
    this.url = url;
    sockets.push(this);
  }
  send(raw) {
    assert.equal(this.readyState, Socket.OPEN);
    const frame = JSON.parse(raw);
    // The real S2 gateway validates request UUIDs before dispatching /btw.
    if (frame.type === 'turn_control' && frame.op !== 'negotiate') {
      assert.match(
        frame.request_id,
        /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i,
      );
    }
    this.sent.push(frame);
  }
  open() {
    this.readyState = Socket.OPEN;
    this.onopen?.();
  }
  receive(frame) {
    this.onmessage?.({ data: JSON.stringify(frame) });
  }
  close(code = 1000) {
    this.readyState = 3;
    this.onclose?.({ code });
  }
}
globalThis.WebSocket = Socket;
const realSetTimeout = globalThis.setTimeout;
const realClearTimeout = globalThis.clearTimeout;
const timers = new Map();
let timerId = 0;
globalThis.setTimeout = (callback, delay) => {
  const id = ++timerId;
  timers.set(id, { callback, delay });
  return id;
};
globalThis.clearTimeout = (id) => timers.delete(id);
function tick(delay) {
  for (const [id, timer] of [...timers]) {
    if (timer.delay === delay) {
      timers.delete(id);
      timer.callback();
    }
  }
}
const requests = [];
let configuredModel = 'synthetic.model';
globalThis.fetch = async (raw, options = {}) => {
  const url = new URL(raw, window.location.origin);
  const method = options.method ?? 'GET';
  requests.push({ method, path: url.pathname });
  let data;
  if (url.pathname.endsWith('/messages'))
    data = { session_persistence: false, messages: [] };
  else if (url.pathname.endsWith('/abort'))
    data = { status: 'abort_requested' };
  else if (method === 'DELETE' && url.pathname.startsWith('/api/sessions/'))
    data = { deleted: true };
  else if (url.pathname === '/api/status') data = { model: configuredModel };
  else if (url.pathname === '/api/config/list') data = { entries: [] };
  else if (url.pathname === '/api/attachments' && method === 'POST')
    data = { id: 'synthetic-file', file_name: 'note.txt' };
  else if (url.pathname === '/api/config/prop') {
    if (method === 'PUT') configuredModel = JSON.parse(options.body).value;
    data = { value: configuredModel };
  } else throw new Error(`Unexpected API request ${method} ${url.pathname}`);
  return new Response(JSON.stringify(data), { status: 200 });
};
async function update(action) {
  await act(async () => {
    await action();
    await new Promise((resolve) => setImmediate(resolve));
  });
}
function chooseFile(input, body, name, type) {
  return update(() => {
    Object.defineProperty(input, 'files', {
      configurable: true,
      value: [new File([body], name, { type })],
    });
    input.dispatchEvent(new dom.window.Event('change', { bubbles: true }));
  });
}
function AgentProbe({ onValue }) {
  const value = useAgent();
  onValue(value);
  return React.createElement(
    'pre',
    null,
    JSON.stringify({
      messages: value.messages,
      typing: value.typing,
      error: value.error,
      streamingContent: value.streamingContent,
      stopRequested: value.stopRequested,
    }),
  );
}

async function withAgent(token, run, renderChat = false, reload = false) {
  if (!reload) localStorage.clear();
  if (token) localStorage.setItem('reiclaw_token', 'synthetic-owner');
  sockets.length = 0;
  requests.length = 0;
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  let value;
  try {
    await update(() =>
      root.render(
        React.createElement(
          ChatDrafts.Provider,
          { value: new Map() },
          React.createElement(
            AgentProvider,
            { agentAlias: 'test-agent' },
            React.createElement(
              MemoryRouter,
              null,
              React.createElement(AgentProbe, {
                onValue: (next) => {
                  value = next;
                },
              }),
              renderChat &&
                React.createElement(AgentChatInner, {
                  agentAlias: 'test-agent',
                  phone: renderChat === 'phone',
                }),
            ),
          ),
        ),
      ),
    );
    await update(() => sockets[0].open());
    await run({
      get value() {
        return value;
      },
      wire: sockets[0],
      container,
    });
  } finally {
    await update(() => root.unmount());
    container.remove();
    timers.clear();
  }
}
const turnId = 'f1111111-1111-4111-8111-111111111111';
const otherTurnId = 'f2222222-2222-4222-8222-222222222222';
const ready = (epoch = 'epoch-1') => ({
  type: 'turn_ready',
  epoch,
  limits: { replay_events: 128 },
});
const event = (request, seq, inner, turn = turnId) => ({
  type: 'turn_event',
  request_id: request,
  turn_id: turn,
  seq,
  event: inner,
});
const sentMessages = () =>
  sockets
    .flatMap((socket) => socket.sent)
    .filter((frame) => frame.op === 'message' || frame.type === 'message');
const restAborts = () =>
  requests.filter((request) => request.path.endsWith('/abort'));
const sideRequests = () =>
  sockets
    .flatMap((socket) => socket.sent)
    .filter(
      (frame) =>
        frame.type === 'btw' ||
        (frame.op === 'message' && frame.content.startsWith('/btw ')),
    );
const sideAnswers = (ctx) =>
  ctx.value.messages.filter(
    (message) => message.sideQuery && message.role === 'agent',
  );
const persistedMessages = () =>
  JSON.parse(
    localStorage.getItem(
      `reiclaw_chat_history_v1:${localStorage.getItem('reiclaw_session_id.test-agent')}`,
    ),
  ).messages;
async function typeChat(ctx, text) {
  const input = ctx.container.querySelector('textarea');
  assert.equal(
    input.disabled,
    false,
    'the composer stays available for side queries',
  );
  await update(() => {
    Object.getOwnPropertyDescriptor(
      dom.window.HTMLTextAreaElement.prototype,
      'value',
    ).set.call(input, text);
    input.dispatchEvent(new dom.window.Event('input', { bubbles: true }));
  });
  return input;
}

test('the chat view restores the exact caption and attachment indicator without storing upload handles', async () => {
  const originalFetch = globalThis.fetch;
  const caption = '[2026-12-13 10:00:00 UTC] My example';
  let requestedView;
  globalThis.fetch = async (raw, options) => {
    const url = new URL(raw, window.location.origin);
    if (!url.pathname.endsWith('/messages')) return originalFetch(raw, options);
    requestedView = url.searchParams.get('view');
    return new Response(
      JSON.stringify({
        session_persistence: true,
        messages: [
          { role: 'user', content: caption, has_attachments: true },
          { role: 'user', content: '', has_attachments: true },
          { role: 'user', content: '[2026-12-13 11:00:00 UTC] Plain message' },
        ],
      }),
    );
  };
  try {
    await withAgent(
      true,
      async (ctx) => {
        assert.equal(requestedView, 'chat');
        const bubbles = ctx.container.querySelectorAll('.chat-bubble');
        assert.ok(bubbles[0].textContent.includes(caption));
        assert.match(bubbles[1].textContent, /Attachments/);
        assert(!bubbles[2].textContent.includes('UTC'));
        assert(!bubbles[2].textContent.includes('Attachments'));
        assert.equal(persistedMessages()[0].hasAttachments, true);
        await update(() => ctx.wire.receive(ready()));
        await update(() =>
          ctx.value.sendMessage('Another file', ['upload-handle']),
        );
        assert.match(
          [...ctx.container.querySelectorAll('.chat-message')].at(-1)
            .textContent,
          /Attachments/,
        );
        assert(!JSON.stringify(persistedMessages()).includes('upload-handle'));
      },
      'phone',
    );
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('an approval shows the summary, the complete arguments and what is missing', async () =>
  withAgent(
    true,
    async (ctx) => {
      const banner = () =>
        ctx.container.querySelector('[role="alert"][aria-labelledby]');
      const shown = () =>
        [...banner().querySelectorAll('pre')].map((node) => node.textContent);
      const notes = () =>
        [...banner().querySelectorAll('.text-status-warning')]
          .map((node) => node.textContent)
          .filter(Boolean);
      // Raw frame text, so numbers arrive exactly as the Gateway writes them.
      const ask = (request_id, arguments_summary, args, extra = {}) =>
        update(() =>
          ctx.wire.receive({
            ...JSON.parse(`{"arguments":${args ?? null}}`),
            ...(args ? {} : { arguments: undefined }),
            type: 'approval_request',
            tool: 'tachi_start',
            timeout_secs: 60,
            request_id,
            arguments_summary,
            ...extra,
          }),
        );
      await update(() => ctx.wire.receive(ready()));
      await ask('plain', 'task: Review…', '{"task":"Review the whole report"}');
      assert.deepEqual(shown(), [
        'task: Review…',
        '{\n  "task": "Review the whole report"\n}',
      ]);
      assert.deepEqual(notes(), []);
      await ask(
        'masked',
        'task: {"auth":"Delete the draft"}',
        '{"task":"[REDACTED]"}',
      );
      assert.deepEqual(shown(), [
        'task: {"auth":"Delete the draft"}',
        '{\n  "task": "[REDACTED]"\n}',
      ]);
      assert.match(notes().join(), /Some text is hidden/);
      await ask('large', 'token: [redacted]', undefined);
      assert.match(
        notes().join(),
        /Some text is hidden.*complete text was not sent/,
      );
      await ask('number', 'target: …', '{"target":{"id":9007199254740993}}');
      assert.match(notes().join(), /too large to show exactly/);
      await ask('direction', 'path: a\u202eb', '{"path":"a\u202eb"}');
      assert.deepEqual(shown(), [
        'path: a\\u202eb',
        '{\n  "path": "a\\u202eb"\n}',
      ]);
      await ask('once', 'Continue… then report', undefined, { one_shot: true });
      assert.deepEqual(notes(), []);
    },
    true,
  ));

test('a supervised next turn displays every byte and allows a single decision', async () =>
  withAgent(
    true,
    async (ctx) => {
      const summary = JSON.stringify({
        request_id: 'review',
        continue_at_revision: 7,
        task: 'Please inspect the complete review and include the call sites in your report. Preserve this final sentence.',
      });
      const prompt = {
        type: 'approval_request',
        request_id: 'once',
        tool: 'tachi_start',
        arguments_summary: summary,
        timeout_secs: 60,
        one_shot: true,
      };
      await update(() => ctx.wire.receive(ready()));
      await update(() => ctx.wire.receive(prompt));
      const banner = () =>
        ctx.container.querySelector('[role="alert"][aria-labelledby]');
      assert.equal(banner().querySelector('pre').textContent, summary);
      assert.equal(
        document.getElementById(banner().getAttribute('aria-labelledby'))
          .textContent,
        'Tool approval required',
      );
      assert.equal(banner().querySelectorAll('button').length, 2);
      const responses = () =>
        ctx.wire.sent.filter((frame) => frame.type === 'approval_response');
      await update(() => ctx.value.respondToApproval('always'));
      assert.deepEqual(responses(), []);
      await update(() => banner().querySelectorAll('button')[1].click());
      assert.deepEqual(responses(), [
        { type: 'approval_response', request_id: 'once', decision: 'approve' },
      ]);
      assert.equal(banner(), null);
      await update(() =>
        ctx.wire.receive({
          ...prompt,
          request_id: 'ordinary',
          one_shot: undefined,
        }),
      );
      assert.equal(banner().querySelectorAll('button').length, 3);
    },
    true,
  ));

test('launch resumes only an enabled last agent or the sole available agent', () => {
  localStorage.clear();
  const one = { alias: 'one', enabled: true };
  const two = { alias: 'two', enabled: true };
  const old = { alias: 'old', enabled: false };
  assert.equal(launchAlias([one, two]), undefined);
  assert.equal(launchAlias([one, old]), 'one');
  localStorage.setItem(
    'reiclaw-chat-workspace',
    JSON.stringify({ activeAlias: 'old' }),
  );
  assert.equal(launchAlias([old]), undefined);
  assert.equal(launchAlias([old, one, two]), undefined);
  localStorage.setItem(
    'reiclaw-chat-workspace',
    JSON.stringify({ activeAlias: 'two' }),
  );
  assert.equal(launchAlias([two, old, one]), 'two');
  localStorage.setItem('reiclaw-chat-workspace', 'invalid');
  assert.equal(launchAlias([]), undefined);
});

test('root and retired routes land on chat with only enabled agents to choose from', async () => {
  const App = jiti('../src/App.tsx').default;
  const originalFetch = globalThis.fetch;
  const matchMedia = window.matchMedia;
  localStorage.clear();
  localStorage.setItem('reiclaw_token', 'synthetic-owner');
  const keys = ['one', 'disabled', 'two'];
  globalThis.fetch = async (raw, options) => {
    const url = new URL(raw, window.location.origin);
    if (
      url.pathname === '/api/config/map-keys' &&
      url.searchParams.get('path') === 'agents'
    )
      return Response.json({ path: 'agents', keys });
    if (url.pathname === '/api/config/list') {
      const prefix = url.searchParams.get('prefix');
      return Response.json({
        entries: [
          {
            path: prefix + '.enabled',
            value: String(prefix !== 'agents.disabled'),
            populated: true,
          },
        ],
      });
    }
    return originalFetch(raw, options);
  };
  try {
    for (const [route, phone] of [
      ['/', false],
      ['/config/agents', false],
      ['/', true],
    ]) {
      window.matchMedia = () => ({
        matches: phone,
        addEventListener() {},
        removeEventListener() {},
      });
      const container = document.createElement('div');
      const root = createRoot(container);
      try {
        await update(() =>
          root.render(
            React.createElement(
              MemoryRouter,
              { initialEntries: [route] },
              React.createElement(App),
            ),
          ),
        );
        const links = (selector) =>
          [...container.querySelectorAll(selector)].map((link) =>
            link.getAttribute('href'),
          );
        assert.deepEqual(links('main a'), ['/agent/one', '/agent/two']);
        assert.deepEqual(links('aside:first-of-type nav a'), [
          '/agent',
          '/review',
          '/monitor',
          '/pairing',
        ]);
        if (phone) {
          await update(() => container.querySelector('main a').click());
          assert.match(
            container.querySelector('.phone-chat-viewport .phone-chat-title')
              .textContent,
            /one/,
          );
        }
      } finally {
        await update(() => root.unmount());
      }
    }
  } finally {
    globalThis.fetch = originalFetch;
    window.matchMedia = matchMedia;
    window.history.replaceState(null, '', '/');
    localStorage.clear();
  }
});

for (const slowHistory of [false, true]) {
  test(`phone keeps live reminders, drafts and the active split pane with ${slowHistory ? 'late' : 'ready'} history`, () =>
    exercisePhoneWorkspace(slowHistory));
}

async function exercisePhoneWorkspace(slowHistory) {
  localStorage.clear();
  localStorage.setItem('reiclaw_token', 'synthetic-owner');
  localStorage.setItem(
    'reiclaw-chat-workspace',
    JSON.stringify({
      openChats: ['test-agent', 'other-agent', 'third-agent'],
      activeAlias: 'test-agent',
      layout: 'split',
      splitAliases: ['test-agent', 'third-agent'],
    }),
  );
  const originalFetch = globalThis.fetch;
  const delayed = [];
  if (slowHistory) {
    globalThis.fetch = (raw, options) =>
      new URL(raw, window.location.origin).pathname.endsWith('/messages')
        ? new Promise((resolve) =>
            delayed.push(() =>
              resolve(
                new Response(
                  JSON.stringify({
                    session_persistence: true,
                    messages: [
                      { role: 'assistant', content: 'Older saved message' },
                    ],
                  }),
                ),
              ),
            ),
          )
        : originalFetch(raw, options);
  }
  sockets.length = 0;
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  const render = (phone) =>
    root.render(
      React.createElement(
        MemoryRouter,
        null,
        React.createElement(ChatWorkspace, {
          initialAlias: 'test-agent',
          phone,
        }),
      ),
    );
  const pane = (alias) => container.querySelector(`#chat-panel-${alias}`);
  const title = () => container.querySelector('.phone-chat-title');
  async function select(alias) {
    await update(() => title().click());
    await update(() => container.querySelector(`#chat-tab-${alias}`).click());
  }

  try {
    await update(() => render(true));
    assert.equal(sockets.length, 3);
    const [first, second, third] = sockets;
    await update(() => {
      first.open();
      second.open();
      third.open();
      first.receive(ready());
      second.receive(ready());
      third.receive(ready());
    });
    assert.match(title().textContent, /test-agentConnected/);
    assert.equal(pane('other-agent').getAttribute('aria-hidden'), 'true');
    await typeChat({ container: pane('test-agent') }, 'first draft');
    await select('other-agent');
    await typeChat({ container: pane('other-agent') }, 'second task');
    await update(() =>
      pane('other-agent').querySelector('button[aria-label="Send"]').click(),
    );
    const request = second.sent.find(
      (frame) => frame.op === 'message',
    ).request_id;
    await update(() =>
      second.receive({
        type: 'turn_ack',
        request_id: request,
        turn_id: turnId,
        status: 'accepted',
      }),
    );
    await select('test-agent');
    await update(() =>
      second.receive(
        event(request, 1, { type: 'chunk', content: 'Hidden stream' }),
      ),
    );
    await update(() =>
      second.receive({
        type: 'approval_request',
        request_id: 'other-approval',
        tool: 'lookup',
        arguments_summary: 'Full arguments',
        timeout_secs: 60,
        one_shot: true,
      }),
    );
    assert.equal(
      pane('test-agent').querySelector('textarea').value,
      'first draft',
    );
    assert.match(title().textContent, /Activity in another chat/);
    assert.equal(pane('other-agent').getAttribute('aria-hidden'), 'true');
    const reminder = container.querySelector('div[role="status"] button');
    assert.match(reminder.textContent, /Approval needed · other-agent/);
    assert.doesNotMatch(reminder.textContent, /Full arguments/);
    await update(() => reminder.click());
    assert.equal(container.querySelector('div[role="status"] button'), null);
    assert.match(title().textContent, /other-agentTool approval required/);
    assert.match(pane('other-agent').textContent, /Hidden stream/);
    assert.equal(
      pane('other-agent').querySelector('.chat-approval pre').textContent,
      'Full arguments',
    );
    await update(() =>
      pane('other-agent')
        .querySelector('.chat-approval button:last-child')
        .click(),
    );
    assert.deepEqual(second.sent.at(-1), {
      type: 'approval_response',
      request_id: 'other-approval',
      decision: 'approve',
    });
    await select('test-agent');
    await update(() =>
      second.receive(
        event(request, 2, {
          type: 'done',
          full_response: 'Finished in another tab',
        }),
      ),
    );
    await update(() =>
      second.receive(
        event(request, 3, { type: 'turn_terminal', outcome: 'done' }),
      ),
    );
    const activity = container.querySelector('div[role="status"] button');
    assert.match(activity.textContent, /New activity · other-agent/);
    assert.doesNotMatch(activity.textContent, /Finished in another tab/);
    if (slowHistory) {
      assert.equal(delayed.length, 3);
      await update(() => {
        for (const resolve of delayed) resolve();
      });
      assert.match(pane('third-agent').textContent, /Older saved message/);
      assert.match(
        container.querySelector('div[role="status"] button').textContent,
        /New activity · other-agent/,
      );
    }
    await update(() => activity.click());
    assert.match(pane('other-agent').textContent, /Finished in another tab/);
    assert.equal(container.querySelector('div[role="status"] button'), null);
    await update(() => render(false));
    assert.deepEqual(sockets, [first, second, third]);
    assert.equal(pane('test-agent').getAttribute('aria-hidden'), 'false');
    assert.equal(pane('other-agent').getAttribute('aria-hidden'), 'false');
    assert.equal(pane('third-agent').getAttribute('aria-hidden'), 'true');
    assert.equal(
      pane('test-agent').querySelector('textarea').value,
      'first draft',
    );
  } finally {
    globalThis.fetch = originalFetch;
    await update(() => root.unmount());
    container.remove();
    window.history.replaceState(null, '', '/');
    timers.clear();
  }
}

test('phone Return keeps dictated text editable, and photo handles only go with Send', async () =>
  withAgent(
    true,
    async (ctx) => {
      await update(() => ctx.wire.receive(ready()));
      const input = await typeChat(ctx, 'Review this photo');
      await update(() =>
        input.dispatchEvent(
          new dom.window.KeyboardEvent('keydown', {
            key: 'Enter',
            bubbles: true,
            cancelable: true,
          }),
        ),
      );
      assert.equal(sentMessages().length, 0);
      assert.equal(input.value, 'Review this photo');
      const photo = ctx.container.querySelector('input[capture="environment"]');
      assert.equal(photo.accept, 'image/*');
      await chooseFile(photo, 'fixture', 'test.jpg', 'image/jpeg');
      assert.equal(
        requests.filter((r) => r.path === '/api/attachments').length,
        1,
      );
      assert.equal(sentMessages().length, 0);
      await update(() =>
        ctx.container.querySelector('button[aria-label="Send"]').click(),
      );
      assert.deepEqual(sentMessages().at(-1).attachments, ['synthetic-file']);
    },
    'phone',
  ));

test('phone composer sends a scoped attachment while steering and Stop retains the original target', async () =>
  withAgent(
    true,
    async (ctx) => {
      await update(() =>
        ctx.wire.receive({ ...ready(), capabilities: ['steer'] }),
      );
      await update(() => ctx.value.sendMessage('original task'));
      const request = sentMessages().at(-1).request_id;
      await update(() =>
        ctx.wire.receive({
          type: 'turn_ack',
          request_id: request,
          turn_id: turnId,
          status: 'accepted',
        }),
      );
      const fileInput = ctx.container.querySelector('input[type="file"]');
      await chooseFile(fileInput, 'synthetic', 'note.txt', 'text/plain');
      const composer = ctx.container.querySelector('.chat-composer');
      assert.match(
        composer.querySelector('.chat-attachments').textContent,
        /note.txt/,
      );
      await typeChat(ctx, 'Use the attached note');
      await update(() =>
        composer
          .querySelector('button[aria-label="Update instructions"]')
          .click(),
      );
      const steer = ctx.wire.sent.at(-1);
      assert.equal(steer.op, 'steer');
      assert.equal(steer.parent_request_id, request);
      assert.equal(steer.turn_id, turnId);
      assert.deepEqual(steer.attachments, ['synthetic-file']);
      assert.equal(composer.querySelector('.chat-attachments'), null);
      await update(() =>
        composer.querySelector('button[aria-label="Stop"]').click(),
      );
      assert.equal(ctx.wire.sent.at(-1).op, 'cancel');
      assert.equal(ctx.wire.sent.at(-1).request_id, request);
    },
    'phone',
  ));

async function cacheLivePrompt() {
  let request;
  await withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    await update(() => ctx.value.sendMessage('Repeat this', ['upload-handle']));
    request = sentMessages().at(-1).request_id;
    await update(() =>
      ctx.wire.receive({
        type: 'turn_ack',
        status: 'accepted',
        request_id: request,
        turn_id: turnId,
      }),
    );
    await update(() =>
      ctx.wire.receive(
        event(request, 1, {
          type: 'approval_request',
          tool: 'file_read',
          request_id: 'consent',
          timeout_secs: 60,
        }),
      ),
    );
  });
  return request;
}

async function reloadWithHistory(messages, late, run) {
  const fetch = globalThis.fetch;
  let complete;
  const response = new Promise((resolve) => {
    complete = () =>
      resolve(
        new Response(JSON.stringify({ session_persistence: true, messages })),
      );
  });
  if (!late) complete();
  globalThis.fetch = (raw, options) =>
    new URL(raw, window.location.origin).pathname.endsWith('/messages')
      ? response
      : fetch(raw, options);
  try {
    await withAgent(true, (ctx) => run(ctx, complete), false, true);
  } finally {
    globalThis.fetch = fetch;
  }
}

for (const late of [false, true]) {
  test(`refresh keeps the pending prompt once when HTTP history arrives ${late ? 'last' : 'first'}`, async () => {
    const request = await cacheLivePrompt();
    await reloadWithHistory([], late, async (ctx, complete) => {
      assert.equal(
        ctx.value.messages.length,
        0,
        'cached prompt waits for its live identity',
      );
      await update(() =>
        ctx.wire.receive({ ...ready(), request_id: request, turn_id: turnId }),
      );
      if (late) await update(complete);
      assert.deepEqual(
        ctx.value.messages.map((m) => m.content),
        ['Repeat this'],
      );
      assert.equal(ctx.value.messages[0].hasAttachments, true);
      assert.equal(
        ctx.wire.sent.filter((frame) => frame.op === 'resume').length,
        1,
      );
      await update(() =>
        ctx.wire.receive(
          event(request, 1, { type: 'done', full_response: 'Done.' }),
        ),
      );
      await update(() =>
        ctx.wire.receive(
          event(request, 2, { type: 'turn_terminal', outcome: 'done' }),
        ),
      );
      assert.deepEqual(
        ctx.value.messages.map((m) => m.content),
        ['Repeat this', 'Done.'],
      );
      assert.deepEqual(sentMessages(), []);
    });
  });

  test(`a request spanning the history snapshot preserves earlier identical prompts with HTTP ${late ? 'last' : 'first'}`, async () => {
    const request = await cacheLivePrompt();
    await reloadWithHistory(
      [
        { role: 'system', content: 'hidden' },
        {
          role: 'user',
          content: 'Repeat this',
          created_at: '2026-12-13T03:00:00Z',
        },
        { role: 'assistant', content: 'Earlier answer' },
        // The HTTP read finished after commit. The open socket will replay this turn.
        { role: 'user', content: 'Repeat this', has_attachments: true },
        { role: 'assistant', content: 'New answer' },
      ],
      late,
      async (ctx, complete) => {
        await update(() =>
          ctx.wire.receive({
            type: 'session_start',
            message_count: 3,
            session_id: localStorage.getItem('reiclaw_session_id.test-agent'),
          }),
        );
        await update(() =>
          ctx.wire.receive({
            ...ready(),
            request_id: request,
            turn_id: turnId,
          }),
        );
        if (late) await update(complete);
        await update(() =>
          ctx.wire.receive(
            event(request, 1, { type: 'done', full_response: 'New answer' }),
          ),
        );
        await update(() =>
          ctx.wire.receive(
            event(request, 2, { type: 'turn_terminal', outcome: 'done' }),
          ),
        );
        assert.deepEqual(
          ctx.value.messages.map((m) => m.content),
          ['Repeat this', 'Earlier answer', 'Repeat this', 'New answer'],
        );
        assert.equal(
          ctx.value.messages[0].timestamp.toISOString(),
          '2026-12-13T03:00:00.000Z',
        );
        assert.equal(ctx.value.messages[2].id, request);
        assert.deepEqual(sentMessages(), []);
      },
    );
  });
}

test('local /help during negotiation survives alongside the confirmed prompt', async () => {
  const request = await cacheLivePrompt();
  await withAgent(
    true,
    async (ctx) => {
      await typeChat(ctx, '/help');
      await update(() =>
        ctx.container.querySelector('button[aria-label="Send"]').click(),
      );
      const help = ctx.value.messages.at(-1);
      assert.ok(help?.ephemeral);
      await update(() =>
        ctx.wire.receive({ ...ready(), request_id: request, turn_id: turnId }),
      );
      assert.deepEqual(
        ctx.value.messages.map((m) => m.content),
        ['Repeat this', help.content],
      );
      assert.deepEqual(
        persistedMessages().map((m) => m.content),
        ['Repeat this'],
      );
      assert.deepEqual(sentMessages(), []);
    },
    'phone',
    true,
  );
});

test('without server persistence a matching terminal confirms the prompt but never reopens consent', async () => {
  const request = await cacheLivePrompt();
  await withAgent(
    true,
    async (ctx) => {
      await update(() => ctx.wire.receive(ready()));
      const replay = {
        type: 'turn_replay',
        epoch: 'epoch-1',
        request_id: request,
        turn_id: turnId,
        terminal: true,
        events: [
          event(request, 1, {
            type: 'approval_request',
            request_id: 'expired',
            tool: 'file_read',
          }),
        ],
      };
      await update(() => ctx.wire.receive({ ...replay, turn_id: otherTurnId }));
      assert.deepEqual(ctx.value.messages, []);
      await update(() => ctx.wire.receive(replay));
      await update(() => ctx.wire.receive(replay));
      assert.deepEqual(
        ctx.value.messages.map((m) => m.content),
        ['Repeat this'],
      );
      assert.equal(ctx.value.messages[0].hasAttachments, true);
      assert.equal(ctx.value.pendingApproval, null);
      assert.equal(ctx.value.typing, false);
      assert.deepEqual(
        persistedMessages().map((m) => m.content),
        ['Repeat this'],
      );
      assert.deepEqual(sentMessages(), []);
    },
    false,
    true,
  );
});

for (const via of [
  'turn_replay',
  'turn_event',
  'reconnect',
  'restart',
  'unknown',
  'another turn',
  'clear',
  'new request',
]) {
  test(`a commit racing an idle turn_ready refreshes only its own untouched history after ${via}`, async () => {
    const request = await cacheLivePrompt();
    let reads = 0;
    const fetch = globalThis.fetch;
    globalThis.fetch = async (raw, options) => {
      if (!new URL(raw, window.location.origin).pathname.endsWith('/messages'))
        return fetch(raw, options);
      return new Response(
        JSON.stringify({
          session_persistence: true,
          messages:
            ++reads === 1
              ? []
              : [
                  { role: 'user', content: 'Committed caption' },
                  { role: 'assistant', content: 'Result' },
                ],
        }),
      );
    };
    try {
      await withAgent(
        true,
        async (ctx) => {
          await update(() => ctx.wire.receive(ready()));
          assert.equal(
            ctx.wire.sent.filter(
              (m) => m.op === 'resume' && m.request_id === request,
            ).length,
            1,
          );
          assert.deepEqual(ctx.value.messages, []);
          const terminal = {
            type: 'turn_replay',
            epoch: 'epoch-1',
            request_id: request,
            turn_id: turnId,
            terminal: true,
          };
          await update(() =>
            ctx.wire.receive({ ...terminal, turn_id: otherTurnId }),
          );
          await update(() =>
            ctx.wire.receive({ ...terminal, epoch: 'epoch-2' }),
          );
          await update(() =>
            ctx.wire.receive({ ...terminal, terminal: false }),
          );
          assert.equal(reads, 1);
          assert.equal(ctx.value.typing, false);
          let wire = ctx.wire;
          if (
            ['reconnect', 'restart', 'unknown', 'another turn'].includes(via)
          ) {
            if (via === 'unknown')
              await update(() =>
                wire.receive({
                  type: 'turn_ack',
                  status: 'unknown',
                  epoch: 'epoch-1',
                  request_id: request,
                }),
              );
            await update(() => wire.close(1006));
            await update(() => tick(1000));
            wire = sockets.at(-1);
            await update(() => wire.open());
            const negotiation =
              via === 'another turn'
                ? {
                    ...ready(),
                    request_id: 'another-request',
                    turn_id: otherTurnId,
                  }
                : ready(via === 'restart' ? 'epoch-2' : 'epoch-1');
            await update(() => wire.receive(negotiation));
            const resumes = wire.sent.filter((m) => m.op === 'resume');
            assert.deepEqual(
              resumes.map((m) => [m.epoch, m.request_id, m.after_seq]),
              via === 'reconnect' ? [['epoch-1', request, 0]] : [],
            );
            assert.equal(ctx.value.typing, false);
            assert.deepEqual(ctx.value.messages, []);
          }
          if (via === 'clear') await update(() => ctx.value.clearAllMessages());
          if (via === 'new request')
            await update(() => ctx.value.sendMessage('Next turn'));
          await update(() =>
            wire.receive({
              ...terminal,
              type: via === 'turn_event' ? via : 'turn_replay',
            }),
          );
          await update(() => wire.receive(terminal));
          const untouched = via.startsWith('turn_') || via === 'reconnect';
          assert.equal(reads, untouched ? 2 : 1);
          assert.deepEqual(
            ctx.value.messages.map((m) => m.content),
            untouched
              ? ['Committed caption', 'Result']
              : via === 'new request'
                ? ['Next turn']
                : [],
          );
          assert.equal(sentMessages().length, via === 'new request' ? 1 : 0);
          assert.ok(
            !sockets.some((s) =>
              s.sent.some((m) => m.type === 'approval_response'),
            ),
          );
        },
        false,
        true,
      );
    } finally {
      globalThis.fetch = fetch;
    }
  });
}

test('a second refresh can still verify the hidden question until the receipt arrives', async () => {
  const request = await cacheLivePrompt();
  const terminal = {
    type: 'turn_replay',
    epoch: 'epoch-1',
    request_id: request,
    turn_id: turnId,
    terminal: true,
  };
  for (const confirmed of [false, true]) {
    await withAgent(
      true,
      async (ctx) => {
        await update(() => ctx.wire.receive(ready()));
        assert.deepEqual(
          ctx.wire.sent
            .filter((m) => m.op === 'resume')
            .map((m) => m.request_id),
          [request],
        );
        assert.deepEqual(ctx.value.messages, []);
        if (confirmed) {
          await update(() => ctx.wire.receive(terminal));
          assert.deepEqual(
            ctx.value.messages.map((m) => m.content),
            ['Repeat this'],
          );
        }
        assert.deepEqual(sentMessages(), []);
        assert.equal(ctx.value.pendingApproval, null);
        assert.ok(!ctx.wire.sent.some((m) => m.type === 'approval_response'));
      },
      false,
      true,
    );
  }
});

for (const history of ['disabled', 'failed', 'delayed', 'first read pending']) {
  test(`a confirmed idle receipt survives a refresh with history ${history}`, async () => {
    const request = await cacheLivePrompt();
    const terminal = {
      type: 'turn_replay',
      epoch: 'epoch-1',
      request_id: request,
      turn_id: turnId,
      terminal: true,
    };
    const fetch = globalThis.fetch;
    let reads = 0;
    let finish;
    const delayed = new Promise((resolve) => {
      finish = resolve;
    });
    const response = (messages) =>
      new Response(
        JSON.stringify({
          session_persistence: history !== 'disabled',
          messages,
        }),
      );
    globalThis.fetch = async (raw, options) => {
      if (!new URL(raw, window.location.origin).pathname.endsWith('/messages'))
        return fetch(raw, options);
      if (++reads === 1)
        return history === 'first read pending' ? delayed : response([]);
      if (reads === 2) {
        if (history === 'delayed') return delayed;
        throw new Error('History unavailable');
      }
      return response(
        reads === 3
          ? []
          : [
              { role: 'user', content: 'Repeat this' },
              { role: 'assistant', content: 'Result' },
            ],
      );
    };
    try {
      const local = history === 'disabled';
      for (const reload of [false, true]) {
        await withAgent(
          true,
          async (ctx) => {
            await update(() => ctx.wire.receive(ready()));
            assert.deepEqual(
              ctx.wire.sent
                .filter((m) => m.op === 'resume')
                .map((m) => m.request_id),
              local && reload ? [] : [request],
            );
            if (!local || !reload)
              await update(() => ctx.wire.receive(terminal));
            if (local) assert.equal(reads, reload ? 2 : 1);
            assert.deepEqual(
              ctx.value.messages.map((m) => m.content),
              local ? ['Repeat this'] : reload ? ['Repeat this', 'Result'] : [],
            );
            assert.deepEqual(
              persistedMessages().map((m) => m.content),
              !local && reload ? ['Repeat this', 'Result'] : ['Repeat this'],
            );
            assert.deepEqual(sentMessages(), []);
            assert.equal(ctx.value.pendingApproval, null);
            assert.ok(
              !ctx.wire.sent.some((m) => m.type === 'approval_response'),
            );
          },
          false,
          true,
        );
        if (!reload) await update(() => finish(response([])));
      }
    } finally {
      globalThis.fetch = fetch;
    }
  });
}

test('the receipt read cannot share a stale pending history request or be overwritten by it', async () => {
  const request = await cacheLivePrompt();
  const fetch = globalThis.fetch;
  let finish,
    reads = 0;
  const stale = new Promise((resolve) => {
    finish = resolve;
  });
  const response = (messages) =>
    new Response(JSON.stringify({ session_persistence: true, messages }));
  globalThis.fetch = (raw, options) => {
    if (!new URL(raw, window.location.origin).pathname.endsWith('/messages'))
      return fetch(raw, options);
    return ++reads === 1
      ? stale
      : Promise.resolve(
          response([
            { role: 'user', content: 'Repeat this' },
            { role: 'assistant', content: 'Done' },
          ]),
        );
  };
  try {
    await withAgent(
      true,
      async (ctx) => {
        await update(() => ctx.wire.receive(ready()));
        await update(() =>
          ctx.wire.receive({
            type: 'turn_replay',
            epoch: 'epoch-1',
            request_id: request,
            turn_id: turnId,
            terminal: true,
          }),
        );
        await update(() => finish(response([])));
        assert.equal(reads, 2);
        assert.deepEqual(
          ctx.value.messages.map((m) => m.content),
          ['Repeat this', 'Done'],
        );
        assert.deepEqual(
          persistedMessages().map((m) => m.content),
          ['Repeat this', 'Done'],
        );
        assert.deepEqual(sentMessages(), []);
        assert.ok(!ctx.wire.sent.some((m) => m.type === 'approval_response'));
      },
      false,
      true,
    );
  } finally {
    globalThis.fetch = fetch;
  }
});

for (const sameEpoch of [true, false]) {
  test(`an admission with no ack yet is bound to its ${sameEpoch ? 'own' : 'old'} negotiated epoch`, async () => {
    let request;
    await withAgent(true, async (ctx) => {
      await update(() => ctx.value.sendMessage('Sent before negotiation'));
      assert.deepEqual(sentMessages(), []);
      await update(() => ctx.wire.receive(ready()));
      request = sentMessages().at(-1).request_id;
    });
    await withAgent(
      true,
      async (ctx) => {
        await update(() =>
          ctx.wire.receive({
            ...ready(sameEpoch ? 'epoch-1' : 'epoch-2'),
            request_id: request,
            turn_id: turnId,
          }),
        );
        assert.deepEqual(
          ctx.value.messages.map((m) => m.content),
          sameEpoch ? ['Sent before negotiation'] : [],
        );
        assert.deepEqual(sentMessages(), []);
      },
      false,
      true,
    );
  });
}

for (const action of ['delete', 'clear']) {
  test(`a late HTTP history cannot undo ${action} after a confirmed replay`, async () => {
    const request = await cacheLivePrompt();
    await reloadWithHistory(
      [{ role: 'user', content: 'Old row' }],
      true,
      async (ctx, complete) => {
        await update(() =>
          ctx.wire.receive({
            type: 'session_start',
            message_count: 1,
            session_id: localStorage.getItem('reiclaw_session_id.test-agent'),
          }),
        );
        await update(() =>
          ctx.wire.receive({
            ...ready(),
            request_id: request,
            turn_id: turnId,
          }),
        );
        assert.equal(ctx.value.messages.at(-1).id, request);
        await update(() =>
          action === 'delete'
            ? ctx.value.deleteMessage(request)
            : ctx.value.clearAllMessages(),
        );
        await update(complete);
        assert.deepEqual(ctx.value.messages, []);
        assert.deepEqual(persistedMessages(), []);
        assert.deepEqual(sentMessages(), []);
      },
    );
  });
}

for (const mismatch of ['turn', 'epoch', 'request', 'clear', 'settled']) {
  test(`refresh discards an unconfirmed prompt after ${mismatch}`, async () => {
    const request = await cacheLivePrompt();
    await withAgent(
      true,
      async (ctx) => {
        assert.equal(ctx.value.messages.length, 0);
        if (mismatch === 'clear')
          await update(() => ctx.value.clearAllMessages());
        const binding =
          mismatch === 'settled'
            ? ready()
            : {
                ...ready(mismatch === 'epoch' ? 'epoch-2' : 'epoch-1'),
                request_id:
                  mismatch === 'request'
                    ? 'a1111111-1111-4111-8111-111111111111'
                    : request,
                turn_id: mismatch === 'turn' ? otherTurnId : turnId,
              };
        await update(() => ctx.wire.receive(binding));
        assert.deepEqual(ctx.value.messages, []);
        assert.deepEqual(sentMessages(), []);
      },
      false,
      true,
    );
  });
}

test('a fresh page resumes the approval turn without resending the instruction', async () =>
  withAgent(true, async (ctx) => {
    const request = 'a1111111-1111-4111-8111-111111111111';
    await update(() =>
      ctx.wire.receive({
        type: 'approval_request',
        request_id: 'once',
        tool: 'tachi_start',
        arguments_summary: 'Check the caller',
        timeout_secs: 60,
        one_shot: true,
      }),
    );
    await update(() =>
      ctx.wire.receive({ ...ready(), request_id: request, turn_id: turnId }),
    );
    assert.equal(ctx.value.typing, true);
    assert.deepEqual(
      ctx.wire.sent.filter((frame) => frame.op === 'resume'),
      [
        {
          type: 'turn_control',
          version: 1,
          op: 'resume',
          epoch: 'epoch-1',
          request_id: request,
          after_seq: 0,
        },
      ],
    );
    assert.equal(ctx.value.pendingApproval.requestId, 'once');
    await update(() => ctx.value.respondToApproval('approve'));
    assert.deepEqual(
      ctx.wire.sent.filter((frame) => frame.type === 'approval_response'),
      [{ type: 'approval_response', request_id: 'once', decision: 'approve' }],
    );
    const done = event(request, 2, {
      type: 'done',
      full_response: 'Instruction accepted.',
    });
    await update(() =>
      ctx.wire.receive(
        event(
          'another',
          1,
          { type: 'done', full_response: 'unrelated' },
          otherTurnId,
        ),
      ),
    );
    await update(() => ctx.wire.receive(done));
    assert.equal(ctx.value.messages.length, 0, 'wait for the replay prefix');
    await update(() =>
      ctx.wire.receive({
        type: 'turn_replay',
        request_id: request,
        turn_id: turnId,
        last_seq: 2,
        events: [
          event(request, 1, { type: 'chunk', content: 'Instruction ' }),
          done,
        ],
      }),
    );
    await update(() =>
      ctx.wire.receive(
        event(request, 3, { type: 'turn_terminal', outcome: 'done' }),
      ),
    );
    assert.equal(ctx.value.typing, false);
    assert.deepEqual(
      ctx.value.messages.map((m) => m.content),
      ['Instruction accepted.'],
    );
    assert.deepEqual(sentMessages(), []);
  }));

test('a fresh replay completes a cached pending tool exactly once, even before the first chunk', async () => {
  const request = 'a1111111-1111-4111-8111-111111111111';
  const call = { type: 'tool_call', id: 'lookup-1', name: 'lookup', args: {} };
  const result = {
    type: 'tool_result',
    id: call.id,
    name: call.name,
    output: 'found',
  };
  const binding = { ...ready(), request_id: request, turn_id: turnId };
  await withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(binding));
    await update(() => ctx.wire.receive(event(request, 1, call)));
    assert.equal(
      persistedMessages().filter((m) => m.toolCall?.id === call.id).length,
      1,
    );
  });
  for (const expected of [undefined, 'found']) {
    await withAgent(
      true,
      async (ctx) => {
        assert.equal(ctx.value.messages.filter((m) => m.toolCall).length, 1);
        assert.equal(ctx.value.messages[0].toolCall.output, expected);
        await update(() => ctx.wire.receive(binding));
        await update(() =>
          ctx.wire.receive({
            type: 'turn_replay',
            request_id: request,
            turn_id: turnId,
            last_seq: 2,
            events: [event(request, 1, call), event(request, 2, result)],
          }),
        );
        assert.deepEqual(
          ctx.value.messages.map((m) => m.toolCall?.output),
          ['found'],
        );
        assert.deepEqual(sentMessages(), []);
      },
      false,
      true,
    );
  }
});

for (const next of [false, true, 'reconnect']) {
  test(`the recovered terminal retires its original approval and preserves a later one (${next})`, async () =>
    withAgent(true, async (ctx) => {
      const request = 'a1111111-1111-4111-8111-111111111111';
      const prompt = {
        type: 'approval_request',
        request_id: 'original',
        tool: 'lookup',
        timeout_secs: 60,
      };
      await update(() => ctx.wire.receive(prompt));
      const binding = { ...ready(), request_id: request, turn_id: turnId };
      await update(() => ctx.wire.receive(binding));
      assert.equal(ctx.value.pendingApproval.requestId, prompt.request_id);
      if (next === 'reconnect') {
        await update(() => ctx.wire.close(1006));
        await update(() => tick(1000));
        ctx.wire = sockets.at(-1);
        await update(() => ctx.wire.open());
      }
      await update(() => ctx.wire.receive(prompt));
      if (next === 'reconnect') await update(() => ctx.wire.receive(binding));
      await update(() =>
        ctx.wire.receive(
          event(request, 1, {
            type: 'done',
            full_response: 'Handled elsewhere.',
          }),
        ),
      );
      if (next === true)
        await update(() => ctx.wire.receive({ ...prompt, request_id: 'next' }));
      await update(() =>
        ctx.wire.receive(
          event(request, 2, { type: 'turn_terminal', outcome: 'done' }),
        ),
      );
      assert.equal(
        ctx.value.pendingApproval?.requestId,
        next === true ? 'next' : undefined,
      );
      assert.equal(
        ctx.wire.sent.some((frame) => frame.type === 'approval_response'),
        false,
      );
    }));
}

for (const lateReady of [true, false]) {
  test(`clear before negotiation retires recovery even if the old socket ${lateReady ? 'negotiates' : 'stays silent'}`, async () =>
    withAgent(true, async (ctx) => {
      const binding = {
        ...ready(),
        request_id: 'a1111111-1111-4111-8111-111111111111',
        turn_id: turnId,
      };
      const stale = event(binding.request_id, 1, {
        type: 'done',
        full_response: 'Old reply.',
      });
      const originalFetch = globalThis.fetch;
      let release;
      const pendingDelete = new Promise((resolve) => {
        release = resolve;
      });
      globalThis.fetch = async (raw, options) => {
        if (options?.method !== 'DELETE') return originalFetch(raw, options);
        await pendingDelete;
        return Response.json({ error: 'Session not found' }, { status: 404 });
      };
      try {
        await update(() => ctx.value.addLocalMessage('Old transcript.'));
        await update(() => ctx.value.clearAllMessages());
        assert.equal(sockets.length, 1);
        if (lateReady) {
          await update(() => ctx.wire.receive(binding));
          await update(() => ctx.wire.receive(stale));
        }
        await update(release);
        const replacement = sockets.at(-1);
        assert.notEqual(replacement, ctx.wire);
        await update(() => replacement.open());
        await update(() => replacement.receive(binding));
        await update(() => replacement.receive(stale));
        assert.equal(
          sockets.some((socket) =>
            socket.sent.some((frame) => frame.op === 'resume'),
          ),
          false,
        );
        assert.equal(ctx.value.typing, false);
        assert.deepEqual(ctx.value.messages, []);
        assert.deepEqual(persistedMessages(), []);
      } finally {
        release();
        globalThis.fetch = originalFetch;
      }
    }));
}

test('a fresh binding never displaces a queued message or crosses an epoch change', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.value.sendMessage('my new request'));
    await update(() =>
      ctx.wire.receive({ ...ready(), request_id: 'busy', turn_id: turnId }),
    );
    assert.equal(sentMessages().length, 1);
    assert.equal(
      ctx.wire.sent.some((frame) => frame.op === 'resume'),
      false,
    );
    await update(() => ctx.wire.close());
    await update(() => tick(1000));
    const replacement = sockets.at(-1);
    await update(() => replacement.open());
    await update(() =>
      replacement.receive({
        ...ready('epoch-2'),
        request_id: 'newer',
        turn_id: otherTurnId,
      }),
    );
    assert.equal(ctx.value.typing, false);
    assert.ok(ctx.value.messages.some((m) => m.notice));
    assert.equal(
      replacement.sent.some((frame) =>
        ['resume', 'message', 'cancel'].includes(frame.op),
      ),
      false,
    );
  }));

test('idle /btw uses the side-query contract and renders a temporary answer without a main turn', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    await update(() => ctx.value.sendMessage('/btw summarize the context'));
    const query = sideRequests()[0];
    assert.ok(query.id.startsWith('btw-'));
    assert.equal(query.type, 'btw');
    assert.equal(query.request_id, undefined);
    assert.equal(
      query.epoch,
      undefined,
      'the dedicated read-only frame is accepted after S2 negotiation',
    );
    assert.equal(ctx.value.typing, false);
    await update(() =>
      ctx.wire.receive({
        type: 'ack',
        id: query.id,
        status: 'accepted',
        turn: 'btw',
        durable: false,
      }),
    );
    await update(() =>
      ctx.wire.receive({
        type: 'btw_response',
        id: query.id,
        content: 'Synthetic side answer.',
      }),
    );
    assert.deepEqual(
      sideAnswers(ctx).map((message) => message.content),
      ['Synthetic side answer.'],
    );
    assert.ok(ctx.value.messages.every((message) => message.ephemeral));
    assert.deepEqual(persistedMessages(), []);
    assert.equal(ctx.value.typing, false);
    assert.equal(ctx.value.error, null);
    await update(() => ctx.value.sendMessage('next ordinary task'));
    assert.equal(
      ctx.value.typing,
      true,
      'a side query never occupies main-turn admission',
    );
  }));

test('busy /btw receipts, results and failures preserve streaming, approval and Stop correlation', async () =>
  withAgent(true, async (ctx) => {
    await update(() =>
      ctx.wire.receive({ ...ready(), capabilities: ['steer'] }),
    );
    await update(() => ctx.value.sendMessage('main task'));
    const parent = sentMessages()[0].request_id;
    await update(() =>
      ctx.wire.receive({
        type: 'turn_ack',
        request_id: parent,
        turn_id: turnId,
        status: 'accepted',
      }),
    );
    await update(() =>
      ctx.wire.receive(
        event(parent, 1, { type: 'chunk', content: 'main output' }),
      ),
    );
    await update(() =>
      ctx.wire.receive(
        event(parent, 2, {
          type: 'approval_request',
          request_id: 'synthetic-approval',
          tool: 'shell',
          timeout_secs: 60,
        }),
      ),
    );
    await update(() =>
      assert.equal(ctx.value.steerMessage('/btw side question'), true),
    );
    const query = sideRequests()[0];
    assert.equal(
      ctx.wire.sent.some((frame) => frame.op === 'steer'),
      false,
      '/btw cannot become a correction',
    );
    await update(() =>
      ctx.wire.receive({
        type: 'ack',
        id: query.id,
        status: 'accepted',
        turn: 'btw',
        durable: false,
      }),
    );
    assert.equal(ctx.value.pendingApproval.requestId, 'synthetic-approval');
    assert.equal(ctx.value.canSteer, true);
    await update(() => ctx.value.abortSession());
    assert.deepEqual(ctx.wire.sent.at(-1), {
      type: 'turn_control',
      version: 1,
      op: 'cancel',
      epoch: 'epoch-1',
      request_id: parent,
      turn_id: turnId,
    });
    for (const receipt of [
      {
        type: 'btw_error',
        id: query.id,
        message: 'synthetic provider failure',
      },
      { type: 'error', id: query.id, code: 'BTW_BUSY' },
      { type: 'btw_response', id: query.id, content: 'late duplicate answer' },
    ])
      await update(() => ctx.wire.receive(receipt));
    assert.ok(
      sideAnswers(ctx)[0].content.includes('synthetic provider failure'),
    );
    assert.equal(ctx.value.typing, true);
    assert.equal(ctx.value.stopRequested, true);
    assert.equal(ctx.value.streamingContent, 'main output');
    assert.deepEqual(
      persistedMessages().map((message) => message.content),
      ['main task'],
    );
    await update(() =>
      ctx.wire.receive(
        event(parent, 3, { type: 'turn_terminal', outcome: 'aborted' }),
      ),
    );
    assert.equal(ctx.value.typing, false);
    assert.equal(ctx.value.stopRequested, false);
  }));

test('side queries correlate out of order, bound concurrency and ignore duplicates or other clients', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    for (let i = 0; i < 4; i++)
      await update(() =>
        assert.equal(ctx.value.sendSideQuery(`question ${i}`), true),
      );
    await update(() =>
      assert.equal(ctx.value.sendSideQuery('over capacity'), false),
    );
    assert.equal(sideRequests().length, 4);
    const queries = sideRequests();
    const ids = sideAnswers(ctx).map((message) => message.id);
    await update(() =>
      ctx.wire.receive({
        type: 'btw_response',
        id: queries[3].id,
        full_response: 'answer 3',
      }),
    );
    await update(() =>
      ctx.wire.receive({ type: 'error', id: queries[1].id, code: 'BTW_BUSY' }),
    );
    await update(() =>
      ctx.wire.receive({
        type: 'btw_response',
        id: queries[0].id,
        content: 'answer 0',
      }),
    );
    await update(() =>
      ctx.wire.receive({
        type: 'btw_response',
        id: queries[3].id,
        content: 'duplicate answer',
      }),
    );
    await update(() =>
      ctx.wire.receive({
        type: 'btw_response',
        id: 'btw-other-client',
        content: 'unrelated answer',
      }),
    );
    assert.deepEqual(
      sideAnswers(ctx).map((message) => message.id),
      ids,
      'results replace their own pending bubble',
    );
    assert.equal(sideAnswers(ctx)[0].content, 'answer 0');
    assert.ok(sideAnswers(ctx)[1].content.includes('BTW_BUSY'));
    assert.equal(sideAnswers(ctx)[3].content, 'answer 3');
    assert.equal(
      ctx.value.messages.some(
        (message) => message.content === 'unrelated answer',
      ),
      false,
    );
    await update(() =>
      assert.equal(ctx.value.sendSideQuery('a freed slot'), true),
    );
    assert.equal(ctx.value.typing, false);
  }));

test('side-query request ids cannot hide ordinary tool events with the same id prefix', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    await update(() => ctx.value.sendMessage('main task with a tool'));
    const parent = sentMessages()[0].request_id;
    await update(() =>
      ctx.wire.receive({
        type: 'turn_ack',
        request_id: parent,
        turn_id: turnId,
        status: 'accepted',
      }),
    );
    await update(() => ctx.value.sendSideQuery('concurrent side question'));
    await update(() =>
      ctx.wire.receive(
        event(parent, 1, {
          type: 'tool_call',
          id: 'btw-synthetic-tool-call',
          name: 'lookup',
          args: {},
        }),
      ),
    );
    await update(() =>
      ctx.wire.receive(
        event(parent, 2, {
          type: 'tool_result',
          id: 'btw-synthetic-tool-call',
          name: 'lookup',
          output: 'ordinary tool result',
        }),
      ),
    );
    assert.equal(
      ctx.value.messages.find((message) => message.toolCall)?.toolCall.output,
      'ordinary tool result',
    );
    assert.equal(ctx.value.typing, true);
    assert.equal(ctx.value.error, null);
  }));

test('side-query validation rejects attachments and invalid UTF-8 byte lengths without losing main state', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    await update(() =>
      assert.equal(
        ctx.value.sendSideQuery('with a file', ['synthetic-handle']),
        false,
      ),
    );
    await update(() => assert.equal(ctx.value.sendSideQuery('  '), false));
    await update(() =>
      assert.equal(ctx.value.sendSideQuery('界'.repeat(5462)), false),
    );
    assert.equal(sideRequests().length, 0);
    assert.ok(
      ctx.value.messages.some((message) =>
        message.content.includes('attachments'),
      ),
    );
    assert.equal(ctx.value.typing, false);
    await update(() =>
      assert.equal(ctx.value.sendSideQuery('x'.repeat(16 * 1024)), true),
    );
    assert.equal(
      sideRequests().length,
      1,
      'the exact byte limit remains usable',
    );
  }));

test('side queries never queue before ready or replay after disconnect while the main turn resumes', async () =>
  withAgent(true, async (ctx) => {
    await update(() =>
      assert.equal(ctx.value.sendSideQuery('before ready'), false),
    );
    await update(() => ctx.wire.receive(ready()));
    assert.equal(sideRequests().length, 0);
    await update(() => ctx.value.sendMessage('main task'));
    const parent = sentMessages()[0].request_id;
    await update(() =>
      ctx.wire.receive({
        type: 'turn_ack',
        request_id: parent,
        turn_id: turnId,
        status: 'accepted',
      }),
    );
    await update(() => ctx.value.sendSideQuery('lost on disconnect'));
    const query = sideRequests()[0];
    await update(() => ctx.wire.close(1006));
    assert.ok(sideAnswers(ctx)[0].content.includes('unknown'));
    await update(() =>
      assert.equal(ctx.value.sendSideQuery('while disconnected'), false),
    );
    await update(() => tick(1000));
    const replacement = sockets.at(-1);
    await update(() => replacement.open());
    await update(() => replacement.receive(ready()));
    assert.equal(sideRequests().length, 1);
    assert.deepEqual(
      replacement.sent
        .filter((frame) => frame.op === 'resume')
        .map((frame) => frame.request_id),
      [parent],
    );
    await update(() =>
      replacement.receive({
        type: 'btw_response',
        id: query.id,
        content: 'late answer',
      }),
    );
    await update(() =>
      replacement.receive({
        type: 'error',
        id: query.id,
        code: 'BTW_UNAVAILABLE',
      }),
    );
    assert.equal(ctx.value.typing, true);
    assert.ok(sideAnswers(ctx)[0].content.includes('unknown'));
  }));

test('a timed-out side query stays retired and its late error cannot stop a new main turn', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    await update(() => ctx.value.sendSideQuery('timeout question'));
    const query = sideRequests()[0];
    await update(() => tick(65_000));
    assert.ok(sideAnswers(ctx)[0].content.includes('unknown'));
    await update(() => ctx.value.sendMessage('successor main task'));
    await update(() =>
      ctx.wire.receive({
        type: 'error',
        id: query.id,
        code: 'BTW_FAILED',
        message: 'late error',
      }),
    );
    await update(() =>
      ctx.wire.receive({
        type: 'btw_response',
        id: query.id,
        content: 'late answer',
      }),
    );
    assert.equal(ctx.value.typing, true);
    assert.ok(sideAnswers(ctx)[0].content.includes('unknown'));
    assert.equal(sideRequests().length, 1);
  }));

for (const retirement of ['clear', 'model switch']) {
  test(`${retirement} retires side queries before replacing the attachment`, async () =>
    withAgent(true, async (ctx) => {
      await update(() => ctx.wire.receive(ready()));
      await update(() => ctx.value.sendSideQuery('old attachment question'));
      const query = sideRequests()[0];
      await update(() =>
        retirement === 'clear'
          ? ctx.value.clearAllMessages()
          : ctx.value.switchModel('synthetic.next-model'),
      );
      const replacement = sockets.at(-1);
      assert.notEqual(replacement, ctx.wire);
      await update(() => replacement.open());
      await update(() => replacement.receive(ready()));
      await update(() =>
        ctx.wire.receive({
          type: 'btw_response',
          id: query.id,
          content: 'old socket answer',
        }),
      );
      await update(() =>
        replacement.receive({
          type: 'btw_response',
          id: query.id,
          content: 'old broadcast answer',
        }),
      );
      assert.equal(sideRequests().length, 1);
      assert.equal(
        sideAnswers(ctx).some((message) => message.content.endsWith('answer')),
        false,
      );
      if (retirement === 'clear') assert.equal(ctx.value.messages.length, 0);
      else assert.ok(sideAnswers(ctx)[0].content.includes('unknown'));
      await update(() =>
        assert.equal(ctx.value.sendSideQuery('new attachment question'), true),
      );
    }));
}

test('legacy side queries use id and keep both answers and admission errors out of the main stream', async () =>
  withAgent(false, async (ctx) => {
    await update(() => ctx.value.sendMessage('legacy main task'));
    await update(() =>
      ctx.wire.receive({ type: 'chunk', content: 'legacy output' }),
    );
    await update(() => ctx.value.sendSideQuery('legacy side question'));
    const query = sideRequests()[0];
    assert.equal(query.type, 'btw');
    assert.ok(query.id);
    assert.equal(query.request_id, undefined);
    assert.equal(query.content, '/btw legacy side question');
    await update(() =>
      ctx.wire.receive({
        type: 'ack',
        id: query.id,
        status: 'accepted',
        turn: 'btw',
        durable: false,
      }),
    );
    await update(() =>
      ctx.wire.receive({
        type: 'btw_response',
        id: query.id,
        content: 'legacy side answer',
      }),
    );
    await update(() => ctx.value.sendSideQuery('legacy refused question'));
    await update(() =>
      ctx.wire.receive({
        type: 'error',
        id: sideRequests()[1].id,
        code: 'BTW_UNAVAILABLE',
        message: 'unavailable',
      }),
    );
    assert.equal(sideAnswers(ctx)[0].content, 'legacy side answer');
    assert.ok(sideAnswers(ctx)[1].content.includes('unavailable'));
    assert.equal(ctx.value.streamingContent, 'legacy output');
    assert.equal(ctx.value.typing, true);
    await update(() => ctx.value.abortSession());
    assert.equal(
      restAborts().length,
      1,
      'side requests cannot change legacy Stop routing',
    );
  }));

test('chat composer recognizes idle /btw and its slash escape, and renders the temporary answer', async () =>
  withAgent(
    true,
    async (ctx) => {
      await update(() => ctx.wire.receive(ready()));
      const input = await typeChat(ctx, '/btw idle question');
      await update(() =>
        input.dispatchEvent(
          new dom.window.KeyboardEvent('keydown', {
            key: 'Enter',
            bubbles: true,
          }),
        ),
      );
      assert.equal(
        sideRequests().length,
        1,
        '/btw reaches the gateway instead of an unknown-command notice',
      );
      assert.equal(input.value, '');
      await update(() =>
        ctx.wire.receive({
          type: 'btw_response',
          id: sideRequests()[0].id,
          content: 'Visible side answer',
        }),
      );
      assert.ok(
        [...ctx.container.querySelectorAll('.chat-markdown')].some(
          (node) => node.textContent === 'Visible side answer',
        ),
      );
      assert.ok(
        ctx.container.textContent.includes(
          'Side query · not saved in chat history',
        ),
      );
      await typeChat(ctx, '//btw escaped question');
      await update(() =>
        ctx.container.querySelector('button[aria-label="Ask aside"]').click(),
      );
      assert.equal(sideRequests()[1].content, '/btw escaped question');
      assert.equal(ctx.value.typing, false);
    },
    true,
  ));

for (const steering of [false, true]) {
  test(`chat composer keeps busy /btw separate from steering (capability=${steering})`, async () =>
    withAgent(
      true,
      async (ctx) => {
        await update(() =>
          ctx.wire.receive({
            ...ready(),
            capabilities: steering ? ['steer'] : [],
          }),
        );
        await update(() => ctx.value.sendMessage('main task'));
        const parent = sentMessages().at(-1).request_id;
        await update(() =>
          ctx.wire.receive({
            type: 'turn_ack',
            request_id: parent,
            turn_id: turnId,
            status: 'accepted',
          }),
        );
        if (steering)
          await update(() =>
            assert.equal(ctx.value.steerMessage('pending correction'), true),
          );
        const input = await typeChat(ctx, '/btw busy question');
        await update(() =>
          input.dispatchEvent(
            new dom.window.KeyboardEvent('keydown', {
              key: 'Enter',
              bubbles: true,
            }),
          ),
        );
        assert.equal(sideRequests().length, 1);
        const query = sideRequests()[0];
        await update(() =>
          ctx.wire.receive({
            type: 'ack',
            id: query.id,
            status: 'accepted',
            turn: 'btw',
            durable: false,
          }),
        );
        await update(() =>
          ctx.wire.receive({
            type: 'btw_response',
            id: query.id,
            content: 'Busy side answer',
          }),
        );
        assert.ok(
          [...ctx.container.querySelectorAll('.chat-markdown')].some(
            (node) => node.textContent === 'Busy side answer',
          ),
        );
        assert.equal(
          ctx.value.steeringPending,
          steering,
          'side-query completion cannot settle a pending correction',
        );
        assert.equal(ctx.value.typing, true);
        assert.ok(ctx.container.querySelector('button[aria-label="Stop"]'));
        assert.equal(
          ctx.wire.sent.filter((frame) => frame.op === 'steer').length,
          steering ? 1 : 0,
        );
        await update(() =>
          ctx.container.querySelector('button[aria-label="Stop"]').click(),
        );
        assert.equal(ctx.wire.sent.at(-1).request_id, parent);
        assert.equal(ctx.wire.sent.at(-1).op, 'cancel');
      },
      true,
    ));
}

test('chat composer keeps attachments and text when /btw rejects them, then sends after removal', async () =>
  withAgent(
    true,
    async (ctx) => {
      await update(() => ctx.wire.receive(ready()));
      const fileInput = ctx.container.querySelector('input[type="file"]');
      await chooseFile(fileInput, 'synthetic', 'note.txt', 'text/plain');
      assert.ok(ctx.container.textContent.includes('note.txt'));
      await typeChat(ctx, '/btw with attachment');
      await update(() =>
        ctx.container.querySelector('button[aria-label="Ask aside"]').click(),
      );
      assert.equal(sideRequests().length, 0);
      assert.equal(
        ctx.container.querySelector('textarea').value,
        '/btw with attachment',
      );
      assert.ok(
        ctx.container.textContent.includes(
          'Side queries do not accept attachments',
        ),
      );
      assert.ok(ctx.container.textContent.includes('note.txt'));
      await update(() =>
        ctx.container
          .querySelector('button[aria-label="Remove attachment"]')
          .click(),
      );
      await update(() =>
        ctx.container.querySelector('button[aria-label="Ask aside"]').click(),
      );
      assert.equal(sideRequests().length, 1);
      assert.equal(sideRequests()[0].attachments, undefined);
    },
    true,
  ));

test('explicit steering is negotiated, scoped and never replaces ordinary turn correlation', async () =>
  withAgent(true, async (ctx) => {
    await update(() =>
      ctx.wire.receive({ ...ready(), capabilities: ['steer'] }),
    );
    await update(() => ctx.value.sendMessage('original task'));
    const parent = sentMessages().at(-1).request_id;
    assert.equal(
      ctx.value.canSteer,
      false,
      'wait for authoritative turn identity',
    );
    await update(() =>
      ctx.wire.receive({
        type: 'turn_ack',
        request_id: parent,
        turn_id: turnId,
        status: 'accepted',
      }),
    );
    assert.equal(ctx.value.canSteer, true);
    await update(() =>
      assert.equal(
        ctx.value.steerMessage('correct destination', ['scoped-file']),
        true,
      ),
    );
    const correction = ctx.wire.sent.at(-1);
    assert.equal(correction.op, 'steer');
    assert.equal(correction.parent_request_id, parent);
    assert.equal(correction.turn_id, turnId);
    assert.equal(correction.epoch, 'epoch-1');
    assert.deepEqual(correction.attachments, ['scoped-file']);
    assert.notEqual(correction.request_id, parent);
    assert.equal(ctx.value.steeringPending, true);
    await update(() => ctx.value.sendMessage('ordinary busy input'));
    assert.equal(sentMessages().length, 1);
    await update(() =>
      ctx.wire.receive({
        ...correction,
        type: 'turn_steer_ack',
        turn_id: otherTurnId,
        status: 'accepted',
      }),
    );
    assert.equal(ctx.value.steeringPending, true, 'wrong target ACK is inert');
    await update(() =>
      ctx.wire.receive({
        ...correction,
        type: 'turn_steer_ack',
        status: 'accepted',
      }),
    );
    assert.equal(ctx.value.steeringPending, false);
    assert.equal(ctx.value.typing, true, 'steer ACK cannot settle the task');
    await update(() => ctx.value.abortSession());
    assert.equal(
      ctx.wire.sent.at(-1).request_id,
      parent,
      'Stop keeps the original admission identity',
    );
    assert.equal(ctx.value.canSteer, false);
    await update(() =>
      assert.equal(ctx.value.steerMessage('after cancel'), false),
    );
  }));

test('steering is unavailable without server opt-in and late receipts cannot affect a successor', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    await update(() => ctx.value.sendMessage('original task'));
    const parent = sentMessages().at(-1).request_id;
    await update(() =>
      ctx.wire.receive({
        type: 'turn_ack',
        request_id: parent,
        turn_id: turnId,
        status: 'accepted',
      }),
    );
    assert.equal(ctx.value.canSteer, false);
    await update(() =>
      assert.equal(ctx.value.steerMessage('unsupported'), false),
    );
    await update(() => ctx.wire.close());
    await update(() => tick(1_000));
    const reconnected = sockets.at(-1);
    await update(() => reconnected.open());
    await update(() =>
      reconnected.receive({ ...ready(), capabilities: ['steer'] }),
    );
    await update(() =>
      assert.equal(ctx.value.steerMessage('receipt lost'), true),
    );
    const correction = reconnected.sent.at(-1);
    await update(() => tick(5_000));
    assert.equal(ctx.value.steeringPending, false);
    assert.equal(
      sockets
        .flatMap((socket) => socket.sent)
        .filter((frame) => frame.op === 'steer').length,
      1,
      'unknown receipt is never resent',
    );
    await update(() =>
      reconnected.receive(
        event(parent, 1, { type: 'turn_terminal', outcome: 'done' }),
      ),
    );
    await update(() => ctx.value.sendMessage('successor'));
    const successor = sentMessages().at(-1).request_id;
    await update(() =>
      reconnected.receive({
        type: 'turn_ack',
        request_id: successor,
        turn_id: otherTurnId,
        status: 'accepted',
      }),
    );
    await update(() =>
      assert.equal(ctx.value.steerMessage('new correction'), true),
    );
    await update(() =>
      reconnected.receive({
        ...correction,
        type: 'turn_steer_ack',
        status: 'accepted',
      }),
    );
    assert.equal(
      ctx.value.steeringPending,
      true,
      'old receipt cannot clear a new pending correction',
    );
    await update(() => reconnected.close());
    assert.equal(
      ctx.value.steeringPending,
      false,
      'disconnect settles as unknown without queueing',
    );
  }));

test('Clear chat retires pending steering before a new attachment can send', async () =>
  withAgent(true, async (ctx) => {
    await update(() =>
      ctx.wire.receive({ ...ready(), capabilities: ['steer'] }),
    );
    await update(() => ctx.value.sendMessage('old task'));
    const parent = sentMessages().at(-1).request_id;
    await update(() =>
      ctx.wire.receive({
        type: 'turn_ack',
        request_id: parent,
        turn_id: turnId,
        status: 'accepted',
      }),
    );
    await update(() =>
      assert.equal(ctx.value.steerMessage('pending old correction'), true),
    );
    const oldCorrection = ctx.wire.sent.at(-1);
    await update(() => ctx.value.clearAllMessages());
    assert.equal(ctx.value.steeringPending, false);
    assert.equal(ctx.value.canSteer, false);
    const replacement = sockets.at(-1);
    await update(() => replacement.open());
    await update(() =>
      replacement.receive({ ...ready(), capabilities: ['steer'] }),
    );
    await update(() => ctx.value.sendMessage('new task'));
    assert.equal(sentMessages().at(-1).content, 'new task');
    const successor = sentMessages().at(-1).request_id;
    await update(() =>
      replacement.receive({
        type: 'turn_ack',
        request_id: successor,
        turn_id: otherTurnId,
        status: 'accepted',
      }),
    );
    await update(() =>
      assert.equal(ctx.value.steerMessage('new correction'), true),
    );
    await update(() =>
      ctx.wire.receive({
        ...oldCorrection,
        type: 'turn_steer_ack',
        status: 'accepted',
      }),
    );
    assert.equal(
      ctx.value.steeringPending,
      true,
      'retired attachment cannot settle a replacement control',
    );
  }));

test('anonymous pairing-disabled chat uses its supported legacy contract', async () =>
  withAgent(false, async ({ value, wire }) => {
    assert.equal(
      wire.sent.length,
      0,
      'S2 cannot negotiate without an authenticated subject',
    );
    await update(() => value.sendMessage('anonymous chat', ['scoped-handle']));
    const sent = wire.sent[0];
    assert.equal(sent.type, 'message');
    assert.equal(sent.content, 'anonymous chat');
    assert.deepEqual(sent.attachments, ['scoped-handle']);
    assert.ok(sent.request_id);
    await update(() => value.abortSession());
    assert.equal(
      restAborts().length,
      1,
      'legacy Stop retains its existing endpoint',
    );
    await update(() => wire.receive({ type: 'aborted' }));
  }));

test('Stop withdraws an unsent request before turn_ready without a session abort', async () =>
  withAgent(true, async (ctx) => {
    assert.equal(ctx.wire.sent[0].op, 'negotiate');
    await update(() => ctx.value.sendMessage('must not run'));
    assert.equal(sentMessages().length, 0);
    assert.equal(ctx.value.typing, true);
    await update(() => ctx.value.abortSession());
    assert.equal(ctx.value.typing, false);
    assert.equal(restAborts().length, 0);
    await update(() => ctx.wire.receive(ready()));
    assert.equal(
      sentMessages().length,
      0,
      'ready cannot resurrect the cancelled queue entry',
    );
    await update(() => ctx.value.sendMessage('explicit next request'));
    assert.deepEqual(
      sentMessages().map((frame) => frame.content),
      ['explicit next request'],
    );
  }));

for (const refusal of [
  { type: 'turn_error', op: 'negotiate', code: 'AUTHENTICATION_REQUIRED' },
  { type: 'error', code: 'BRIDGE_OPERATION_DENIED', message: 'Access denied' },
]) {
  test(`negotiation refusal ${refusal.code} settles queued requests and blocks late flush`, async () =>
    withAgent(true, async (ctx) => {
      await update(() => ctx.value.sendMessage('queued before refusal'));
      await update(() => ctx.wire.receive(refusal));
      assert.equal(ctx.value.typing, false);
      assert.equal(ctx.value.connected, false);
      assert.ok(ctx.value.error.includes(refusal.code));
      await update(() => ctx.wire.receive(ready()));
      await update(() =>
        ctx.value.sendMessage('cannot send on refused transport'),
      );
      assert.equal(sentMessages().length, 0);
      assert.equal(restAborts().length, 0);
    }));
}

test('Stop waits for an ACK-bound turn id and ignores stale cancellation acknowledgements', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    await update(() => ctx.value.sendMessage('sent but not acknowledged'));
    const request = sentMessages()[0].request_id;
    await update(() => ctx.value.abortSession());
    assert.equal(
      ctx.value.typing,
      true,
      'sent work has not been confirmed stopped',
    );
    assert.equal(ctx.value.stopRequested, true);
    assert.equal(restAborts().length, 0);
    assert.equal(
      ctx.wire.sent.filter((frame) => frame.op === 'cancel').length,
      0,
    );
    await update(() =>
      ctx.wire.receive({
        type: 'turn_ack',
        status: 'accepted',
        request_id: request,
        turn_id: turnId,
      }),
    );
    assert.deepEqual(
      ctx.wire.sent.find((frame) => frame.op === 'cancel'),
      {
        type: 'turn_control',
        version: 1,
        op: 'cancel',
        epoch: 'epoch-1',
        request_id: request,
        turn_id: turnId,
      },
    );
    await update(() =>
      ctx.wire.receive(
        event(request, 1, { type: 'turn_terminal', outcome: 'aborted' }),
      ),
    );
    assert.equal(ctx.value.typing, false);
    assert.equal(ctx.value.stopRequested, false);
    const oldAck = {
      type: 'turn_cancel_ack',
      request_id: request,
      turn_id: turnId,
      status: 'requested',
    };
    await update(() => ctx.wire.receive(oldAck));
    assert.equal(
      ctx.value.stopRequested,
      false,
      'late acknowledgement cannot revive a settled Stop badge',
    );
    await update(() => ctx.value.sendMessage('next turn'));
    const nextRequest = sentMessages()[1].request_id;
    await update(() =>
      ctx.wire.receive({
        type: 'turn_ack',
        status: 'accepted',
        request_id: nextRequest,
        turn_id: otherTurnId,
      }),
    );
    await update(() => ctx.wire.receive(oldAck));
    assert.equal(
      ctx.value.stopRequested,
      false,
      'old cancellation cannot affect a later turn',
    );
    assert.equal(ctx.value.typing, true);
  }));

test('Stop survives reconnect and binds to the replayed request without resending it', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    await update(() => ctx.value.sendMessage('unknown admission'));
    const request = sentMessages()[0].request_id;
    await update(() => ctx.wire.close(1006));
    await update(() => ctx.value.abortSession());
    await update(() => tick(1000));
    const reconnect = sockets.at(-1);
    await update(() => reconnect.open());
    await update(() => reconnect.receive(ready()));
    assert.ok(
      reconnect.sent.some(
        (frame) => frame.op === 'resume' && frame.request_id === request,
      ),
    );
    assert.equal(sentMessages().length, 1);
    await update(() =>
      reconnect.receive({
        type: 'turn_replay',
        request_id: request,
        turn_id: turnId,
        events: [],
        last_seq: 0,
        terminal: false,
      }),
    );
    assert.ok(
      reconnect.sent.some(
        (frame) =>
          frame.op === 'cancel' &&
          frame.request_id === request &&
          frame.turn_id === turnId,
      ),
    );
    assert.equal(restAborts().length, 0);
    assert.equal(ctx.value.typing, true);
    await update(() =>
      reconnect.receive(
        event(request, 1, { type: 'turn_terminal', outcome: 'aborted' }),
      ),
    );
    assert.equal(ctx.value.typing, false);
  }));

test('losing authentication on reconnect never downgrades a sent S2 request', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    await update(() => ctx.value.sendMessage('possibly admitted'));
    await update(() => ctx.wire.close(1006));
    localStorage.removeItem('reiclaw_token');
    await update(() => tick(1000));
    const reconnect = sockets.at(-1);
    await update(() => reconnect.open());
    assert.equal(reconnect.sent[0].op, 'negotiate');
    await update(() => ctx.value.abortSession());
    await update(() =>
      reconnect.receive({
        type: 'turn_error',
        op: 'negotiate',
        code: 'AUTHENTICATION_REQUIRED',
      }),
    );
    assert.equal(sentMessages().length, 1);
    assert.equal(restAborts().length, 0);
    assert.ok(
      ctx.value.messages.some(
        (message) => message.notice && message.content.includes('outcome'),
      ),
    );
    assert.equal(ctx.value.typing, false);
  }));

for (const refused of [false, true]) {
  test(`S2 stays required after ${refused ? 'refused' : 'interrupted'} initial negotiation and token loss`, async () =>
    withAgent(true, async (ctx) => {
      await update(() => ctx.value.sendMessage('initially queued request'));
      if (refused) {
        await update(() =>
          ctx.wire.receive({
            type: 'turn_error',
            op: 'negotiate',
            code: 'AUTHENTICATION_REQUIRED',
          }),
        );
      }
      await update(() => ctx.wire.close(1006));
      localStorage.removeItem('reiclaw_token');
      await update(() => tick(1000));
      const reconnect = sockets.at(-1);
      await update(() => reconnect.open());
      assert.equal(reconnect.sent[0].op, 'negotiate');
      await update(() => ctx.value.abortSession());
      await update(() => reconnect.receive(ready()));
      assert.equal(
        sentMessages().length,
        0,
        'neither refused nor locally stopped work can execute later',
      );
      assert.equal(restAborts().length, 0);
    }));
}

test('a model-switch client preserves the previous attachment S2 requirement', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    localStorage.removeItem('reiclaw_token');
    await update(() => ctx.value.switchModel('synthetic.next'));
    const replacement = sockets.at(-1);
    assert.notEqual(replacement, ctx.wire);
    await update(() => replacement.open());
    assert.equal(replacement.sent[0].op, 'negotiate');
    assert.equal(restAborts().length, 0);
  }));

for (const negotiated of [false, true]) {
  test(`Clear chat preserves S2 after token loss ${negotiated ? 'after' : 'before'} initial ready`, async () =>
    withAgent(true, async (ctx) => {
      if (negotiated) await update(() => ctx.wire.receive(ready()));
      localStorage.removeItem('reiclaw_token');
      await update(() => ctx.value.clearAllMessages());
      assert.ok(
        requests.some(
          (request) =>
            request.method === 'DELETE' &&
            request.path.startsWith('/api/sessions/'),
        ),
      );
      const replacement = sockets.at(-1);
      assert.notEqual(replacement, ctx.wire);
      await update(() => replacement.open());
      assert.equal(
        replacement.sent[0]?.op,
        'negotiate',
        'history reset cannot downgrade the selected contract',
      );
      await update(() => ctx.value.sendMessage('queued on the replacement'));
      assert.equal(sentMessages().length, 0);
      await update(() =>
        ctx.wire.receive({
          type: 'turn_error',
          op: 'negotiate',
          code: 'AUTHENTICATION_REQUIRED',
        }),
      );
      assert.equal(
        ctx.value.connected,
        true,
        'a stale callback cannot reject the replacement',
      );
      assert.equal(ctx.value.typing, true);
      await update(() => ctx.value.abortSession());
      assert.equal(
        restAborts().length,
        0,
        'Stop must not fall back to session REST abort',
      );
      assert.equal(ctx.value.typing, false);
      await update(() => replacement.receive(ready()));
      assert.equal(
        sentMessages().length,
        0,
        'ready cannot send the withdrawn request',
      );
    }));
}

test('a changed process epoch settles sent uncertainty without replaying the message', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    await update(() => ctx.value.sendMessage('old epoch request'));
    await update(() => ctx.wire.close(1006));
    await update(() => tick(1000));
    const reconnect = sockets.at(-1);
    await update(() => reconnect.open());
    await update(() => reconnect.receive(ready('epoch-2')));
    assert.equal(ctx.value.typing, false);
    assert.equal(sentMessages().length, 1);
    assert.ok(
      ctx.value.messages.some(
        (message) => message.notice && message.content.includes('outcome'),
      ),
    );
    assert.equal(
      reconnect.sent.filter((frame) => frame.op !== 'negotiate').length,
      0,
    );
  }));

test('an unsent request queued on reconnect belongs to the new epoch when ready', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    await update(() => ctx.wire.close(1006));
    await update(() => tick(1000));
    const reconnect = sockets.at(-1);
    await update(() => reconnect.open());
    await update(() => ctx.value.sendMessage('new epoch request'));
    await update(() => reconnect.receive(ready('epoch-2')));
    const sent = sentMessages()[0];
    assert.equal(sent.epoch, 'epoch-2');
    assert.equal(ctx.value.typing, true);
    assert.equal(
      ctx.value.messages.some(
        (message) => message.notice && message.content.includes('outcome'),
      ),
      false,
    );
    await update(() =>
      reconnect.receive(
        event(sent.request_id, 1, {
          type: 'done',
          full_response: 'new epoch response',
        }),
      ),
    );
    await update(() =>
      reconnect.receive(
        event(sent.request_id, 2, { type: 'turn_terminal', outcome: 'done' }),
      ),
    );
    assert.ok(
      ctx.value.messages.some(
        (message) => message.content === 'new epoch response',
      ),
    );
  }));

test('a gap replay recovers the entire cached prefix before applying an early live terminal', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    await update(() => ctx.value.sendMessage('replay the result'));
    const request = sentMessages()[0].request_id;
    const terminal = event(request, 131, {
      type: 'turn_terminal',
      outcome: 'done',
    });
    await update(() => ctx.wire.receive(terminal));
    assert.equal(ctx.value.typing, true, 'terminal waits for earlier events');
    const events = [
      event(request, 1, {
        type: 'tool_call',
        name: 'lookup',
        id: 'call-1',
        args: {},
      }),
      event(request, 2, {
        type: 'tool_result',
        name: 'lookup',
        id: 'call-1',
        output: 'recovered result',
      }),
      ...Array.from({ length: 126 }, (_, index) =>
        event(request, index + 3, { type: 'chunk', content: 'x' }),
      ),
      terminal,
    ];
    await update(() =>
      ctx.wire.receive({
        type: 'turn_replay',
        request_id: request,
        turn_id: turnId,
        events,
        gap: true,
        terminal: true,
        last_seq: 131,
      }),
    );
    assert.equal(
      ctx.value.messages.find((message) => message.toolCall)?.toolCall.output,
      'recovered result',
    );
    assert.equal(ctx.value.streamingContent, 'x'.repeat(126));
    assert.equal(ctx.value.typing, false);
  }));

test('an earlier replay gap cannot discard recoverable events beyond that snapshot', async () =>
  withAgent(true, async (ctx) => {
    await update(() => ctx.wire.receive(ready()));
    await update(() => ctx.value.sendMessage('two replay batches'));
    const request = sentMessages()[0].request_id;
    await update(() =>
      ctx.wire.receive({
        type: 'turn_replay',
        request_id: request,
        turn_id: turnId,
        events: [
          event(request, 1, { type: 'thinking', content: 'trace' }),
          event(request, 3, { type: 'chunk', content: 'A' }),
        ],
        gap: true,
        last_seq: 3,
        terminal: false,
      }),
    );
    const terminal = event(request, 6, {
      type: 'turn_terminal',
      outcome: 'done',
    });
    await update(() => ctx.wire.receive(terminal));
    assert.equal(ctx.value.typing, true, 'the old gap only covered seq <= 3');
    await update(() => tick(3000));
    assert.ok(
      ctx.wire.sent.some(
        (frame) => frame.op === 'resume' && frame.after_seq === 3,
      ),
    );
    await update(() =>
      ctx.wire.receive({
        type: 'turn_replay',
        request_id: request,
        turn_id: turnId,
        events: [
          event(request, 4, { type: 'chunk', content: 'B' }),
          event(request, 5, { type: 'done' }),
          terminal,
        ],
        gap: true,
        last_seq: 6,
        terminal: true,
      }),
    );
    assert.ok(ctx.value.messages.some((message) => message.content === 'AB'));
    assert.equal(ctx.value.typing, false);
  }));

const selectionKey = 'reiclaw_session_id.test-agent';
const browserHistory = (id) => `reiclaw_chat_history_v1:${id}`;
const chatRow = (session_id, name) => ({
  session_id,
  session_key: `gw_${session_id}`,
  channel_id: null,
  agent_alias: 'test-agent',
  name,
  message_count: 1,
});
const chatButton = (ctx, label) => {
  const button = [...ctx.container.querySelectorAll('button')].find(
    (button) =>
      button.getAttribute('aria-label') === label ||
      button.textContent.includes(label),
  );
  assert.ok(button, `Missing button: ${label}`);
  return button;
};
const clickChat = (ctx, label) => update(() => chatButton(ctx, label).click());
const socketSession = (wire) =>
  new URL(wire.url).searchParams.get('session_id');
const connectLatest = () =>
  update(() => {
    sockets.at(-1).open();
    sockets.at(-1).receive(ready());
  });

test('phone A → new → A scopes drafts, ignores late history and socket events, and renames only a known web chat', async () => {
  const fetch = globalThis.fetch;
  const firstRead = Promise.withResolvers();
  const other = crypto.randomUUID();
  const unknown = crypto.randomUUID();
  let original,
    second,
    reads = 0,
    rename;
  globalThis.fetch = (raw, options) => {
    const path = new URL(raw, window.location.origin).pathname;
    if (path.endsWith('/messages')) {
      original ??= localStorage.getItem(selectionKey);
      assert.equal(path, `/api/sessions/gw_${original}/messages`);
      if (++reads === 1) return firstRead.promise;
      return Response.json({
        session_persistence: true,
        messages: [{ role: 'assistant', content: 'Current snapshot' }],
      });
    }
    if (path === '/api/sessions')
      return Response.json({
        sessions: [
          chatRow(original, 'First chat'),
          ...(second ? [chatRow(second, 'Second chat')] : []),
          chatRow(unknown, 'Other device'),
          { ...chatRow(other, 'Other agent'), agent_alias: 'different' },
          { ...chatRow(other, 'Channel'), channel_id: 'linked' },
          { ...chatRow(other, 'Wrong key'), session_key: 'gw_bad' },
        ],
      });
    if (options.method === 'PUT') {
      rename = [path, JSON.parse(options.body)];
      return Response.json({ session_id: original, name: rename[1].name });
    }
    return fetch(raw, options);
  };
  try {
    await withAgent(
      true,
      async (ctx) => {
        await update(() => ctx.wire.receive(ready()));
        localStorage.setItem(browserHistory(other), '{"messages":[]}');
        await typeChat(ctx, 'A draft');
        await clickChat(ctx, 'Conversations');
        assert.doesNotMatch(
          ctx.container.querySelector('[role="dialog"]').textContent,
          /Other device|Other agent|Channel|Wrong key/,
        );
        assert.equal(
          ctx.container.textContent.includes(original.slice(0, 8)),
          false,
        );
        assert.equal(ctx.container.textContent.includes('Clear all'), false);
        assert.ok(
          chatButton(ctx, 'Conversations').closest('.chat-model-header'),
        );
        await clickChat(ctx, 'New conversation');
        second = localStorage.getItem(selectionKey);
        assert.notEqual(second, original);
        assert.equal(socketSession(sockets.at(-1)), second);
        await connectLatest();
        assert.equal(ctx.container.querySelector('textarea').value, '');
        await typeChat(ctx, 'B draft');
        await clickChat(ctx, 'Conversations');
        await clickChat(ctx, 'First chat');
        await connectLatest();
        assert.equal(
          reads,
          2,
          'returning must not coalesce with the first read',
        );
        assert.equal(ctx.container.querySelector('textarea').value, 'A draft');
        await update(() => {
          ctx.wire.receive({
            type: 'approval_request',
            request_id: 'stale',
            timeout_secs: 60,
          });
          firstRead.resolve(
            Response.json({
              session_persistence: true,
              messages: [{ role: 'assistant', content: 'Old snapshot' }],
            }),
          );
        });
        assert.equal(ctx.value.pendingApproval, null);
        assert.deepEqual(
          ctx.value.messages.map((m) => m.content),
          ['Current snapshot'],
        );
        await clickChat(ctx, 'Conversations');
        const field = ctx.container.querySelector(
          'input[aria-label="Conversation name"]',
        );
        await update(() => {
          Object.getOwnPropertyDescriptor(
            dom.window.HTMLInputElement.prototype,
            'value',
          ).set.call(field, '  Renamed  ');
          field.dispatchEvent(new dom.window.Event('input', { bubbles: true }));
        });
        await clickChat(ctx, 'Rename');
        assert.deepEqual(rename, [
          `/api/sessions/${original}`,
          { name: 'Renamed' },
        ]);
        await clickChat(ctx, 'Second chat');
        assert.equal(ctx.container.querySelector('textarea').value, 'B draft');
        assert.equal(
          requests.some((r) => r.method === 'DELETE'),
          false,
        );
      },
      'phone',
    );
  } finally {
    firstRead.resolve(Response.json({ messages: [] }));
    globalThis.fetch = fetch;
  }
});

test('delete requires confirmation, preserves history on failure and retires the exact chat on success', async () => {
  const fetch = globalThis.fetch;
  const pending = Promise.withResolvers();
  const deletes = [];
  globalThis.fetch = (raw, options) => {
    if (new URL(raw, window.location.origin).pathname === '/api/sessions')
      return Response.json({ sessions: [] }); // A local chat with no listed row must still be clearable.
    if (options.method === 'DELETE') {
      deletes.push(new URL(raw, window.location.origin).pathname);
      return deletes.length === 1
        ? new Response('{}', { status: 503 })
        : pending.promise;
    }
    return fetch(raw, options);
  };
  try {
    await withAgent(
      true,
      async (ctx) => {
        const id = socketSession(ctx.wire);
        await update(() => ctx.wire.receive(ready()));
        await update(() => ctx.value.addLocalMessage('Local feedback'));
        await clickChat(ctx, 'Conversations');
        await clickChat(ctx, 'Delete current conversation');
        assert.match(ctx.container.textContent, /Delegated tasks may continue/);
        await clickChat(ctx, 'Cancel');
        assert.equal(deletes.length, 0);
        await typeChat(ctx, '/clear');
        await clickChat(ctx, 'Send');
        assert.equal(deletes.length, 0);
        await clickChat(ctx, 'Delete');
        assert.equal(socketSession(sockets.at(-1)), id);
        assert.match(ctx.container.textContent, /Could not delete/);
        await connectLatest();
        await update(() => ctx.value.addLocalMessage('Still here'));
        await clickChat(ctx, 'Conversations');
        await clickChat(ctx, 'Delete current conversation');
        await clickChat(ctx, 'Delete');
        assert.equal(ctx.container.querySelector('textarea'), null);
        assert.deepEqual(deletes, Array(2).fill(`/api/sessions/gw_${id}`));
        await update(() => pending.resolve(Response.json({ deleted: true })));
        assert.notEqual(socketSession(sockets.at(-1)), id);
        assert.equal(localStorage.getItem(browserHistory(id)), null);
        assert.equal(
          localStorage.getItem(selectionKey),
          socketSession(sockets.at(-1)),
        );
        assert.equal(restAborts().length, 0);
      },
      true,
    );
  } finally {
    pending.resolve(Response.json({ deleted: true }));
    globalThis.fetch = fetch;
  }
});

for (const disabled of [false, true]) {
  test(
    disabled
      ? 'persistence disabled offers an explicit browser-only clear without confirming a remote delete'
      : 'an unknown 404 preserves the selected conversation, draft and history',
    async () => {
      const fetch = globalThis.fetch;
      const pending = Promise.withResolvers();
      const body = disabled ? { error: 'Session persistence is disabled' } : {};
      let deletes = 0;
      globalThis.fetch = (raw, options) => {
        if (
          !disabled &&
          new URL(raw, window.location.origin).pathname.endsWith('/messages')
        )
          return Response.json({ session_persistence: true, messages: [] });
        if (options.method !== 'DELETE') return fetch(raw, options);
        deletes++;
        if (deletes === 2) return pending.promise;
        return Response.json(body, { status: 404 });
      };
      try {
        const { deleteChat } = jiti('../src/lib/chatSessions.ts');
        await withAgent(
          true,
          async (ctx) => {
            const id = ctx.value.sessionId;
            await update(() => ctx.wire.receive(ready()));
            await update(() => ctx.value.sendMessage('Keep me'));
            const request = sentMessages().at(-1).request_id;
            await update(() =>
              ctx.wire.receive(
                event(request, 1, { type: 'done', full_response: 'Reply' }),
              ),
            );
            await update(() =>
              ctx.wire.receive(
                event(request, 2, { type: 'turn_terminal', outcome: 'done' }),
              ),
            );
            await typeChat(ctx, 'Keep this draft');
            const history = localStorage.getItem(browserHistory(id));
            assert.match(history, /Keep me/);
            // The shared helper must leave local data intact without a deletion receipt.
            await assert.rejects(deleteChat('test-agent', id));
            await update(() => ctx.value.clearAllMessages());
            assert.equal(ctx.container.querySelector('textarea'), null);
            await update(() =>
              pending.resolve(Response.json(body, { status: 404 })),
            );
            assert.equal(localStorage.getItem(selectionKey), id);
            assert.equal(localStorage.getItem(browserHistory(id)), history);
            if (disabled) {
              assert.match(ctx.container.textContent, /gateway did not delete/);
              await clickChat(ctx, 'Cancel');
            } else {
              assert.match(ctx.container.textContent, /Could not delete/);
              assert.doesNotMatch(
                ctx.container.textContent,
                /Clear local history/,
              );
            }
            assert.equal(ctx.value.sessionId, id);
            assert.equal(
              ctx.container.querySelector('textarea').value,
              'Keep this draft',
            );
            assert.equal(ctx.value.messages[0].content, 'Keep me');
            if (disabled) {
              await connectLatest();
              await update(() => ctx.value.clearAllMessages());
              await clickChat(ctx, 'Clear local history');
              assert.equal(
                deletes,
                3,
                'the local action does not repeat DELETE',
              );
              assert.notEqual(ctx.value.sessionId, id);
              assert.equal(localStorage.getItem(browserHistory(id)), null);
              assert.equal(ctx.container.querySelector('textarea').value, '');
              assert.deepEqual(ctx.value.messages, []);
            }
          },
          true,
        );
      } finally {
        globalThis.fetch = fetch;
      }
    },
  );
}

test('another tab changing its selection does not retarget a reconnect, upload or legacy Stop', async () => {
  const fetch = globalThis.fetch;
  let upload;
  globalThis.fetch = (raw, options) => {
    const url = new URL(raw, window.location.origin);
    if (url.pathname === '/api/attachments')
      upload = url.searchParams.get('session_id');
    if (url.pathname === '/api/sessions')
      return Response.json({ sessions: [chatRow(upload, 'Active')] });
    return fetch(raw, options);
  };
  try {
    await withAgent(
      false,
      async (ctx) => {
        const id = socketSession(ctx.wire);
        localStorage.setItem(selectionKey, crypto.randomUUID());
        await update(() => ctx.wire.close(1006));
        await update(() => tick(1000));
        assert.equal(socketSession(sockets.at(-1)), id);
        await update(() => sockets.at(-1).open());
        const file = ctx.container.querySelector('input[type="file"]');
        await chooseFile(file, 'ok', 'a.txt', 'text/plain');
        assert.equal(upload, id);
        await clickChat(ctx, 'Conversations');
        assert.ok(chatButton(ctx, 'New conversation').disabled);
        assert.ok(chatButton(ctx, 'Delete current conversation').disabled);
        await clickChat(ctx, 'Close conversations');
        await typeChat(ctx, 'Send this');
        await clickChat(ctx, 'Send');
        await clickChat(ctx, 'Conversations');
        assert.ok(chatButton(ctx, 'New conversation').disabled);
        await clickChat(ctx, 'Close conversations');
        await update(() => ctx.value.abortSession());
        assert.deepEqual(restAborts(), [
          { method: 'POST', path: `/api/sessions/${id}/abort` },
        ]);
      },
      true,
    );
  } finally {
    globalThis.fetch = fetch;
  }
});

test('/new keeps the original chat and stale controls cannot act on its replacement', async () =>
  withAgent(
    true,
    async (ctx) => {
      await update(() => ctx.wire.receive(ready()));
      const previous = ctx.value;
      await typeChat(ctx, '/new');
      await clickChat(ctx, 'Send');
      const replacement = ctx.value.sessionId;
      assert.notEqual(replacement, previous.sessionId);
      await connectLatest();
      await update(() => previous.clearAllMessages());
      await update(() => previous.selectConversation());
      assert.equal(ctx.value.sessionId, replacement);
      assert.equal(localStorage.getItem(selectionKey), replacement);
      assert.ok(localStorage.getItem(browserHistory(previous.sessionId)));
      assert.equal(
        requests.some((r) => r.method === 'DELETE'),
        false,
      );
      assert.equal(sentMessages().length, 0);
    },
    true,
  ));

test('remount during a pending delete never reattaches the old id or loses the newer selection', async () => {
  const fetch = globalThis.fetch;
  const pending = Promise.withResolvers();
  let removed;
  globalThis.fetch = (raw, options) => {
    if (options.method === 'DELETE') return pending.promise;
    if (new URL(raw, window.location.origin).pathname === '/api/sessions')
      return Response.json({ sessions: [chatRow(removed, 'Pending delete')] });
    return fetch(raw, options);
  };
  try {
    await withAgent(true, async (ctx) => {
      removed = ctx.value.sessionId;
      await update(() => ctx.value.clearAllMessages());
    });
    await withAgent(
      true,
      async (ctx) => {
        const selected = ctx.value.sessionId;
        assert.notEqual(selected, removed);
        await update(() => ctx.wire.receive(ready()));
        await clickChat(ctx, 'Conversations');
        assert.doesNotMatch(ctx.container.textContent, /Pending delete/);
        await update(() => pending.resolve(Response.json({ deleted: true })));
        assert.equal(localStorage.getItem(selectionKey), selected);
        assert.equal(localStorage.getItem(browserHistory(removed)), null);
        assert.equal(sockets.length, 1);
      },
      true,
      true,
    );
  } finally {
    pending.resolve(Response.json({ deleted: true }));
    globalThis.fetch = fetch;
  }
});

for (const action of ['picker', 'command']) {
  test(`a local conversation stays reachable after New via ${action} with persistence disabled`, async () => {
    const fetch = globalThis.fetch;
    globalThis.fetch = (raw, options) =>
      new URL(raw, window.location.origin).pathname === '/api/sessions'
        ? Response.json({
            sessions: [],
            message: 'Session persistence is disabled',
          })
        : fetch(raw, options);
    try {
      await withAgent(
        true,
        async (ctx) => {
          const first = ctx.value.sessionId;
          await update(() => ctx.wire.receive(ready()));
          await update(() => ctx.value.sendMessage('My original question'));
          const request = sentMessages()[0].request_id;
          await update(() =>
            ctx.wire.receive(
              event(request, 1, {
                type: 'done',
                full_response: 'Original answer',
              }),
            ),
          );
          await update(() =>
            ctx.wire.receive(
              event(request, 2, { type: 'turn_terminal', outcome: 'done' }),
            ),
          );
          if (action === 'picker') {
            await typeChat(ctx, 'Original draft');
            await clickChat(ctx, 'Conversations');
            await clickChat(ctx, 'New conversation');
          } else {
            await typeChat(ctx, '/new');
            await clickChat(ctx, 'Send');
          }
          const second = ctx.value.sessionId;
          assert.notEqual(second, first);
          await connectLatest();
          assert.deepEqual(ctx.value.messages, []);
          await typeChat(ctx, 'Unsent second draft');
          await clickChat(ctx, 'Conversations');
          await clickChat(ctx, 'Local conversation 1');
          await connectLatest();
          assert.equal(ctx.value.sessionId, first);
          assert.deepEqual(
            ctx.value.messages.map((m) => m.content),
            ['My original question', 'Original answer'],
          );
          assert.equal(
            ctx.container.querySelector('textarea').value,
            action === 'picker' ? 'Original draft' : '',
          );
          await clickChat(ctx, 'Conversations');
          await clickChat(ctx, 'Local conversation 1');
          await connectLatest();
          assert.equal(ctx.value.sessionId, second);
          assert.equal(
            ctx.container.querySelector('textarea').value,
            'Unsent second draft',
          );
          assert.equal(sentMessages().length, 1);
          assert.ok(!requests.some((r) => r.method === 'DELETE'));
          await update(() => {
            localStorage.removeItem(browserHistory(first));
            window.dispatchEvent(
              new window.StorageEvent('storage', {
                key: browserHistory(first),
                newValue: null,
              }),
            );
          });
          await clickChat(ctx, 'Conversations');
          assert.doesNotMatch(
            ctx.container.querySelector('[role="dialog"]').textContent,
            /Local conversation/,
          );
        },
        'phone',
      );
    } finally {
      globalThis.fetch = fetch;
    }
  });
}

for (const via of ['empty response', 'read failure', 'pending first read']) {
  test(`a failed deletion restores the full visible transcript after ${via}`, async () => {
    const fetch = globalThis.fetch;
    const slow = Promise.withResolvers();
    const deletion = Promise.withResolvers();
    const rows = Array.from({ length: 103 }, (_, i) => ({
      role: 'assistant',
      content: 'Line ' + i,
    }));
    const respond = (messages) =>
      Response.json({ session_persistence: true, messages });
    let reads = 0;
    globalThis.fetch = (raw, options) => {
      if (options.method === 'DELETE') return deletion.promise;
      if (!new URL(raw, window.location.origin).pathname.endsWith('/messages'))
        return fetch(raw, options);
      if (++reads === 1)
        return via === 'pending first read' ? slow.promise : respond(rows);
      if (via === 'read failure') throw new Error('temporarily unavailable');
      return respond(via === 'empty response' ? [] : rows);
    };
    try {
      await withAgent(true, async (ctx) => {
        const id = ctx.value.sessionId;
        await update(() => ctx.wire.receive(ready()));
        if (via !== 'pending first read') {
          assert.equal(ctx.value.messages.length, 103);
          assert.equal(persistedMessages().length, 100);
        }
        await update(() => ctx.value.clearAllMessages());
        assert.match(ctx.container.textContent, /Deleting conversation/);
        await update(() =>
          deletion.resolve(new Response('{}', { status: 503 })),
        );
        await connectLatest();
        await update(() =>
          slow.resolve(respond([{ role: 'assistant', content: 'Stale' }])),
        );
        assert.equal(ctx.value.sessionId, id);
        assert.match(ctx.value.error, /Could not delete/);
        assert.equal(ctx.value.messages.length, 103);
        assert.equal(ctx.value.messages[0].content, 'Line 0');
        assert.equal(ctx.value.messages.at(-1).content, 'Line 102');
        assert.equal(persistedMessages().length, 100);
        assert.equal(reads, 2);
        assert.equal(sentMessages().length, 0);
      });
    } finally {
      slow.resolve(respond([]));
      globalThis.fetch = fetch;
    }
  });
}

test('a lost legacy reply stops blocking conversation management without replay', async () => {
  await withAgent(false, async (ctx) => {
    await update(() => ctx.value.sendMessage('One submission', ['test-file']));
    await update(() => ctx.wire.receive({ type: 'thinking', content: 'Busy' }));
    await update(() => ctx.wire.receive({ type: 'chunk', content: 'Partial' }));
    assert.equal(ctx.value.conversationBusy, true);
    await update(() => ctx.wire.close(1006));
    assert.equal(ctx.value.conversationBusy, true, 'still offline');
    await update(() => tick(1000));
    await update(() => sockets.at(-1).open());
    assert.equal(ctx.value.typing, false);
    assert.equal(ctx.value.conversationBusy, false);
    assert.equal(ctx.value.streamingContent, '');
    assert.equal(ctx.value.streamingThinking, '');
    assert.equal(
      ctx.value.messages.filter(
        (m) => m.notice && m.content.includes('unknown'),
      ).length,
      1,
    );
    assert.equal(sentMessages().length, 1);
    assert.equal(restAborts().length, 0);
    await update(() => sockets.at(-1).close(1006));
    await update(() => tick(1000));
    await update(() => sockets.at(-1).open());
    assert.equal(
      ctx.value.messages.filter((m) => m.notice).length,
      1,
      'idle disconnect stays quiet',
    );
    assert.equal(sentMessages().length, 1);
  });
});

after(() => {
  globalThis.setTimeout = realSetTimeout;
  globalThis.clearTimeout = realClearTimeout;
  dom.window.close();
});
