import { useRef, useState } from 'react';
import {
  Plus,
  X,
  Columns2,
  Square,
  Bot,
  Loader2,
  ChevronDown,
} from 'lucide-react';
import { t } from '@/lib/i18n';
import { Button } from '@/components/ui';
import { getMapKeys } from '@/lib/api';
import { useOutsideDismiss } from '@/hooks/useOutsideDismiss';

/** Per-alias indicator state surfaced in the tab bar. */
export interface TabIndicator {
  /** Agent is mid-turn (streaming) — accent pulse dot. */
  streaming: boolean;
  /** New messages arrived while the tab was not visible — accent unread dot. */
  unread: boolean;
  connected: boolean;
  waitingForApproval: boolean;
  stopping: boolean;
}

export type WorkspaceLayout = 'tabs' | 'split';

export interface ChatTabBarProps {
  /** Open chat aliases, in tab order. */
  openChats: string[];
  /** Currently active (visible, in `tabs` layout) alias. */
  activeAlias: string;
  /** Per-alias streaming / unread indicators. */
  indicators: Record<string, TabIndicator>;
  phone: boolean;
  layout: WorkspaceLayout;
  /** Disable split when fewer than two chats are open. */
  splitDisabled: boolean;
  onSelect: (alias: string) => void;
  onClose: (alias: string) => void;
  onOpen: (alias: string) => void;
  onToggleLayout: () => void;
}

/**
 * Tab bar for the multi-agent ChatWorkspace.
 *
 * One tab per open chat (agent name + live status dot + close affordance), a
 * `+` agent picker that lists agents not already open, and a layout toggle that
 * flips between stacked tabs and a side-by-side split. Fully keyboard
 * navigable: `role="tablist"` with arrow-key movement between tabs.
 */
