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
  /** A separate client must verify pairing is enabled before using its token. */
  connectionError: string | null;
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
  const [loading, setLoading] = useState<boolean>(
    standaloneClient || !checkAuth(),
  );
  const [connectionError, setConnectionError] = useState<string | null>(null);

  // On mount: check if server requires pairing at all
  useEffect(() => {
    if (!standaloneClient && checkAuth()) return;
    if (standaloneClient && window.location.protocol !== 'https:') {
      setConnectionError(
        'Open the private HTTPS address to connect to ReiClaw.',
      );
      setLoading(false);
      return;
    }
    let cancelled = false;
    getPublicHealth()
      .then((health) => {
        if (cancelled) return;
        if (standaloneClient && health.require_pairing !== true) {
          setConnectionError(
            'Enable pairing on the gateway before connecting this device.',
          );
        } else if (health.require_pairing === false) {
          setRequiresPairing(false);
          setAuthenticated(true);
        }
      })
      .catch(() => {
        if (!cancelled && standaloneClient) {
          setConnectionError(
            'Cannot reach the gateway. Check your private connection.',
          );
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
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
