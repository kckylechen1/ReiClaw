import type { SessionMessageRow } from '@/types/api';
import { generateUUID } from '@/lib/uuid';

const MAX_MESSAGES = 100;
const PREFIX = 'reiclaw_chat_history_v1:';

export interface PersistedChatBubble {
  id: string;
  role: 'user' | 'agent';
  content: string;
  hasAttachments?: boolean;
  thinking?: string;
  markdown?: boolean;
  /** Verbatim locally-composed user input — never gateway-prefixed, so the
   *  bubble skips stripServerTimestamp for it. (Server rows omit this.) */
  local?: boolean;
  toolCall?: { name: string; args?: unknown; output?: string };
  timestamp: string;
}

export function storageKey(sessionId: string): string {
  return `${PREFIX}${sessionId}`;
}

export interface CachedTurn {
  requestId: string;
  epoch: string | null;
  turnId: string | null;
}

/** Uncommitted text stays hidden until the paired gateway identifies the
 * same live request. Its tool events are supplied by the scoped replay. */
export function loadChatHistory(sessionId: string): {
  messages: PersistedChatBubble[];
  pending?: CachedTurn & { prompt: PersistedChatBubble };
} {
  try {
    const raw = localStorage.getItem(storageKey(sessionId));
    if (!raw) return { messages: [] };
    const { messages, pending } = JSON.parse(raw) as {
      messages?: PersistedChatBubble[];
      pending?: CachedTurn;
    };
    if (!Array.isArray(messages)) return { messages: [] };
    if (!pending) return { messages };
    const index = messages.findIndex(
      (m) => m.id === pending.requestId && m.local && m.role === 'user',
    );
    const prompt = messages[index];
    if (!prompt || typeof pending.requestId !== 'string')
      return { messages: [] };
    return {
      messages: messages.slice(0, index),
      pending: { ...pending, prompt },
    };
  } catch {
    return { messages: [] };
  }
}

export function saveChatHistory(
  sessionId: string,
  messages: PersistedChatBubble[],
  turn?: CachedTurn | null,
): void {
  try {
    if (turn === undefined) {
      const previous = localStorage.getItem(storageKey(sessionId));
      if (previous && JSON.parse(previous)?.pending) return;
    }
    const index = turn
      ? messages.findIndex(
          (m) => m.id === turn.requestId && m.local && m.role === 'user',
        )
      : -1;
    // Replay reconstructs the active tail. Keep the prompt even after a long
    // run would otherwise have pushed it out of the bounded browser mirror.
    const slice = (index < 0 ? messages : messages.slice(0, index + 1)).slice(
      -MAX_MESSAGES,
    );
    localStorage.setItem(
      storageKey(sessionId),
      JSON.stringify({
        messages: slice,
        pending: index < 0 ? undefined : turn,
      }),
    );
  } catch {
    // QuotaExceeded or private mode
  }
}

/** Preserve recorded times. Only undated or invalid legacy rows need a fallback. */
export function mapServerMessagesToPersisted(
  rows: SessionMessageRow[],
): PersistedChatBubble[] {
  const base = Date.now() - rows.length * 1000;
  const out: PersistedChatBubble[] = [];
  let idx = 0;
  for (const row of rows) {
    if (row.role === 'system') continue;
    const recorded = row.created_at ? Date.parse(row.created_at) : NaN;
    const ts = new Date(
      Number.isFinite(recorded) ? recorded : base + idx * 1000,
    ).toISOString();
    idx += 1;
    if (row.role === 'user') {
      out.push({
        id: generateUUID(),
        role: 'user',
        content: row.content,
        hasAttachments: row.has_attachments,
        timestamp: ts,
      });
    } else if (row.role === 'assistant') {
      out.push({
        id: generateUUID(),
        role: 'agent',
        content: row.content,
        markdown: true,
        timestamp: ts,
      });
    } else {
      out.push({
        id: generateUUID(),
        role: 'agent',
        content: row.content,
        markdown: false,
        timestamp: ts,
      });
    }
  }
  return out;
}

export function persistedToUiMessages(rows: PersistedChatBubble[]): Array<{
  id: string;
  role: 'user' | 'agent';
  content: string;
  hasAttachments?: boolean;
  thinking?: string;
  markdown?: boolean;
  local?: boolean;
  toolCall?: { name: string; args?: unknown; output?: string };
  timestamp: Date;
}> {
  return rows.map((m) => ({
    id: m.id,
    role: m.role,
    content: m.content,
    hasAttachments: m.hasAttachments,
    thinking: m.thinking,
    markdown: m.markdown,
    local: m.local,
    toolCall: m.toolCall,
    timestamp: new Date(m.timestamp),
  }));
}

export function uiMessagesToPersisted(
  messages: Array<{
    id: string;
    role: 'user' | 'agent';
    content: string;
    hasAttachments?: boolean;
    thinking?: string;
    markdown?: boolean;
    local?: boolean;
    ephemeral?: boolean;
    toolCall?: { name: string; args?: unknown; output?: string };
    timestamp: Date;
  }>,
): PersistedChatBubble[] {
  return (
    messages
      // Skip messages flagged `ephemeral: true` (web slash-command output like
      // /help, /model banners, unknown-command notices). They are throwaway UI
      // feedback and must not be re-hydrated as fake assistant replies on reload. #7137
      .filter((m) => !m.ephemeral)
      .map((m) => ({
        id: m.id,
        role: m.role,
        content: m.content,
        hasAttachments: m.hasAttachments,
        thinking: m.thinking,
        markdown: m.markdown,
        // Preserve the verbatim-user-input flag so reloaded bubbles still skip
        // server-timestamp stripping.
        local: m.local,
        toolCall: m.toolCall,
        timestamp: m.timestamp.toISOString(),
      }))
  );
}
