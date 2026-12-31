import {
  Component,
  createContext,
  useContext,
  useEffect,
  useState,
  type ErrorInfo,
  type ReactNode,
} from "react";
import { AlertTriangle, Home, RefreshCw, RotateCcw } from "lucide-react";
import OwnerKeyDialog from "./components/OwnerKeyDialog";
import { ErrorState } from "./components/ui";
import { ThemeProvider } from "./contexts/ThemeContext";

import { loadLocale, saveLocale } from "./contexts/ThemeContext";
import { AuthProvider, useAuth } from "./hooks/useAuth";
import { DraftContext, useDraftStore } from "./hooks/useDraft";
import { basePath, standaloneClient } from "./lib/basePath";
import { ConfigDraftProvider } from "./lib/draftStore";
import { setLocale, t, type Locale } from "./lib/i18n";
import { Router } from "./router/router";

// Locale context
interface LocaleContextType {
  locale: string;
  setAppLocale: (locale: string) => void;
}

export const LocaleContext = createContext<LocaleContextType>({
  locale: "en",
  setAppLocale: () => {},
});

export const useLocaleContext = () => useContext(LocaleContext);

// ---------------------------------------------------------------------------
// Error boundary — catches render crashes and shows a recoverable message
// instead of a black screen
// ---------------------------------------------------------------------------

interface ErrorBoundaryProps {
  children: ReactNode;
  level?: "root" | "route";
}

interface ErrorBoundaryState {
  error: Error | null;
  componentStack: string | null;
}

export class ErrorBoundary extends Component<
  ErrorBoundaryProps,
  ErrorBoundaryState
> {
  constructor(props: ErrorBoundaryProps) {
    super(props);
    this.state = { error: null, componentStack: null };
  }

  static getDerivedStateFromError(error: Error): Partial<ErrorBoundaryState> {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("[ReiClaw] Render error:", error, info.componentStack);
    this.setState({ componentStack: info.componentStack ?? null });
    // Stale-chunk recovery: when Vite rebuilds, the loaded index.html
    // still references the previous chunk hashes. A dynamic import for
    // a lazy route then 404s with "error loading dynamically imported
    // module". Reload once so the user gets the new index.html and the
    // current chunk hashes; the sessionStorage marker prevents reload
    // loops if reload doesn't actually help.
    if (
      isChunkLoadError(error) &&
      !sessionStorage.getItem("reiclaw-chunk-reloaded")
    ) {
      sessionStorage.setItem("reiclaw-chunk-reloaded", "1");
      window.location.reload();
    }
  }

  render() {
    if (this.state.error) {
      const isRoot = this.props.level === "root";
      const details = [
        this.state.error.message,
        this.state.error.stack,
        this.state.componentStack,
      ]
        .filter(Boolean)
        .join("\n\n");

      return (
        <div
          role="alert"
          className={
            isRoot
              ? "min-h-dvh flex items-center justify-center p-6 bg-pc-base text-pc-text"
              : "p-6"
          }
        >
          <div
            className="card p-6 w-full max-w-lg mx-auto"
            style={{ borderColor: "var(--color-status-error-alpha-30)" }}
          >
            <div className="flex items-start gap-3 mb-4">
              <div
                className="flex h-10 w-10 shrink-0 items-center justify-center rounded-full border border-status-error/30 text-status-error"
                style={{ background: "var(--color-status-error-alpha-08)" }}
              >
                <AlertTriangle className="h-5 w-5" aria-hidden="true" />
              </div>
              <div className="min-w-0">
                <h2 className="text-base font-semibold text-pc-text">
                  {isRoot
                    ? "ReiClaw ran into an unexpected problem"
                    : "This view ran into a problem"}
                </h2>
                <p className="text-sm mt-1 text-pc-text-secondary">
                  Your gateway and agents are still running. You can try
                  rendering this view again, reload the page, or return to the
                  Dashboard.
                </p>
              </div>
            </div>

            <div className="flex flex-wrap items-center gap-2 mt-5">
              <button
                type="button"
                onClick={() => {
                  sessionStorage.removeItem("reiclaw-chunk-reloaded");
                  this.setState({ error: null, componentStack: null });
                }}
                className="inline-flex items-center justify-center gap-1.5 h-9 px-3.5 rounded-[var(--radius-md)] text-sm font-medium bg-pc-accent text-[#0b1220] hover:bg-pc-accent-light transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)] focus-visible:ring-offset-2 focus-visible:ring-offset-pc-base cursor-pointer"
              >
                <RotateCcw className="h-4 w-4" aria-hidden="true" />
                Try again
              </button>
              <button
                type="button"
                onClick={() => window.location.reload()}
                className="inline-flex items-center justify-center gap-1.5 h-9 px-3.5 rounded-[var(--radius-md)] text-sm font-medium border border-pc-border text-pc-text-secondary hover:bg-[var(--pc-hover)] hover:text-pc-text hover:border-pc-border-strong transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)] focus-visible:ring-offset-2 focus-visible:ring-offset-pc-base cursor-pointer"
              >
                <RefreshCw className="h-4 w-4" aria-hidden="true" />
                Reload page
              </button>
              <button
                type="button"
                onClick={() => {
                  sessionStorage.removeItem("reiclaw-chunk-reloaded");
                  window.location.assign(`${basePath}/`);
                }}
                className="inline-flex items-center justify-center gap-1.5 h-9 px-3.5 rounded-[var(--radius-md)] text-sm font-medium border border-pc-border text-pc-text-secondary hover:bg-[var(--pc-hover)] hover:text-pc-text hover:border-pc-border-strong transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)] focus-visible:ring-offset-2 focus-visible:ring-offset-pc-base cursor-pointer"
              >
                <Home className="h-4 w-4" aria-hidden="true" />
                Go to Dashboard
              </button>
            </div>

            <details className="mt-5 border-t border-pc-border pt-3 text-xs text-pc-text-muted">
              <summary className="cursor-pointer select-none font-medium text-pc-text-secondary hover:text-pc-text">
                Technical details
              </summary>
              <pre
                className="mt-2 text-xs rounded-lg p-3 overflow-x-auto max-h-48 whitespace-pre-wrap break-all font-mono"
                style={{
                  background: "var(--pc-bg-base)",
                  color: "var(--color-status-error)",
                }}
              >
                {details}
              </pre>
            </details>
          </div>
        </div>
      );
    }
    return this.props.children;
  }
}

