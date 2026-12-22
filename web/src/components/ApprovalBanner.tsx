import { useEffect, useId, useState } from 'react';
import { AlertTriangle, Check, X, ShieldCheck } from 'lucide-react';
import type { ApprovalDecision, PendingApproval } from '@/types/api';
import { Button } from '@/components/ui';
import { t } from '@/lib/i18n';

interface ApprovalBannerProps {
  pending: PendingApproval;
  onRespond: (decision: ApprovalDecision) => void;
}

/** Direction marks can make text read differently from what the tool receives. */
function visible(text: string): string {
  return text.replace(/[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g,
    mark => `\\u${mark.charCodeAt(0).toString(16).padStart(4, '0')}`);
}

export default function ApprovalBanner({ pending, onRespond }: ApprovalBannerProps) {
  const titleId = useId();
  const argumentsId = useId();
  const fullId = useId();
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, []);

  const elapsedMs = now - pending.receivedAt;
  const remainingSec = Math.max(0, Math.ceil(pending.timeoutSecs - elapsedMs / 1000));

  // Say what the text below does not show. A one-shot summary is already complete.
  const notes = [
    /\[redacted/i.test(pending.argumentsSummary + (pending.argumentsFull ?? '')) && t('agent.approval_masked'),
    !pending.argumentsFull && !pending.oneShot && t('agent.approval_shortened'),
    pending.argumentsRounded && t('agent.approval_rounded'),
  ].filter((note): note is string => Boolean(note));

  return (
    <div
      role="alert"
      aria-live="assertive"
      aria-labelledby={titleId}
      className="chat-approval border-y border-status-warning/20 bg-status-warning/[0.08] px-4 py-3 animate-fade-in"
    >
      <div className="chat-approval-card max-w-4xl mx-auto flex min-h-0 flex-col gap-2">
        <div className="chat-approval-detail flex items-start gap-3">
          <AlertTriangle className="h-5 w-5 shrink-0 mt-0.5 text-status-warning" aria-hidden="true" />
          <div className="flex-1 min-w-0">
            <div className="flex items-center justify-between gap-2 flex-wrap">
              <p
                id={titleId}
                className="text-sm font-semibold text-pc-text"
              >
                {t('agent.approval_title')}
              </p>
              <span
                className="text-xs font-mono text-pc-text-muted"
                aria-hidden="true"
              >
                {t('agent.approval_timeout_in')}: {remainingSec}s
              </span>
            </div>
            <p className="text-xs mt-1 text-pc-text-secondary">
              <span className="text-pc-text-muted">{t('agent.approval_tool')}:</span>{' '}
              <span className="font-mono break-all">{pending.toolName}</span>
            </p>
            {pending.argumentsSummary && (
              <>
                <p
                  className="text-xs mt-1 text-pc-text-muted"
                  id={argumentsId}
                >
                  {t('agent.approval_arguments')}:
                </p>
                <pre
                  className="text-xs mt-1 whitespace-pre-wrap break-words leading-relaxed p-2 rounded-[var(--radius-md)] max-h-40 overflow-auto bg-pc-code text-pc-text-secondary border border-pc-border"
                  tabIndex={0}
                  aria-labelledby={argumentsId}
                >
                  {visible(pending.argumentsSummary)}
                </pre>
              </>
            )}
            {notes.map(note => (
              <p key={note} className="text-xs mt-1 text-status-warning">{note}</p>
            ))}
            {pending.argumentsFull && (
              <>
                <p className="text-xs mt-1 text-pc-text-muted" id={fullId}>
                  {t('agent.approval_full')}:
                </p>
                <pre
                  className="text-xs mt-1 whitespace-pre-wrap break-words leading-relaxed p-2 rounded-[var(--radius-md)] max-h-60 overflow-auto bg-pc-code text-pc-text-secondary border border-pc-border"
                  tabIndex={0}
                  aria-labelledby={fullId}
                >
                  {visible(pending.argumentsFull)}
                </pre>
              </>
            )}
          </div>
        </div>

        <div className="chat-approval-actions flex items-center gap-2 justify-end">
          <Button
            size="sm"
            variant="danger"
            onClick={() => onRespond('deny')}
          >
            <X className="h-3.5 w-3.5" />
            {t('agent.approval_deny')}
          </Button>
          {!pending.oneShot && (
            <Button
              size="sm"
              variant="ghost"
              onClick={() => onRespond('always')}
              title={t('agent.approval_always_hint')}
            >
              <ShieldCheck className="h-3.5 w-3.5" />
              {t('agent.approval_always')}
            </Button>
          )}
          <Button
            size="sm"
            variant="primary"
            onClick={() => onRespond('approve')}
          >
            <Check className="h-3.5 w-3.5" />
            {t('agent.approval_approve')}
          </Button>
        </div>
      </div>
    </div>
  );
}
