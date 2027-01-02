import type {
  StatusResponse,
  Session,
  SessionMessagesResponse,
} from "../types/api";
import { clearToken, getToken, setToken } from "./auth";
import { apiOrigin, basePath } from "./basePath";
import { ownerFetch } from "./ownerKey";

// ---------------------------------------------------------------------------
// Base fetch wrapper
// ---------------------------------------------------------------------------

export class UnauthorizedError extends Error {
  constructor() {
    super("Unauthorized");
    this.name = "UnauthorizedError";
  }
}

/**
 * Thrown when the gateway returns a structured `ConfigApiError` response body.
 * Carries the parsed envelope directly so callers can dispatch on `.code`
 * instead of regex-matching the message string. Also includes the HTTP
 * status for callers that care about it (typically just for Retry-After
 * 429 logic; the code is the authoritative dispatch key).
 */
export class ApiError extends Error {
  constructor(
    public readonly status: number,
    public readonly envelope: {
      code: string;
      message: string;
      path?: string;
      op_index?: number;
    },
  ) {
    super(`[${envelope.code}] ${envelope.message}`);
    this.name = "ApiError";
  }
}

// A response reduced to the plain data the downstream logic needs, so it can be
// shared between coalesced callers (a Response body can only be read once).
interface RawResult {
  ok: boolean;
  status: number;
  statusText: string;
  text: string;
}

class HttpError extends Error {
  constructor(readonly result: RawResult) {
    super(`API ${result.status}: ${result.text || result.statusText}`);
  }
}

// In-flight GET coalescer. Concurrent identical GETs (same URL + token, no body)
// share a single network request instead of each firing their own — this folds
// away the duplicate fetches from React StrictMode's double-invoked effects and
// from sibling components polling the same endpoint. Each caller re-parses the
// shared response TEXT below, so no two callers ever share a mutable object.
// Keyed entries are removed as soon as the request settles, so this only merges
// genuinely-overlapping requests, never caches stale data.
const inFlightGets = new Map<string, Promise<RawResult>>();

export async function apiFetch<T = unknown>(
  path: string,
  options: RequestInit = {},
): Promise<T> {
  const token = getToken();
  const url = `${apiOrigin}${basePath}${path}`;
  const method = (options.method ?? "GET").toUpperCase();
  // Only idempotent, body-less GETs are safe to coalesce. Skip coalescing when
  // the request carries custom headers (which could change the response) or an
  // AbortSignal — the cached entry closes over the FIRST caller's options, so a
  // later caller would silently get the wrong response and have its signal
  // ignored. Plain header-less, signal-less GETs still share one request.
  const coalesceKey =
    method === "GET" && !options.body && !options.headers && !options.signal
      ? `${token ?? ""} ${url}`
      : null;

  const doFetch = async (): Promise<RawResult> => {
    const headers = new Headers(options.headers);
    if (token) {
      headers.set("Authorization", `Bearer ${token}`);
    }
    if (
      options.body &&
      typeof options.body === "string" &&
      !headers.has("Content-Type")
    ) {
      headers.set("Content-Type", "application/json");
    }
    const response = await ownerFetch(url, { ...options, headers });
    const text =
      response.status === 204 ? "" : await response.text().catch(() => "");
    return {
      ok: response.ok,
      status: response.status,
      statusText: response.statusText,
      text,
    };
  };

  let result: RawResult;
  if (coalesceKey) {
    const existing = inFlightGets.get(coalesceKey);
    if (existing) {
      result = await existing;
    } else {
      const pending = doFetch().finally(() => inFlightGets.delete(coalesceKey));
      inFlightGets.set(coalesceKey, pending);
      result = await pending;
    }
  } else {
    result = await doFetch();
  }

  if (result.status === 401) {
    clearToken();
    window.dispatchEvent(new Event("reiclaw-unauthorized"));
    throw new UnauthorizedError();
  }

  if (!result.ok) {
    // Try to parse a structured ConfigApiError envelope. Falls back to a
    // plain Error when the body is non-JSON or doesn't match the shape.
    // Centralises the parsing so callers
    // never have to regex-match `error.message` to recover the structured
    // code — they just `instanceof ApiError` and read `.envelope.code`.
    if (result.text) {
      try {
        const parsed = JSON.parse(result.text);
        if (
          parsed &&
          typeof parsed === "object" &&
          typeof parsed.code === "string" &&
          typeof parsed.message === "string"
        ) {
          throw new ApiError(result.status, parsed);
        }
      } catch (e) {
        if (e instanceof ApiError) throw e;
        // JSON.parse failure → fall through to the plain Error path.
      }
    }
    throw new HttpError(result);
  }

  // Only 204 No Content is a genuinely empty success. A non-204 success with
  // an empty body is a contract violation (truncated/misbehaving response):
  // fall through to JSON.parse so it surfaces as a clear parse error here
  // rather than silently coercing to `undefined` and exploding far away.
  if (result.status === 204) {
    return undefined as unknown as T;
  }

  return JSON.parse(result.text) as T;
}