function isChunkLoadError(error: Error): boolean {
  const m = error?.message ?? "";
  return (
    m.includes("dynamically imported module") ||
    m.includes("Failed to fetch dynamically") ||
    m.includes("Importing a module script failed") ||
    error?.name === "ChunkLoadError"
  );
}

// Pairing dialog component
function PairingDialog({
  onPair,
}: {
  onPair: (code: string) => Promise<void>;
}) {
  const [code, setCode] = useState("");
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);
  // Browser requests cannot read or mint owner pairing codes. The operator
  // obtains one on the gateway host and enters it in the existing form.
  // The private HTTPS listener and the host-local gateway need not share a port.
  const gatewayPort = standaloneClient ? "" : window.location.port;
  const cliRecoveryCommand = `rei gateway get-paircode --new${gatewayPort ? ` --port ${gatewayPort}` : ""}`;
  const canPair = !loading && /^[0-9]{6}$/.test(code);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!canPair) return;
    setLoading(true);
    setError("");
    try {
      await onPair(code);
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : "Pairing failed");
    } finally {
      setLoading(false);
    }
  };

  return (
    <div
      className="min-h-dvh flex items-center justify-center px-4 py-10"
      style={{ background: "var(--pc-bg-base)" }}
    >
      <div className="surface-panel p-6 sm:p-8 w-full max-w-sm">
        <div className="text-center mb-6">
          <img
            src={`${basePath}/_app/rei-192.png`}
            alt="ReiClaw"
            className="h-16 w-16 rounded-2xl mx-auto mb-4"
            onError={(e) => {
              e.currentTarget.style.display = "none";
            }}
          />
          <h1 className="text-2xl font-semibold mb-2 text-pc-text">
            ReiClaw
          </h1>
          <p className="text-sm text-pc-text-secondary">
            {t("auth.enter_code")}
          </p>
        </div>

        <form onSubmit={handleSubmit}>
          <input
            type="text"
            inputMode="numeric"
            pattern="[0-9]{6}"
            autoComplete="one-time-code"
            aria-label={t("auth.pairing_code")}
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
              style={{ color: "var(--color-status-error)" }}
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
              "Pair this device"
            )}
          </button>
        </form>
        <details className="mt-5 text-sm text-pc-text-secondary">
          <summary className="cursor-pointer py-3">Where do I get a code?</summary>
          <p className="mb-2">{t("pairing.owner_code_hint")}</p>
          <code className="block text-xs break-words select-all text-pc-text">
            {cliRecoveryCommand}
          </code>
        </details>
        {window.isSecureContext && !window.matchMedia("(display-mode: standalone)").matches && (
          <details className="text-sm text-pc-text-secondary border-t border-pc-border">
            <summary className="cursor-pointer py-3">Add to Home Screen</summary>
            <p>On iPhone, open Share in Safari. On Android, open the browser menu.
              Choose Add to Home Screen, then open ReiClaw from its icon and pair there.</p>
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
    retryConnection,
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
    window.addEventListener("reiclaw-unauthorized", logout);
    return () => window.removeEventListener("reiclaw-unauthorized", logout);
  }, [logout]);

  if (loading) {
    return (
      <div
        className="min-h-screen flex items-center justify-center"
        style={{ background: "var(--pc-bg-base)" }}
      >
        <div className="flex flex-col items-center gap-4 animate-fade-in">
          <div
            className="h-10 w-10 border-2 rounded-full animate-spin"
            style={{
              borderColor: "var(--pc-border)",
              borderTopColor: "var(--pc-accent)",
            }}
          />
          <p className="text-sm" style={{ color: "var(--pc-text-muted)" }}>
            Connecting...
          </p>
        </div>
      </div>
    );
  }

  if (connectionError) {
    return (
      <div
        className="min-h-dvh flex items-center justify-center px-4 py-10"
        style={{ background: "var(--pc-bg-base)" }}
      >
        <div className="w-full max-w-md space-y-4">
          <div className="text-center">
            <h1 className="text-xl font-semibold text-pc-text">ReiClaw</h1>
          </div>
          <ErrorState
            variant="panel"
            title="Cannot connect to gateway"
            message={connectionError}
            onRetry={retryConnection}
            retryLabel="Retry"
          />
        </div>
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
    <ErrorBoundary level="root">
      <AuthProvider>
        <ThemeProvider>
          <AppContent />
        </ThemeProvider>
      </AuthProvider>
    </ErrorBoundary>
  );
}
