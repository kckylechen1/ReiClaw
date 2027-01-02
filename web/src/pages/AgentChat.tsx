import { memo, useContext, useState, useEffect, useRef, useCallback } from 'react';
import { Link, Navigate, useNavigate, useOutletContext, useParams } from 'react-router-dom';
import { Send, Square, Bot, User, AlertCircle, Copy, Check, X, Minimize2, Maximize2, ChevronDown, Wrench, BarChart2, Quote, Paperclip, Camera, Ellipsis, MessagesSquare, RotateCcw, Pencil } from 'lucide-react';
import ReactMarkdown, { type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { useAgent, type ChatMessage, type RetryPayload } from '@/contexts/AgentContext';
import { useOutsideDismiss } from '@/hooks/useOutsideDismiss';
import { t } from '@/lib/i18n';
import {
  ATTACHMENT_ACCEPTED_MIME,
  ATTACHMENT_MAX_PER_MESSAGE,
  attachmentMaxBytes,
  uploadAttachment,
} from '@/lib/api';
import { ChatDrafts, draftKey, type DraftAttachment } from '@/lib/chatSessions';
import { ConversationPicker } from '@/components/ConversationPicker';
import { ConfirmDialog } from '@/components/ui/ConfirmDialog';
import { pinnedExemplarDraft, type ChatRow } from '@/lib/review';
import {
  COMMANDS,
  helpText,
  isSlashCommand,
  matchCommands,
  parseCommand,
  sideQueryQuestion,
  type CommandSpec,
} from '@/lib/slashCommands';
import { Button } from '@/components/ui';
import ChatWorkspace, { launchAlias } from '@/pages/ChatWorkspace';
import { loadAgentPickerSummaries, type AgentPickerSummary } from '@/lib/agents';

import ToolCallCard from '@/components/ToolCallCard';
import ApprovalBanner from '@/components/ApprovalBanner';

// Open chat links in a new tab so navigation never replaces the live chat
// page. In-page anchors (e.g. GFM footnote refs) keep default navigation.
const markdownComponents: Components = {
  a: ({ node: _node, href, ...props }) =>
    href?.startsWith('#') ? (
      <a {...props} href={href} />
    ) : (
      <a {...props} href={href} target="_blank" rel="noopener noreferrer" />
    ),
};

/** Format token count with commas (e.g., 12345 -> "12,345"). */
function fmtTokens(n: number): string {
  return n.toLocaleString();
}

/** Context bar component showing context window usage. */
function ContextBar({ contextMaxTokens, contextInputTokens }: { 
  contextMaxTokens: number | null; 
  contextInputTokens: number | null; 
}) {
  if (!contextMaxTokens) return null;

  const used = contextInputTokens ?? 0;
  const max = contextMaxTokens;
  const pct = max > 0 ? Math.min((used / max) * 100, 100) : 0;
  const barWidth = 16;
  const filled = Math.round((pct / 100) * barWidth);
  const empty = Math.max(0, barWidth - filled);
  const bar = '█'.repeat(filled) + '░'.repeat(empty);

  const label = `ctx: ${fmtTokens(used).padStart(7)} / ${fmtTokens(max).padStart(7)}  [${bar}]  ${pct.toFixed(0)}%`;

  return (
    <div className="chat-context-bar px-4 py-1.5 border-b text-[11px] font-mono flex items-center gap-2" style={{ borderColor: 'var(--pc-border)', background: 'var(--pc-bg-surface)' }}>
      <BarChart2 className="h-3 w-3 shrink-0" style={{ color: 'var(--pc-text-muted)' }} />
      <span style={{ color: 'var(--pc-text-secondary)' }}>{label}</span>
    </div>
  );
}

/**
 * Route entry point for `/agent/:alias`. Reads the alias from the URL and
 * hands it to the multi-agent ChatWorkspace as the initial chat to open and
 * activate. The workspace itself owns the set of open chats and never
 * remounts on tab/layout switches, so the alias is passed as a prop (not used
 * as a React `key`) — that keeps every chat's AgentProvider WebSocket alive
 * across tab switches. A fresh launch resolves the last active chat.
 */
export default function AgentChat() {
  const { alias } = useParams<{ alias: string }>();
  const phone = useOutletContext<boolean>() ?? false;
  if (!alias) {
    return <ChatLaunch />;
  }
  return <ChatWorkspace initialAlias={alias} phone={phone} />;
}

function ChatLaunch() {
  const [agents, setAgents] = useState<AgentPickerSummary[] | null>();
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let stale = false;
    loadAgentPickerSummaries()
      .then(result => { if (!stale) setAgents(result); })
      .catch(() => { if (!stale) setAgents(null); });
    return () => { stale = true; };
  }, [attempt]);

  if (agents === undefined) return <p role="status" className="m-auto p-6">{t('common.loading')}</p>;
  const target = agents && launchAlias(agents);
  if (target) return <Navigate to={`/agent/${encodeURIComponent(target)}`} replace />;

  const choices = agents?.filter(agent => agent.enabled);
  return (
    <section className="mx-auto max-w-md space-y-3 p-6">
      <h2 className="text-lg font-semibold">{t('agent.choose')}</h2>
      {choices?.length ? choices.map(({ alias }) => (
        <Link
          key={alias}
          className="block rounded-lg border border-pc-border p-3 break-words hover:text-pc-accent"
          to={`/agent/${encodeURIComponent(alias)}`}
          replace
        >
          {alias}
        </Link>
      )) : (
        <>
          <p role="status">{t(agents ? 'agent.none_enabled' : 'workspace.picker_error')}</p>
          <Button onClick={() => { setAgents(undefined); setAttempt(n => n + 1); }}>
            {t('common.retry')}
          </Button>
        </>
      )}
    </section>
  );
}

/** Status snapshot a chat pane pushes up to the workspace tab bar. */
export interface AgentChatStatus {
  typing: boolean;
  latestReplyId: string | null;
  connected: boolean;
  waitingForApproval: boolean;
  stopping: boolean;
}

/**
 * Full chat view for a single agent. Must be rendered inside an
 * `<AgentProvider>` (it calls `useAgent()` internally). Exported so the
 * multi-agent `ChatWorkspace` can mount one instance per open chat and keep
 * them all alive simultaneously.
 *
 * `onStatus` lets the host (the workspace) observe live typing and reply
 * changes per pane without itself subscribing to the agent context — used to
 * drive the streaming and unread indicators in the tab bar.
 */