export function ChatTabBar({
  openChats,
  activeAlias,
  indicators,
  phone,
  layout,
  splitDisabled,
  onSelect,
  onClose,
  onOpen,
  onToggleLayout,
}: ChatTabBarProps) {
  const [pickerOpen, setPickerOpen] = useState(false);
  const [switcherOpen, setSwitcherOpen] = useState(false);
  const switcherRef = useRef<HTMLDivElement>(null);
  const switcherTrigger = useRef<HTMLButtonElement>(null);
  const [allAgents, setAllAgents] = useState<string[]>([]);
  const [pickerLoading, setPickerLoading] = useState(false);
  const [pickerError, setPickerError] = useState(false);
  const pickerRef = useRef<HTMLDivElement>(null);
  const tabRefs = useRef<Record<string, HTMLButtonElement | null>>({});

  // Close the agent picker on outside click.
  useOutsideDismiss(pickerRef, pickerOpen, () => setPickerOpen(false));
  useOutsideDismiss(switcherRef, switcherOpen, closeSwitcher, 'pointerdown');

  function closeSwitcher() {
    setSwitcherOpen(false);
    setPickerOpen(false);
  }

  function selectChat(alias: string, open = false) {
    if (open) onOpen(alias);
    else onSelect(alias);
    if (phone) {
      closeSwitcher();
      switcherTrigger.current?.focus();
    }
  }

  // Enumerate configured agents when the picker opens. Aliases come straight
  // from the config map key `agents` — the same source the Dashboard and
  // agents list use — so the picker never drifts from real configuration.
  function openPicker() {
    setPickerOpen((v) => !v);
    if (pickerOpen) return;
    setPickerLoading(true);
    setPickerError(false);
    getMapKeys('agents')
      .then((r) => setAllAgents(r.keys))
      .catch(() => setPickerError(true))
      .finally(() => setPickerLoading(false));
  }

  function handleTabKeyDown(e: React.KeyboardEvent, idx: number) {
    const forward = phone ? 'ArrowDown' : 'ArrowRight';
    const backward = phone ? 'ArrowUp' : 'ArrowLeft';
    if (e.key === forward || e.key === backward) {
      e.preventDefault();
      const dir = e.key === forward ? 1 : -1;
      const next = openChats[(idx + dir + openChats.length) % openChats.length];
      if (next) {
        onSelect(next);
        tabRefs.current[next]?.focus();
      }
    } else if (e.key === 'Home') {
      e.preventDefault();
      const first = openChats[0];
      if (first) {
        onSelect(first);
        tabRefs.current[first]?.focus();
      }
    } else if (e.key === 'End') {
      e.preventDefault();
      const last = openChats[openChats.length - 1];
      if (last) {
        onSelect(last);
        tabRefs.current[last]?.focus();
      }
    }
  }

  // Agents available to open = configured agents not already open as a tab.
  const closableLast = openChats.length <= 1;
  const availableToOpen = allAgents.filter((a) => !openChats.includes(a));
  const backgroundAttention = openChats.some(
    (alias) =>
      alias !== activeAlias &&
      (indicators[alias]?.unread || indicators[alias]?.waitingForApproval),
  );

  return (
    <div
      className={phone ? 'phone-chat-bar' : 'contents'}
      ref={switcherRef}
      onKeyDown={(e) => {
        if (phone && e.key === 'Escape' && switcherOpen) {
          closeSwitcher();
          switcherTrigger.current?.focus();
        }
      }}
    >
      {phone && (
        <h1 className="min-w-0">
          <button
            ref={switcherTrigger}
            type="button"
            className="phone-chat-title flex w-full min-w-0 items-center gap-2 px-2 text-left rounded-[var(--radius-md)]"
            aria-expanded={switcherOpen}
            aria-controls="phone-chat-list"
            onClick={() => {
              if (switcherOpen) closeSwitcher();
              else setSwitcherOpen(true);
            }}
          >
            <span className="grid place-items-center shrink-0 w-9 h-9 rounded-xl bg-pc-accent/10 text-pc-accent">
              <Bot size={19} aria-hidden="true" />
            </span>
            <span className="min-w-0 flex-1">
              <span
                className="block truncate text-base font-semibold tracking-tight"
                title={activeAlias}
              >
                {activeAlias}
              </span>
              <span
                className="block truncate text-xs text-pc-text-secondary"
                role="status"
              >
                {chatStatus(indicators[activeAlias])}
              </span>
            </span>
            {backgroundAttention && (
              <span className="sr-only">Activity in another chat</span>
            )}
            <ChevronDown
              size={16}
              className={`shrink-0 ${backgroundAttention ? 'text-pc-accent' : 'text-pc-text-muted'}`}
              aria-hidden="true"
            />
          </button>
        </h1>
      )}
      <div
        id={phone ? 'phone-chat-list' : undefined}
        hidden={phone && !switcherOpen}
        className={
          phone
            ? 'phone-chat-popover phone-chat-switcher'
            : 'relative z-20 flex items-stretch border-b border-pc-border bg-pc-surface'
        }
      >
        <div
          role="tablist"
          aria-label={t('workspace.tablist_label')}
          aria-orientation={phone ? 'vertical' : 'horizontal'}
          className={
            phone
              ? 'flex flex-col gap-1 p-1'
              : 'flex items-stretch gap-1 overflow-x-auto px-2 py-1.5 flex-1 min-w-0'
          }
        >
          {openChats.map((alias, idx) => {
            const active = alias === activeAlias;
            const ind = indicators[alias];
            return (
              <button
                key={alias}
                ref={(el) => {
                  tabRefs.current[alias] = el;
                }}
                role="tab"
                id={`chat-tab-${alias}`}
                aria-selected={active}
                aria-controls={`chat-panel-${alias}`}
                tabIndex={active ? 0 : -1}
                onClick={() => selectChat(alias)}
                onKeyDown={(e) => handleTabKeyDown(e, idx)}
                className={[
                  'group flex items-center gap-2 pl-2.5 pr-1.5 rounded-[var(--radius-md)]',
                  phone ? 'min-h-11 w-full text-left' : 'h-8',
                  'text-xs font-medium whitespace-nowrap transition-colors',
                  'focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)]',
                  active
                    ? 'bg-pc-accent/10 text-pc-accent border border-pc-accent/30'
                    : 'border border-transparent text-pc-text-secondary hover:bg-[var(--pc-hover)] hover:text-pc-text',
                ].join(' ')}
              >
                <StatusDot {...ind} active={active} />
                <Bot className="h-3.5 w-3.5 shrink-0" aria-hidden />
                <span
                  className={
                    phone ? 'flex-1 min-w-0' : 'max-w-[160px] truncate'
                  }
                >
                  <span className="block truncate">{alias}</span>
                  {phone && (
                    <span className="block truncate text-pc-text-secondary">
                      {chatStatus(ind)}
                    </span>
                  )}
                </span>
                <span
                  role="button"
                  tabIndex={-1}
                  aria-label={t('workspace.close_chat')}
                  title={t('workspace.close_chat')}
                  aria-disabled={closableLast}
                  onClick={(e) => {
                    e.stopPropagation();
                    if (!closableLast) onClose(alias);
                  }}
                  className={[
                    'inline-flex items-center justify-center rounded-[var(--radius-sm)] shrink-0',
                    phone ? (closableLast ? 'hidden' : 'h-11 w-11') : 'h-5 w-5',
                    'text-pc-text-muted transition-colors',
                    closableLast
                      ? 'opacity-30 cursor-not-allowed'
                      : 'hover:bg-status-error/15 hover:text-status-error cursor-pointer',
                  ].join(' ')}
                >
                  <X className="h-3 w-3" />
                </span>
              </button>
            );
          })}
        </div>

        {/* Agent picker — sibling of the scrolling tablist (NOT inside it):
            overflow-x-auto on the tablist clips the y-axis too, which would hide
            this dropdown. */}
        <div
          className={
            phone
              ? 'border-t border-pc-border p-1'
              : 'relative flex items-center px-1'
          }
          ref={pickerRef}
        >
          <button
            type="button"
            onClick={openPicker}
            aria-haspopup="menu"
            aria-expanded={pickerOpen}
            aria-label={t('workspace.open_chat')}
            title={t('workspace.open_chat')}
            className={
              phone
                ? 'flex min-h-11 w-full items-center gap-2 rounded-[var(--radius-md)] px-2.5 text-sm text-pc-text-secondary hover:bg-[var(--pc-hover)]'
                : 'inline-flex items-center justify-center h-8 w-8 rounded-[var(--radius-md)] text-pc-text-secondary border border-transparent transition-colors hover:bg-[var(--pc-hover)] hover:text-pc-text focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)]'
            }
          >
            <Plus className="h-4 w-4" />
            {phone && t('workspace.open_chat')}
          </button>

          {pickerOpen && (
            <div
              role="menu"
              aria-label={t('workspace.open_chat')}
              className={
                phone
                  ? 'py-1'
                  : 'absolute right-0 top-full mt-1.5 z-50 min-w-[200px] max-h-72 overflow-y-auto rounded-[var(--radius-md)] border border-pc-border bg-pc-elevated py-1 shadow-[var(--pc-shadow-md)]'
              }
            >
              {pickerLoading && (
                <div className="flex items-center gap-2 px-3 py-2 text-xs text-pc-text-muted">
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  {t('common.loading')}
                </div>
              )}
              {!pickerLoading && pickerError && (
                <div className="px-3 py-2 text-xs text-status-error">
                  {t('workspace.picker_error')}
                </div>
              )}
              {!pickerLoading &&
                !pickerError &&
                availableToOpen.length === 0 && (
                  <div className="px-3 py-2 text-xs text-pc-text-muted">
                    {t('workspace.no_more_agents')}
                  </div>
                )}
              {!pickerLoading &&
                !pickerError &&
                availableToOpen.map((alias) => (
                  <button
                    key={alias}
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      selectChat(alias, true);
                      setPickerOpen(false);
                    }}
                    className={`flex w-full items-center gap-2 px-3 py-2 text-left text-xs text-pc-text transition-colors hover:bg-[var(--pc-hover)] focus-visible:outline-none focus-visible:bg-[var(--pc-hover)] ${phone ? 'min-h-11' : ''}`}
                  >
                    <Bot
                      className="h-3.5 w-3.5 text-pc-accent shrink-0"
                      aria-hidden
                    />
                    <span className="truncate">{alias}</span>
                  </button>
                ))}
            </div>
          )}
        </div>
        {/* Layout toggle */}
        {!phone && (
          <div className="flex items-center px-2 border-l border-pc-border">
            <Button
              variant="ghost"
              size="sm"
              onClick={onToggleLayout}
              disabled={splitDisabled}
              aria-pressed={layout === 'split'}
              aria-label={
                layout === 'split'
                  ? t('workspace.layout_tabs')
                  : t('workspace.layout_split')
              }
              title={
                layout === 'split'
                  ? t('workspace.layout_tabs')
                  : t('workspace.layout_split')
              }
            >
              {layout === 'split' ? (
                <Square className="h-3.5 w-3.5" />
              ) : (
                <Columns2 className="h-3.5 w-3.5" />
              )}
              <span className="hidden sm:inline">
                {layout === 'split'
                  ? t('workspace.layout_tabs')
                  : t('workspace.layout_split')}
              </span>
            </Button>
          </div>
        )}
      </div>
    </div>
  );
}

