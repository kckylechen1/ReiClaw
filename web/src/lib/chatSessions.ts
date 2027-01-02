import { createContext } from 'react';
import type { Session } from '@/types/api';
import { storageKey } from '@/lib/chatHistoryStorage';
import { deleteSession } from '@/lib/api';
import { forgetSession, rememberSession } from '@/lib/ws';

// Only in-flight deletes. A route change can remount the picker while
// the gateway is still draining the old execution queue.
const deleting = new Set<string>();
export const isDeletingChat = (id: string) => deleting.has(id);
export const CHAT_DELETED = 'reiclaw-chat-deleted';
export interface DraftAttachment {
  id: string;
  name: string;
}

export interface ChatDraft {
  text: string;
  attachments: DraftAttachment[];
}

// Composer drafts survive navigation within the paired shell, never a reload.
export const ChatDrafts = createContext(new Map<string, ChatDraft>());
export const draftKey = (agent: string, id: string) => `agent-chat.${agent}.${id}`;

// The sessions endpoint includes other devices, channels and agents. Only
// offer browser-created conversations this client already knows about.
export function isLocalChat(session: Session, agent: string, activeId: string): boolean {
  const id = session.session_id;
  if (typeof id !== 'string' || deleting.has(id) || session.agent_alias !== agent || session.channel_id !== null || session.session_key !== `gw_${id}`
    || !/^[\da-f]{8}-[\da-f]{4}-4[\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12}$/i.test(id)) return false;
  if (id === activeId) return true;
  try {
    const raw = localStorage.getItem(storageKey(id));
    return !!raw && Array.isArray(JSON.parse(raw)?.messages);
  } catch {
    return false;
  }
}

// A different route or tab may own the same chat
// by the time DELETE returns. Never erase a newer choice for this alias.
export async function deleteChat(agent: string, id: string) {
  if (deleting.has(id)) throw new Error('Already deleting this conversation.');
  deleting.add(id);
  const selected = forgetSession(agent, id);
  try {
    await deleteSession(`gw_${id}`);
  } catch (error) {
    if (selected) rememberSession(agent, id, true);
    throw error;
  } finally {
    deleting.delete(id);
  }
  clearLocalChat(agent, id);
}

export function clearLocalChat(agent: string, id: string) {
  forgetSession(agent, id);
  try { localStorage.removeItem(storageKey(id)); } catch { /* Private browsing. */ }
  window.dispatchEvent(new window.CustomEvent(CHAT_DELETED, { detail: id }));
}
