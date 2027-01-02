import { useEffect, useRef, useState } from 'react';
import { Check, Plus, Trash2, X } from 'lucide-react';
import { Button } from '@/components/ui';
import { useAgent } from '@/contexts/AgentContext';
import { useFocusTrap } from '@/hooks/useFocusTrap';
import { getSessions, renameSession } from '@/lib/api';
import { isDeletingChat, isLocalChat } from '@/lib/chatSessions';
import type { Session } from '@/types/api';

interface Props {
  agent: string;
  blocked: string | null;
  onClose: () => void;
  onDelete: () => void;
}

function activityTime(row: Session) {
  const date = new Date(row.last_activity || row.created_at);
  return Number.isFinite(date.getTime())
    ? date.toLocaleString('en', { dateStyle: 'medium', timeStyle: 'medium' })
    : '';
}

export function ConversationPicker({
  agent,
  blocked,
  onClose,
  onDelete,
}: Props) {
  const { sessionId, selectConversation, previousIds } = useAgent();
  const [unlisted, setUnlisted] = useState<string[]>([]);
  const [sessions, setSessions] = useState<Session[]>();
  const [error, setError] = useState('');
  const [name, setName] = useState('');
  const [saving, setSaving] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const close = () => {
    if (!saving) onClose();
  };
  useFocusTrap(ref, { onClose: close });
  useEffect(() => {
    ref.current?.querySelector('button')?.focus();
    const controller = new AbortController();
    getSessions(controller.signal)
      .then((rows) => {
        if (controller.signal.aborted) return;
        const local = rows.filter((row) => isLocalChat(row, agent, sessionId));
        setSessions(local);
        setUnlisted(
          previousIds.filter(
            (id) => !rows.some((row) => row.session_id === id),
          ),
        );
        setName(local.find((row) => row.session_id === sessionId)?.name ?? '');
      })
      .catch(() => {
        if (!controller.signal.aborted)
          setError('Could not load conversations. Reopen to retry.');
      });
    return () => controller.abort();
  }, [agent, sessionId, previousIds]);

  const current = sessions?.find((row) => row.session_id === sessionId);
  const localOnly = unlisted.filter(
    (id) => previousIds.includes(id) && !isDeletingChat(id),
  );
  const locked = saving || !!blocked;
  const rename = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!current || !name.trim() || saving) return;
    setSaving(true);
    setError('');
    try {
      const saved = await renameSession(sessionId, name.trim());
      if (saved.session_id !== sessionId || !saved.name)
        throw new Error('Rename was not confirmed.');
      setName(saved.name);
      setSessions((rows) =>
        rows?.map((row) =>
          row === current ? { ...row, name: saved.name } : row,
        ),
      );
    } catch {
      setError('Could not rename the conversation. Try again.');
    } finally {
      setSaving(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-pc-base/70 p-3"
      onClick={close}
    >
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-label="Conversations"
        onClick={(e) => e.stopPropagation()}
        className="flex w-full min-w-0 max-w-sm max-h-[85dvh] flex-col gap-3 overflow-y-auto rounded-xl border border-pc-border bg-pc-surface p-4 text-sm text-pc-text shadow-lg"
      >
        <div className="flex items-center justify-between gap-2">
          <h2 className="truncate font-medium">Conversations · {agent}</h2>
          <button
            className="chat-touch-icon shrink-0"
            aria-label="Close conversations"
            disabled={saving}
            onClick={close}
          >
            <X size={18} />
          </button>
        </div>
        {blocked && (
          <p role="status" className="text-pc-text-muted">
            {blocked}
          </p>
        )}
        {error && (
          <p role="alert" className="text-status-error">
            {error}
          </p>
        )}
        <Button
          className="min-h-11 shrink-0"
          disabled={locked}
          onClick={() => selectConversation()}
        >
          <Plus size={16} /> New conversation
        </Button>
        <div className="min-h-20 divide-y divide-pc-border overflow-y-auto overscroll-contain">
          {!sessions && !error && <p role="status">Loading conversations…</p>}
          {sessions && !current && (
            <p className="py-2 text-pc-text-muted">
              This conversation is not listed by the gateway.
            </p>
          )}
          {localOnly.length > 0 && (
            <p className="py-2 text-xs text-pc-text-muted">
              Available in this tab until reload
            </p>
          )}
          {localOnly.map((id, index) => (
            <button
              key={id}
              disabled={locked}
              className="flex min-h-11 w-full items-center rounded-md p-2 text-left hover:bg-[var(--pc-hover)]"
              onClick={() => {
                if (!isDeletingChat(id)) selectConversation(id);
              }}
            >
              Local conversation {index + 1}
            </button>
          ))}
          {sessions?.map((row, index) => {
            const time = activityTime(row);
            return (
              <button
                key={row.session_id}
                aria-current={row === current}
                disabled={locked || row === current}
                onClick={() => {
                  if (isLocalChat(row, agent, sessionId))
                    selectConversation(row.session_id);
                  else setError('This conversation is no longer available.');
                }}
                className="flex w-full items-center gap-2 rounded-md p-2 text-left hover:bg-[var(--pc-hover)] aria-current:bg-pc-accent/10"
              >
                <span className="min-w-0 flex-1">
                  <span className="block truncate">
                    {row.name || time || `Conversation ${index + 1}`}
                  </span>
                  <span className="block text-xs text-pc-text-muted">
                    {row.message_count}{' '}
                    {row.message_count === 1 ? 'message' : 'messages'}
                    {row.name && time && ` · ${time}`}
                  </span>
                </span>
                {row === current && (
                  <Check
                    aria-label="Current"
                    size={16}
                    className="shrink-0 text-pc-accent"
                  />
                )}
              </button>
            );
          })}
        </div>
        <section className="shrink-0 border-t border-pc-border">
          <div className="flex items-center justify-between gap-2">
            <h3 className="text-xs font-medium text-pc-text-secondary">
              Current conversation
            </h3>
            <button
              aria-label="Delete current conversation"
              disabled={locked}
              onClick={onDelete}
              className="inline-flex min-h-11 items-center gap-1 px-2 text-xs text-pc-text-muted hover:text-status-error disabled:opacity-50"
            >
              <Trash2 size={14} /> Delete
            </button>
          </div>
          {current && (
            <form className="flex gap-2" onSubmit={rename}>
              <input
                aria-label="Conversation name"
                placeholder="Name this conversation"
                value={name}
                disabled={saving}
                className="min-w-0 flex-1 rounded-md border border-pc-border bg-pc-input px-3 text-base"
                onChange={(e) => setName(e.target.value)}
              />
              <Button
                className="min-h-11"
                type="submit"
                variant="ghost"
                disabled={
                  saving || !name.trim() || current.name === name.trim()
                }
              >
                Rename
              </Button>
            </form>
          )}
        </section>
      </div>
    </div>
  );
}
