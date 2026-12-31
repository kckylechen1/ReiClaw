import { useEffect, useRef, useState } from 'react';
import { Button, ConfirmDialog } from '@/components/ui';
import { usePolling } from '@/hooks/usePolling';
import { getToken } from '@/lib/auth';
import {
  inspectReminder,
  readReminderPage,
  reminderRequest,
  ReminderError,
  sendReminderRequest,
  type ReminderAction,
  type ReminderReceipt,
  type ReminderRequest,
  type ReminderScope,
} from '@/lib/cronReminder';

const statusLabel: Record<string, string> = {
  accepted: 'Queued',
  sent: 'Handed to bridge',
  confirmed: 'Delivery confirmed',
  unknown: 'Delivery unknown',
  dismissed: 'Dismissed',
  expired: 'Expired',
};

interface Snapshot {
  cursor: number;
  more: boolean;
  latestId: string | null;
  receipt: ReminderReceipt | null;
  muteId: string | null;
}

export default function CronReminder({ scope }: { scope: ReminderScope }) {
  const [token] = useState(getToken);
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [reading, setReading] = useState(false);
  const [sending, setSending] = useState(false);
  const [denied, setDenied] = useState(false);
  const [dismissId, setDismissId] = useState<string | null>(null);
  const [readError, setReadError] = useState('');
  const [actionMessage, setActionMessage] = useState('');
  const [retry, setRetry] = useState<ReminderRequest | null>(null);
  const lifetime = useRef<{
    controller: AbortController;
    busy: boolean;
  } | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    lifetime.current = { controller, busy: false };
    return () => controller.abort();
  }, []);

  async function refresh(isStale = () => false, afterAction = false) {
    const active = lifetime.current;
    if (
      !active ||
      active.busy ||
      denied ||
      document.hidden ||
      (dismissId && !afterAction)
    )
      return;
    const { signal } = active.controller;
    active.busy = true;
    setReading(true);
    try {
      // Refresh just the affected receipt after an action. A confirmation
      // instead reloads the list, including any newer mute from another device.
      const page =
        afterAction && snapshot?.receipt
          ? {
              cursor: snapshot.cursor,
              more: false,
              latest: null,
              muteId: snapshot.muteId,
            }
          : await readReminderPage(scope, snapshot?.cursor ?? 0, token, signal);
      if (isStale() || signal.aborted || document.hidden) return;
      const latestId = page.latest?.id ?? snapshot?.latestId ?? null;
      const receipt =
        latestId && !page.more
          ? (page.latest ??
            (await inspectReminder(scope, latestId, token, signal)))
          : null;
      if (isStale() || signal.aborted || document.hidden) return;
      if (getToken() !== token) {
        setDenied(true);
        return;
      }
      const muteId = receipt
        ? receipt.muted
          ? (page.muteId ?? receipt.id)
          : null
        : page.muteId;
      // A terminal receipt can be purged between reads. Re-scan from the start
      // on the next check so an older retained receipt can become the latest.
      const purged = latestId !== null && !page.more && !receipt;
      setSnapshot({
        cursor: purged ? 0 : page.cursor,
        more: purged || page.more,
        latestId: purged ? null : latestId,
        receipt,
        muteId,
      });
      setReadError('');
    } catch (error) {
      if (isStale() || signal.aborted) return;
      if (
        error instanceof ReminderError &&
        (error.status === 401 || error.status === 403)
      ) {
        setDenied(true);
      } else {
        setReadError(
          error instanceof ReminderError && error.status === 429
            ? 'Too many requests. Try again in a minute.'
            : 'Could not check reminder status.',
        );
      }
    } finally {
      active.busy = false;
      if (!isStale() && !signal.aborted) setReading(false);
    }
  }

  usePolling(refresh, 45_000, [], !denied);

  async function act(request: ReminderRequest, retrying = false) {
    const active = lifetime.current;
    if (!active || active.busy || denied || document.hidden) return;
    const { signal } = active.controller;
    active.busy = true;
    setSending(true);
    setActionMessage('');
    // Only dismiss is a confirmed, terminal decision on a specific receipt.
    // Retrying a lost mutable action must never overwrite a newer choice.
    const replayOnly = retrying && request.action !== 'dismiss';
    let check = false;
    try {
      await sendReminderRequest(request, token, signal, replayOnly);
      if (signal.aborted) return;
      setRetry(null);
      setActionMessage(
        replayOnly ? 'Earlier update confirmed.' : 'Reminder updated.',
      );
      check = true;
    } catch (error) {
      if (signal.aborted) return;
      const status = error instanceof ReminderError ? error.status : 0;
      if (status === 401 || status === 403) {
        setDenied(true);
      } else if (
        status === 404 ||
        status === 409 ||
        (replayOnly && status === 400)
      ) {
        setRetry(null);
        setActionMessage(
          replayOnly
            ? 'No update confirmed. Check the current reminder before choosing again.'
            : 'The gateway could not apply this action. Check the current reminder.',
        );
        check = true;
      } else {
        setRetry(request);
        setActionMessage(
          status === 429
            ? 'Too many requests. Wait a minute before retrying.'
            : 'Could not confirm the update. Retry the same action.',
        );
      }
    } finally {
      active.busy = false;
      if (!signal.aborted) {
        setSending(false);
        if (check) void refresh(undefined, !replayOnly);
      }
    }
  }

  if (denied)
    return (
      <p role="status" className="p-4 text-sm text-pc-text-secondary">
        Reminders require an operator credential on this gateway.
      </p>
    );

  const receipt = snapshot?.receipt;
  const muteId = snapshot?.muteId;
  const now = Math.floor(Date.now() / 1000);
  const busy = reading || sending;
  const canAct = !readError && !retry && !snapshot?.more;
  const settledReceipt = canAct ? receipt : null;
  const snoozedUntil =
    receipt?.delivery_state === 'accepted' && receipt.snoozed_until;
  const submit = (id: string, action: ReminderAction) =>
    void act(reminderRequest(scope, id, action));

  return (
    <div className="space-y-2 p-4 text-sm text-pc-text-secondary">
      <div role="status">
        {readError ||
          (snapshot?.more
            ? 'More receipts to check.'
            : receipt
              ? `Latest reminder: ${statusLabel[receipt.delivery_state] ?? 'Status unavailable'}`
              : snapshot
                ? 'No bridge reminder receipt for this job.'
                : 'Checking reminder status…')}
        {!readError &&
          !snapshot?.more &&
          typeof snoozedUntil === 'number' &&
          snoozedUntil > now && (
            <span className="block">
              Snoozed until {new Date(snoozedUntil * 1000).toLocaleString()}.
            </span>
          )}
        {!readError && muteId && (
          <span className="block">Job reminders are muted.</span>
        )}
      </div>
      {actionMessage && <p role="status">{actionMessage}</p>}
      <div className="flex flex-wrap gap-1">
        {retry && (
          <>
            <Button
              size="sm"
              className="min-h-11"
              disabled={busy}
              onClick={() => void act(retry, true)}
            >
              Retry action
            </Button>
            <Button
              variant="ghost"
              size="sm"
              className="min-h-11"
              disabled={busy}
              onClick={() => {
                setRetry(null);
                setActionMessage('');
                void refresh();
              }}
            >
              Stop retrying
            </Button>
          </>
        )}
        {settledReceipt?.delivery_state === 'accepted' &&
          settledReceipt.expires_at > now + 15 * 60 && (
            <Button
              size="sm"
              className="min-h-11"
              disabled={busy}
              onClick={() => submit(settledReceipt.id, 'snooze')}
            >
              Snooze 15 min
            </Button>
          )}
        {settledReceipt &&
          ['accepted', 'unknown', 'sent'].includes(
            settledReceipt.delivery_state,
          ) && (
            <Button
              variant="ghost"
              size="sm"
              className="min-h-11"
              disabled={busy}
              onClick={() => setDismissId(settledReceipt.id)}
            >
              Dismiss reminder
            </Button>
          )}
        {canAct && (muteId || settledReceipt) && (
          <Button
            variant="ghost"
            size="sm"
            className="min-h-11"
            disabled={busy}
            onClick={() => {
              if (muteId) submit(muteId, 'unmute');
              else if (settledReceipt) submit(settledReceipt.id, 'mute');
            }}
          >
            {muteId ? 'Unmute job reminders' : 'Mute job reminders'}
          </Button>
        )}
        <Button
          variant="ghost"
          size="sm"
          className="min-h-11"
          disabled={busy}
          onClick={() => void refresh()}
        >
          {reading
            ? 'Checking…'
            : snapshot?.more
              ? 'Check next page'
              : 'Check now'}
        </Button>
      </div>
      <ConfirmDialog
        open={dismissId !== null}
        title="Dismiss this reminder?"
        message="This clears the message from the delivery queue. Future runs are unchanged."
        confirmLabel="Dismiss"
        danger
        onConfirm={() => {
          if (dismissId) submit(dismissId, 'dismiss');
          setDismissId(null);
        }}
        onClose={() => setDismissId(null)}
      />
    </div>
  );
}
