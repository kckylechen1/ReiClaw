import { AlertCircle, RefreshCw, X } from 'lucide-react';
import { t } from '@/lib/i18n';

export type ErrorStateVariant = 'banner' | 'panel';

export interface ErrorStateProps {
  /** 'banner' for non-blocking inline errors; 'panel' for failed initial loads. */
  variant?: ErrorStateVariant;
  /** Optional heading shown ahead of or above the error message. */
  title?: string;
  /** Human-readable error message. */
  message: string;
  /** Optional retry handler; renders a keyboard-focusable Retry button when provided. */
  onRetry?: () => void;
  /** Custom label for the Retry button (defaults to localized Retry). */
  retryLabel?: string;
  /** Shows a loading state and disables the Retry button while retrying. */
  retrying?: boolean;
  /** Optional dismiss handler; renders a close button when provided. */
  onDismiss?: () => void;
  /** Accessible label for the Dismiss button. */
  dismissLabel?: string;
  className?: string;
}

/**
 * Shared accessible error recovery primitive.
 *
 * Uses CSS design tokens from `index.css` so both `banner` (inline, non-blocking)
 * and `panel` (initial-load failure) variants adapt cleanly across all light and
 * dark themes.
 */
export function ErrorState({
  variant = 'banner',
  title,
  message,
  onRetry,
  retryLabel,
  retrying = false,
  onDismiss,
  dismissLabel,
  className = '',
}: ErrorStateProps) {
  const resolvedRetryLabel = retryLabel ?? t('common.retry');
  const resolvedDismissLabel = dismissLabel ?? t('common.close');

  if (variant === 'panel') {
    return (
      <div
        role="alert"
        className={`rounded-[var(--radius-lg)] border border-status-error/30 bg-pc-surface p-6 text-center shadow-[var(--pc-shadow-sm)] ${className}`.trim()}
      >
        <div
          className="mx-auto mb-3 flex h-10 w-10 items-center justify-center rounded-full border border-status-error/30 text-status-error"
          style={{ background: 'var(--color-status-error-alpha-08)' }}
        >
          <AlertCircle className="h-5 w-5" aria-hidden="true" />
        </div>
        {title && (
          <h3 className="text-sm font-semibold text-pc-text mb-1">
            {title}
          </h3>
        )}
        <p className="mx-auto max-w-md text-sm text-status-error whitespace-pre-wrap break-words">
          {message}
        </p>
        {(onRetry || onDismiss) && (
          <div className="mt-4 flex flex-wrap items-center justify-center gap-2">
            {onRetry && (
              <button
                type="button"
                onClick={onRetry}
                disabled={retrying}
                className="inline-flex items-center justify-center gap-1.5 h-8 px-3.5 rounded-[var(--radius-md)] text-xs font-medium bg-pc-accent/10 border border-pc-accent/30 text-pc-accent hover:bg-pc-accent/20 hover:border-pc-accent/50 transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)] focus-visible:ring-offset-2 focus-visible:ring-offset-pc-base disabled:opacity-40 disabled:cursor-not-allowed cursor-pointer"
              >
                <RefreshCw
                  className={`h-3.5 w-3.5 ${retrying ? 'animate-spin' : ''}`}
                  aria-hidden="true"
                />
                {resolvedRetryLabel}
              </button>
            )}
            {onDismiss && (
              <button
                type="button"
                onClick={onDismiss}
                aria-label={resolvedDismissLabel}
                className="inline-flex items-center justify-center gap-1 h-8 px-3 rounded-[var(--radius-md)] text-xs font-medium border border-pc-border text-pc-text-secondary hover:bg-[var(--pc-hover)] hover:text-pc-text transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)] focus-visible:ring-offset-2 focus-visible:ring-offset-pc-base cursor-pointer"
              >
                {resolvedDismissLabel}
              </button>
            )}
          </div>
        )}
      </div>
    );
  }

  return (
    <div
      role="alert"
      className={`flex flex-wrap sm:flex-nowrap items-center justify-between gap-3 px-4 py-3 rounded-[var(--radius-lg)] border transition-colors duration-150 ${className}`.trim()}
      style={{
        background: 'var(--color-status-error-alpha-08)',
        borderColor: 'var(--color-status-error-alpha-30)',
      }}
    >
      <div className="flex items-start sm:items-center gap-3 min-w-0 flex-1">
        <AlertCircle
          className="h-4 w-4 shrink-0 text-status-error mt-0.5 sm:mt-0"
          aria-hidden="true"
        />
        <p className="text-sm text-status-error whitespace-pre-wrap break-words min-w-0">
          {title ? (
            <>
              <span className="font-medium">{title}:</span> {message}
            </>
          ) : (
            message
          )}
        </p>
      </div>
      {(onRetry || onDismiss) && (
        <div className="flex items-center gap-2 shrink-0 ml-auto">
          {onRetry && (
            <button
              type="button"
              onClick={onRetry}
              disabled={retrying}
              className="inline-flex items-center justify-center gap-1.5 px-3 py-1 rounded-[var(--radius-md)] text-xs font-medium bg-pc-accent/10 border border-pc-accent/30 text-pc-accent hover:bg-pc-accent/20 hover:border-pc-accent/50 transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)] focus-visible:ring-offset-2 focus-visible:ring-offset-pc-base disabled:opacity-40 disabled:cursor-not-allowed cursor-pointer whitespace-nowrap"
            >
              <RefreshCw
                className={`h-3.5 w-3.5 ${retrying ? 'animate-spin' : ''}`}
                aria-hidden="true"
              />
              {resolvedRetryLabel}
            </button>
          )}
          {onDismiss && (
            <button
              type="button"
              onClick={onDismiss}
              aria-label={resolvedDismissLabel}
              className="inline-flex h-7 w-7 items-center justify-center rounded-[var(--radius-md)] text-status-error/70 hover:text-status-error hover:bg-status-error/15 transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)] focus-visible:ring-offset-2 focus-visible:ring-offset-pc-base cursor-pointer"
            >
              <X className="h-4 w-4" aria-hidden="true" />
            </button>
          )}
        </div>
      )}
    </div>
  );
}

export default ErrorState;
