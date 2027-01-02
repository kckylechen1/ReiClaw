import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import {
  AlertCircle,
  ArrowLeft,
  ArrowRight,
  Check,
  CheckCircle2,
  Eye,
  EyeOff,
  Loader2,
  RotateCw,
  Shield,
  Sparkles,
} from 'lucide-react';
import {
  getMapKeys,
  listProps,
  reloadDaemon,
  UnauthorizedError,
} from '@/lib/api';
import { Button } from '@/components/ui';
import { t } from '@/lib/i18n';
import {
  applyQuickstartConfig,
  extractProviderRefsFromProps,
  formatQuickstartError,
  isProviderLocal,
  resolveProviderRef,
  resolveRiskAlias,
  resolveRuntimeAlias,
  RISK_PRESETS,
  validateIdentityStep,
  validateProviderStep,
  validateSafetyStep,
  waitForGatewayHealth,
  type ApplyStage,
  type CatalogProvider,
  type FieldErrors,
  type QuickstartDraft,
  type QuickstartStepIndex,
} from '@/lib/quickstart';

interface PickerItem {
  key: string;
  label: string;
  description?: string;
}

interface AgentOptionsSummary {
  model_providers: string[];
  risk_profiles: string[];
  runtime_profiles: string[];
  agents: string[];
}

interface FeaturedProviderCard {
  name: string;
  label: string;
  subtitle: string;
  local: boolean;
}

const FEATURED_PROVIDERS: readonly FeaturedProviderCard[] = [
  {
    name: 'openai',
    label: 'OpenAI',
    subtitle: 'GPT-4o, o3-mini & reasoning',
    local: false,
  },
  {
    name: 'anthropic',
    label: 'Anthropic',
    subtitle: 'Claude Sonnet & Haiku',
    local: false,
  },
  {
    name: 'ollama',
    label: 'Ollama (Local)',
    subtitle: 'On-device Llama, Qwen & DeepSeek',
    local: true,
  },
];

const SUGGESTED_MODELS: Record<string, readonly string[]> = {
  openai: ['gpt-4o', 'gpt-4.1', 'o3-mini'],
  anthropic: ['claude-sonnet-4-5', 'claude-haiku-4-5'],
  ollama: ['llama3.2:latest', 'qwen2.5:latest', 'deepseek-r1:latest'],
};

const BUILTIN_CATALOG: readonly CatalogProvider[] = FEATURED_PROVIDERS.map(
  ({ name, label, local }) => ({ name, label, local }),
);

const BUILTIN_MEMORY_ITEMS: PickerItem[] = [
  {
    key: 'markdown',
    label: 'Markdown',
    description: 'Human-readable local markdown files with no external database.',
  },
  {
    key: 'memorycore',
    label: 'MemoryCore',
    description: 'Portable local memory kernel with structured recall and companion memory.',
  },
  {
    key: 'none',
    label: 'None',
    description: 'Stateless conversations without persistent memory storage.',
  },
];

const MEMORY_DESCRIPTIONS: Record<string, string> = {
  memorycore: 'Portable local memory kernel with structured recall and companion memory.',
  markdown: 'Human-readable local markdown files with no external database.',
  none: 'Stateless conversations without persistent memory storage.',
};

const STEP_KEYS: readonly string[] = [
  'quickstart.step.provider',
  'quickstart.step.safety',
  'quickstart.step.identity',
  'quickstart.step.review',
];

const CUSTOM_MODEL_SENTINEL = '__custom__';

const INITIAL_DRAFT: QuickstartDraft = {
  providerMode: 'create',
  existingProvider: '',
  providerType: 'openai',
  providerAlias: 'default',
  apiKey: '',
  endpointUri: '',
  model: '',
  riskMode: 'create',
  existingRiskProfile: '',
  riskPreset: 'balanced',
  memoryBackend: 'markdown',
  agentAlias: '',
  systemPrompt: '',
};

