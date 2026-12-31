import { getOwnerKey, setOwnerKey } from './auth';
import { t } from './i18n';

/** Resolves with the typed key, or null when the owner backs out. */
type Prompt = (rejected: boolean) => Promise<string | null>;

let prompt: Prompt | null = null;
let asking: Promise<string | null> | null = null;

/** The mounted dialog registers itself here. */
export function setOwnerKeyPrompt(next: Prompt | null): void {
  prompt = next;
}

/** Requests that need the key at the same time share one question. */
export function askOwnerKey(rejected = false): Promise<string | null> {
  asking ??= (prompt?.(rejected) ?? Promise.resolve(null))
    .then((key) => {
      if (key) setOwnerKey(key);
      return key;
    })
    .finally(() => {
      asking = null;
    });
  return asking;
}

export class OwnerKeyRequiredError extends Error {
  constructor() {
    super(t('owner_key.required'));
    this.name = 'OwnerKeyRequiredError';
  }
}

async function needsOwnerKey(response: Response): Promise<boolean> {
  if (response.status !== 403) return false;
  const body: unknown = await response
    .clone()
    .json()
    .catch(() => null);
  return (
    !!body &&
    typeof body === 'object' &&
    'code' in body &&
    body.code === 'owner_key_required'
  );
}

/**
 * Sends the ordinary login first. The key goes out only after the gateway asked
 * for it, and the gateway refuses before acting, so sending again is safe.
 */
export async function ownerFetch(
  url: string,
  init: RequestInit,
): Promise<Response> {
  const first = await fetch(url, init);
  if (!(await needsOwnerKey(first))) return first;
  let rejected = false;
  for (;;) {
    const key = getOwnerKey() ?? (await askOwnerKey(rejected));
    if (!key) throw new OwnerKeyRequiredError();
    const headers = new Headers(init.headers);
    headers.set('Authorization', `Bearer ${key}`);
    const response = await fetch(url, { ...init, headers });
    // An ordinary login typed here is refused again rather than unknown.
    if (response.status !== 401 && !(await needsOwnerKey(response)))
      return response;
    // A wrong key must not sign the ordinary login out.
    if (getOwnerKey() === key) setOwnerKey(null);
    rejected = true;
  }
}
