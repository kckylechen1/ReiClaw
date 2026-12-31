import {
  Bot,
  Brain,
  ChevronRight,
  DollarSign,
  MessageSquare,
  Power,
  Wifi,
} from 'lucide-react';
import type { AgentSummary } from '@/lib/agents';
import { Badge, ButtonLink } from '@/components/ui';
import { formatUsd } from '@/lib/format';
import { t } from '@/lib/i18n';

export interface AgentCardProps {
  agent: AgentSummary;
  /** Open the detail drawer for this agent. */
  onSelect: () => void;
  /** Highlight when this row's agent is the one shown in the drawer. */
  selected?: boolean;
}

// A compact inline fact: icon + value, with a muted caption that collapses on
// the narrowest rows. Keeps the row dense but scannable.
function RowFact({
  icon: Icon,
  value,
  label,
  title,
}: {
  icon: typeof Wifi;
  value: string | number;
  label: string;
  title?: string;
}) {
  return (
    <span
      className="flex items-center gap-1 text-xs text-pc-text-secondary tabular-nums"
      title={title}
    >
      <Icon className="h-3.5 w-3.5 flex-shrink-0 text-pc-text-faint" aria-hidden="true" />
      <span className="font-medium text-pc-text">{value}</span>
      <span className="hidden lg:inline text-pc-text-muted">{label}</span>
    </span>
  );
}

/**
 * Dense, scannable list row for one agent. Uses a non-interactive container
 * holding a primary detail trigger button and a sibling chat link so keyboard
 * navigation and screen readers see valid, non-nested interactive controls.
 */
export default function AgentCard({ agent, onSelect, selected = false }: AgentCardProps) {
  const channelCount = agent.channels.length;
  const chatHref = `/agent/${encodeURIComponent(agent.alias)}`;

  return (
    <div
      className={[
        'group w-full flex items-center gap-3 px-4 py-3',
        'border-b border-pc-border last:border-b-0',
        'transition-colors duration-150',
        'hover:bg-[var(--pc-hover)]',
        selected ? 'bg-pc-elevated' : '',
      ]
        .filter(Boolean)
        .join(' ')}
    >
      <button
        type="button"
        onClick={onSelect}
        aria-haspopup="dialog"
        aria-label={`${t('agentcard.open_detail_prefix')} ${agent.alias} ${t('agentcard.open_detail_suffix')}`}
        className="flex-1 min-w-0 flex items-center gap-3 text-left cursor-pointer rounded-[var(--radius-sm)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)] focus-visible:ring-offset-2 focus-visible:ring-offset-pc-base"
      >
        {/* Identity */}
        <div className="h-8 w-8 rounded-[var(--radius-md)] flex-shrink-0 flex items-center justify-center bg-pc-accent/10">
          <Bot className="h-4 w-4 text-pc-accent" aria-hidden="true" />
        </div>
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2 min-w-0">
            <span className="text-sm font-semibold truncate text-pc-text">
              {agent.alias}
            </span>
            <Badge tone={agent.enabled ? 'ok' : 'neutral'} className="flex-shrink-0">
              <Power className="h-3 w-3" aria-hidden="true" />
              {agent.enabled ? t('agent.enabled') : t('agent.disabled')}
            </Badge>
          </div>
          <span className="block text-xs truncate font-mono text-pc-text-muted">
            {agent.modelProvider || t('agent.no_model_provider')}
          </span>
        </div>

        {/* Inline facts — hidden on the narrowest viewports to keep the row clean */}
        <div className="hidden sm:flex items-center gap-4 flex-shrink-0">
          <RowFact
            icon={Wifi}
            value={channelCount}
            label={channelCount === 1 ? t('agentcard.channel') : t('agentcard.channels')}
            title={
              channelCount === 0
                ? t('agentcard.no_channels_bound')
                : `${t('agentcard.channels_title')}: ${agent.channels.join(', ')}`
            }
          />
          <RowFact
            icon={MessageSquare}
            value={agent.sessionCount}
            label={agent.sessionCount === 1 ? t('agentcard.session') : t('agentcard.sessions')}
            title={t('agentcard.active_sessions')}
          />
          <RowFact
            icon={Brain}
            value={agent.memoryCount}
            label={agent.memoryCount === 1 ? t('agentcard.memory') : t('agentcard.memories')}
            title={t('agentcard.stored_memories')}
          />
          <RowFact
            icon={DollarSign}
            value={formatUsd(agent.monthCostUsd)}
            label={t('agentcard.this_month')}
            title={
              agent.monthCostUsd === null
                ? t('agent.cost_untracked_title')
                : t('agent.cost_tracked_title')
            }
          />
        </div>
      </button>

      {/* Primary action: one-click into the chat. Sibling of the detail trigger
          so keyboard and assistive technologies see separate valid controls. */}
      <ButtonLink
        to={chatHref}
        variant="ghost"
        size="sm"
        aria-label={`${t('agent.open_chat')} · ${agent.alias}`}
        title={t('agent.open_chat')}
        className="flex-shrink-0 text-xs border-transparent bg-pc-accent/10 text-pc-accent hover:bg-pc-accent/20 hover:text-pc-accent hover:border-transparent"
      >
        <MessageSquare className="h-3.5 w-3.5" aria-hidden="true" />
        <span className="hidden sm:inline">{t('agent.open_chat')}</span>
      </ButtonLink>

      <ChevronRight
        className="h-4 w-4 flex-shrink-0 text-pc-text-faint transition-colors group-hover:text-pc-text-muted"
        aria-hidden="true"
      />
    </div>
  );
}
