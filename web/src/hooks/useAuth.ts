import {
  createContext,
  useContext,
  useState,
  useCallback,
  useEffect,
  type ReactNode,
} from 'react';
import React from 'react';
import {
  getToken as readToken,
  setToken as writeToken,
  clearToken as removeToken,
  isAuthenticated as checkAuth,
  setOwnerKey,
} from '../lib/auth';
import { pair as apiPair, getPublicHealth } from '../lib/api';
import { standaloneClient } from '../lib/basePath';

// ---------------------------------------------------------------------------
// Context shape
// ---------------------------------------------------------------------------

export interface AuthState {
  /** The current bearer token, or null if not authenticated. */
  token: string | null;
  /** Whether the user is currently authenticated. */
  isAuthenticated: boolean;
  /** Whether the server requires pairing. Defaults to true (safe fallback). */
  requiresPairing: boolean;
  /** True while the initial auth check is in progress. */
  loading: boolean;
  /** Error message when the gateway cannot be reached or rejects the client. */
  connectionError: string | null;
  /** Re-run the initial gateway health check after a connection error. */
  retryConnection: () => void;
  /** Pair with the agent using a pairing code. Stores the token on success. */
  pair: (code: string) => Promise<void>;
  /** Clear the stored token and sign out. */
  logout: () => void;
}

const AuthContext = createContext<AuthState | null>(null);

// ---------------------------------------------------------------------------
// Provider
// ---------------------------------------------------------------------------

export interface AuthProviderProps {
  children: ReactNode;
}

export function AuthProvider({ children }: AuthProviderProps) {
  const [token, setTokenState] = useState<string | null>(readToken);
  const [authenticated, setAuthenticated] = useState<boolean>(checkAuth);
  const [requiresPairing, setRequiresPairing] = useState<boolean>(true);
  const [loading, setLoading] = useState<boolean>(standaloneClient || !checkAuth());
  const [connectionError, setConnectionError] = useState<string | null>(null);
  const [retryNonce, setRetryNonce] = useState<number>(0);

  // On mount (and when retrying): check if server is reachable and requires pairing
  useEffect(() => {
    if (!standaloneClient && checkAuth()) return;
    if (standaloneClient && window.location.protocol !== 'https:') {
      setConnectionError('Open the private HTTPS address to connect to ReiClaw.');
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    setConnectionError(null);
    getPublicHealth()
      .then((health) => {
        if (cancelled) return;
        setConnectionError(null);
        if (standaloneClient && health.require_pairing !== true) {
          setConnectionError('Enable pairing on the gateway before connecting this device.');
        } else if (health.require_pairing === false) {
          setRequiresPairing(false);
          setAuthenticated(true);
        }
      })
      .catch(() => {
        if (!cancelled) {
          setConnectionError(
            standaloneClient
              ? 'Cannot reach the gateway. Check your private connection.'
              : 'Cannot reach the ReiClaw gateway. Check that the daemon is running and try again.',
          );
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [retryNonce]);

  const retryConnection = useCallback((): void => {
    setRetryNonce((n) => n + 1);
  }, []);

  // Keep state in sync if localStorage is changed in another tab
  useEffect(() => {
    const handler = (e: StorageEvent) => {
      if (e.key === 'reiclaw_token') {
        const t = readToken();
        setTokenState(t);
        if (!t) setOwnerKey(null);
        setAuthenticated(t !== null && t.length > 0);
      }
    };
    window.addEventListener('storage', handler);
    return () => window.removeEventListener('storage', handler);
  }, []);

  const pair = useCallback(async (code: string): Promise<void> => {
    const { token: newToken } = await apiPair(code);
    writeToken(newToken);
    setTokenState(newToken);
    setAuthenticated(true);
  }, []);

  const logout = useCallback((): void => {
    removeToken();
    setTokenState(null);
    setAuthenticated(false);
  }, []);

  const value: AuthState = {
    token,
    isAuthenticated: authenticated,
    requiresPairing,
    loading,
    connectionError,
    retryConnection,
    pair,
    logout,
  };

  return React.createElement(AuthContext.Provider, { value }, children);
}

// ---------------------------------------------------------------------------
// Hook
// ---------------------------------------------------------------------------

/**
 * Access the authentication state from any component inside `<AuthProvider>`.
 * Throws if used outside the provider.
 */
export function useAuth(): AuthState {
  const ctx = useContext(AuthContext);
  if (!ctx) {
    throw new Error('useAuth must be used within an <AuthProvider>');
  }
  return ctx;
}
