const TOKEN_KEY = 'reiclaw_token';

/**
 * Retrieve the stored authentication token.
 */
export function getToken(): string | null {
  try {
    return localStorage.getItem(TOKEN_KEY);
  } catch {
    return null;
  }
}

/**
 * Store an authentication token.
 */
export function setToken(token: string): void {
  try {
    localStorage.setItem(TOKEN_KEY, token);
  } catch {
    // localStorage may be unavailable (e.g. in some private browsing modes)
  }
}

// The owner's key changes settings and must not outlive the page: it is kept in
// memory only, so closing or reloading the tab forgets it.
let ownerKey: string | null = null;

export function getOwnerKey(): string | null {
  return ownerKey;
}

export function setOwnerKey(key: string | null): void {
  ownerKey = key || null;
}

/**
 * Remove the stored authentication token.
 */
export function clearToken(): void {
  ownerKey = null;
  try {
    localStorage.removeItem(TOKEN_KEY);
  } catch {
    // Ignore
  }
}

/**
 * Returns true if a token is currently stored.
 */
export function isAuthenticated(): boolean {
  const token = getToken();
  return token !== null && token.length > 0;
}
