import type { CronJob } from '../types/api';
import { getOwnerKey, getToken } from './auth';
import { apiOrigin, basePath } from './basePath';
import { generateUUID } from './uuid';

export interface ReminderScope {
  bridge: string;
  recipient: string;
  jobId: string;
}

interface Candidate {
  id: string;
  recipient: string;
  source_kind: string;
  source_id: string;
}

export interface ReminderReceipt extends Candidate {
  delivery_state: string;
  snoozed_until: number | null;
  expires_at: number;
  muted: boolean;
}

export type ReminderAction = 'snooze' | 'dismiss' | 'mute' | 'unmute';

export interface ReminderRequest {
  action: ReminderAction;
  path: string;
  body: string;
}

export class ReminderError extends Error {
  constructor(public readonly status: number) {
    super(`Reminder HTTP ${status}`);
  }
}

export function reminderScope(
  job: Pick<CronJob, 'id' | 'delivery'>,
): ReminderScope | null {
  const { mode, channel, to } = job.delivery ?? {};
  if (
    mode?.toLowerCase() !== 'announce' ||
    !channel?.trim() ||
    !to?.trim() ||
    channel === '.' ||
    channel === '..'
  )
    return null;
  return { bridge: channel, recipient: to, jobId: job.id };
}

function matches(candidate: Candidate, scope: ReminderScope): boolean {
  return (
    candidate.recipient === scope.recipient &&
    candidate.source_kind === 'cron' &&
    candidate.source_id === scope.jobId
  );
}

function reminderPath(scope: ReminderScope, id?: string): string {
  const bridge = `/api/attention/${encodeURIComponent(scope.bridge)}`;
  return id === undefined ? bridge : `${bridge}/${encodeURIComponent(id)}`;
}

// A regular paired browser can lack operator authority. Keep these failures
// local to reminders, including a 401 after an operator credential changes.
async function reminderFetch(
  path: string,
  token: string | null,
  signal: AbortSignal,
  body?: string,
) {
  if (!token || token !== getToken()) throw new ReminderError(401);
  const headers = new Headers({
    Authorization: `Bearer ${getOwnerKey() ?? token}`,
  });
  if (body !== undefined) headers.set('Content-Type', 'application/json');
  const response = await fetch(`${apiOrigin}${basePath}${path}`, {
    method: body === undefined ? 'GET' : 'POST',
    headers,
    body,
    signal,
    cache: 'no-store',
  });
  if (token !== getToken()) throw new ReminderError(401);
  if (!response.ok) throw new ReminderError(response.status);
  return response;
}

export async function readReminderPage(
  scope: ReminderScope,
  afterSeq: number,
  token: string | null,
  signal: AbortSignal,
) {
  const response = await reminderFetch(
    `${reminderPath(scope)}?after_seq=${afterSeq}`,
    token,
    signal,
  );
  const { items, mutes } = (await response.json()) as {
    items: (ReminderReceipt & { seq: number })[];
    mutes: Candidate[];
  };
  let cursor = afterSeq;
  let latest: ReminderReceipt | null = null;
  for (const item of items) {
    if (!Number.isSafeInteger(item.seq) || item.seq <= cursor) {
      throw new Error('Invalid reminder cursor');
    }
    cursor = item.seq;
    if (matches(item, scope)) latest = item;
  }
  return {
    cursor,
    // The operator list is capped at 100 items and ordered by insertion.
    more: items.length === 100,
    latest,
    muteId: mutes.find((item) => matches(item, scope))?.id ?? null,
  };
}

export async function inspectReminder(
  scope: ReminderScope,
  id: string,
  token: string | null,
  signal: AbortSignal,
): Promise<ReminderReceipt | null> {
  try {
    const response = await reminderFetch(
      reminderPath(scope, id),
      token,
      signal,
    );
    const receipt = (await response.json()) as ReminderReceipt;
    if (receipt.id !== id || !matches(receipt, scope)) {
      throw new Error('Reminder receipt changed scope');
    }
    return receipt;
  } catch (error) {
    if (error instanceof ReminderError && error.status === 404) return null;
    throw error;
  }
}

export function reminderRequest(
  scope: ReminderScope,
  id: string,
  action: ReminderAction,
): ReminderRequest {
  const now = Math.floor(Date.now() / 1000);
  return {
    action,
    path: reminderPath(scope, id),
    body: JSON.stringify({
      recipient: scope.recipient,
      source_kind: 'cron',
      source_id: scope.jobId,
      action,
      ...(action === 'snooze' ? { until: now + 15 * 60 } : {}),
      request_id: `${now}:${generateUUID()}`,
    }),
  };
}

export async function sendReminderRequest(
  request: ReminderRequest,
  token: string | null,
  signal: AbortSignal,
  replayOnly = false,
) {
  const body = replayOnly
    ? JSON.stringify({ ...JSON.parse(request.body), replay_only: true })
    : request.body;
  const response = await reminderFetch(request.path, token, signal, body);
  if (response.status !== 204)
    throw new Error('Unexpected reminder action response');
}
