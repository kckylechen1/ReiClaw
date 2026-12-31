import { useId, useRef, type ReactNode } from 'react';
import { Button } from '@/components/ui/Button';
import { ModalDialog } from '@/components/ui/ModalDialog';
import { t } from '@/lib/i18n';

export interface ConfirmDialogProps {
  /** Whether the dialog is mounted/visible. */
  open: boolean;
  /** Dialog heading. */
  title: string;
  /** Optional supporting copy (string or nodes). */
  message?: ReactNode;
  /** Label for the confirm button. Defaults to "Confirm". */
  confirmLabel?: string;
  /** Label for the cancel button. Defaults to "Cancel". */
  cancelLabel?: string;
  /** Render the confirm action as destructive (danger variant). */
  danger?: boolean;
  /** Optional extra classes for the dialog width/container (defaults to `max-w-sm`). */
  className?: string;
  /** Invoked when the user confirms. */
  onConfirm: () => void;
  /** Invoked on cancel, Esc, or backdrop click. */
  onClose: () => void;
}

/**
 * Operator Console confirmation modal.
 *
 * A centered replacement for `window.confirm` backed by the native `<dialog>`
 * `ModalDialog` primitive. The confirm button receives initial focus on open;
 * Esc and a backdrop click close it; the browser top layer keeps background
 * content inert and focus is restored to the trigger on close.
 */
export function ConfirmDialog({
  open,
  title,
  message,
  confirmLabel = t('common.confirm'),
  cancelLabel = t('common.cancel'),
  danger = false,
  className = 'max-w-sm',
  onConfirm,
  onClose,
}: ConfirmDialogProps) {
  const titleId = useId();
  const descId = useId();
  const confirmRef = useRef<HTMLButtonElement>(null);

  return (
    <ModalDialog
      open={open}
      onClose={onClose}
      aria-labelledby={titleId}
      aria-describedby={message != null ? descId : undefined}
      initialFocusRef={confirmRef}
      className={className}
      panelClassName="w-full rounded-[var(--radius-xl)] border border-pc-border bg-pc-base shadow-[var(--pc-shadow-md)] animate-fade-in"
    >
      {/* Body */}
      <div className="px-6 pt-5 pb-4 flex flex-col gap-2">
        <h2 id={titleId} className="text-sm font-semibold text-pc-text">
          {title}
        </h2>
        {message != null && (
          <div id={descId} className="text-xs leading-relaxed text-pc-text-muted">
            {message}
          </div>
        )}
      </div>

      {/* Footer */}
      <div className="flex items-center justify-end gap-2 px-6 py-4 border-t border-pc-border">
        <Button variant="ghost" onClick={onClose}>
          {cancelLabel}
        </Button>
        <Button
          ref={confirmRef}
          variant={danger ? 'danger' : 'primary'}
          onClick={onConfirm}
        >
          {confirmLabel}
        </Button>
      </div>
    </ModalDialog>
  );
}

export default ConfirmDialog;