function unwrapField<T>(value: T | Record<string, T>, key: string): T {
  if (
    value !== null &&
    typeof value === "object" &&
    !Array.isArray(value) &&
    key in value
  ) {
    const unwrapped = (value as Record<string, T | undefined>)[key];
    if (unwrapped !== undefined) {
      return unwrapped;
    }
  }
  return value as T;
}

// ---------------------------------------------------------------------------
// Pairing
// ---------------------------------------------------------------------------

/** Best-effort human label for the paired device, shown in the device list. */
function pairingDeviceName(): string {
  const ua = typeof navigator !== "undefined" ? navigator.userAgent : "";
  const browser = /Edg/.test(ua)
    ? "Edge"
    : /OPR|Opera/.test(ua)
      ? "Opera"
      : /Chrome/.test(ua)
        ? "Chrome"
        : /Firefox/.test(ua)
          ? "Firefox"
          : /Safari/.test(ua)
            ? "Safari"
            : "Browser";
  const os = /Windows/.test(ua)
    ? "Windows"
    : /Android/.test(ua)
      ? "Android"
      : /iPhone|iPad|iOS/.test(ua)
        ? "iOS"
        : /Mac/.test(ua)
          ? "macOS"
          : /Linux/.test(ua)
            ? "Linux"
            : "";
  return os ? `${browser} on ${os}` : browser;
}

export async function pair(code: string): Promise<{ token: string }> {
  // Use the enhanced /api/pair endpoint (not legacy /pair): it registers the
  // device in the device_registry so it shows up in the paired-devices list and
  // can be revoked. /pair only persists the bearer token, leaving the device
  // invisible/unmanageable in the UI. Both are unauthenticated (code-gated).
  const response = await fetch(`${basePath}/api/pair`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      code,
      device_name: pairingDeviceName(),
      device_type: "browser",
    }),
  });

  if (!response.ok) {
    const text = await response.text().catch(() => "");
    throw new Error(
      `Pairing failed (${response.status}): ${text || response.statusText}`,
    );
  }

  const data = (await response.json()) as { token: string };
  setToken(data.token);
  return data;
}

export async function getAdminPairCode(): Promise<{
  pairing_code: string | null;
  pairing_required: boolean;
}> {
  // This endpoint reports pairing status; the code is always null.
  // Operators read codes on the gateway host and enter them manually.
  const publicResp = await fetch(`${basePath}/pair/code`);
  if (publicResp.ok) {
    return publicResp.json() as Promise<{
      pairing_code: string | null;
      pairing_required: boolean;
    }>;
  }

  const response = await fetch("/admin/paircode");
  if (!response.ok) {
    throw new Error(`Failed to fetch pairing code (${response.status})`);
  }
  return response.json() as Promise<{
    pairing_code: string | null;
    pairing_required: boolean;
  }>;
}

// ---------------------------------------------------------------------------
// Public health (no auth required)
// ---------------------------------------------------------------------------

export async function getPublicHealth(): Promise<{
  require_pairing: boolean;
  paired: boolean;
}> {
  const response = await fetch(`${basePath}/health`, { cache: 'no-store' });
  if (!response.ok) {
    throw new Error(`Health check failed (${response.status})`);
  }
  return response.json() as Promise<{
    require_pairing: boolean;
    paired: boolean;
  }>;
}

// ---------------------------------------------------------------------------
// Status / Health
// ---------------------------------------------------------------------------

