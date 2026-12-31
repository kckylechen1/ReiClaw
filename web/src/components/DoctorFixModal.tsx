import { useId, useRef } from 'react';
import { Link } from 'react-router-dom';
import { ExternalLink, X } from 'lucide-react';
import { Button, ModalDialog } from '@/components/ui';
import FieldForm from '@/components/sections/FieldForm';
import { t } from '@/lib/i18n';

export interface DoctorFixModalProps {
  /** Whether the modal is mounted/visible. */
  open: boolean;
  /** Dotted config entity prefix to edit, e.g. `providers.models.openai.ss`
   *  or `channels.telegram.gnosis`. FieldForm fetches and renders every field
   *  under this prefix and owns its own Save. */
  prefix: string;
  /** Human-friendly entity name shown in the header (e.g. `openai.ss`). */
  entity: string;
  /** Deep-link to the full config page for this entity (the `?tab=…` URL). */
  href: string;
  /** Invoked on Esc, backdrop click, or the close/Done buttons. */
  onClose: () => void;
}

/**
 * Operator Console "fix in place" modal for the Doctor page.
 *
 * Lets the operator edit a flagged config entity's fields inline — without
 * leaving the Doctor list or losing their place — so they don't have to
 * navigate to /config and re-run diagnostics. The entity's editable fields
 * (including the model field) are rendered by the shared `FieldForm`, which
 * also handles Save. A "Open full page →" link is offered for operators who
 * want the complete config surface.
 */
export default function DoctorFixModal({
  open,
  prefix,
  entity,
  href,
  onClose,
}: DoctorFixModalProps) {
  const closeRef = useRef<HTMLButtonElement>(null);
  const titleId = useId();

  return (
    <ModalDialog
      open={open}
      onClose={onClose}
      aria-labelledby={titleId}
      initialFocusRef={closeRef}
      align="top"
      className="max-w-2xl"
      panelClassName="w-full rounded-[var(--radius-lg)] border border-pc-border bg-pc-base shadow-[var(--pc-shadow-md)] animate-fade-in"
    >
      {/* Header */}
      <div className="flex items-center justify-between gap-3 px-6 pt-5 pb-4 border-b border-pc-border">
        <div className="min-w-0">
          <p className="text-[11px] font-semibold uppercase tracking-wider text-pc-text-muted">
            {t('doctor_fix.title')}
          </p>
          <h2
            id={titleId}
            className="text-sm font-semibold text-pc-text font-mono break-all"
          >
            {entity}
          </h2>
        </div>
        <button
          ref={closeRef}
          type="button"
          onClick={onClose}
          aria-label={t('common.close')}
          className="inline-flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-[var(--radius-md)] border border-pc-border bg-transparent text-pc-text-secondary transition-colors duration-150 hover:bg-[var(--pc-hover)] hover:text-pc-text hover:border-pc-border-strong focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)] focus-visible:ring-offset-2 focus-visible:ring-offset-pc-base"
        >
          <X className="h-4 w-4" />
        </button>
      </div>

      {/* Body — the entity's editable fields. FieldForm owns its own Save. */}
      <div className="px-6 py-4 max-h-[60vh] overflow-y-auto">
        <FieldForm prefix={prefix} drift={[]} onSaved={() => undefined} inlineSaveBar />
      </div>

      {/* Footer — escape hatch to the full config page + close. */}
      <div className="flex items-center justify-between gap-2 px-6 py-4 border-t border-pc-border">
        <Link
          to={href}
          className="inline-flex h-9 items-center gap-1.5 rounded-[var(--radius-md)] border border-pc-border bg-transparent px-3.5 text-sm font-medium text-pc-text-secondary transition-colors duration-150 hover:bg-[var(--pc-hover)] hover:text-pc-text hover:border-pc-border-strong focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)] focus-visible:ring-offset-2 focus-visible:ring-offset-pc-base"
        >
          {t('doctor_fix.open_full_page')}
          <ExternalLink className="h-3.5 w-3.5" />
        </Link>
        <Button variant="ghost" onClick={onClose}>
          {t('doctor_fix.done')}
        </Button>
      </div>
    </ModalDialog>
  );
}