export default function Quickstart() {
  const navigate = useNavigate();

  const [step, setStep] = useState<QuickstartStepIndex>(0);
  const [draft, setDraft] = useState<QuickstartDraft>(INITIAL_DRAFT);
  const [errors, setErrors] = useState<FieldErrors>({});

  // Gateway discovery data
  const [loadingInit, setLoadingInit] = useState(true);
  const [initError, setInitError] = useState<string | null>(null);
  const catalog = BUILTIN_CATALOG;
  const [agentOptions, setAgentOptions] = useState<AgentOptionsSummary | null>(null);
  const memoryItems = BUILTIN_MEMORY_ITEMS;

  // Curated model suggestions for selected provider
  const [customModelMode, setCustomModelMode] = useState(false);

  // UI state (secrets stay strictly in memory, never in storage or URL)
  const [showApiKey, setShowApiKey] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [applyStage, setApplyStage] = useState<ApplyStage | null>(null);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [savedBeforeReloadError, setSavedBeforeReloadError] = useState<string | null>(null);

  const stepHeadingRef = useRef<HTMLHeadingElement>(null);
  const prevStepRef = useRef<QuickstartStepIndex>(0);

  const loadInitialData = useCallback(async () => {
    setLoadingInit(true);
    setInitError(null);
    try {
      const [agentsRes, risksRes, runtimesRes, providersRes] = await Promise.all([
        getMapKeys('agents'),
        getMapKeys('risk_profiles'),
        getMapKeys('runtime_profiles'),
        listProps('providers.models'),
      ]);

      const optionsResp: AgentOptionsSummary = {
        agents: agentsRes.keys ?? [],
        risk_profiles: risksRes.keys ?? [],
        runtime_profiles: runtimesRes.keys ?? [],
        model_providers: extractProviderRefsFromProps(providersRes.entries ?? []),
      };

      setAgentOptions(optionsResp);

      setDraft((prev) => {
        const hasExistingProviders = optionsResp.model_providers.length > 0;
        const hasExistingRisks = optionsResp.risk_profiles.length > 0;
        const defaultMemory = BUILTIN_MEMORY_ITEMS[0]?.key ?? 'markdown';
        const defaultModel = SUGGESTED_MODELS[prev.providerType]?.[0] ?? '';
        return {
          ...prev,
          model: prev.model || defaultModel,
          existingProvider:
            prev.existingProvider || optionsResp.model_providers[0] || '',
          providerMode:
            hasExistingProviders && prev.providerMode === 'existing'
              ? 'existing'
              : prev.providerMode,
          existingRiskProfile:
            prev.existingRiskProfile || optionsResp.risk_profiles[0] || '',
          riskMode:
            hasExistingRisks && prev.riskMode === 'existing'
              ? 'existing'
              : prev.riskMode,
          memoryBackend: BUILTIN_MEMORY_ITEMS.some((m) => m.key === prev.memoryBackend)
            ? prev.memoryBackend
            : defaultMemory,
        };
      });
    } catch (err) {
      if (err instanceof UnauthorizedError) {
        // App-level unauthorized listener opens the pairing flow.
        return;
      }
      setInitError(`${t('quickstart.load_error')} ${formatQuickstartError(err)}`);
    } finally {
      setLoadingInit(false);
    }
  }, []);

  useEffect(() => {
    void loadInitialData();
  }, [loadInitialData]);

  const models = useMemo(
    () => (draft.providerMode === 'create' ? [...(SUGGESTED_MODELS[draft.providerType] ?? [])] : []),
    [draft.providerMode, draft.providerType],
  );

  // Sync default suggested model whenever providerType changes in Create New mode
  useEffect(() => {
    if (draft.providerMode !== 'create' || !draft.providerType) return;
    setCustomModelMode(false);
    const list = SUGGESTED_MODELS[draft.providerType] ?? [];
    setDraft((prev) => {
      if (prev.providerType !== draft.providerType) return prev;
      const firstModel = list[0];
      if (firstModel && !list.includes(prev.model)) {
        return { ...prev, model: firstModel };
      }
      return prev;
    });
  }, [draft.providerMode, draft.providerType]);

  // Move focus to the step heading when advancing/retreating for keyboard users
  useEffect(() => {
    if (!loadingInit && prevStepRef.current !== step) {
      stepHeadingRef.current?.focus();
    }
    prevStepRef.current = step;
  }, [step, loadingInit]);

  const existingProviders = agentOptions?.model_providers ?? [];
  const existingRiskProfiles = agentOptions?.risk_profiles ?? [];
  const existingRuntimeProfiles = agentOptions?.runtime_profiles ?? [];
  const existingAgents = agentOptions?.agents ?? [];

  const isSelectedProviderLocal = useMemo(
    () => isProviderLocal(draft.providerType, catalog),
    [draft.providerType, catalog],
  );

  const featuredCards = FEATURED_PROVIDERS;

  const updateField = <K extends keyof QuickstartDraft>(
    field: K,
    value: QuickstartDraft[K],
  ) => {
    setDraft((prev) => ({ ...prev, [field]: value }));
    setErrors((prev) => {
      if (!prev[field]) return prev;
      const next = { ...prev };
      delete next[field];
      return next;
    });
  };

  const validateCurrentStep = (targetStep: QuickstartStepIndex): FieldErrors => {
    if (targetStep === 0) return validateProviderStep(draft, catalog);
    if (targetStep === 1) return validateSafetyStep(draft);
    if (targetStep === 2) return validateIdentityStep(draft, existingAgents);
    return {};
  };

  const handleContinue = () => {
    const stepErrors = validateCurrentStep(step);
    if (Object.keys(stepErrors).length > 0) {
      setErrors(stepErrors);
      return;
    }
    setErrors({});
    setSubmitError(null);
    if (step < 3) {
      setStep((prev) => (prev + 1) as QuickstartStepIndex);
    }
  };

  const handleBack = () => {
    setErrors({});
    setSubmitError(null);
    if (step === 0) {
      navigate('/');
      return;
    }
    setStep((prev) => (prev - 1) as QuickstartStepIndex);
  };

  const handleStepJump = (target: QuickstartStepIndex) => {
    if (submitting || target >= step) return;
    setErrors({});
    setSubmitError(null);
    setStep(target);
  };

  const handleLaunch = async () => {
    // Re-validate all prior steps before writing anything
    const pErr = validateProviderStep(draft, catalog);
    if (Object.keys(pErr).length > 0) {
      setErrors(pErr);
      setStep(0);
      return;
    }
    const sErr = validateSafetyStep(draft);
    if (Object.keys(sErr).length > 0) {
      setErrors(sErr);
      setStep(1);
      return;
    }
    const iErr = validateIdentityStep(draft, existingAgents);
    if (Object.keys(iErr).length > 0) {
      setErrors(iErr);
      setStep(2);
      return;
    }

    setSubmitting(true);
    setSubmitError(null);
    setSavedBeforeReloadError(null);

    const lastStage: { current: ApplyStage } = { current: 'provider' };
    try {
      const result = await applyQuickstartConfig(draft, {
        catalog,
        existingRiskProfiles,
        existingRuntimeProfiles,
        onStage: (stage) => {
          lastStage.current = stage;
          setApplyStage(stage);
        },
      });
      navigate(`/agent/${encodeURIComponent(result.agentAlias)}`);
    } catch (err) {
      if (err instanceof UnauthorizedError) {
        return;
      }
      const message = formatQuickstartError(err);
      if (lastStage.current === 'reload' || lastStage.current === 'health') {
        setSavedBeforeReloadError(draft.agentAlias.trim());
        setSubmitError(
          `Configuration was saved, but daemon reload did not complete: ${message}`,
        );
      } else {
        setSubmitError(`Could not save configuration: ${message}`);
      }
    } finally {
      setSubmitting(false);
      setApplyStage(null);
    }
  };

  const handleRetryReload = async () => {
    const alias = savedBeforeReloadError || draft.agentAlias.trim();
    if (!alias) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      setApplyStage('reload');
      await reloadDaemon();
      setApplyStage('health');
      await waitForGatewayHealth();
      navigate(`/agent/${encodeURIComponent(alias)}`);
    } catch (err) {
      if (err instanceof UnauthorizedError) return;
      setSubmitError(`Reload failed: ${formatQuickstartError(err)}`);
    } finally {
      setSubmitting(false);
      setApplyStage(null);
    }
  };

  const runtimeChoice = useMemo(
    () => resolveRuntimeAlias(draft, catalog, existingRuntimeProfiles),
    [draft, catalog, existingRuntimeProfiles],
  );

  const stageLabel = applyStage ? t(`quickstart.stage.${applyStage}`) : '';

  return (
    <div className="flex flex-col items-center justify-start px-4 sm:px-6 py-8 sm:py-10">
      <div className="w-full max-w-[760px]">
        {/* Calm Header */}
        <div className="mb-8">
          <h1 className="text-2xl font-semibold tracking-tight text-pc-text mb-2">
            {existingAgents.length > 0
              ? t('quickstart.heading_another')
              : t('quickstart.heading_first')}
          </h1>
          <p className="text-sm text-pc-text-secondary">
            {t('quickstart.subtitle')}
          </p>
        </div>

        {/* 4-Step Horizontal Progress Stepper */}
        <nav aria-label={t('quickstart.steps_aria')} className="mb-8">
          <ol className="grid grid-cols-2 sm:grid-cols-4 gap-3">
            {STEP_KEYS.map((labelKey, idx) => {
              const stepIdx = idx as QuickstartStepIndex;
              const isActive = step === stepIdx;
              const isCompleted = step > stepIdx;
              const barClass =
                isActive || isCompleted ? 'bg-pc-accent' : 'bg-pc-elevated';

              const content = (
                <div className="flex flex-col gap-2 w-full text-left">
                  <div className={`h-1 w-full rounded-full transition-colors ${barClass}`} />
                  <div className="flex items-center gap-2 min-w-0">
                    <span
                      className={[
                        'w-5 h-5 rounded-full font-mono text-[11px] font-medium flex items-center justify-center shrink-0 border transition-colors',
                        isActive || isCompleted
                          ? 'bg-pc-accent/15 border-pc-accent text-pc-accent'
                          : 'bg-pc-surface border-pc-border-strong text-pc-text-muted',
                      ].join(' ')}
                    >
                      {isCompleted ? <Check className="h-3 w-3" aria-hidden="true" /> : idx + 1}
                    </span>
                    <span
                      className={[
                        'text-[13px] font-medium truncate',
                        isActive
                          ? 'text-pc-accent'
                          : isCompleted
                            ? 'text-pc-text'
                            : 'text-pc-text-muted',
                      ].join(' ')}
                    >
                      {t(labelKey)}
                    </span>
                  </div>
                </div>
              );

              return (
                <li key={labelKey} aria-current={isActive ? 'step' : undefined} className="flex">
                  {isCompleted ? (
                    <button
                      type="button"
                      onClick={() => handleStepJump(stepIdx)}
                      disabled={submitting}
                      className="block w-full cursor-pointer rounded-[var(--radius-sm)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)]"
                    >
                      {content}
                    </button>
                  ) : (
                    content
                  )}
                </li>
              );
            })}
          </ol>
        </nav>

        {/* Initial discovery error */}
        {initError && (
          <div
            role="alert"
            className="mb-6 rounded-[var(--radius-lg)] border border-status-error/30 bg-status-error/10 p-4 flex items-start justify-between gap-3 text-sm text-status-error"
          >
            <div className="flex items-start gap-2.5">
              <AlertCircle className="h-4 w-4 shrink-0 mt-0.5" />
              <span>{initError}</span>
            </div>
            <Button variant="ghost" size="sm" onClick={() => void loadInitialData()}>
              {t('quickstart.retry')}
            </Button>
          </div>
        )}

        {/* Main Card */}
        <section className="bg-pc-surface border border-pc-border rounded-[var(--radius-lg)] overflow-hidden">
          {loadingInit ? (
            <div className="p-12 flex flex-col items-center justify-center gap-3 text-sm text-pc-text-muted">
              <Loader2 className="h-6 w-6 animate-spin text-pc-accent" />
              <span>{t('dashboard.loading_agents')}</span>
            </div>
          ) : (
            <>
              <div className="p-6 space-y-6">
                {/* ── Step 1: Model Provider ── */}
                {step === 0 && (
                  <>
                    <div className="flex flex-wrap items-center justify-between gap-4">
                      <h2
                        ref={stepHeadingRef}
                        tabIndex={-1}
                        className="text-base font-semibold text-pc-text outline-none"
                      >
                        {t('quickstart.step1.title')}
                      </h2>
                      <div
                        role="tablist"
                        aria-label="Provider mode"
                        className="inline-flex p-0.5 rounded-[var(--radius-md)] bg-pc-input border border-pc-border"
                      >
                        <button
                          type="button"
                          role="tab"
                          aria-selected={draft.providerMode === 'create'}
                          onClick={() => updateField('providerMode', 'create')}
                          className={[
                            'px-3 py-1.5 rounded-[var(--radius-sm)] text-xs font-medium transition-colors cursor-pointer',
                            draft.providerMode === 'create'
                              ? 'bg-pc-elevated text-pc-text'
                              : 'text-pc-text-secondary hover:text-pc-text',
                          ].join(' ')}
                        >
                          {t('quickstart.mode.create')}
                        </button>
                        <button
                          type="button"
                          role="tab"
                          aria-selected={draft.providerMode === 'existing'}
                          onClick={() => updateField('providerMode', 'existing')}
                          className={[
                            'px-3 py-1.5 rounded-[var(--radius-sm)] text-xs font-medium transition-colors cursor-pointer',
                            draft.providerMode === 'existing'
                              ? 'bg-pc-elevated text-pc-text'
                              : 'text-pc-text-secondary hover:text-pc-text',
                          ].join(' ')}
                        >
                          {t('quickstart.mode.existing')}
                          {existingProviders.length > 0 && (
                            <span className="ml-1.5 font-mono text-[11px] text-pc-accent">
                              ({existingProviders.length})
                            </span>
                          )}
                        </button>
                      </div>
                    </div>

                    {draft.providerMode === 'existing' ? (
                      <div className="space-y-4">
                        {existingProviders.length === 0 ? (
                          <div className="rounded-[var(--radius-md)] border border-dashed border-pc-border p-5 text-sm text-pc-text-secondary">
                            {t('quickstart.existing_provider.empty')}
                          </div>
                        ) : (
                          <div className="space-y-1.5">
                            <label
                              htmlFor="qs-existing-provider"
                              className="block text-[13px] font-medium text-pc-text"
                            >
                              {t('quickstart.existing_provider.label')}
                            </label>
                            <select
                              id="qs-existing-provider"
                              value={draft.existingProvider}
                              onChange={(e) => updateField('existingProvider', e.target.value)}
                              className="input-electric w-full px-3.5 py-2.5 text-sm font-mono"
                            >
                              {existingProviders.map((ref) => (
                                <option key={ref} value={ref}>
                                  {ref}
                                </option>
                              ))}
                            </select>
                            <p className="text-xs text-pc-text-muted">
                              {t('quickstart.existing_provider.hint')}
                            </p>
                          </div>
                        )}
                        {errors.existingProvider && (
                          <p role="alert" className="text-xs text-status-error">
                            {errors.existingProvider}
                          </p>
                        )}
                      </div>
                    ) : (
                      <>
                        {/* Featured Provider Cards */}
                        <div
                          role="radiogroup"
                          aria-label={t('quickstart.step.provider')}
                          className="grid grid-cols-1 sm:grid-cols-3 gap-4"
                        >
                          {featuredCards.map((card) => {
                            const selected = draft.providerType === card.name;
                            return (
                              <button
                                key={card.name}
                                type="button"
                                role="radio"
                                aria-checked={selected}
                                onClick={() => {
                                  updateField('providerType', card.name);
                                  updateField('model', '');
                                }}
                                className={[
                                  'text-left p-4 rounded-[var(--radius-lg)] border transition-colors duration-150 flex flex-col gap-2 cursor-pointer',
                                  selected
                                    ? 'border-pc-accent bg-pc-accent/10'
                                    : 'border-pc-border bg-pc-elevated/40 hover:bg-pc-elevated hover:border-pc-border-strong',
                                ].join(' ')}
                              >
                                <div className="flex items-center justify-between gap-2">
                                  <span className="text-sm font-semibold text-pc-text">
                                    {card.label}
                                  </span>
                                  <CheckCircle2
                                    aria-hidden="true"
                                    className={`h-4 w-4 shrink-0 transition-opacity ${
                                      selected ? 'text-pc-accent opacity-100' : 'opacity-0'
                                    }`}
                                  />
                                </div>
                                <span className="text-xs text-pc-text-secondary leading-relaxed">
                                  {card.subtitle}
                                </span>
                              </button>
                            );
                          })}
                        </div>

                        {errors.providerType && (
                          <p role="alert" className="text-xs text-status-error">
                            {errors.providerType}
                          </p>
                        )}

                        {/* Single-Column Form */}
                        <form
                          className="space-y-5"
                          onSubmit={(e) => {
                            e.preventDefault();
                            handleContinue();
                          }}
                        >
                          {/* Provider Alias */}
                          <div className="space-y-1.5">
                            <label
                              htmlFor="qs-provider-alias"
                              className="block text-[13px] font-medium text-pc-text"
                            >
                              {t('quickstart.provider_alias.label')}
                            </label>
                            <input
                              id="qs-provider-alias"
                              type="text"
                              value={draft.providerAlias}
                              onChange={(e) => updateField('providerAlias', e.target.value)}
                              placeholder={t('quickstart.provider_alias.placeholder')}
                              autoComplete="off"
                              className="input-electric w-full px-3.5 py-2.5 text-sm font-mono"
                            />
                            {errors.providerAlias && (
                              <p role="alert" className="text-xs text-status-error">
                                {errors.providerAlias}
                              </p>
                            )}
                          </div>

                          {/* API Key (remote) OR Local Endpoint URL (local) */}
                          {isSelectedProviderLocal ? (
                            <div className="space-y-1.5">
                              <label
                                htmlFor="qs-endpoint-uri"
                                className="block text-[13px] font-medium text-pc-text"
                              >
                                {t('quickstart.endpoint.label')}
                              </label>
                              <input
                                id="qs-endpoint-uri"
                                type="url"
                                value={draft.endpointUri}
                                onChange={(e) => updateField('endpointUri', e.target.value)}
                                placeholder={t('quickstart.endpoint.placeholder')}
                                autoComplete="off"
                                className="input-electric w-full px-3.5 py-2.5 text-sm font-mono"
                              />
                              <p className="text-xs text-pc-text-muted">
                                {t('quickstart.endpoint.hint')}
                              </p>
                            </div>
                          ) : (
                            <div className="space-y-1.5">
                              <label
                                htmlFor="qs-api-key"
                                className="block text-[13px] font-medium text-pc-text"
                              >
                                {t('quickstart.api_key.label')}
                              </label>
                              <div className="relative">
                                <input
                                  id="qs-api-key"
                                  type={showApiKey ? 'text' : 'password'}
                                  value={draft.apiKey}
                                  onChange={(e) => updateField('apiKey', e.target.value)}
                                  placeholder={t('quickstart.api_key.placeholder')}
                                  autoComplete="off"
                                  className="input-electric w-full px-3.5 py-2.5 pr-10 text-sm font-mono"
                                />
                                <button
                                  type="button"
                                  onClick={() => setShowApiKey((v) => !v)}
                                  aria-label={
                                    showApiKey
                                      ? t('fieldform.secret_hide')
                                      : t('fieldform.secret_reveal')
                                  }
                                  aria-pressed={showApiKey}
                                  className="btn-icon absolute right-1.5 top-1/2 -translate-y-1/2"
                                >
                                  {showApiKey ? (
                                    <EyeOff className="h-4 w-4" />
                                  ) : (
                                    <Eye className="h-4 w-4" />
                                  )}
                                </button>
                              </div>
                              <p className="text-xs text-pc-text-muted">
                                {t('quickstart.api_key.hint')}
                              </p>
                              {errors.apiKey && (
                                <p role="alert" className="text-xs text-status-error">
                                  {errors.apiKey}
                                </p>
                              )}
                            </div>
                          )}

                          {/* Model Selector */}
                          <div className="space-y-1.5">
                            <div className="flex items-center justify-between gap-2">
                              <label
                                htmlFor="qs-model"
                                className="block text-[13px] font-medium text-pc-text"
                              >
                                {t('quickstart.model.label')}
                              </label>
                              {models.length > 0 && !customModelMode ? (
                                <span className="font-mono text-[11px] text-pc-text-secondary">
                                  {t('quickstart.model.live_badge')}
                                </span>
                              ) : null}
                            </div>

                            {models.length > 0 && !customModelMode ? (
                              <select
                                id="qs-model"
                                value={models.includes(draft.model) ? draft.model : models[0]}
                                onChange={(e) => {
                                  if (e.target.value === CUSTOM_MODEL_SENTINEL) {
                                    setCustomModelMode(true);
                                    updateField('model', '');
                                  } else {
                                    updateField('model', e.target.value);
                                  }
                                }}
                                className="input-electric w-full px-3.5 py-2.5 text-sm font-mono"
                              >
                                {models.map((m) => (
                                  <option key={m} value={m}>
                                    {m}
                                  </option>
                                ))}
                                <option value={CUSTOM_MODEL_SENTINEL}>
                                  {t('quickstart.model.custom_option')}
                                </option>
                              </select>
                            ) : (
                              <div className="space-y-1.5">
                                <input
                                  id="qs-model"
                                  type="text"
                                  value={draft.model}
                                  onChange={(e) => updateField('model', e.target.value)}
                                  placeholder={t('quickstart.model.custom_placeholder')}
                                  autoComplete="off"
                                  className="input-electric w-full px-3.5 py-2.5 text-sm font-mono"
                                />
                                {models.length > 0 && (
                                  <button
                                    type="button"
                                    onClick={() => {
                                      setCustomModelMode(false);
                                      updateField('model', models[0] ?? '');
                                    }}
                                    className="text-xs text-pc-accent hover:underline cursor-pointer"
                                  >
                                    Choose from catalog list
                                  </button>
                                )}
                              </div>
                            )}
                            {errors.model && (
                              <p role="alert" className="text-xs text-status-error">
                                {errors.model}
                              </p>
                            )}
                          </div>
                        </form>
                      </>
                    )}
                  </>
                )}

                {/* ── Step 2: Safety & Memory ── */}
                {step === 1 && (
                  <>
                    <div className="flex flex-wrap items-center justify-between gap-4">
                      <h2
                        ref={stepHeadingRef}
                        tabIndex={-1}
                        className="text-base font-semibold text-pc-text outline-none"
                      >
                        {t('quickstart.step2.title')}
                      </h2>
                      {existingRiskProfiles.length > 0 && (
                        <div
                          role="tablist"
                          aria-label="Risk profile mode"
                          className="inline-flex p-0.5 rounded-[var(--radius-md)] bg-pc-input border border-pc-border"
                        >
                          <button
                            type="button"
                            role="tab"
                            aria-selected={draft.riskMode === 'create'}
                            onClick={() => updateField('riskMode', 'create')}
                            className={[
                              'px-3 py-1.5 rounded-[var(--radius-sm)] text-xs font-medium transition-colors cursor-pointer',
                              draft.riskMode === 'create'
                                ? 'bg-pc-elevated text-pc-text'
                                : 'text-pc-text-secondary hover:text-pc-text',
                            ].join(' ')}
                          >
                            {t('quickstart.mode.create')}
                          </button>
                          <button
                            type="button"
                            role="tab"
                            aria-selected={draft.riskMode === 'existing'}
                            onClick={() => updateField('riskMode', 'existing')}
                            className={[
                              'px-3 py-1.5 rounded-[var(--radius-sm)] text-xs font-medium transition-colors cursor-pointer',
                              draft.riskMode === 'existing'
                                ? 'bg-pc-elevated text-pc-text'
                                : 'text-pc-text-secondary hover:text-pc-text',
                            ].join(' ')}
                          >
                            {t('quickstart.mode.existing')} ({existingRiskProfiles.length})
                          </button>
                        </div>
                      )}
                    </div>

                    {/* Risk Profile Selection */}
                    <div className="space-y-3">
                      <div className="flex items-center gap-2 text-[13px] font-medium text-pc-text">
                        <Shield className="h-4 w-4 text-pc-accent" aria-hidden="true" />
                        <span>{t('quickstart.risk.label')}</span>
                      </div>

                      {draft.riskMode === 'existing' && existingRiskProfiles.length > 0 ? (
                        <div className="space-y-1.5">
                          <label
                            htmlFor="qs-existing-risk"
                            className="block text-xs text-pc-text-secondary"
                          >
                            {t('quickstart.risk.existing_label')}
                          </label>
                          <select
                            id="qs-existing-risk"
                            value={draft.existingRiskProfile}
                            onChange={(e) => updateField('existingRiskProfile', e.target.value)}
                            className="input-electric w-full px-3.5 py-2.5 text-sm font-mono"
                          >
                            {existingRiskProfiles.map((alias) => (
                              <option key={alias} value={alias}>
                                {alias}
                              </option>
                            ))}
                          </select>
                        </div>
                      ) : (
                        <div
                          role="radiogroup"
                          aria-label={t('quickstart.risk.label')}
                          className="grid grid-cols-1 sm:grid-cols-3 gap-3"
                        >
                          {RISK_PRESETS.map((preset) => {
                            const selected = draft.riskPreset === preset.key;
                            return (
                              <button
                                key={preset.key}
                                type="button"
                                role="radio"
                                aria-checked={selected}
                                onClick={() => updateField('riskPreset', preset.key)}
                                className={[
                                  'text-left p-4 rounded-[var(--radius-lg)] border transition-colors duration-150 flex flex-col gap-2 cursor-pointer',
                                  selected
                                    ? 'border-pc-accent bg-pc-accent/10'
                                    : 'border-pc-border bg-pc-elevated/40 hover:bg-pc-elevated hover:border-pc-border-strong',
                                ].join(' ')}
                              >
                                <div className="flex items-center justify-between gap-2">
                                  <span className="text-sm font-semibold text-pc-text">
                                    {preset.label}
                                  </span>
                                  <CheckCircle2
                                    aria-hidden="true"
                                    className={`h-4 w-4 shrink-0 ${
                                      selected ? 'text-pc-accent opacity-100' : 'opacity-0'
                                    }`}
                                  />
                                </div>
                                {preset.badge && (
                                  <span className="inline-flex self-start px-2 py-0.5 rounded-full text-[11px] font-medium bg-pc-accent/15 text-pc-accent">
                                    {preset.badge}
                                  </span>
                                )}
                                <p className="text-xs text-pc-text-secondary leading-relaxed">
                                  {preset.summary}
                                </p>
                              </button>
                            );
                          })}
                        </div>
                      )}
                      {(errors.riskPreset || errors.existingRiskProfile) && (
                        <p role="alert" className="text-xs text-status-error">
                          {errors.riskPreset || errors.existingRiskProfile}
                        </p>
                      )}
                    </div>

                    {/* Memory Backend Selection */}
                    <div className="space-y-3 pt-2 border-t border-pc-border">
                      <span className="block text-[13px] font-medium text-pc-text">
                        {t('quickstart.memory.label')}
                      </span>
                      <div
                        role="radiogroup"
                        aria-label={t('quickstart.memory.label')}
                        className="grid grid-cols-1 sm:grid-cols-2 gap-3"
                      >
                        {memoryItems.map((item) => {
                          const selected = draft.memoryBackend === item.key;
                          const desc =
                            item.description ||
                            MEMORY_DESCRIPTIONS[item.key] ||
                            '';
                          return (
                            <button
                              key={item.key}
                              type="button"
                              role="radio"
                              aria-checked={selected}
                              onClick={() => updateField('memoryBackend', item.key)}
                              className={[
                                'text-left p-4 rounded-[var(--radius-lg)] border transition-colors duration-150 flex flex-col gap-1.5 cursor-pointer',
                                selected
                                  ? 'border-pc-accent bg-pc-accent/10'
                                  : 'border-pc-border bg-pc-elevated/40 hover:bg-pc-elevated hover:border-pc-border-strong',
                              ].join(' ')}
                            >
                              <div className="flex items-center justify-between gap-2">
                                <span className="text-sm font-semibold text-pc-text">
                                  {item.label}
                                </span>
                                <CheckCircle2
                                  aria-hidden="true"
                                  className={`h-4 w-4 shrink-0 ${
                                    selected ? 'text-pc-accent opacity-100' : 'opacity-0'
                                  }`}
                                />
                              </div>
                              {desc && (
                                <p className="text-xs text-pc-text-secondary leading-relaxed">
                                  {desc}
                                </p>
                              )}
                            </button>
                          );
                        })}
                      </div>
                      {errors.memoryBackend && (
                        <p role="alert" className="text-xs text-status-error">
                          {errors.memoryBackend}
                        </p>
                      )}
                    </div>
                  </>
                )}

                {/* ── Step 3: Agent Identity ── */}
                {step === 2 && (
                  <>
                    <h2
                      ref={stepHeadingRef}
                      tabIndex={-1}
                      className="text-base font-semibold text-pc-text outline-none"
                    >
                      {t('quickstart.step3.title')}
                    </h2>

                    <form
                      className="space-y-5"
                      onSubmit={(e) => {
                        e.preventDefault();
                        handleContinue();
                      }}
                    >
                      <div className="space-y-1.5">
                        <label
                          htmlFor="qs-agent-alias"
                          className="block text-[13px] font-medium text-pc-text"
                        >
                          {t('quickstart.agent_alias.label')}
                        </label>
                        <input
                          id="qs-agent-alias"
                          type="text"
                          value={draft.agentAlias}
                          onChange={(e) => updateField('agentAlias', e.target.value)}
                          placeholder={t('quickstart.agent_alias.placeholder')}
                          autoComplete="off"
                          className="input-electric w-full px-3.5 py-2.5 text-sm font-mono"
                        />
                        <p className="text-xs text-pc-text-muted">
                          {t('quickstart.agent_alias.hint')}
                        </p>
                        {errors.agentAlias && (
                          <p role="alert" className="text-xs text-status-error">
                            {errors.agentAlias}
                          </p>
                        )}
                      </div>

                      <div className="space-y-1.5">
                        <label
                          htmlFor="qs-system-prompt"
                          className="block text-[13px] font-medium text-pc-text"
                        >
                          {t('quickstart.system_prompt.label')}
                        </label>
                        <textarea
                          id="qs-system-prompt"
                          rows={4}
                          value={draft.systemPrompt}
                          onChange={(e) => updateField('systemPrompt', e.target.value)}
                          placeholder={t('quickstart.system_prompt.placeholder')}
                          className="input-electric w-full px-3.5 py-2.5 text-sm resize-y"
                        />
                        <p className="text-xs text-pc-text-muted">
                          {t('quickstart.system_prompt.hint')}
                        </p>
                      </div>
                    </form>
                  </>
                )}

                {/* ── Step 4: Review & Launch ── */}
                {step === 3 && (
                  <>
                    <div className="space-y-1">
                      <h2
                        ref={stepHeadingRef}
                        tabIndex={-1}
                        className="text-base font-semibold text-pc-text outline-none"
                      >
                        {t('quickstart.step4.title')}
                      </h2>
                      <p className="text-sm text-pc-text-secondary">
                        {t('quickstart.review.intro')}
                      </p>
                    </div>

                    <dl className="divide-y divide-pc-border rounded-[var(--radius-md)] border border-pc-border bg-pc-input/60">
                      <ReviewRow
                        label={t('quickstart.review.provider')}
                        value={resolveProviderRef(draft)}
                        mono
                      />
                      {draft.providerMode === 'create' && (
                        <ReviewRow
                          label={t('quickstart.review.model')}
                          value={draft.model.trim()}
                          mono
                        />
                      )}
                      <ReviewRow
                        label={t('quickstart.review.credentials')}
                        value={
                          draft.providerMode === 'existing'
                            ? t('quickstart.review.credentials_existing')
                            : isSelectedProviderLocal
                              ? draft.endpointUri.trim() ||
                                t('quickstart.review.credentials_local')
                              : t('quickstart.review.credentials_set')
                        }
                      />
                      <ReviewRow
                        label={t('quickstart.review.risk')}
                        value={resolveRiskAlias(draft)}
                        mono
                      />
                      <ReviewRow
                        label={t('quickstart.review.runtime')}
                        value={runtimeChoice.alias}
                        mono
                      />
                      <ReviewRow
                        label={t('quickstart.review.memory')}
                        value={draft.memoryBackend}
                        mono
                      />
                      <ReviewRow
                        label={t('quickstart.review.agent')}
                        value={draft.agentAlias.trim()}
                        mono
                      />
                      <ReviewRow
                        label={t('quickstart.review.prompt')}
                        value={
                          draft.systemPrompt.trim()
                            ? `${draft.systemPrompt.trim().slice(0, 120)}${
                                draft.systemPrompt.trim().length > 120 ? '…' : ''
                              }`
                            : t('quickstart.review.prompt_default')
                        }
                      />
                    </dl>

                    {submitting && stageLabel && (
                      <div
                        role="status"
                        aria-live="polite"
                        className="rounded-[var(--radius-md)] border border-pc-accent/30 bg-pc-accent/10 px-4 py-3 flex items-center gap-2.5 text-sm text-pc-accent"
                      >
                        <Loader2 className="h-4 w-4 animate-spin shrink-0" />
                        <span>{stageLabel}</span>
                      </div>
                    )}

                    {submitError && (
                      <div
                        role="alert"
                        className="rounded-[var(--radius-md)] border border-status-error/30 bg-status-error/10 p-4 space-y-3 text-sm text-status-error"
                      >
                        <div className="flex items-start gap-2.5">
                          <AlertCircle className="h-4 w-4 shrink-0 mt-0.5" />
                          <span>{submitError}</span>
                        </div>
                        {savedBeforeReloadError && (
                          <div className="flex flex-wrap items-center gap-2 pl-6">
                            <Button
                              variant="primary"
                              size="sm"
                              onClick={() => void handleRetryReload()}
                              disabled={submitting}
                            >
                              <RotateCw className="h-3.5 w-3.5" />
                              {t('quickstart.action.retry_reload')}
                            </Button>
                            <Button
                              variant="ghost"
                              size="sm"
                              onClick={() =>
                                navigate(
                                  `/agent/${encodeURIComponent(savedBeforeReloadError)}`,
                                )
                              }
                            >
                              {t('quickstart.action.open_agent')}
                            </Button>
                          </div>
                        )}
                      </div>
                    )}
                  </>
                )}
              </div>

              {/* Card Footer */}
              <div className="px-6 py-4 bg-pc-elevated/40 border-t border-pc-border flex items-center justify-between gap-3">
                <Button
                  variant="ghost"
                  size="md"
                  onClick={handleBack}
                  disabled={submitting}
                >
                  {step > 0 && <ArrowLeft className="h-4 w-4" aria-hidden="true" />}
                  {step === 0
                    ? t('quickstart.action.cancel')
                    : t('quickstart.action.back')}
                </Button>

                {step < 3 ? (
                  <Button
                    variant="primary"
                    size="md"
                    onClick={handleContinue}
                    disabled={submitting}
                  >
                    <span>{t('quickstart.action.continue')}</span>
                    <ArrowRight className="h-4 w-4" aria-hidden="true" />
                  </Button>
                ) : (
                  <Button
                    variant="primary"
                    size="md"
                    onClick={() => void handleLaunch()}
                    disabled={submitting}
                  >
                    {submitting ? (
                      <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
                    ) : (
                      <Sparkles className="h-4 w-4" aria-hidden="true" />
                    )}
                    <span>{t('quickstart.action.launch')}</span>
                  </Button>
                )}
              </div>
            </>
          )}
        </section>
      </div>
    </div>
  );
}

function ReviewRow({
  label,
  value,
  mono = false,
}: {
  label: string;
  value: string;
  mono?: boolean;
}) {
  return (
    <div className="px-4 py-3 flex flex-col sm:flex-row sm:items-center sm:justify-between gap-1 text-sm">
      <dt className="text-pc-text-secondary shrink-0">{label}</dt>
      <dd
        className={[
          'text-pc-text break-all sm:text-right',
          mono ? 'font-mono text-[13px]' : '',
        ].join(' ')}
      >
        {value}
      </dd>
    </div>
  );
}