/** Pass the agent alias to read its resolved model instead of the gateway default. */
export function getStatus(agent?: string): Promise<StatusResponse> {
  const qs = agent ? `?agent=${encodeURIComponent(agent)}` : "";
  return apiFetch<StatusResponse>(`/api/status${qs}`);
}

// ---------------------------------------------------------------------------
// Agent and model selection
// ---------------------------------------------------------------------------

interface PropResponse {
  path: string;
  value?: unknown;
  populated?: boolean;
}

interface ListResponse {
  entries: { path: string; value?: unknown; populated: boolean }[];
}

export function getProp(path: string): Promise<PropResponse> {
  return apiFetch<PropResponse>(
    `/api/config/prop?path=${encodeURIComponent(path)}`,
  );
}

export function putProp(
  path: string,
  value: unknown,
  comment?: string,
): Promise<PropResponse> {
  return apiFetch<PropResponse>("/api/config/prop", {
    method: "PUT",
    body: JSON.stringify({ path, value, comment }),
  });
}

export function listProps(prefix?: string): Promise<ListResponse> {
  const q = prefix ? `?prefix=${encodeURIComponent(prefix)}` : "";
  return apiFetch<ListResponse>(`/api/config/list${q}`);
}

interface MapKeysResponse {
  path: string;
  keys: string[];
}

// Review supplies its own reader to keep cancellation and 401/403 recovery local.
export function getMapKeys(
  path: string,
  read: (url: string) => Promise<MapKeysResponse> = apiFetch,
): Promise<MapKeysResponse> {
  return read(`/api/config/map-keys?path=${encodeURIComponent(path)}`);
}

export interface PatchOp {
  op: "add" | "remove" | "replace" | "test" | "comment";
  path: string;
  value?: unknown;
  comment?: string;
}

export interface PatchResponse {
  saved: boolean;
  results: Array<{
    op: string;
    path: string;
    value?: unknown;
    populated?: boolean;
    comment?: string;
  }>;
  warnings?: Array<{ code: string; message: string; path?: string }>;
}

export function patchConfig(ops: PatchOp[]): Promise<PatchResponse> {
  return apiFetch<PatchResponse>("/api/config", {
    method: "PATCH",
    body: JSON.stringify(ops),
  });
}

export function putPersonalityFile(
  filename: string,
  content: string,
  expectedMtimeMs?: number | null,
  agent?: string,
): Promise<unknown> {
  const qs = agent ? `?agent=${encodeURIComponent(agent)}` : "";
  return apiFetch(`/api/personality/${encodeURIComponent(filename)}${qs}`, {
    method: "PUT",
    body: JSON.stringify({
      content,
      expected_mtime_ms: expectedMtimeMs ?? null,
    }),
  });
}

export async function reloadDaemon(): Promise<void> {
  await apiFetch("/admin/reload", { method: "POST" });
}

// ---------------------------------------------------------------------------
// Attachments
// ---------------------------------------------------------------------------

/** Server-side cap on one uploaded image attachment (bytes). */
export const ATTACHMENT_MAX_BYTES = 2 * 1024 * 1024;
/** Server-side cap on one text/JSON attachment (bytes) — stricter than images. */
export const ATTACHMENT_MAX_TEXT_BYTES = 64 * 1024;
/** Server-side cap on attachments carried by one chat message. */
export const ATTACHMENT_MAX_PER_MESSAGE = 4;
/** MIME types the attachment endpoint accepts. */
export const ATTACHMENT_ACCEPTED_MIME = [
  "text/plain",
  "text/markdown",
  "text/csv",
  "application/json",
  "image/png",
  "image/jpeg",
  "image/gif",
  "image/webp",
] as const;

export interface UploadedAttachment {
  id: string;
  file_name: string;
  mime_type: string;
  size: number;
  expires_in_secs: number;
}

/**
 * Upload one attachment for the chat's session. The raw file body is sent
 * with its MIME type; the handle comes back as `id` and travels on the
 * `/ws/chat` message frame's `attachments` array (already contract-supported
 * server-side). Requires a gateway token and the agent to be enabled.
 */
