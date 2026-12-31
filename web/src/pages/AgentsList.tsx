import { useEffect, useState, useCallback } from 'react';
import { Link } from 'react-router-dom';
import { Bot, Plus } from 'lucide-react';
import AgentCard from '@/components/AgentCard';
import AgentDrawer from '@/components/AgentDrawer';
import { Button, ErrorState, PageHeader } from '@/components/ui';
import { t } from '@/lib/i18n';
import { loadAgentSummaries, toggleAgentEnabled, type AgentSummary } from '@/lib/agents';

interface AgentSummariesState {
  loading: boolean;
  hasLoaded: boolean;
  loadError: string | null;
  actionError: string | null;
  agents: AgentSummary[];
}

export default function AgentsList() {
  const [state, setState] = useState<AgentSummariesState>({
    loading: true,
    hasLoaded: false,
    loadError: null,
    actionError: null,
    agents: [],
  });
  const [toggling, setToggling] = useState<Set<string>>(new Set());
  // Selecting a row sets the drawer's agent (by alias); closing clears it. We
  // key off the alias so the open drawer reflects live toggle updates.
  const [selectedAlias, setSelectedAlias] = useState<string | null>(null);

  const refresh = useCallback(() => {
    setState((s) => ({ ...s, loading: true, loadError: null }));
    loadAgentSummaries()
      .then((agents) =>
        setState((s) => ({
          ...s,
          loading: false,
          hasLoaded: true,
          loadError: null,
          agents,
        })),
      )
      .catch((err: unknown) =>
        setState((s) => ({
          ...s,
          loading: false,
          loadError: err instanceof Error ? err.message : t('agents_list.load_failed'),
        })),
      );
  }, []);

  useEffect(() => {
    refresh();
  }, [refresh]);

  const toggleEnabled = useCallback(async (agent: AgentSummary) => {
    setToggling((prev) => new Set(prev).add(agent.alias));
    setState((s) => ({ ...s, actionError: null }));
    try {
      await toggleAgentEnabled(agent.alias, !agent.enabled);
      setState((s) => ({
        ...s,
        agents: s.agents.map((a) =>
          a.alias === agent.alias ? { ...a, enabled: !a.enabled } : a,
        ),
      }));
    } catch (err) {
      setState((s) => ({
        ...s,
        actionError:
          err instanceof Error
            ? err.message
            : `${t('agents_list.toggle_failed_prefix')}${agent.alias}`,
      }));
    } finally {
      setToggling((prev) => {
        const next = new Set(prev);
        next.delete(agent.alias);
        return next;
      });
    }
  }, []);

  const selectedAgent =
    selectedAlias === null
      ? null
      : state.agents.find((a) => a.alias === selectedAlias) ?? null;

  return (
    <div className="p-6 max-w-6xl mx-auto">
      <PageHeader
        className="mb-6"
        title={t('nav.agents')}
        description={t('agents_list.description')}
        actions={
          <Link to="/config/agents">
            <Button variant="primary" size="md">
              <Plus className="h-4 w-4" />
              {t('agents_list.new_agent')}
            </Button>
          </Link>
        }
      />

      {state.actionError && (
        <ErrorState
          variant="banner"
          message={state.actionError}
          onDismiss={() => setState((s) => ({ ...s, actionError: null }))}
          className="mb-4"
        />
      )}

      {state.loadError && state.hasLoaded && (
        <ErrorState
          variant="banner"
          title={t('agents_list.load_failed')}
          message={state.loadError}
          onRetry={refresh}
          retrying={state.loading}
          onDismiss={() => setState((s) => ({ ...s, loadError: null }))}
          className="mb-4"
        />
      )}

      {state.loading && !state.hasLoaded ? (
        <div className="rounded-[var(--radius-lg)] border border-pc-border bg-pc-surface p-8 text-center text-sm text-pc-text-muted">
          {t('common.loading')}
        </div>
      ) : state.loadError && !state.hasLoaded ? (
        <ErrorState
          variant="panel"
          title={t('agents_list.load_failed')}
          message={state.loadError}
          onRetry={refresh}
          retrying={state.loading}
        />
      ) : state.agents.length === 0 ? (
        <EmptyState />
      ) : (
        <div className="rounded-[var(--radius-lg)] border border-pc-border bg-pc-surface overflow-hidden">
          {state.agents.map((agent) => (
            <AgentCard
              key={agent.alias}
              agent={agent}
              selected={agent.alias === selectedAlias}
              onSelect={() => setSelectedAlias(agent.alias)}
            />
          ))}
        </div>
      )}

      <AgentDrawer
        agent={selectedAgent}
        onClose={() => setSelectedAlias(null)}
        onToggle={toggleEnabled}
        toggling={selectedAgent ? toggling.has(selectedAgent.alias) : false}
      />
    </div>
  );
}

function EmptyState() {
  return (
    <div className="rounded-[var(--radius-lg)] border border-dashed border-pc-border bg-pc-surface p-12 text-center">
      <div className="h-12 w-12 rounded-[var(--radius-lg)] mx-auto mb-4 flex items-center justify-center bg-pc-accent/10">
        <Bot className="h-6 w-6 text-pc-accent" />
      </div>
      <p className="text-base font-medium mb-1 text-pc-text">
        {t('agents_list.empty_title')}
      </p>
      <p className="text-sm mb-4 text-pc-text-muted">
        {t('agents_list.empty_hint')}
      </p>
      <Link to="/config/agents" className="inline-block">
        <Button variant="primary" size="md">
          <Plus className="h-4 w-4" />
          {t('agents_list.open_config')}
        </Button>
      </Link>
    </div>
  );
}
