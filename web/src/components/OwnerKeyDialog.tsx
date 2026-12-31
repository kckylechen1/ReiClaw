import { useEffect, useId, useRef, useState } from 'react';
import { Button } from '@/components/ui';
import { setOwnerKeyPrompt } from '@/lib/ownerKey';
import { t } from '@/lib/i18n';

interface Question {
  rejected: boolean;
  answer: (key: string | null) => void;
}

/** Asks for the owner's key when a change needs it. Mounted once. */
export default function OwnerKeyDialog() {
  const [question, setQuestion] = useState<Question | null>(null);
  const [key, setKey] = useState('');
  const dialog = useRef<HTMLDialogElement>(null);
  const titleId = useId();

  useEffect(() => {
    let open: Question | null = null;
    setOwnerKeyPrompt(
      (rejected) =>
        new Promise((resolve) => {
          open = {
            rejected,
            answer: (value) => {
              open = null;
              setQuestion(null);
              setKey('');
              resolve(value);
            },
          };
          setQuestion(open);
        }),
    );
    return () => {
      setOwnerKeyPrompt(null);
      open?.answer(null);
    };
  }, []);

  // The native modal sits above every other layer, traps focus and returns it.
  useEffect(() => {
    if (question && !dialog.current?.open) dialog.current?.showModal();
  }, [question]);

  if (!question) return null;
  return (
    <dialog
      ref={dialog}
      aria-labelledby={titleId}
      className="m-auto w-[calc(100%-2rem)] max-w-sm rounded-[var(--radius-xl)] border border-pc-border bg-pc-base p-6 text-pc-text backdrop:bg-black/50"
      onCancel={(event) => {
        event.preventDefault();
        question.answer(null);
      }}
      // Escape must close this question only, not the editor underneath.
      onKeyDown={(event) => event.stopPropagation()}
    >
      <form
        className="space-y-4"
        onSubmit={(event) => {
          event.preventDefault();
          if (key.trim()) question.answer(key.trim());
        }}
      >
        <h2 id={titleId} className="text-sm font-semibold">
          {t('owner_key.title')}
        </h2>
        <p className="text-xs text-pc-text-muted">{t('owner_key.hint')}</p>
        {question.rejected && (
          <p role="alert" className="text-xs text-status-error">
            {t('owner_key.rejected')}
          </p>
        )}
        {/* Not type="password": browsers offer to save those. */}
        <input
          autoFocus
          aria-label={t('owner_key.title')}
          autoComplete="off"
          autoCapitalize="none"
          spellCheck={false}
          className="input-electric w-full px-3 py-2 text-sm [-webkit-text-security:disc]"
          value={key}
          onChange={(event) => setKey(event.target.value)}
        />
        <div className="flex justify-end gap-2">
          <Button
            type="button"
            variant="ghost"
            onClick={() => question.answer(null)}
          >
            {t('common.cancel')}
          </Button>
          <Button type="submit" disabled={!key.trim()}>
            {t('owner_key.confirm')}
          </Button>
        </div>
      </form>
    </dialog>
  );
}
