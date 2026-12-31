import assert from 'node:assert/strict';

let token = 'synthetic-operator';
Object.assign(globalThis, {
  window: { __ZEROCLAW_BASE__: '/controller' },
  localStorage: { getItem: () => token },
});
const {
  inspectReminder,
  readReminderPage,
  reminderRequest,
  reminderScope,
  ReminderError,
  sendReminderRequest,
} = await import('./cronReminder');

const job = {
  id: 'job',
  delivery: { mode: 'ANNOUNCE', channel: 'bridge/name', to: ' 42 ' },
};
const scope = { bridge: 'bridge/name', recipient: ' 42 ', jobId: 'job' };
assert.deepEqual(reminderScope(job), scope);
assert.equal(
  reminderScope({ ...job, delivery: { ...job.delivery, mode: 'none' } }),
  null,
);
assert.equal(
  reminderScope({ ...job, delivery: { ...job.delivery, to: '' } }),
  null,
);
assert.equal(
  reminderScope({ ...job, delivery: { ...job.delivery, channel: '..' } }),
  null,
);

const receipt = {
  id: 'candidate/id',
  recipient: ' 42 ',
  source_kind: 'cron',
  source_id: 'job',
  delivery_state: 'unknown',
  snoozed_until: null,
  expires_at: 2_000_000_000,
  muted: true,
};
const exactMute = { ...receipt, id: 'purged-candidate' };
const otherRecipient = { ...receipt, recipient: '42' };
const otherKind = { ...receipt, source_kind: 'reminder' };
const otherJob = { ...receipt, source_id: 'another-job' };
const signal = new AbortController().signal;
const base = '/controller/api/attention/bridge%2Fname';
const page = Array.from({ length: 100 }, (_, index) => ({
  ...(index === 94 ? receipt : otherJob),
  seq: index + 5,
}));
page[95] = { ...otherKind, seq: 100 };
page[96] = { ...otherRecipient, seq: 101 };

globalThis.fetch = async (path, options) => {
  assert.equal(path, `${base}?after_seq=4`);
  assert.equal(options?.method, 'GET');
  assert.equal(options?.cache, 'no-store');
  assert.equal(options?.signal, signal);
  assert.equal(
    new Headers(options?.headers).get('Authorization'),
    'Bearer synthetic-operator',
  );
  return Response.json({
    items: page,
    mutes: [otherRecipient, otherKind, otherJob, exactMute],
  });
};
assert.deepEqual(await readReminderPage(scope, 4, token, signal), {
  cursor: 104,
  more: true,
  latest: page[94],
  muteId: exactMute.id,
});
globalThis.fetch = async (path) => {
  assert.equal(path, `${base}?after_seq=104`);
  return Response.json({ items: [], mutes: [exactMute] });
};
assert.deepEqual(await readReminderPage(scope, 104, token, signal), {
  cursor: 104,
  more: false,
  latest: null,
  muteId: exactMute.id,
});
globalThis.fetch = async () =>
  Response.json({ items: [page[94], page[91]], mutes: [] });
await assert.rejects(
  readReminderPage(scope, 4, token, signal),
  /Invalid reminder cursor/,
);

globalThis.fetch = async (path) => {
  assert.equal(path, `${base}/candidate%2Fid`);
  return Response.json(receipt);
};
assert.deepEqual(
  await inspectReminder(scope, receipt.id, token, signal),
  receipt,
);
globalThis.fetch = async () => Response.json(otherRecipient);
await assert.rejects(
  inspectReminder(scope, receipt.id, token, signal),
  /changed scope/,
);
globalThis.fetch = async () => new Response(null, { status: 404 });
assert.equal(await inspectReminder(scope, receipt.id, token, signal), null);
globalThis.fetch = async () => new Response('Forbidden', { status: 403 });
await assert.rejects(
  readReminderPage(scope, 0, token, signal),
  (error: unknown) => error instanceof ReminderError && error.status === 403,
);
assert.equal(token, 'synthetic-operator');

const snooze = reminderRequest(scope, receipt.id, 'snooze');
const body = JSON.parse(snooze.body);
assert.deepEqual(Object.keys(body), [
  'recipient',
  'source_kind',
  'source_id',
  'action',
  'until',
  'request_id',
]);
assert.equal(body.recipient, ' 42 ');
assert.equal(body.source_kind, 'cron');
assert.equal(body.source_id, 'job');
assert.equal(body.action, 'snooze');
assert.match(
  body.request_id,
  /^\d+:[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/,
);
assert.equal(body.until, Number(body.request_id.split(':')[0]) + 900);
let attempts = 0;
globalThis.fetch = async (path, options) => {
  assert.equal(path, `${base}/candidate%2Fid`);
  assert.equal(
    new Headers(options?.headers).get('Authorization'),
    'Bearer synthetic-operator',
  );
  assert.equal(options?.method, 'POST');
  assert.equal(options?.body, snooze.body);
  if (++attempts === 1) throw new TypeError('Synthetic lost response');
  return new Response(null, { status: 204 });
};
await assert.rejects(
  sendReminderRequest(snooze, token, signal),
  /Synthetic lost response/,
);
await sendReminderRequest(snooze, token, signal);
const originalToken = token;
token = 'replacement-operator';
await assert.rejects(
  sendReminderRequest(snooze, originalToken, signal),
  (error: unknown) => error instanceof ReminderError && error.status === 401,
);
assert.equal(attempts, 2);

const unmute = reminderRequest(scope, exactMute.id, 'unmute');
assert.equal(unmute.path, '/api/attention/bridge%2Fname/purged-candidate');
assert.equal(JSON.parse(unmute.body).action, 'unmute');
assert.equal('until' in JSON.parse(unmute.body), false);
console.log(
  'Cron reminder scope, cursor, operator errors and exact action retries passed',
);
