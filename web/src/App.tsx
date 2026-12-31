import {
  Component,
  createContext,
  useContext,
  useEffect,
  useState,
  type ErrorInfo,
  type ReactNode,
} from 'react';
import OwnerKeyDialog from './components/OwnerKeyDialog';
import { ThemeProvider } from './contexts/ThemeContext';

import { loadLocale, saveLocale } from './contexts/ThemeContext';
import { AuthProvider, useAuth } from './hooks/useAuth';
import { DraftContext, useDraftStore } from './hooks/useDraft';
import { basePath, standaloneClient } from './lib/basePath';
import { ConfigDraftProvider } from './lib/draftStore';
import { setLocale, t, type Locale } from './lib/i18n';
import { Router } from './router/router';

// Locale context
interface LocaleContextType {
  locale: string;
  setAppLocale: (locale: string) => void;
}

export const LocaleContext = createContext<LocaleContextType>({
  locale: 'en',
  setAppLocale: () => {},
});

export const useLocaleContext = () => useContext(LocaleContext);

// ---------------------------------------------------------------------------
// Error boundary — catches render crashes and shows a recoverable message
// instead of a black screen
// ---------------------------------------------------------------------------

interface ErrorBoundaryState {
  error: Error | null;
}

export class ErrorBoundary extends Component<
  { children: ReactNode },
  ErrorBoundaryState
> {
  constructor(props: { children: ReactNode }) {
    super(props);
    this.state = { error: null };
  }

  static getDerivedStateFromError(error: Error): ErrorBoundaryState {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error('[ReiClaw] Render error:', error, info.componentStack);
    // Stale-chunk recovery: when Vite rebuilds, the loaded index.html
    // still references the previous chunk hashes. A dynamic import for
    // a lazy route then 404s with "error loading dynamically imported
    // module". Reload once so the user gets the new index.html and the
    // current chunk hashes; the sessionStorage marker prevents reload
    // loops if reload doesn't actually help.
    if (
      isChunkLoadError(error) &&
      !sessionStorage.getItem('reiclaw-chunk-reloaded')
    ) {
      sessionStorage.setItem('reiclaw-chunk-reloaded', '1');
      window.location.reload();
    }
  }

  render() {
    if (this.state.error) {
      return (
        <div className="p-6">
          <div
            className="card p-6 w-full max-w-lg"
            style={{ borderColor: 'var(--color-status-error-alpha-30)' }}
          >
            <h2
              className="text-lg font-semibold mb-2"
              style={{ color: 'var(--color-status-error)' }}
            >
              Something went wrong
            </h2>
            <p
              className="text-sm mb-4"
              style={{ color: 'var(--pc-text-muted)' }}
            >
              A render error occurred. Check the browser console for details.
            </p>
            <pre
              className="text-xs rounded-lg p-3 overflow-x-auto whitespace-pre-wrap break-all font-mono"
              style={{
                background: 'var(--pc-bg-base)',
                color: 'var(--color-status-error)',
              }}
            >
              {this.state.error.message}
            </pre>
            <button
              onClick={() => {
                sessionStorage.removeItem('reiclaw-chunk-reloaded');
                this.setState({ error: null });
              }}
              className="btn-electric mt-6 px-4 py-2 text-sm font-medium"
            >
              Try again
            </button>
          </div>
        </div>
      );
    }
    return this.props.children;
  }
}

function isChunkLoadError(error: Error): boolean {
  const m = error?.message ?? '';
  return (
    m.includes('dynamically imported module') ||
    m.includes('Failed to fetch dynamically') ||
    m.includes('Importing a module script failed') ||
    error?.name === 'ChunkLoadError'
  );
}