export function AgentChatInner({
  agentAlias,
  onStatus,
  phone = false,
  visible = true,
}: {
  agentAlias: string;
  onStatus?: (s: AgentChatStatus) => void;
  phone?: boolean;
  visible?: boolean;
}) {
  const {
    sessionId,
    selectConversation,
    conversationBusy,
    messages,
    latestReplyId,
    sendMessage,
    sendSideQuery,
    steerMessage,
    canSteer,
    steeringPending,
    connected,
    error,
    typing,
    streamingContent,
    streamingThinking,
    currentModel,
    availableModels,
    switchModel,
    modelLoading,
    deleteMessage,
    clearAllMessages,
    addLocalMessage,
    abortSession,
    stopRequested,
    pendingApproval,
    respondToApproval,
    contextMaxTokens,
    contextInputTokens,
  } = useAgent();

  const [dialog, setDialog] = useState<'picker' | 'delete' | null>(null);
  const drafts = useContext(ChatDrafts);
  const key = draftKey(agentAlias, sessionId);
  const [input, setInput] = useState(() => drafts.get(key)?.text ?? '');
  // The gateway also reserves /btw after the documented // escape is removed.
  const sideQuestion = sideQueryQuestion(input.trim().replace(/^\/\//, '/'));
  const isSideQuery = sideQuestion !== null;
  const [attachments, setAttachments] = useState<DraftAttachment[]>(() => drafts.get(key)?.attachments ?? []);
  const [sendNotice, setSendNotice] = useState<string | null>(null);
  const [pendingComposerDraft, setPendingComposerDraft] = useState<{
    text: string;
    attachments?: DraftAttachment[];
  } | null>(null);
  const [focusComposerTick, setFocusComposerTick] = useState(0);
  const [uploadingAttachment, setUploadingAttachment] = useState(false);
  const [attachmentError, setAttachmentError] = useState<string | null>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const photoInputRef = useRef<HTMLInputElement>(null);
  const upload = useRef<AbortController | null>(null);
  useEffect(() => () => upload.current?.abort(), []);
  const blocked = uploadingAttachment || attachments.length
    ? 'Finish uploading and send or remove attachments before switching or deleting.'
    : conversationBusy ? 'Wait for the current activity to finish before switching or deleting.' : null;
  useEffect(() => {
    if (!visible || (dialog === 'delete' && blocked)) setDialog(null);
  }, [visible, dialog, blocked]);
  const canAttach = connected && !isSideQuery && (!typing || (canSteer && !steeringPending)) && !uploadingAttachment;

  /** Upload selected files as scoped attachments. Invalid types/sizes and
   * files past the per-message cap are rejected client-side with a notice;
   * server-side scope/authorization remains the enforcing boundary. */
  const addAttachmentFiles = useCallback(async (list: FileList | File[]) => {
    setAttachmentError(null);
    // Mirror the server's per-type caps client-side: images up to 2 MiB,
    // text/JSON up to 64 KiB, nothing empty — a file the server would 4xx
    // never gets a "try again" message that cannot succeed.
    const accepted = Array.from(list).filter((file) => {
      if (!ATTACHMENT_ACCEPTED_MIME.includes(file.type as never)) return false;
      if (file.size === 0) return false;
      if (file.size > attachmentMaxBytes(file.type)) return false;
      return true;
    });
    if (accepted.length !== Array.from(list).length) {
      setAttachmentError(t('agent.attach_rejected'));
    }
    if (accepted.length === 0) return;
    const controller = new AbortController();
    upload.current = controller;
    setUploadingAttachment(true);
    // Concurrent batches are blocked while uploading (paperclip disabled,
    // drop guarded), so the closure count is authoritative for this batch.
    let count = attachments.length;
    try {
      for (const file of accepted) {
        if (count >= ATTACHMENT_MAX_PER_MESSAGE) {
          setAttachmentError(t('agent.attach_limit').replace('{n}', String(ATTACHMENT_MAX_PER_MESSAGE)));
          break;
        }
        const info = await uploadAttachment(sessionId, agentAlias, file, controller.signal);
        if (controller.signal.aborted) return;
        count += 1;
        // Persist each success immediately: a later failure must not
        // discard handles the server already accepted (they expire on
        // their own after the TTL).
        setAttachments((prev) => [...prev, { id: info.id, name: info.file_name }]);
      }
    } catch (e) {
      setAttachmentError(t('agent.attach_failed'));
    } finally {
      upload.current = null;
      setUploadingAttachment(false);
    }
  }, [agentAlias, sessionId, attachments.length]);
  const pickFiles = (e: React.ChangeEvent<HTMLInputElement>) => {
    const files = Array.from(e.currentTarget.files ?? []);
    e.currentTarget.value = '';
    if (canAttach && files.length) void addAttachmentFiles(files);
  };
  const [showModelDropdown, setShowModelDropdown] = useState(false);
  // Slash-command autocomplete popover (#7137). Shown while the input begins
  // with a single '/' and the token still matches at least one command.
  const [showCommandHint, setShowCommandHint] = useState(false);
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [compact, setCompact] = useState(() => {
    try { return localStorage.getItem('reiclaw_chat_compact') === '1'; } catch { return false; }
  });
  // Tool execution is plumbing, not chat. Default off so tool_call /
  // tool_result frames do not surface inline in the conversation transcript.
  // Toggleable from the chat toolbar (Wrench button). The WebSocket lives in
  // AgentContext, which always pushes tool cards into messages; this toggle
  // filters them at render time so toggling on retroactively reveals prior
  // tool activity.
  const [showToolActivity, setShowToolActivity] = useState(() => {
    try { return localStorage.getItem('reiclaw_show_tool_activity') === '1'; } catch { return false; }
  });

  const transcriptRef = useRef<HTMLDivElement>(null);
  const followLatest = useRef(true);
  const toolsRef = useRef<HTMLDetailsElement>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const inputValueRef = useRef(input);
  const attachmentsRef = useRef(attachments);
  const modelDropdownRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    inputValueRef.current = input;
  }, [input]);

  useEffect(() => {
    attachmentsRef.current = attachments;
  }, [attachments]);

  // Persist draft text and attachment handles to in-memory store so they survive route changes
  useEffect(() => {
    if (input || attachments.length > 0) drafts.set(key, { text: input, attachments });
    else drafts.delete(key);
  }, [drafts, key, input, attachments]);

  // Clear the unsent-draft notice once both input and attachments are cleared
  useEffect(() => {
    if (!input.trim() && attachments.length === 0) {
      setSendNotice(null);
    }
  }, [input, attachments.length]);

  // Focus composer after ConfirmDialog closes so its focus-restoration cleanup does not steal focus back
  useEffect(() => {
    if (focusComposerTick === 0 || pendingComposerDraft !== null) return;
    const el = inputRef.current;
    if (!el) return;
    el.focus();
    const len = el.value.length;
    el.setSelectionRange(len, len);
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, 200)}px`;
  }, [focusComposerTick, pendingComposerDraft]);

  const waitingForApproval = Boolean(pendingApproval);
  useEffect(() => {
    onStatus?.({ typing, connected, waitingForApproval, stopping: stopRequested, latestReplyId });
  }, [typing, connected, waitingForApproval, stopRequested, latestReplyId, onStatus]);

  // Scroll the pane, and let readers stay on earlier messages while streaming.
  useEffect(() => {
    const transcript = transcriptRef.current;
    if (visible && transcript && followLatest.current) transcript.scrollTop = transcript.scrollHeight;
  }, [visible, messages, typing, streamingContent, streamingThinking]);

  useEffect(() => {
    const transcript = transcriptRef.current;
    if (!phone || !visible || !transcript || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(() => {
      if (followLatest.current) transcript.scrollTop = transcript.scrollHeight;
    });
    observer.observe(transcript);
    return () => observer.disconnect();
  }, [phone, visible]);

  useOutsideDismiss(toolsRef, phone && visible, () => {
    if (toolsRef.current?.open) toolsRef.current.open = false;
  }, 'pointerdown');

  // Close model dropdown when clicking outside
  useOutsideDismiss(modelDropdownRef, true, () => setShowModelDropdown(false));

  /**
   * Slash-command dispatcher (#7137). Returns true when `trimmed` was handled
   * as a command (and therefore must NOT be sent to the model as a prompt).
   * Local commands drive existing session primitives; /btw uses a separate,
   * read-only gateway request and keeps its output out of chat history.
   */
  const runCommand = useCallback((trimmed: string): boolean => {
    if (!isSlashCommand(trimmed)) return false;

    const { command, args } = parseCommand(trimmed);
    switch (command) {
      case 'btw':
        return sendSideQuery(args, attachments.map((attachment) => attachment.id));

      case 'help':
        addLocalMessage(helpText());
        return true;

      case 'clear':
      case 'new':
        if (blocked) {
          addLocalMessage(blocked);
          return false;
        }
        if (command === 'new') selectConversation();
        else setDialog('delete');
        return true;

      case 'model': {
        const name = args.trim();
        if (!name) {
          const current = currentModel
            ? t('agent.cmd_model_current').replace('{model}', currentModel)
            : t('agent.cmd_model_none');
          const list = availableModels.length > 0
            ? `\n${t('agent.cmd_model_available').replace('{models}', availableModels.join(', '))}`
            : '';
          addLocalMessage(`${current}${list}`);
          return true;
        }
        if (name === currentModel) {
          addLocalMessage(t('agent.cmd_model_current').replace('{model}', name));
          return true;
        }
        if (availableModels.length > 0 && !availableModels.includes(name)) {
          addLocalMessage(
            t('agent.cmd_model_unknown')
              .replace('{model}', name)
              .replace('{models}', availableModels.join(', ')),
          );
          return true;
        }
        // switchModel silently no-ops while another switch is in flight, which
        // looks like the command was ignored. Surface that state explicitly. #7137
        if (modelLoading) {
          addLocalMessage(t('agent.cmd_model_busy'));
          return true;
        }
        addLocalMessage(t('agent.cmd_model_switching').replace('{model}', name));
        // Reuse the existing model-switch path (config write + socket rebuild).
        void switchModel(name).catch(() => {
          // switchModel surfaces its own error via context `error` state, but
          // the user just typed a command and expects inline feedback there too.
          addLocalMessage(t('agent.cmd_model_failed').replace('{model}', name));
        });
        return true;
      }

      default:
        addLocalMessage(t('agent.cmd_unknown').replace('{cmd}', `/${command}`));
        return true;
    }
  }, [addLocalMessage, blocked, selectConversation, currentModel, availableModels, switchModel, modelLoading, sendSideQuery, attachments]);

  const handleSend = () => {
    const trimmed = input.trim();
    if (!trimmed || uploadingAttachment) return;

    // Slash commands are dispatched BEFORE the connectivity check so purely
    // local commands like /help still work during transient disconnects.
    // Network-dependent commands (/clear, /model) self-recover via their own
    // reconnect paths inside the context. #7137
    // Side queries remain available while a turn runs, even when steering is
    // unavailable or awaiting a receipt. They must never enter the steer path.
    const attachmentIds = attachments.map((attachment) => attachment.id);
    const captionIds = attachmentIds.length > 0 ? attachmentIds : undefined;
    const attachmentMeta = attachments.length > 0 ? attachments : undefined;
    const keptNotice = () => t(
      attachments.length > 0 ? 'agent.send_not_sent_with_attachments' : 'agent.send_not_sent',
    );
    if (sideQuestion !== null) {
      if (!sendSideQuery(sideQuestion, attachmentIds)) {
        setSendNotice(keptNotice());
        return;
      }
    } else if (typing && !/^\/(new|clear)(?:\s|$)/i.test(trimmed)) {
      if (!steerMessage(trimmed, captionIds)) {
        setSendNotice(keptNotice());
        return;
      }
    } else if (isSlashCommand(trimmed)) {
      if (!runCommand(trimmed)) return;
    } else {
      if (!connected) {
        setSendNotice(keptNotice());
        return;
      }
      // `//` is the documented escape for a literal leading slash (#7223);
      // strip one `/` so `//foo` is sent to the agent as `/foo`.
      // Attachments ride the same frame; the text stays the caption the
      // agent reads first.
      const accepted = sendMessage(
        trimmed.startsWith('//') ? trimmed.slice(1) : trimmed,
        captionIds,
        attachmentMeta,
      );
      if (!accepted) {
        setSendNotice(keptNotice());
        return;
      }
    }
    setSendNotice(null);
    setShowCommandHint(false);
    setInput('');
    setAttachments([]);
    setAttachmentError(null);
    drafts.delete(key);
    followLatest.current = true;
    if (inputRef.current) {
      inputRef.current.style.height = 'auto';
      inputRef.current.focus();
    }
  };

  const isComposingRef = useRef(false);

  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === 'Escape' && showCommandHint) {
      setShowCommandHint(false);
      return;
    }
    // A phone keyboard's Return key also finishes dictation and composes text.
    // Keep the draft editable until Send is tapped.
    if (phone && !e.ctrlKey && !e.metaKey) return;
    if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing && !isComposingRef.current) {
      e.preventDefault();
      handleSend();
    }
  };

  const handleTextareaChange = (e: React.ChangeEvent<HTMLTextAreaElement>) => {
    const value = e.target.value;
    setInput(value);
    // Show the command popover while typing the command token (a single
    // leading '/' with no space yet). Hide once the user moves to arguments or
    // the token no longer matches any command.
    const showHint = /^\/[^/\s]*$/.test(value) && matchCommands(value.slice(1)).length > 0;
    setShowCommandHint(showHint);
    e.target.style.height = 'auto';
    e.target.style.height = `${Math.min(e.target.scrollHeight, 200)}px`;
  };

  // Apply a command from the autocomplete popover: fill the input with the
  // command and a trailing space (for arg-taking commands) or dispatch it
  // immediately when it takes no further input.
  const applyCommandHint = useCallback((spec: CommandSpec) => {
    setShowCommandHint(false);
    const takesArgs = spec.usage.includes('[');
    setInput(`/${spec.name}${takesArgs ? ' ' : ''}`);
    inputRef.current?.focus();
  }, []);

  const matchedCommands: CommandSpec[] = /^\/[^/\s]*$/.test(input)
    ? matchCommands(input.slice(1))
    : COMMANDS.slice();

  const handleCopy = useCallback((msgId: string, content: string) => {
    const onSuccess = () => {
      setCopiedId(msgId);
      setTimeout(() => setCopiedId((prev) => (prev === msgId ? null : prev)), 2000);
    };

    if (navigator.clipboard?.writeText) {
      navigator.clipboard.writeText(content).then(onSuccess).catch(() => {
        fallbackCopy(content) && onSuccess();
      });
    } else {
      fallbackCopy(content) && onSuccess();
    }
  }, []);

  // "Use as tone example": hand the reply and the owner's message before it to
  // the Review page through router state (in memory, never the URL or storage).
  // Nothing is saved here; the owner edits the draft to fit and saves there.
  const navigate = useNavigate();
  const messagesRef = useRef(messages);
  useEffect(() => {
    messagesRef.current = messages;
  }, [messages]);
  const handleUseAsToneExample = useCallback((msgId: string) => {
    const rows: ChatRow[] = messagesRef.current.map((m) => ({
      id: m.id,
      role: m.role,
      text: messageText(m),
      plain: !m.toolCall && !m.notice && !m.ephemeral,
    }));
    const draft = pinnedExemplarDraft(rows, msgId);
    if (!draft) return;
    navigate(`/review?agent=${encodeURIComponent(agentAlias)}`, {
      state: { toneExemplarDraft: { agent: agentAlias, ...draft } },
    });
  }, [agentAlias, navigate]);

  const handleDeleteMessage = useCallback((msgId: string) => {
    deleteMessage(msgId);
  }, [deleteMessage]);

  const applyComposerDraft = useCallback((text: string, nextAttachments?: DraftAttachment[]) => {
    setInput(text);
    if (nextAttachments !== undefined) {
      setAttachments(nextAttachments);
    }
    setSendNotice(null);
    setShowCommandHint(false);
    const el = inputRef.current;
    if (el) {
      el.focus();
      el.style.height = 'auto';
      el.style.height = `${Math.min(el.scrollHeight, 200)}px`;
    }
    setFocusComposerTick((n) => n + 1);
  }, []);

  const handleEditMessage = useCallback((text: string) => {
    if (inputValueRef.current.trim().length > 0) {
      setPendingComposerDraft({ text });
      return;
    }
    applyComposerDraft(text);
  }, [applyComposerDraft]);

  const handleRestoreDraft = useCallback((payload: RetryPayload) => {
    if (inputValueRef.current.trim().length > 0 || attachmentsRef.current.length > 0) {
      setPendingComposerDraft({ text: payload.content, attachments: payload.attachments });
      return;
    }
    applyComposerDraft(payload.content, payload.attachments);
  }, [applyComposerDraft]);

  const handleRetryMessage = useCallback((msgId: string, payload: RetryPayload) => {
    const attachmentIds = payload.attachments.map((attachment) => attachment.id);
    const captionIds = attachmentIds.length > 0 ? attachmentIds : undefined;
    const attachmentMeta = payload.attachments.length > 0 ? payload.attachments : undefined;
    const accepted = sendMessage(payload.content, captionIds, attachmentMeta);
    if (accepted) {
      deleteMessage(msgId);
      setSendNotice(null);
      followLatest.current = true;
    } else {
      setSendNotice(t(
        payload.attachments.length > 0 ? 'agent.send_not_sent_with_attachments' : 'agent.send_not_sent',
      ));
    }
  }, [sendMessage, deleteMessage]);

  const canRetryFailedTurn = connected && !typing && !uploadingAttachment;

  const showConversations = () => {
    if (phone && toolsRef.current) toolsRef.current.open = false;
    setDialog('picker');
  };

  // Stop button (#549): S2 scoped cancellation of the observed turn — the
  // gateway acks `requested`, then the terminal marker confirms `aborted`
  // (our handler maps that to typing=false). The legacy session-abort REST
  // call remains the fallback for an unnegotiated socket.
  const handleAbort = useCallback(async () => {
    try {
      await abortSession();
    } catch {
      // Best-effort: surface nothing if the abort itself fails. The
      // user can retry, and any leaked typing state clears on the next
      // server frame.
    }
  }, [abortSession]);

  const toggleCompact = useCallback(() => {
    setCompact((prev) => {
      const next = !prev;
      try { localStorage.setItem('reiclaw_chat_compact', next ? '1' : '0'); } catch { /* noop */ }
      return next;
    });
  }, []);

  const toggleToolActivity = useCallback(() => {
    setShowToolActivity((prev) => {
      const next = !prev;
      try { localStorage.setItem('reiclaw_show_tool_activity', next ? '1' : '0'); } catch { /* noop */ }
      return next;
    });
  }, []);

  /**
   * Fallback copy using a temporary textarea for HTTP contexts
   * where navigator.clipboard is unavailable.
   */
  function fallbackCopy(text: string): boolean {
    const textarea = document.createElement('textarea');
    textarea.value = text;
    textarea.style.position = 'fixed';
    textarea.style.opacity = '0';
    document.body.appendChild(textarea);
    textarea.select();
    try {
      document.execCommand('copy');
      return true;
    } catch {
      return false;
    } finally {
      document.body.removeChild(textarea);
    }
  }

  const handleModelSwitch = async (model: string) => {
    setShowModelDropdown(false);
    if (model === currentModel) return;
    try {
      await switchModel(model);
    } catch {
      // Error is already set by switchModel internally
    }
  };

  return (
    /* translate="no" / notranslate (#7057): browser auto-translation (e.g.
       Chrome → Google Translate) rewrites text nodes into <font> wrappers.
       React reconciliation then trips "Failed to execute 'removeChild' on
       'Node'" and unmounts the view. The crash repro surface spans every
       dynamic-text region on this page: streaming output, ReactMarkdown
       message bodies, the {error} banner above the toolbar, and
       ApprovalBanner (whose <pre>{argumentsSummary}</pre> and per-second
       remainingSec re-render are at least as crash-prone as streaming).
       Hoisting the opt-out to the outermost container covers all of them
       with a single ancestor. Static UI chrome here localizes through
       t() i18n, so losing browser translation on it is intentional. */
    <div translate="no" className="notranslate flex flex-col h-full min-h-0 min-w-0">
      <details
        ref={toolsRef}
        open={!phone}
        className={phone ? 'phone-chat-tools' : 'contents'}
        onKeyDown={(e) => {
          if (phone && e.key === 'Escape') {
            e.currentTarget.open = false;
            e.currentTarget.querySelector('summary')?.focus();
          }
        }}
      >
        <summary className={phone ? 'chat-touch-icon' : 'hidden'} aria-label="Conversation options">
          <Ellipsis aria-hidden="true" size={22} />
        </summary>
        <div className={phone ? 'phone-chat-popover phone-chat-tools-menu' : 'contents'}>
          {/* Header with model selector */}
          <div className={`chat-model-header flex min-w-0 items-center gap-2 px-4 py-2 border-b border-pc-border bg-pc-surface ${phone ? 'flex-col' : ''}`}>
            {!phone && <div className="flex min-w-0 flex-1 items-center gap-2">
              <Bot className="h-4 w-4 shrink-0 text-pc-accent" />
              <span className="truncate text-sm font-medium text-pc-text" title={agentAlias}>{agentAlias}</span>
            </div>}
            <Button variant="ghost" size="sm" onClick={showConversations} aria-haspopup="dialog"
              className={phone ? undefined : 'min-w-0 max-w-[42%]'} title="Conversations" aria-label="Conversations">
              <MessagesSquare size={16} className="shrink-0" />
              <span className="truncate">Conversations</span>
            </Button>

            <div className={phone ? 'relative' : 'relative min-w-0 max-w-[38%]'} ref={modelDropdownRef}>
              <button
                type="button"
                onClick={() => setShowModelDropdown((v) => !v)}
                disabled={modelLoading || typing || (availableModels.length === 0 && currentModel === null)}
                aria-expanded={showModelDropdown}
                className="chat-model-button flex max-w-full items-center gap-2 px-3 h-7 rounded-[var(--radius-md)] text-xs font-medium border border-pc-border bg-pc-elevated text-pc-text-secondary transition-colors hover:text-pc-text hover:border-pc-border-strong disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)]"
              >
                <span className="max-w-[180px] truncate" title={currentModel ?? undefined}>
                  {modelLoading
                    ? t('agent.model_switching')
                    : (currentModel ?? (availableModels.length === 0 ? t('agent.model_loading') : t('agent.select_model')))}
                </span>
                <ChevronDown className="h-3 w-3" />
              </button>

              {showModelDropdown && availableModels.length > 0 && (
                <div className="chat-model-list absolute right-0 mt-1.5 rounded-[var(--radius-md)] border border-pc-border bg-pc-elevated shadow-[var(--pc-shadow-md)] z-50 py-1 min-w-[200px] max-h-60 overflow-y-auto">
                  {availableModels.map((model) => {
                    const isActive = model === currentModel;
                    return (
                      <button
                        key={model}
                        type="button"
                        onClick={() => handleModelSwitch(model)}
                        className={`chat-model-option w-full text-left px-3 py-2 text-xs transition-colors ${
                          isActive
                            ? 'text-pc-accent bg-pc-accent/10'
                            : 'text-pc-text hover:bg-[var(--pc-hover)]'
                        }`}
                      >
                        {model}
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          </div>

          {/* Chat toolbar */}
          {messages.length > 0 && (
            <div className="chat-tools-row flex flex-wrap items-center justify-end gap-2 px-4 py-2 border-b border-pc-border bg-pc-surface">
              <Button
                variant="ghost"
                size="sm"
                onClick={toggleCompact}
                aria-label={t('agent.compact_mode')}
                aria-pressed={compact}
              >
                {compact ? <Maximize2 className="h-3 w-3" /> : <Minimize2 className="h-3 w-3" />}
                {t('agent.compact_mode')}
              </Button>
              <Button
                variant="ghost"
                size="sm"
                onClick={toggleToolActivity}
                aria-label={showToolActivity ? t('agent.tool_activity_hide') : t('agent.tool_activity_show')}
                aria-pressed={showToolActivity}
              >
                <Wrench className="h-3 w-3" />
                {showToolActivity ? t('agent.tool_activity_hide') : t('agent.tool_activity_show')}
              </Button>
            </div>
          )}

          {phone && <ContextBar contextMaxTokens={contextMaxTokens} contextInputTokens={contextInputTokens} />}
        </div>
      </details>

      {visible && dialog === 'picker' && <ConversationPicker agent={agentAlias} blocked={blocked}
        onClose={() => setDialog(null)} onDelete={() => setDialog('delete')} />}
      <ConfirmDialog open={visible && dialog === 'delete'} title="Delete conversation?" danger
        message={`Delete the current conversation with ${agentAlias}, including its history and draft? The current chat reply will stop. Delegated tasks may continue. This cannot be undone.`}
        confirmLabel="Delete" onClose={() => setDialog(null)}
        onConfirm={() => {
          setDialog(null);
          if (!blocked) clearAllMessages();
        }} />
      <ConfirmDialog
        open={visible && pendingComposerDraft !== null}
        title={t('agent.replace_draft_title')}
        message={t('agent.replace_draft_message')}
        confirmLabel={t('agent.replace_draft_confirm')}
        onClose={() => setPendingComposerDraft(null)}
        onConfirm={() => {
          const next = pendingComposerDraft;
          setPendingComposerDraft(null);
          if (next) applyComposerDraft(next.text, next.attachments);
        }}
      />

      {/* Connection status bar */}
      {error && (
        <div className="chat-error px-4 py-2 border-b border-status-error/20 bg-status-error/10 text-status-error flex items-center gap-2 text-sm animate-fade-in">
          <AlertCircle className="h-4 w-4 shrink-0" />
          {error}
        </div>
      )}

      {/* Messages area. */}
      <div
        ref={transcriptRef}
        onScroll={(e) => {
          const { scrollHeight, scrollTop, clientHeight } = e.currentTarget;
          if (clientHeight) followLatest.current = scrollHeight - scrollTop - clientHeight < 48;
        }}
        className={`chat-transcript flex-1 min-h-0 overflow-y-auto overscroll-contain p-4 ${compact ? 'space-y-1.5' : 'space-y-4'}`}
      >
        {messages.length === 0 && (
          <div className="flex flex-col items-center justify-center h-full text-center animate-fade-in text-pc-text-muted">
            <div className="h-14 w-14 rounded-[var(--radius-lg)] flex items-center justify-center mb-4 bg-pc-accent/10">
              <Bot className="h-7 w-7 text-pc-accent" />
            </div>
            <p className="text-base font-semibold mb-1 text-pc-text">{t('agentchat.empty_title')}</p>
            <p className="text-sm text-pc-text-muted">{t('agent.start_conversation')}</p>
          </div>
        )}

        {messages
          .filter((msg) => showToolActivity || !msg.toolCall)
          .map((msg, idx) => (
            <MessageItem
              key={msg.id}
              msg={msg}
              idx={idx}
              compact={compact}
              phone={phone}
              isCopied={copiedId === msg.id}
              canRetry={canRetryFailedTurn}
              onCopy={handleCopy}
              onDelete={handleDeleteMessage}
              onToneExample={handleUseAsToneExample}
              onEdit={handleEditMessage}
              onRetry={handleRetryMessage}
              onRestoreDraft={handleRestoreDraft}
            />
          ))}

        {typing && (
          <div className="flex items-start gap-3 animate-fade-in">
            <div className="chat-message-avatar flex-shrink-0 w-8 h-8 rounded-[var(--radius-md)] flex items-center justify-center border border-pc-border bg-pc-elevated">
              <Bot className="h-4 w-4 text-pc-accent" />
            </div>
            {streamingContent || streamingThinking ? (
              <div className="chat-bubble rounded-[var(--radius-lg)] px-4 py-3 border border-pc-border bg-pc-elevated text-pc-text min-w-0 max-w-[75%]">
                {streamingThinking && (
                  <details className="mb-2" open={!streamingContent}>
                    <summary className="text-xs cursor-pointer select-none text-pc-text-muted">{t('agentchat.thinking')}{!streamingContent && '...'}</summary>
                    <pre className="text-xs mt-1 whitespace-pre-wrap break-words leading-relaxed overflow-auto max-h-60 p-2 rounded-[var(--radius-sm)] text-pc-text-muted bg-pc-code">{streamingThinking}</pre>
                  </details>
                )}
                {streamingContent && <p className="text-sm whitespace-pre-wrap break-words leading-relaxed">{streamingContent}</p>}
              </div>
            ) : (
              <div className="rounded-[var(--radius-lg)] px-4 py-3 border border-pc-border bg-pc-elevated flex items-center gap-1.5">
                <span className="bounce-dot w-1.5 h-1.5 rounded-full bg-pc-accent" />
                <span className="bounce-dot w-1.5 h-1.5 rounded-full bg-pc-accent" />
                <span className="bounce-dot w-1.5 h-1.5 rounded-full bg-pc-accent" />
              </div>
            )}
          </div>
        )}

      </div>

      {/* Tool approval banner — supervised-mode consent prompt (#6522). */}
      {pendingApproval && (
        <ApprovalBanner pending={pendingApproval} onRespond={respondToApproval} />
      )}

      {/* Input area */}
      <div className="chat-composer shrink-0 border-t border-pc-border bg-pc-surface p-4">
        {/* Slash-command autocomplete popover (#7137) */}
        {showCommandHint && matchedCommands.length > 0 && (
          <div className="relative max-w-4xl mx-auto">
            <div
              className="chat-command-picker absolute bottom-1 left-0 rounded-xl border shadow-lg z-50 py-1 min-w-[260px] overflow-y-auto"
              style={{ background: 'var(--pc-bg-elevated)', borderColor: 'var(--pc-border)' }}
            >
              <div
                className="px-3 py-1 text-[10px] uppercase tracking-wide"
                style={{ color: 'var(--pc-text-faint)' }}
              >
                {t('agent.cmd_hint_title')}
              </div>
              {matchedCommands.map((spec) => (
                <button
                  key={spec.name}
                  type="button"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => applyCommandHint(spec)}
                  className="w-full text-left px-3 py-2 text-xs transition-colors flex items-center gap-2"
                  style={{ color: 'var(--pc-text-primary)' }}
                  onMouseEnter={(e) => { e.currentTarget.style.background = 'var(--pc-bg-surface)'; }}
                  onMouseLeave={(e) => { e.currentTarget.style.background = 'transparent'; }}
                >
                  <span className="font-mono font-medium" style={{ color: 'var(--pc-accent)' }}>{spec.usage}</span>
                  <span className="truncate" style={{ color: 'var(--pc-text-muted)' }}>{t(spec.descriptionKey)}</span>
                </button>
              ))}
            </div>
          </div>
        )}
        <div className="max-w-4xl mx-auto">
          <input
            ref={fileInputRef}
            type="file"
            multiple
            accept={ATTACHMENT_ACCEPTED_MIME.join(',')}
            className="hidden"
            onChange={pickFiles}
          />
          {phone && (
            <input ref={photoInputRef} type="file" accept="image/*" capture="environment"
              className="hidden" onChange={pickFiles} />
          )}
          {(attachments.length > 0 || attachmentError || sendNotice) && (
            <div className="chat-attachments flex flex-wrap items-center gap-1.5 pb-1.5 text-xs">
              {attachments.map((a) => (
                <span
                  key={a.id}
                  className="inline-flex min-w-0 max-w-full items-center gap-1 rounded-full border border-pc-border bg-pc-input pl-2 text-pc-text"
                >
                  <span className="truncate" title={a.name}>{a.name}</span>
                  <button
                    type="button"
                    aria-label={t('agent.attach_remove')}
                    onClick={() => setAttachments((prev) => prev.filter((x) => x.id !== a.id))}
                    className="chat-attachment-remove p-2 text-pc-text-muted hover:text-pc-text"
                  >
                    <X className="h-3 w-3" />
                  </button>
                </span>
              ))}
              {sendNotice && (
                <span
                  role="status"
                  className="chat-send-notice inline-flex items-center gap-1.5 rounded-[var(--radius-md)] border border-status-error/30 bg-status-error/10 px-2.5 py-1 text-xs font-medium text-status-error"
                >
                  {sendNotice}
                </span>
              )}
              {attachmentError && (
                <span className="w-full text-status-error" role="alert">{attachmentError}</span>
              )}
            </div>
          )}
          <div className="chat-composer-controls flex items-end gap-3">
            <textarea
              ref={inputRef}
              aria-label={t('agent.type_message')}
              rows={1}
              value={input}
              onChange={handleTextareaChange}
              onKeyDown={handleKeyDown}
              onDragOver={(e) => {
                if (e.dataTransfer.types.includes('Files')) e.preventDefault();
              }}
              onDrop={(e) => {
                if (uploadingAttachment) return;
                if (e.dataTransfer.files && e.dataTransfer.files.length > 0) {
                  e.preventDefault();
                  if (isSideQuery) {
                    setAttachmentError(t('agent.btw_attachments'));
                    return;
                  }
                  void addAttachmentFiles(e.dataTransfer.files);
                }
              }}
              onCompositionStart={() => { isComposingRef.current = true; }}
              onCompositionEnd={() => { isComposingRef.current = false; }}
              placeholder={!connected
                ? t('agent.connecting')
                : typing
                  ? canSteer ? t(phone ? 'agent.steer' : 'agent.steer_placeholder') : t(phone ? 'agent.btw_send' : 'agent.btw_placeholder')
                  : t('agent.type_message')}
              className="chat-message-input flex-1 min-w-0 px-4 text-sm resize-none rounded-[var(--radius-md)] border border-pc-border bg-pc-input text-pc-text placeholder:text-pc-text-muted transition-colors focus:outline-none focus:border-pc-accent focus:ring-2 focus:ring-pc-accent/30 disabled:opacity-40"
            />
            <Button
              variant="ghost"
              size="md"
              disabled={!canAttach}
              onClick={() => fileInputRef.current?.click()}
              aria-label={t('agent.attach')}
              title={t('agent.attach')}
              className="chat-composer-button chat-attach-button flex-shrink-0 w-10 px-0"
            >
              <Paperclip className={`h-4 w-4 ${uploadingAttachment ? 'animate-pulse' : ''}`} />
            </Button>
            {phone && !typing && (
              <Button variant="ghost" size="md" disabled={!canAttach}
                aria-label="Take a photo" onClick={() => photoInputRef.current?.click()}
                className="chat-composer-button chat-attach-button px-0">
                <Camera className="h-[18px] w-[18px]" />
              </Button>
            )}
            {typing && (canSteer || isSideQuery) && (
              <Button
                variant="primary"
                size="md"
                onClick={handleSend}
                disabled={!connected || !input.trim() || (!isSideQuery && steeringPending) || uploadingAttachment}
                aria-label={t(isSideQuery ? 'agent.btw_send' : steeringPending ? 'agent.steer_pending' : 'agent.steer')}
                title={t(isSideQuery ? 'agent.btw_send' : 'agent.steer')}
                className={phone ? 'chat-composer-button flex-shrink-0 w-10 px-0' : undefined}
              >
                {phone
                  ? <Send className="h-4 w-4" aria-hidden="true" />
                  : isSideQuery ? t('agent.btw_send') : steeringPending ? t('agent.steer_pending') : t('agent.steer')}
              </Button>
            )}
            {typing ? (
              <Button
                variant="danger"
                size="md"
                onClick={handleAbort}
                disabled={stopRequested}
                className="chat-composer-button flex-shrink-0 w-10 px-0"
                aria-label={stopRequested ? t('agent.stop_requested') : t('agent.stop')}
                title={stopRequested ? t('agent.stop_requested') : t('agent.stop')}
              >
                <Square className={`h-4 w-4 ${stopRequested ? 'animate-pulse' : ''}`} fill="currentColor" />
              </Button>
            ) : (
              <Button
                variant="primary"
                size="md"
                onClick={handleSend}
                disabled={!connected || !input.trim() || uploadingAttachment}
                className="chat-composer-button flex-shrink-0 w-10 px-0"
                aria-label={t(isSideQuery ? 'agent.btw_send' : 'agent.send')}
              >
                <Send className="h-4 w-4" />
              </Button>
            )}
          </div>
        </div>
        {!phone && <div className="flex items-center justify-between mt-2 gap-2 max-w-4xl mx-auto">
          <div className="flex items-center gap-2">
            <span
              className="status-dot"
              style={typing
                ? { background: 'var(--pc-accent)', boxShadow: '0 0 6px var(--pc-accent)' }
                : connected
                  ? { background: 'var(--color-status-success)', boxShadow: '0 0 6px var(--color-status-success)' }
                  : { background: 'var(--color-status-error)', boxShadow: '0 0 6px var(--color-status-error)' }
              }
            />
            <span className="text-[10px]" style={{ color: 'var(--pc-text-faint)' }}>
              {typing
                ? t('agent.running')
                : connected
                  ? t('agent.connected_status')
                  : t('agent.disconnected_status')}
            </span>
          </div>
          <ContextBar contextMaxTokens={contextMaxTokens} contextInputTokens={contextInputTokens} />
        </div>}
      </div>
    </div>
  );
}

// Channel-user (and some agent) messages arrive with a leading
// `[YYYY-MM-DD HH:MM:SS TZ] ` prefix the gateway prepends. The zone is a chrono
// `%Z` abbreviation (e.g. CEST) that JS `Date` can't reliably parse, so we
// don't try — we just strip the prefix for display and copy; the bubble shows
// its own wall-clock caption separately. Anchored to the start so a bracketed
// datetime appearing mid-message (a log line, an error report) is left intact.
const SERVER_TIMESTAMP_RE = /^\s*\[\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2} [^\]]+\]\s*/;

function stripServerTimestamp(content: string): string {
  return content.replace(SERVER_TIMESTAMP_RE, '');
}

// A restored attachment caption is the exact submitted text, even if the
// user quoted a timestamp. Copy and tone examples use the same text.
function messageText(msg: ChatMessage): string {
  return msg.local || msg.ephemeral || msg.hasAttachments ? msg.content : stripServerTimestamp(msg.content);
}

// Each chat message is rendered through this memoized component so that
// typing into the input does not re-render every existing message (and
// re-run ReactMarkdown on each one). Keep the prop surface small and pass
// `isCopied` rather than the parent's full copiedId so only the affected
// row re-renders when the copy indicator flips. See #5125.
interface MessageItemProps {
  msg: ChatMessage;
  idx: number;
  compact: boolean;
  phone: boolean;
  isCopied: boolean;
  canRetry: boolean;
  onCopy: (id: string, content: string) => void;
  onDelete: (id: string) => void;
  onToneExample: (id: string) => void;
  onEdit: (content: string) => void;
  onRetry: (id: string, payload: RetryPayload) => void;
  onRestoreDraft: (payload: RetryPayload) => void;
}

const MessageItem = memo(function MessageItem({
  msg,
  idx,
  compact,
  phone,
  isCopied,
  canRetry,
  onCopy,
  onDelete,
  onToneExample,
  onEdit,
  onRetry,
  onRestoreDraft,
}: MessageItemProps) {
  const cleanContent = messageText(msg);
  const retryPayload = msg.retryPayload;
  const isFailedTurn = Boolean(retryPayload);

  return (
    <div
      className={`chat-message group flex items-start ${compact ? 'gap-2' : 'gap-3'} ${
        msg.role === 'user' ? 'flex-row-reverse animate-slide-in-right' : 'animate-slide-in-left'
      }`}
      style={{ animationDelay: `${Math.min(idx * 30, 200)}ms` }}
    >
      {!compact && (
        <div
          className={`chat-message-avatar flex-shrink-0 w-8 h-8 rounded-[var(--radius-md)] flex items-center justify-center border ${
            isFailedTurn
              ? 'bg-status-error/10 border-status-error/30'
              : msg.notice
              ? 'bg-status-warning/10 border-status-warning/30'
              : msg.role === 'user'
              ? 'bg-pc-accent/15 border-pc-accent/30'
              : 'bg-pc-elevated border-pc-border'
          }`}
        >
          {isFailedTurn ? (
            <AlertCircle className="h-4 w-4 text-status-error" />
          ) : msg.notice ? (
            <AlertCircle className="h-4 w-4 text-status-warning" />
          ) : msg.role === 'user' ? (
            <User className="h-4 w-4 text-pc-accent" />
          ) : (
            <Bot className="h-4 w-4 text-pc-accent" />
          )}
        </div>
      )}
      <div className="chat-bubble relative min-w-0 max-w-[75%]">
        <div
          className={`${compact ? 'rounded-[var(--radius-md)] border' : 'rounded-[var(--radius-lg)] border'} text-pc-text overflow-hidden ${
            isFailedTurn
              ? 'chat-failed-turn bg-status-error/10 border-status-error/30'
              : msg.notice
              ? 'bg-status-warning/5 border-status-warning/30'
              : msg.role === 'user'
              ? 'bg-pc-accent/10 border-pc-accent/20'
              : 'bg-pc-elevated border-pc-border'
          }`}
        >
          <div className={compact ? 'px-3 py-1.5' : 'px-4 py-3'}>
            {msg.sideQuery && (
              <p className="text-[10px] mb-1 text-pc-text-muted">{t('agent.btw_label')}</p>
            )}
            {msg.hasAttachments && (
              <p className="flex items-center gap-1 text-xs text-pc-text-secondary">
                <Paperclip size={13} aria-hidden="true" /> Attachments
              </p>
            )}
            {msg.thinking && (
              <details className="mb-2">
                <summary className="text-xs cursor-pointer select-none text-pc-text-muted">{t('agentchat.thinking')}</summary>
                <pre className="text-xs mt-1 whitespace-pre-wrap break-words leading-relaxed overflow-auto max-h-60 p-2 rounded-[var(--radius-sm)] text-pc-text-muted bg-pc-code">{msg.thinking}</pre>
              </details>
            )}
            {msg.toolCall ? (
              <ToolCallCard toolCall={msg.toolCall} />
            ) : isFailedTurn ? (
              <div className="flex items-start gap-2">
                <AlertCircle className="h-4 w-4 shrink-0 mt-0.5 text-status-error" aria-hidden="true" />
                <p className={`${compact ? 'text-xs' : 'text-sm'} whitespace-pre-wrap break-words leading-relaxed`}>{cleanContent}</p>
              </div>
            ) : msg.markdown ? (
              <div className={`${compact ? 'text-xs' : 'text-sm'} break-words leading-relaxed chat-markdown`}><ReactMarkdown remarkPlugins={[remarkGfm]} components={markdownComponents}>{cleanContent}</ReactMarkdown></div>
            ) : (
              <p className={`${compact ? 'text-xs' : 'text-sm'} whitespace-pre-wrap break-words leading-relaxed`}>{cleanContent}</p>
            )}
            {!compact && !isFailedTurn && (
              <p className={phone ? 'text-[11px] mt-1 text-pc-text-secondary' : 'text-[10px] mt-1.5 text-pc-text-faint'}>
                {msg.timestamp.toLocaleTimeString(undefined, phone ? { hour: '2-digit', minute: '2-digit' } : undefined)}
              </p>
            )}
          </div>
          {retryPayload && (
            <div className={`chat-failed-actions flex flex-wrap items-center gap-2 border-t border-status-error/20 bg-pc-surface/60 ${compact ? 'px-3 py-1.5' : 'px-4 py-2'}`}>
              <Button
                variant="primary"
                size="sm"
                disabled={!canRetry}
                onClick={() => onRetry(msg.id, retryPayload)}
                aria-label={t('agent.retry')}
                title={t('agent.retry')}
              >
                <RotateCcw className="h-3.5 w-3.5" aria-hidden="true" />
                <span>{t('agent.retry')}</span>
              </Button>
              <Button
                variant="ghost"
                size="sm"
                onClick={() => onRestoreDraft(retryPayload)}
                aria-label={t('agent.restore_to_composer')}
                title={t('agent.restore_to_composer')}
              >
                <span>{t('agent.restore_to_composer')}</span>
              </Button>
            </div>
          )}
        </div>
        <details open={!phone} className={phone ? '' : 'contents'}>
          <summary aria-label="Message actions" className={phone
            ? `chat-touch-icon absolute top-0 ${msg.role === 'user' ? 'end-full' : 'start-full'}`
            : 'hidden'}>
            <Ellipsis size={17} aria-hidden="true" />
          </summary>
          <div className="chat-message-actions flex items-center justify-end gap-1 mt-1 opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 [@media(hover:none)]:opacity-100 transition-opacity">
            {msg.role === 'user' && cleanContent.trim() && (
              <button
                type="button"
                onClick={() => onEdit(cleanContent)}
                aria-label={t('agent.edit_message')}
                title={t('agent.edit_message')}
                className="flex items-center gap-1 px-1.5 py-1 text-[11px] rounded-[var(--radius-sm)] text-pc-text-muted hover:text-pc-text hover:bg-[var(--pc-hover)] transition-colors"
              >
                <Pencil className="h-3.5 w-3.5" aria-hidden="true" />
                <span>{t('agent.edit')}</span>
              </button>
            )}
            {msg.role === 'agent' && !msg.toolCall && !msg.notice && !msg.ephemeral && !isFailedTurn && cleanContent.trim() && (
              <button
                type="button"
                onClick={() => onToneExample(msg.id)}
                className="flex items-center gap-1 p-1 text-[11px] rounded-[var(--radius-sm)] text-pc-text-muted hover:text-pc-text transition-colors"
              >
                <Quote className="h-3.5 w-3.5" />
                {t('agent.use_as_tone_example')}
              </button>
            )}
            <button
              type="button"
              onClick={() => onCopy(msg.id, cleanContent)}
              aria-label={t('agent.copy_message')}
              title={t('agent.copy_message')}
              className="flex items-center gap-1 px-1.5 py-1 text-[11px] rounded-[var(--radius-sm)] text-pc-text-muted hover:text-pc-text hover:bg-[var(--pc-hover)] transition-colors"
            >
              {isCopied ? (
                <Check className="h-3.5 w-3.5 text-status-success" aria-hidden="true" />
              ) : (
                <Copy className="h-3.5 w-3.5" aria-hidden="true" />
              )}
              <span>{isCopied ? t('agent.copied') : t('agent.copy')}</span>
            </button>
            <button
              type="button"
              onClick={() => onDelete(msg.id)}
              aria-label={t('agent.delete_message')}
              title={t('agent.delete_message')}
              className="flex items-center gap-1 px-1.5 py-1 text-[11px] rounded-[var(--radius-sm)] text-pc-text-muted hover:text-status-error hover:bg-status-error/10 transition-colors"
            >
              <X className="h-3.5 w-3.5" aria-hidden="true" />
              <span>{t('agent.delete')}</span>
            </button>
          </div>
        </details>
      </div>
    </div>
  );
});
