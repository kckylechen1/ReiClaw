import { useCallback, useEffect, useRef, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { CornerDownLeft, Search, Settings } from 'lucide-react';
import { useFocusTrap } from '@/hooks/useFocusTrap';
import { t } from '@/lib/i18n';
import { navigation } from '@/router/navigation';

interface CommandPaletteProps {
  open: boolean;
  onClose: () => void;
  onOpenSettings: () => void;
}

export default function CommandPalette({
  open,
  onClose,
  onOpenSettings,
}: CommandPaletteProps) {
  const navigate = useNavigate();
  const [query, setQuery] = useState('');
  const [selected, setSelected] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const dialogRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);

  useFocusTrap(dialogRef, {
    enabled: open,
    onClose,
    filterVisible: true,
    preventDefaultOnEscape: true,
  });

  const search = query.trim().toLowerCase();
  const results = [
    ...navigation,
    { to: null, icon: Settings, labelKey: 'settings.title' },
  ].filter(
    (item) =>
      t(item.labelKey).toLowerCase().includes(search) ||
      (item.to ?? 'settings').includes(search),
  );

  useEffect(() => {
    if (open) {
      setQuery('');
      setSelected(0);
      inputRef.current?.focus();
    }
  }, [open]);

  const commit = (to: string | null) => {
    onClose();
    if (to) navigate(to);
    else onOpenSettings();
  };

  // Keep the highlighted row scrolled into view.
  // biome-ignore lint/correctness/useExhaustiveDependencies: re-scroll when filtered result count changes
  useEffect(() => {
    if (!open) return;
    const el = listRef.current?.querySelector<HTMLElement>(
      `[data-cmdk-index="${selected}"]`,
    );
    el?.scrollIntoView({ block: 'nearest' });
  }, [selected, open, results.length]);

  const onKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      setSelected((s) => (results.length ? (s + 1) % results.length : 0));
      return;
    }
    if (e.key === 'ArrowUp') {
      e.preventDefault();
      setSelected((s) =>
        results.length ? (s - 1 + results.length) % results.length : 0,
      );
      return;
    }
    if (e.key === 'Enter') {
      e.preventDefault();
      const target = results[selected];
      if (target) commit(target.to);
      return;
    }
  };

  if (!open) return null;

  return (
    <div
      className="fixed inset-0 z-[200] flex items-start justify-center px-4 pt-[12vh] animate-fade-in"
      onKeyDown={onKeyDown}
    >
      {/* Backdrop */}
      <button
        type="button"
        aria-label={t('nav.cmdk.close')}
        onClick={onClose}
        className="absolute inset-0 bg-black/50 backdrop-blur-sm cursor-default"
        tabIndex={-1}
      />

      {/* Dialog */}
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-label={t('nav.cmdk.title')}
        className="relative w-full max-w-xl overflow-hidden rounded-[var(--radius-lg)] border border-pc-border bg-pc-surface shadow-[var(--pc-shadow-md)]"
      >
        {/* Search input */}
        <div className="flex items-center gap-2.5 border-b border-pc-border px-3.5">
          <Search
            className="h-4 w-4 shrink-0 text-pc-text-muted"
            aria-hidden="true"
          />
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setSelected(0);
            }}
            placeholder={t('nav.cmdk.placeholder')}
            aria-label={t('nav.cmdk.placeholder')}
            autoComplete="off"
            spellCheck={false}
            className="h-12 w-full bg-transparent text-sm text-pc-text placeholder:text-pc-text-faint outline-none border-none"
          />
        </div>

        {/* Results */}
        <div
          ref={listRef}
          role="listbox"
          aria-label={t('nav.cmdk.title')}
          className="max-h-[min(50vh,360px)] overflow-y-auto p-1.5"
        >
          {results.length === 0 ? (
            <div className="px-3 py-6 text-center text-sm text-pc-text-muted">
              {t('nav.cmdk.empty')}
            </div>
          ) : (
            results.map((d, i) => {
              const Icon = d.icon;
              const isSel = i === selected;
              return (
                <button
                  key={d.labelKey}
                  type="button"
                  role="option"
                  aria-selected={isSel}
                  data-cmdk-index={i}
                  onClick={() => commit(d.to)}
                  onMouseMove={() => setSelected(i)}
                  className={[
                    'flex w-full items-center gap-3 rounded-[var(--radius-md)] px-3 py-2 text-left text-sm transition-colors',
                    isSel
                      ? 'bg-pc-accent/10 text-pc-text'
                      : 'text-pc-text-secondary',
                  ].join(' ')}
                >
                  <Icon
                    className={`h-4 w-4 shrink-0 ${isSel ? 'text-pc-accent' : 'text-pc-text-muted'}`}
                    aria-hidden="true"
                  />
                  <span className="flex-1 truncate">{t(d.labelKey)}</span>
                  {isSel && (
                    <CornerDownLeft
                      className="h-3.5 w-3.5 shrink-0 text-pc-text-muted"
                      aria-hidden="true"
                    />
                  )}
                </button>
              );
            })
          )}
        </div>

        {/* Footer hint */}
        <div className="flex items-center gap-3 border-t border-pc-border px-3.5 py-2 text-[11px] text-pc-text-faint">
          <span className="flex items-center gap-1">
            <kbd className="rounded-[var(--radius-sm)] border border-pc-border bg-pc-elevated px-1.5 py-0.5 font-mono">
              ↑
            </kbd>
            <kbd className="rounded-[var(--radius-sm)] border border-pc-border bg-pc-elevated px-1.5 py-0.5 font-mono">
              ↓
            </kbd>
            {t('nav.cmdk.hint.navigate')}
          </span>
          <span className="flex items-center gap-1">
            <kbd className="rounded-[var(--radius-sm)] border border-pc-border bg-pc-elevated px-1.5 py-0.5 font-mono">
              ↵
            </kbd>
            {t('nav.cmdk.hint.open')}
          </span>
          <span className="flex items-center gap-1">
            <kbd className="rounded-[var(--radius-sm)] border border-pc-border bg-pc-elevated px-1.5 py-0.5 font-mono">
              esc
            </kbd>
            {t('nav.cmdk.hint.dismiss')}
          </span>
        </div>
      </div>
    </div>
  );
}

/**
 * Hook that wires the global ⌘K / Ctrl+K toggle and exposes open state.
 * Mount the returned <CommandPalette> once (Layout owns it). The keydown
 * listener is registered on mount and cleaned up on unmount.
 */
export function useCommandPalette() {
  const [open, setOpen] = useState(false);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && (e.key === 'k' || e.key === 'K')) {
        e.preventDefault();
        setOpen((v) => !v);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  return {
    open,
    openPalette: useCallback(() => setOpen(true), []),
    closePalette: useCallback(() => setOpen(false), []),
  };
}
