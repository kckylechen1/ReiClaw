export interface StatusResponse {
  version?: string;
  model: string;
}

export interface Session {
  /** Display form: `gw_` stripped for gateway sessions, full composite for
   * channel-driven sessions. */
  session_id: string;
  /** Full DB key. Use this when calling DELETE / messages / abort
   * endpoints — `session_id` is for display only. */
  session_key: string;
  created_at: string;
  last_activity: string;
  message_count: number;
  name?: string;
  /** Alias of the agent that owned this session. `null` for legacy rows
   * with no attribution at all (channel_id null too). */
  agent_alias: string | null;
  /** Owning channel as `<type>.<alias>` for channel-driven sessions
   * (Telegram, …). `null` for gateway WebSocket sessions. */
  channel_id: string | null;
}

export interface WsMessage {
  type:
    | 'message'
    | 'chunk'
    | 'chunk_reset'
    | 'thinking'
    | 'tool_call'
    | 'tool_result'
    | 'done'
    | 'error'
    | 'ack'
    | 'btw_response'
    | 'btw_error'
    | 'session_start'
    | 'connected'
    | 'approval_request'
    | 'history_trimmed'
    | 'aborted'
    | 'turn_state'
    // S2 turn-control transport (#498, adopted by the web client in #549).
    // Display payloads (`chunk`, `done`, …) arrive as `WsMessage` wrapped in
    // `turn_event.event` and `turn_replay.events[]`.
    | 'turn_ready'
    | 'turn_ack'
    | 'turn_steer_ack'
    | 'turn_event'
    | 'turn_replay'
    | 'turn_cancel_ack'
    | 'turn_error'
    | 'turn_gap'
    // Terminal marker wrapped in `turn_event.event` / `turn_replay.events[]`;
    // never a top-level wire frame.
    | 'turn_terminal';
  content?: string;
  full_response?: string;
  name?: string;
  args?: unknown;
  output?: string;
  id?: string;
  message?: string;
  code?: string;
  session_id?: string;
  resumed?: boolean;
  message_count?: number;
  timestamp?: string;
  job_id?: string;
  success?: boolean;
  // Supervised-mode tool approval (server → client). See #6522.
  request_id?: string;
  tool?: string;
  arguments_summary?: string;
  /** Complete arguments with credentials masked. Absent when they are too large. */
  arguments?: unknown;
  one_shot?: boolean;
  timeout_secs?: number;
  dropped_messages?: number;
  kept_turns?: number;
  reason?: string;
  // Context window info (present on "done" frames). See #7311.
  max_context_tokens?: number;
  input_tokens?: number;
  output_tokens?: number;
  last_input_tokens?: number;
  // Completion attribution: provider keeps the configured turn-start identity;
  // provider_ref/model identify the final successful runtime request route.
  provider?: string;
  provider_ref?: string;
  model?: string;
  // Turn-control state (present on "turn_state" frames; see #457). `turn_id`
  // is null when no turn is active; `revision` orders buffered reconnect events.
  control_version?: number;
  revision?: number;
  turn_id?: string | null;
  // S2 turn-control transport fields (#549).
  /** Gateway process epoch; changes when the gateway restarts. */
  epoch?: string;
  /** Explicit opt-in operations enabled on this attachment. */
  capabilities?: string[];
  /** Original admission targeted by an explicit steering request. */
  parent_request_id?: string;
  /** The failing operation on `turn_error` (negotiate | message | cancel | resume). */
  op?: string;
  /** Negotiated bounds on `turn_ready`: the server's replay-cache size. */
  limits?: {
    replay_events?: number;
    content_bytes?: number;
    replay_bytes?: number;
    requests_per_epoch?: number;
    write_timeout_ms?: number;
  };
  /** `turn_ack` / `turn_cancel_ack` outcome: accepted | duplicate | conflict |
   * busy | btw | unknown | requested | stale | no_active. */
  status?: string;
  /** Monotonic per-request event order (`turn_event` / `turn_replay`). */
  seq?: number;
  /** True on the terminal `turn_event` / on a `turn_replay` whose request already finished. */
  terminal?: boolean;
  /** Wrapped display frame for `turn_event`; `turn_terminal` marker carries `outcome`. */
  event?: WsMessage;
  /** Replay batch for `turn_replay`; empty when nothing follows `after_seq`. */
  events?: WsMessage[];
  /** True when some replayable output was dropped (size bounds); recover via resume. */
  gap?: boolean;
  last_seq?: number;
  /** Terminal outcome on the `turn_terminal` marker: done | aborted | error. */
  outcome?: string;
}

export type ApprovalDecision = 'approve' | 'deny' | 'always';

export interface PendingApproval {
  requestId: string;
  toolName: string;
  argumentsSummary: string;
  /** Complete arguments, shown next to the summary and never instead of it. */
  argumentsFull?: string;
  /** The browser cannot represent a number in `argumentsFull` exactly. */
  argumentsRounded?: boolean;
  oneShot?: boolean;
  timeoutSecs: number;
  /** Wall-clock millis when the request arrived; used to compute remaining time. */
  receivedAt: number;
}

/** Row from GET /api/sessions/{id}/messages */
export interface SessionMessageRow {
  role: string;
  content: string;
  /** The chat view returned the verbatim caption without the uploaded payloads. */
  has_attachments?: boolean;
  /** RFC 3339 timestamp recorded when the row was persisted. `null` for
   * backends that don't stamp per-row timestamps (JSONL / in-memory). */
  created_at: string | null;
}

export interface SessionMessagesResponse {
  session_id: string;
  messages: SessionMessageRow[];
  session_persistence: boolean;
}