/** Effective server-side byte cap for one file by MIME type. */
export function attachmentMaxBytes(mime: string): number {
  return mime.startsWith("text/") || mime === "application/json"
    ? ATTACHMENT_MAX_TEXT_BYTES
    : ATTACHMENT_MAX_BYTES;
}

export async function uploadAttachment(
  sessionId: string,
  agent: string,
  file: File,
  signal?: AbortSignal,
): Promise<UploadedAttachment> {
  const qs = new URLSearchParams({
    session_id: sessionId,
    agent,
    file_name: file.name || "attachment",
  });
  return apiFetch<UploadedAttachment>(`/api/attachments?${qs}`, {
    method: "POST",
    headers: { "Content-Type": file.type || "text/plain" },
    body: file,
    signal,
  });
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

export function getSessions(signal?: AbortSignal): Promise<Session[]> {
  return apiFetch<Session[] | { sessions: Session[] }>("/api/sessions", { signal }).then(
    (data) => {
      const result = unwrapField(data, "sessions");
      return Array.isArray(result) ? result : [];
    },
  );
}

/** Load the persisted WebSocket transcript for this conversation. */
export function getSessionMessages(
  id: string,
  signal?: AbortSignal,
): Promise<SessionMessagesResponse> {
  return apiFetch<SessionMessagesResponse>(
    `/api/sessions/${encodeURIComponent(id)}/messages?view=chat`,
    { signal },
  );
}

/** The rename handler adds gw_ itself, unlike the delete handler. */
export function renameSession(id: string, name: string): Promise<{ session_id: string; name: string }> {
  return apiFetch(`/api/sessions/${encodeURIComponent(id)}`, {
    method: "PUT",
    body: JSON.stringify({ name }),
  });
}

export class SessionPersistenceDisabled extends Error {}

/** Delete a persisted session by its full DB key. */
export async function deleteSession(
  sessionKey: string,
): Promise<{ deleted: boolean; absent?: boolean }> {
  try {
    const result = await apiFetch<{ deleted: boolean; session_id?: string }>(
      `/api/sessions/${encodeURIComponent(sessionKey)}`,
      { method: "DELETE" },
    );
    if (result.deleted !== true || (result.session_id && result.session_id !== sessionKey)) {
      throw new Error("Delete was not confirmed.");
    }
    return result;
  } catch (error) {
    if (error instanceof HttpError && error.result.status === 404) {
      // A missing row is already gone. Persistence disabled also returns
      // 404, but it is not a receipt for deletion.
      const body = JSON.parse(error.result.text);
      if (body?.error === "Session not found") return { deleted: false, absent: true };
      if (body?.error === "Session persistence is disabled")
        throw new SessionPersistenceDisabled(body.error);
    }
    throw error;
  }
}

/**
 * Cancel an in-flight agent turn for a session. Idempotent — returns
 * `{ status: "no_active_response" }` when the session is idle.
 */
export function abortSession(id: string): Promise<{ status: string }> {
  return apiFetch<{ status: string }>(
    `/api/sessions/${encodeURIComponent(id)}/abort`,
    { method: "POST" },
  );
}

// ---------------------------------------------------------------------------
// Logs (persisted JSONL via zeroclaw-log)
// ---------------------------------------------------------------------------

/** Mirrors `zeroclaw_log::event::LogEvent` (Rust is the source of truth). */
export interface LogEvent {
  id: string;
  "@timestamp": string;
  severity_number: number;
  severity_text: string;
  event: { category: string; action: string; outcome?: string };
  service?: { name: string; version: string };
  trace_id?: string | null;
  span_id?: string | null;
  zeroclaw: Record<string, string> & { duration_ms?: number };
  message?: string;
  attributes?: Record<string, unknown>;
  schema_version?: number;
}

export interface LogsResponse {
  events: LogEvent[];
  at_end: boolean;
  daemon_started_at: string;
}

interface LogsQueryParams {
  since_ts?: string;
  category?: string;
  hide_internal?: boolean;
  limit?: number;
}

export function getLogs(params: LogsQueryParams = {}): Promise<LogsResponse> {
  const usp = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) {
    if (value === undefined || value === null || value === "") continue;
    usp.set(key, String(value));
  }
  const qs = usp.toString();
  return apiFetch<LogsResponse>(`/api/logs${qs ? `?${qs}` : ""}`);
}