function chatStatus(indicator: TabIndicator | undefined) {
  if (!indicator?.connected) return t('agent.disconnected_status');
  if (indicator.waitingForApproval) return t('agent.approval_title');
  if (indicator.stopping) return t('agent.stop_requested');
  return indicator.streaming ? t('agent.running') : t('agent.connected_status');
}

/**
 * Tab status dot:
 * - streaming → pulsing accent dot (agent is mid-turn)
 * - unread (and not streaming) → solid accent dot
 * - otherwise → a faint idle dot so tab metrics stay aligned
 */
function StatusDot({
  streaming,
  unread,
  waitingForApproval,
  active,
}: Partial<TabIndicator> & { active: boolean }) {
  if (waitingForApproval) {
    return (
      <span
        className="inline-flex h-2 w-2 shrink-0 rounded-full bg-status-warning"
        aria-hidden
      />
    );
  }
  if (streaming) {
    return (
      <span className="relative inline-flex h-2 w-2 shrink-0" aria-hidden>
        <span className="absolute inline-flex h-full w-full rounded-full bg-pc-accent opacity-60 animate-ping" />
        <span className="relative inline-flex h-2 w-2 rounded-full bg-pc-accent" />
      </span>
    );
  }
  if (unread) {
    return (
      <span
        className="inline-flex h-2 w-2 shrink-0 rounded-full bg-pc-accent"
        aria-hidden
      />
    );
  }
  return (
    <span
      className={[
        'inline-flex h-2 w-2 shrink-0 rounded-full',
        active ? 'bg-pc-accent/40' : 'bg-pc-text-faint/40',
      ].join(' ')}
      aria-hidden
    />
  );
}

export default ChatTabBar;