// Pairing dialog component
function PairingDialog({
  onPair,
}: {
  onPair: (code: string) => Promise<void>;
}) {
  const [code, setCode] = useState('');
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(false);
  // Browser requests cannot read or mint owner pairing codes. The operator
  // obtains one on the gateway host and enters it in the existing form.
  // The private HTTPS listener and the host-local gateway need not share a port.
  const gatewayPort = standaloneClient ? '' : window.location.port;
  const cliRecoveryCommand = `rei gateway get-paircode --new${gatewayPort ? ` --port ${gatewayPort}` : ''}`;
  const canPair = !loading && /^[0-9]{6}$/.test(code);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!canPair) return;
    setLoading(true);
    setError('');
    try {
      await onPair(code);
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : 'Pairing failed');
    } finally {
      setLoading(false);
    }
  };

  return (
    <div
      className="min-h-dvh flex items-center justify-center px-4 py-10"
      style={{ background: 'var(--pc-bg-base)' }}
    >
      <div className="surface-panel p-6 sm:p-8 w-full max-w-sm">
        <div className="text-center mb-6">
          <img
            src={`${basePath}/_app/rei-192.png`}
            alt="ReiClaw"
            className="h-16 w-16 rounded-2xl mx-auto mb-4"
            onError={(e) => {
              e.currentTarget.style.display = 'none';
            }}
          />
          <h1 className="text-2xl font-semibold mb-2 text-pc-text">ReiClaw</h1>
          <p className="text-sm text-pc-text-secondary">
            {t('auth.enter_code')}
          </p>
        </div>

        <form onSubmit={handleSubmit}>
          <input
            type="text"
            inputMode="numeric"
            pattern="[0-9]{6}"
            autoComplete="one-time-code"
            aria-label={t('auth.pairing_code')}
            value={code}
            onChange={(e) => setCode(e.target.value)}
            placeholder="• • • • • •"
            className="input-electric w-full px-4 py-3 text-center text-2xl tracking-[0.3em] tabular-nums mb-4"
            maxLength={6}
          />
          {error && (
            <p
              aria-live="polite"
              className="text-sm mb-4 text-center animate-fade-in"
              style={{ color: 'var(--color-status-error)' }}
            >
              {error}
            </p>
          )}
          <button
            type="submit"
            disabled={!canPair}
            className="btn-electric w-full py-3.5 text-sm font-semibold tracking-wide"
          >
            {loading ? (
              <span className="flex items-center justify-center gap-2">
                <span className="h-4 w-4 border-2 border-white/30 border-t-white rounded-full animate-spin" />
                Pairing...
              </span>
            ) : (
              'Pair this device'
            )}
          </button>
        </form>
        <details className="mt-5 text-sm text-pc-text-secondary">
          <summary className="cursor-pointer py-3">
            Where do I get a code?
          </summary>
          <p className="mb-2">{t('pairing.owner_code_hint')}</p>
          <code className="block text-xs break-words select-all text-pc-text">
            {cliRecoveryCommand}
          </code>
        </details>
        {window.isSecureContext &&
          !window.matchMedia('(display-mode: standalone)').matches && (
            <details className="text-sm text-pc-text-secondary border-t border-pc-border">
              <summary className="cursor-pointer py-3">
                Add to Home Screen
              </summary>
              <p>
                On iPhone, open Share in Safari. On Android, open the browser
                menu. Choose Add to Home Screen, then open ReiClaw from its icon
                and pair there.
              </p>
            </details>
          )}
      </div>
    </div>
  );
}

function AppContent() {
  const {
    isAuthenticated,
    requiresPairing,
    loading,
    connectionError,
    pair,
    logout,
  } = useAuth();
  const [locale, setLocaleState] = useState(loadLocale());
  const draftStore = useDraftStore();
  setLocale(locale as Locale);

  const setAppLocale = (newLocale: string) => {
    setLocaleState(newLocale);
    setLocale(newLocale as Locale);
    saveLocale(newLocale);
  };

  // Listen for 401 events to force logout
  useEffect(() => {
    window.addEventListener('reiclaw-unauthorized', logout);
    return () => window.removeEventListener('reiclaw-unauthorized', logout);
  }, [logout]);

  if (loading) {
    return (
      <div
        className="min-h-screen flex items-center justify-center"
        style={{ background: 'var(--pc-bg-base)' }}
      >
        <div className="flex flex-col items-center gap-4 animate-fade-in">
          <div
            className="h-10 w-10 border-2 rounded-full animate-spin"
            style={{
              borderColor: 'var(--pc-border)',
              borderTopColor: 'var(--pc-accent)',
            }}
          />
          <p className="text-sm" style={{ color: 'var(--pc-text-muted)' }}>
            Connecting...
          </p>
        </div>
      </div>
    );
  }

  if (connectionError) {
    return (
      <div className="min-h-dvh grid place-content-center gap-4 p-6 text-center">
        <h1 className="text-xl font-semibold">ReiClaw</h1>
        <p role="alert">{connectionError}</p>
        <button
          className="btn-electric py-3"
          onClick={() => window.location.reload()}
        >
          Try again
        </button>
      </div>
    );
  }

  if (!isAuthenticated && requiresPairing) {
    return <PairingDialog onPair={pair} />;
  }

  return (
    <DraftContext.Provider value={draftStore}>
      <ConfigDraftProvider>
        <LocaleContext.Provider value={{ locale, setAppLocale }}>
          <Router />
          <OwnerKeyDialog />
        </LocaleContext.Provider>
      </ConfigDraftProvider>
    </DraftContext.Provider>
  );
}

export default function App() {
  return (
    <AuthProvider>
      <ThemeProvider>
        <AppContent />
      </ThemeProvider>
    </AuthProvider>
  );
}
